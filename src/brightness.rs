//! Screen brightness control through systemd-logind
//! (`SPEC-SHELL-001` FR-SHELL-028).
//!
//! Enumerates `/sys/class/backlight` (reading `brightness`/`max_brightness`)
//! and applies ~5% steps through
//! `org.freedesktop.login1.Session.SetBrightness("backlight", device, value)`
//! using the session returned by `Manager.GetSessionByPID`. The shell never
//! writes sysfs directly and does not require `brightnessctl`.

use std::path::{Path, PathBuf};

use tracing::warn;
use zbus::Connection;
use zbus::zvariant::OwnedObjectPath;

const BACKLIGHT_SUBSYSTEM: &str = "backlight";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BacklightDevice {
    pub name: String,
    pub current: u32,
    pub max: u32,
}

pub fn backlight_root() -> PathBuf {
    PathBuf::from("/sys/class/backlight")
}

/// Scans a backlight root directory in deterministic name order and returns
/// the first device with parseable brightness/max values and max > 0.
pub fn scan_backlight(root: &Path) -> Option<BacklightDevice> {
    let mut names: Vec<String> = std::fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            entry
                .file_name()
                .into_string()
                .ok()
                .filter(|name| !name.is_empty() && !name.starts_with('.'))
        })
        .collect();
    names.sort();
    for name in names {
        let dir = root.join(&name);
        let Ok(current_text) = std::fs::read_to_string(dir.join("brightness")) else {
            continue;
        };
        let Ok(max_text) = std::fs::read_to_string(dir.join("max_brightness")) else {
            continue;
        };
        let (Ok(current), Ok(max)) = (
            current_text.trim().parse::<u32>(),
            max_text.trim().parse::<u32>(),
        ) else {
            continue;
        };
        if max == 0 {
            continue;
        }
        return Some(BacklightDevice {
            name,
            current: current.min(max),
            max,
        });
    }
    None
}

/// Step size of about 5% of max_brightness, at least 1.
pub fn brightness_step(max: u32) -> u32 {
    (max / 20).max(1)
}

/// Computes the clamped target brightness for a ± step.
pub fn next_brightness(current: u32, max: u32, delta: i32) -> u32 {
    if max == 0 {
        return 0;
    }
    let current = current.min(max);
    let step = brightness_step(max) as i64;
    let delta = i64::from(delta.signum());
    let target = (i64::from(current) + delta * step).clamp(1, i64::from(max));
    target as u32
}

fn logind_error(error: impl std::fmt::Display) -> String {
    format!("brightness control failed: {error}")
}

/// Applies brightness on an existing (system or mock) D-Bus connection.
pub async fn set_brightness_on(
    connection: &Connection,
    device: &str,
    value: u32,
) -> Result<(), String> {
    let reply = connection
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "GetSessionByPID",
            &(std::process::id(),),
        )
        .await
        .map_err(logind_error)?;
    let session_path = reply
        .body()
        .deserialize::<OwnedObjectPath>()
        .map_err(logind_error)?;
    let reply = connection
        .call_method(
            Some("org.freedesktop.login1"),
            session_path.as_str(),
            Some("org.freedesktop.login1.Session"),
            "SetBrightness",
            &(BACKLIGHT_SUBSYSTEM, device, value),
        )
        .await
        .map_err(logind_error)?;
    reply.body().deserialize::<()>().map_err(logind_error)
}

/// Applies one brightness step against an explicit backlight root and bus
/// connection (used by tests). Returns `Ok(())` when no change is needed.
pub async fn apply_step_on(connection: &Connection, root: &Path, delta: i32) -> Result<(), String> {
    let device =
        scan_backlight(root).ok_or_else(|| "no usable backlight device found".to_owned())?;
    let target = next_brightness(device.current, device.max, delta);
    if target == device.current {
        return Ok(());
    }
    set_brightness_on(connection, &device.name, target).await
}

/// Applies one brightness step using the real `/sys/class/backlight` and the
/// system D-Bus. Intended to run on a helper thread.
pub fn apply_brightness_step(delta: i32) -> Result<(), String> {
    let root = backlight_root();
    if scan_backlight(&root).is_none() {
        return Err("no usable backlight device found".to_owned());
    }
    zbus::block_on(async {
        let connection = Connection::system().await.map_err(logind_error)?;
        apply_step_on(&connection, &root, delta).await
    })
}

/// Runs one brightness step asynchronously on a helper thread, logging
/// diagnostics on failure.
pub fn spawn_brightness_step(delta: i32) {
    let spawn_result = std::thread::Builder::new()
        .name("foxycat-shell-brightness".to_owned())
        .spawn(move || {
            if let Err(error) = apply_brightness_step(delta) {
                warn!(%error, "failed to change screen brightness");
            }
        });
    if let Err(error) = spawn_result {
        warn!(%error, "failed to spawn brightness worker thread");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write_device(root: &Path, name: &str, current: &str, max: &str) {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("brightness"), current).unwrap();
        fs::write(dir.join("max_brightness"), max).unwrap();
    }

    /// REQ: FR-SHELL-028 — enumeration is deterministic, skips invalid
    /// devices, and step math clamps to 1..=max.
    #[test]
    fn backlight_scan_and_step_math() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_device(root, "a-broken", "x", "100");
        write_device(root, "b-zero", "10", "0");
        write_device(root, "c-intel", "500", "1000");
        assert_eq!(
            scan_backlight(root),
            Some(BacklightDevice {
                name: "c-intel".to_owned(),
                current: 500,
                max: 1000,
            })
        );
        assert_eq!(brightness_step(1000), 50);
        assert_eq!(brightness_step(10), 1);
        assert_eq!(next_brightness(500, 1000, 1), 550);
        assert_eq!(next_brightness(500, 1000, -1), 450);
        assert_eq!(next_brightness(1000, 1000, 1), 1000);
        assert_eq!(next_brightness(1, 1000, -1), 1);
        assert_eq!(next_brightness(0, 10, -1), 1);
        assert!(scan_backlight(&root.join("missing")).is_none());
    }
}
