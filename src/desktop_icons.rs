//! Desktop directory scanning, resolution, launching and change polling
//! (`SPEC-SHELL-001` FR-SHELL-023).
//!
//! Entries come from the XDG desktop directory (`user-dirs.dirs`
//! `XDG_DESKTOP_DIR`, falling back to `$HOME/Desktop`). Non-hidden folders,
//! files, symlinks, and valid `Type=Application` `.desktop` shortcuts are
//! returned in deterministic sorted order. A polling worker publishes updated
//! lists to the shell UI when the directory contents change.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use foxycat_ui::iced::futures::channel::mpsc::UnboundedReceiver;
use tracing::warn;

use crate::launcher::{Application, load_desktop_application, spawn_application};
use crate::locale::Locale;

const DESKTOP_POLL_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopIconKind {
    Application(Application),
    Directory,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopIcon {
    pub label: String,
    pub path: PathBuf,
    pub kind: DesktopIconKind,
}

fn home_from_env(env: &impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    env("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// Resolves the XDG desktop directory from `user-dirs.dirs`, expanding
/// `$HOME`, with `$HOME/Desktop` fallback.
pub fn resolve_desktop_directory(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let home = home_from_env(&env)?;
    let config_home = env("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let user_dirs = config_home.join("user-dirs.dirs");
    if let Ok(text) = fs::read_to_string(user_dirs) {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if key.trim() != "XDG_DESKTOP_DIR" {
                continue;
            }
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
                .unwrap_or(value);
            let expanded = if value == "$HOME" {
                Some(home.clone())
            } else if let Some(rest) = value.strip_prefix("$HOME/") {
                Some(home.join(rest))
            } else if value.starts_with('/') {
                Some(PathBuf::from(value))
            } else {
                None
            };
            if let Some(path) = expanded.filter(|path| path.is_absolute()) {
                tracing::debug!(path = %path.display(), "resolved XDG desktop directory");
                return Some(path);
            }
        }
    }
    Some(home.join("Desktop"))
}

/// Scans a desktop directory into sorted icon entries.
pub fn scan_desktop_icons_in(directory: &Path, locale: Locale) -> Vec<DesktopIcon> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut icons = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if name.starts_with('.') || name.is_empty() {
            continue;
        }
        let path = entry.path();
        if !seen.insert(path.clone()) {
            continue;
        }
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            icons.push(DesktopIcon {
                label: name.to_owned(),
                path,
                kind: DesktopIconKind::Directory,
            });
            continue;
        }
        if !metadata.is_file() {
            continue;
        }
        if name.ends_with(".desktop") {
            if let Some(app) = load_desktop_application(&path, name.to_owned(), locale) {
                icons.push(DesktopIcon {
                    label: app.name.clone(),
                    path,
                    kind: DesktopIconKind::Application(app),
                });
            }
            continue;
        }
        icons.push(DesktopIcon {
            label: name.to_owned(),
            path,
            kind: DesktopIconKind::File,
        });
    }
    icons.sort_by(|a, b| {
        a.label
            .to_lowercase()
            .cmp(&b.label.to_lowercase())
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.path.cmp(&b.path))
    });
    icons
}

/// Scans the desktop directory resolved from the process environment.
pub fn scan_desktop_icons_from_env(locale: Locale) -> Vec<DesktopIcon> {
    resolve_desktop_directory(|key| std::env::var_os(key))
        .map(|directory| scan_desktop_icons_in(&directory, locale))
        .unwrap_or_default()
}

