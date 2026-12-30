//! Audio volume status and control through WirePlumber's `wpctl`
//! (`SPEC-SHELL-001` FR-SHELL-027).
//!
//! The worker thread polls the default sink every two seconds and applies
//! commands with fixed argv (never through a shell). Missing `wpctl` or an
//! unavailable sink produces an unavailable snapshot with an error diagnostic
//! instead of crashing the shell.

use std::process::Command;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

use foxycat_ui::iced::futures::channel::mpsc::UnboundedReceiver;
use tracing::warn;

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const STEP_PERCENT: u8 = 5;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AudioSnapshot {
    pub available: bool,
    pub volume_percent: u8,
    pub muted: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioCommand {
    Refresh,
    SetVolume(u8),
    Adjust(i8),
    ToggleMute,
}

/// Parses `wpctl get-volume @DEFAULT_AUDIO_SINK@` output such as
/// `Volume: 0.35` or `Volume: 0.00 [MUTED]`.
pub fn parse_get_volume(output: &str) -> Result<(u8, bool), String> {
    let line = output
        .lines()
        .find(|line| line.trim_start().starts_with("Volume:"))
        .ok_or_else(|| "wpctl output did not contain a volume line".to_owned())?;
    let rest = line
        .trim_start()
        .strip_prefix("Volume:")
        .unwrap_or("")
        .trim();
    let mut parts = rest.split_whitespace();
    let volume_text = parts
        .next()
        .ok_or_else(|| "wpctl volume value is missing".to_owned())?;
    let volume: f32 = volume_text
        .parse()
        .map_err(|_| format!("invalid wpctl volume value {volume_text:?}"))?;
    if !volume.is_finite() {
        return Err("wpctl volume value is not finite".to_owned());
    }
    let percent = (volume.clamp(0.0, 1.0) * 100.0).round() as u8;
    let muted = rest.contains("[MUTED]");
    Ok((percent, muted))
}

fn run_wpctl(program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .map_err(|error| format!("failed to run {program}: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            format!("{program} exited with {}", output.status)
        } else {
            format!("{program} failed: {detail}")
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Queries the default sink volume using the given `wpctl` executable.
pub fn query_audio_with_program(program: &str) -> AudioSnapshot {
    match run_wpctl(program, &["get-volume", "@DEFAULT_AUDIO_SINK@"]) {
        Ok(output) => match parse_get_volume(&output) {
            Ok((volume_percent, muted)) => AudioSnapshot {
                available: true,
                volume_percent,
                muted,
                error: None,
            },
            Err(error) => AudioSnapshot {
                error: Some(error),
                ..Default::default()
            },
        },
        Err(error) => AudioSnapshot {
            error: Some(error),
            ..Default::default()
        },
    }
}

/// Applies one command through the given `wpctl` executable and returns a
/// fresh snapshot. Command failures are attached to the snapshot error.
pub fn execute_audio_command_with_program(program: &str, command: &AudioCommand) -> AudioSnapshot {
    let args: Option<Vec<String>> = match command {
        AudioCommand::Refresh => None,
        AudioCommand::SetVolume(percent) => Some(vec![
            "set-volume".to_owned(),
            "@DEFAULT_AUDIO_SINK@".to_owned(),
            format!("{}%", (*percent).min(100)),
        ]),
        AudioCommand::Adjust(delta) if *delta > 0 => Some(vec![
            "set-volume".to_owned(),
            "@DEFAULT_AUDIO_SINK@".to_owned(),
            format!("{STEP_PERCENT}%+"),
        ]),
        AudioCommand::Adjust(delta) if *delta < 0 => Some(vec![
            "set-volume".to_owned(),
            "@DEFAULT_AUDIO_SINK@".to_owned(),
            format!("{STEP_PERCENT}%-"),
        ]),
        AudioCommand::Adjust(_) => None,
        AudioCommand::ToggleMute => Some(vec![
            "set-mute".to_owned(),
            "@DEFAULT_AUDIO_SINK@".to_owned(),
            "toggle".to_owned(),
        ]),
    };
    let command_error = args.and_then(|args| {
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run_wpctl(program, &arg_refs).err()
    });
    let mut snapshot = query_audio_with_program(program);
    if let Some(error) = command_error {
        snapshot.error = Some(error);
    }
    snapshot
}

/// Spawns the audio worker thread using `wpctl` from `PATH`.
pub fn spawn_audio_service() -> (Sender<AudioCommand>, UnboundedReceiver<AudioSnapshot>) {
    spawn_audio_service_with_program("wpctl".to_owned())
}

/// Spawns the audio worker thread with an explicit `wpctl` executable path
/// (used by tests and isolated verification).
pub fn spawn_audio_service_with_program(
    program: String,
) -> (Sender<AudioCommand>, UnboundedReceiver<AudioSnapshot>) {
    let (command_tx, command_rx) = mpsc::channel();
    let (snapshot_tx, snapshot_rx) = futures::channel::mpsc::unbounded();
    let spawn_result = std::thread::Builder::new()
        .name("foxycat-shell-audio".to_owned())
        .spawn(move || {
            let mut last: Option<AudioSnapshot> = None;
            let publish = |snapshot: AudioSnapshot, last: &mut Option<AudioSnapshot>| {
                if last.as_ref() != Some(&snapshot)
                    && let Some(error) = snapshot.error.as_deref()
                    && last.as_ref().and_then(|existing| existing.error.as_deref()) != Some(error)
                {
                    warn!(%error, "audio status error");
                }
                if last.as_ref() != Some(&snapshot) {
                    *last = Some(snapshot.clone());
                    let _ = snapshot_tx.unbounded_send(snapshot);
                }
            };
            publish(query_audio_with_program(&program), &mut last);
            loop {
                match command_rx.recv_timeout(POLL_INTERVAL) {
                    Ok(command) => {
                        let snapshot = execute_audio_command_with_program(&program, &command);
                        if let Some(error) = &snapshot.error {
                            warn!(%error, "audio command failed");
                        }
                        publish(snapshot, &mut last);
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        publish(query_audio_with_program(&program), &mut last);
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        });
    if let Err(error) = spawn_result {
        warn!(%error, "failed to spawn audio worker thread");
    }
    (command_tx, snapshot_rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn fake_wpctl(root: &std::path::Path, volume: &str) -> String {
        let script = root.join("wpctl");
        let state = root.join("state.txt");
        let log = root.join("log.txt");
        fs::write(&state, volume).unwrap();
        let body = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {log}\ncase \"$1\" in\nget-volume) cat {state} ;;\nset-volume)\n  case \"$3\" in\n    *%+) ;; *%-) ;; *) printf 'Volume: 0.42\\n' > {state} ;;\n  esac\n  ;;\nset-mute) printf 'Volume: 0.35 [MUTED]\\n' > {state} ;;\nesac\n",
            log = log.display(),
            state = state.display()
        );
        fs::write(&script, body).unwrap();
        let mut perms = fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).unwrap();
        script.display().to_string()
    }

    /// REQ: FR-SHELL-027 — wpctl get-volume parsing covers normal/muted and
    /// invalid output fallback.
    #[test]
    fn parses_wpctl_volume_output() {
        assert_eq!(parse_get_volume("Volume: 0.35\n"), Ok((35, false)));
        assert_eq!(parse_get_volume("Volume: 0.00 [MUTED]\n"), Ok((0, true)));
        assert_eq!(parse_get_volume("Volume: 1.00\n"), Ok((100, false)));
        assert!(parse_get_volume("garbage\n").is_err());
        assert!(parse_get_volume("Volume: NaN\n").is_err());
    }

    /// REQ: FR-SHELL-027 — commands use fixed argv, update snapshots, and
    /// missing workers produce unavailable snapshots with errors.
    #[test]
    fn audio_commands_and_unavailable_path() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_wpctl(dir.path(), "Volume: 0.20\n");
        assert_eq!(
            query_audio_with_program(&program),
            AudioSnapshot {
                available: true,
                volume_percent: 20,
                muted: false,
                error: None,
            }
        );
        let adjusted = execute_audio_command_with_program(&program, &AudioCommand::Adjust(1));
        assert_eq!(adjusted.volume_percent, 20);
        assert!(adjusted.available);
        let log = fs::read_to_string(dir.path().join("log.txt")).unwrap();
        assert!(log.contains("set-volume @DEFAULT_AUDIO_SINK@ 5%+"), "{log}");

        let muted = execute_audio_command_with_program(&program, &AudioCommand::ToggleMute);
        assert!(muted.muted);
        assert_eq!(muted.volume_percent, 35);
        let log = fs::read_to_string(dir.path().join("log.txt")).unwrap();
        assert!(
            log.contains("set-mute @DEFAULT_AUDIO_SINK@ toggle"),
            "{log}"
        );

        let set = execute_audio_command_with_program(&program, &AudioCommand::SetVolume(50));
        assert_eq!(set.volume_percent, 42);
        let log = fs::read_to_string(dir.path().join("log.txt")).unwrap();
        assert!(log.contains("set-volume @DEFAULT_AUDIO_SINK@ 50%"), "{log}");

        let missing = query_audio_with_program("/no/such/wpctl");
        assert!(!missing.available);
        assert!(missing.error.is_some());
    }

    /// REQ: FR-SHELL-027 — worker publishes snapshots and handles commands.
    #[test]
    fn audio_worker_publishes_initial_snapshot_and_commands() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_wpctl(dir.path(), "Volume: 0.10 [MUTED]\n");
        let (tx, mut rx) = spawn_audio_service_with_program(program);
        let initial = futures::executor::block_on(futures::StreamExt::next(&mut rx))
            .expect("initial snapshot");
        assert!(initial.available);
        assert_eq!(initial.volume_percent, 10);
        assert!(initial.muted);
        tx.send(AudioCommand::SetVolume(55)).unwrap();
        let updated = futures::executor::block_on(futures::StreamExt::next(&mut rx))
            .expect("command snapshot");
        assert_eq!(updated.volume_percent, 42);
        assert!(!updated.muted);
        drop(tx);
    }
}