fn spawn_detached(program: &str, path: &Path) -> Result<(), String> {
    let mut command = Command::new(program);
    command
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to launch {program}: {error}"))?;
    let _ = std::thread::Builder::new()
        .name("foxycat-shell-desktop-child-wait".to_owned())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

/// Opens one desktop icon: `.desktop` shortcuts launch via the Desktop Entry
/// rules, directories open through `foxycat-files`, and files through
/// `xdg-open` without shell interpolation.
pub fn open_desktop_icon(icon: &DesktopIcon) -> Result<(), String> {
    match &icon.kind {
        DesktopIconKind::Application(app) => spawn_application(app),
        DesktopIconKind::Directory => spawn_detached("foxycat-files", &icon.path),
        DesktopIconKind::File => spawn_detached("xdg-open", &icon.path),
    }
}

/// Starts the polling worker that publishes desktop icon lists when contents
/// change (at most every two seconds).
pub fn spawn_desktop_icon_service(locale: Locale) -> UnboundedReceiver<Vec<DesktopIcon>> {
    spawn_desktop_icon_service_with(
        move || scan_desktop_icons_from_env(locale),
        DESKTOP_POLL_INTERVAL,
    )
}

/// Spawns the change-polling worker with an explicit scanner and interval
/// (used by tests and isolated verification).
pub fn spawn_desktop_icon_service_with<F>(
    mut scan: F,
    interval: Duration,
) -> UnboundedReceiver<Vec<DesktopIcon>>
where
    F: FnMut() -> Vec<DesktopIcon> + Send + 'static,
{
    let (tx, rx) = futures::channel::mpsc::unbounded();
    let spawn_result = std::thread::Builder::new()
        .name("foxycat-shell-desktop-icons".to_owned())
        .spawn(move || {
            let mut last: Option<Vec<DesktopIcon>> = None;
            loop {
                let icons = scan();
                if last.as_ref() != Some(&icons) {
                    last = Some(icons.clone());
                    if tx.unbounded_send(icons).is_err() {
                        break;
                    }
                }
                std::thread::sleep(interval);
            }
        });
    if let Err(error) = spawn_result {
        warn!(%error, "failed to spawn desktop icon watcher thread");
    }
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn env_from<'a>(pairs: &'a [(&'a str, String)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| OsString::from(value))
        }
    }

    /// REQ: FR-SHELL-023 — user-dirs.dirs XDG_DESKTOP_DIR expansion and
    /// `$HOME/Desktop` fallback.
    #[test]
    fn resolves_desktop_directory_from_user_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let home = root.join("home");
        let config = root.join("config");
        fs::create_dir_all(&home).unwrap();
        write(
            &config.join("user-dirs.dirs"),
            "# comment\nXDG_DESKTOP_DIR=\"$HOME/デスクトップ\"\n",
        );
        let pairs = [
            ("HOME", home.display().to_string()),
            ("XDG_CONFIG_HOME", config.display().to_string()),
        ];
        assert_eq!(
            resolve_desktop_directory(env_from(&pairs)),
            Some(home.join("デスクトップ"))
        );
        fs::remove_file(config.join("user-dirs.dirs")).unwrap();
        assert_eq!(
            resolve_desktop_directory(env_from(&pairs)),
            Some(home.join("Desktop"))
        );
        assert_eq!(
            resolve_desktop_directory(env_from(&[("HOME", "/home/a".to_owned())])),
            Some(PathBuf::from("/home/a/Desktop"))
        );
    }

    /// REQ: FR-SHELL-023 — scan filters hidden/invalid entries, localizes
    /// `.desktop` shortcuts, follows symlinks, and sorts deterministically.
    #[test]
    fn scans_desktop_icons_sorted_and_filtered() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let desktop = root.join("Desktop");
        fs::create_dir_all(desktop.join("Folder")).unwrap();
        write(&desktop.join("zeta.txt"), "hello");
        write(
            &desktop.join("browser.desktop"),
            "[Desktop Entry]\nType=Application\nName=Browser\nName[ja]=ブラウザ\nExec=fake-browser %U\nIcon=fake-browser\nNoDisplay=true\nOnlyShowIn=GNOME;\n",
        );
        write(
            &desktop.join("invalid.desktop"),
            "[Desktop Entry]\nType=Link\nName=Bad\nExec=bad\n",
        );
        write(
            &desktop.join("hidden.desktop"),
            "[Desktop Entry]\nType=Application\nName=Hidden\nExec=hidden\nHidden=true\n",
        );
        write(&desktop.join(".hidden.txt"), "skip");
        write(&desktop.join("alpha.desktop"), "not a desktop file\n");
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("target.txt"), desktop.join("link.txt")).unwrap();
        write(&root.join("target.txt"), "target");

        let en = scan_desktop_icons_in(&desktop, Locale::En);
        let labels: Vec<&str> = en.iter().map(|icon| icon.label.as_str()).collect();
        assert_eq!(labels, vec!["Browser", "Folder", "link.txt", "zeta.txt"]);
        assert!(matches!(
            en[0].kind,
            DesktopIconKind::Application(ref app)
                if app.name == "Browser"
                    && app.exec == vec!["fake-browser"]
                    && app.icon.as_deref() == Some("fake-browser")
        ));
        assert!(matches!(en[1].kind, DesktopIconKind::Directory));
        assert!(matches!(en[2].kind, DesktopIconKind::File));
        assert!(matches!(en[3].kind, DesktopIconKind::File));

        let ja = scan_desktop_icons_in(&desktop, Locale::Ja);
        assert!(ja.iter().any(|icon| {
            matches!(icon.kind, DesktopIconKind::Application(_)) && icon.label == "ブラウザ"
        }));
        assert!(ja.iter().all(|icon| !icon.label.starts_with('.')));
    }

    /// REQ: FR-SHELL-023 — missing directory yields an empty list; opening
    /// missing programs reports errors instead of panicking.
    #[test]
    fn empty_and_failure_paths() {
        let dir = tempfile::tempdir().unwrap();
        assert!(scan_desktop_icons_in(&dir.path().join("missing"), Locale::En).is_empty());
        let icon = DesktopIcon {
            label: "file".to_owned(),
            path: dir.path().join("x"),
            kind: DesktopIconKind::File,
        };
        let error = spawn_detached("/no/such/xdg-open", &icon.path).unwrap_err();
        assert!(error.contains("/no/such/xdg-open"), "{error}");
        let missing_app = DesktopIcon {
            label: "missing".to_owned(),
            path: dir.path().join("missing.desktop"),
            kind: DesktopIconKind::Application(Application {
                desktop_id: "missing.desktop".to_owned(),
                name: "Missing".to_owned(),
                comment: None,
                keywords: Vec::new(),
                exec: vec!["/no/such/foxycat-app".to_owned()],
                icon: None,
                terminal: false,
                path: None,
                startup_wm_class: None,
            }),
        };
        assert!(open_desktop_icon(&missing_app).is_err());
    }

    /// REQ: FR-SHELL-023 — polling worker publishes initial icons and updates
    /// when directory contents change.
    #[test]
    fn polling_worker_publishes_changes() {
        let dir = tempfile::tempdir().unwrap();
        let desktop = dir.path().to_path_buf();
        let scan_dir = desktop.clone();
        let rx = spawn_desktop_icon_service_with(
            move || scan_desktop_icons_in(&scan_dir, Locale::En),
            Duration::from_millis(30),
        );
        let wait = |rx: &mut UnboundedReceiver<Vec<DesktopIcon>>, expected: usize| {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            loop {
                match rx.try_recv() {
                    Ok(icons) if icons.len() == expected => return icons,
                    Ok(_) => continue,
                    Err(futures::channel::mpsc::TryRecvError::Empty) => {
                        assert!(std::time::Instant::now() < deadline, "watcher timeout");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(futures::channel::mpsc::TryRecvError::Closed) => {
                        panic!("watcher channel closed")
                    }
                }
            }
        };
        let mut rx = rx;
        let initial = wait(&mut rx, 0);
        assert!(initial.is_empty());
        write(&desktop.join("hello.txt"), "hello");
        let updated = wait(&mut rx, 1);
        assert_eq!(updated[0].label, "hello.txt");
        assert!(matches!(updated[0].kind, DesktopIconKind::File));
        write(&desktop.join("Folder").join("marker"), "x");
        let updated = wait(&mut rx, 2);
        let labels: Vec<&str> = updated.iter().map(|icon| icon.label.as_str()).collect();
        assert_eq!(labels, vec!["Folder", "hello.txt"]);
    }
}
