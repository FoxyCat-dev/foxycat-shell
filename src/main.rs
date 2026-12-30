//! `foxycat-shell` entry point and helper CLI (`SPEC-SHELL-001` FR-SHELL-001/014).

use std::process::ExitCode;

use foxycat_shell::control::{ControlAction, call_control};
use foxycat_shell::locale::current_locale;
use foxycat_shell::ui::run_shell;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliAction {
    Run,
    ToggleLauncher,
    Lock,
    VolumeUp,
    VolumeDown,
    VolumeMute,
    BrightnessUp,
    BrightnessDown,
    Help,
    Version,
}

impl CliAction {
    fn control_action(self) -> Option<ControlAction> {
        Some(match self {
            Self::ToggleLauncher => ControlAction::ToggleLauncher,
            Self::Lock => ControlAction::Lock,
            Self::VolumeUp => ControlAction::VolumeUp,
            Self::VolumeDown => ControlAction::VolumeDown,
            Self::VolumeMute => ControlAction::VolumeMute,
            Self::BrightnessUp => ControlAction::BrightnessUp,
            Self::BrightnessDown => ControlAction::BrightnessDown,
            Self::Run | Self::Help | Self::Version => return None,
        })
    }
}

fn parse_args(args: &[String]) -> Result<CliAction, String> {
    match args {
        [] => Ok(CliAction::Run),
        [flag] if flag == "--toggle-launcher" => Ok(CliAction::ToggleLauncher),
        [flag] if flag == "--lock" => Ok(CliAction::Lock),
        [flag] if flag == "--volume-up" => Ok(CliAction::VolumeUp),
        [flag] if flag == "--volume-down" => Ok(CliAction::VolumeDown),
        [flag] if flag == "--volume-mute" => Ok(CliAction::VolumeMute),
        [flag] if flag == "--brightness-up" => Ok(CliAction::BrightnessUp),
        [flag] if flag == "--brightness-down" => Ok(CliAction::BrightnessDown),
        [flag] if flag == "--help" || flag == "-h" => Ok(CliAction::Help),
        [flag] if flag == "--version" || flag == "-V" => Ok(CliAction::Version),
        _ => Err(
            "usage: foxycat-shell [--toggle-launcher|--lock|--volume-up|--volume-down|--volume-mute|--brightness-up|--brightness-down|--help|--version]"
                .to_owned(),
        ),
    }
}

const USAGE: &str = "foxycat-shell - FoxyCat desktop shell (SPEC-SHELL-001)

Usage:
  foxycat-shell                    Run the desktop shell (single primary instance)
  foxycat-shell --toggle-launcher  Toggle the running shell's launcher and exit
  foxycat-shell --lock             Ask the running shell to lock and exit
  foxycat-shell --volume-up        Raise the default output volume by 5%
  foxycat-shell --volume-down      Lower the default output volume by 5%
  foxycat-shell --volume-mute      Toggle default output mute
  foxycat-shell --brightness-up    Raise screen brightness by about 5%
  foxycat-shell --brightness-down  Lower screen brightness by about 5%
  foxycat-shell --help             Show this help
  foxycat-shell --version          Show version
";

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

fn main() -> ExitCode {
    init_logging();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let action = match parse_args(&args) {
        Ok(action) => action,
        Err(message) => {
            eprintln!("foxycat-shell: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match action {
        CliAction::Help => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        CliAction::Version => {
            println!("foxycat-shell {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        CliAction::Run => match run_shell(current_locale()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                tracing::error!(%message, "foxycat-shell failed to start or run");
                ExitCode::FAILURE
            }
        },
        _ => {
            let Some(control_action) = action.control_action() else {
                return ExitCode::FAILURE;
            };
            match zbus::block_on(call_control(None, control_action)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(message) => {
                    eprintln!("foxycat-shell: {message}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    /// REQ: FR-SHELL-014 — CLI accepts normal mode and helper flags and rejects
    /// invalid invocations.
    #[test]
    fn parses_cli() {
        assert_eq!(parse_args(&args(&[])), Ok(CliAction::Run));
        assert_eq!(
            parse_args(&args(&["--toggle-launcher"])),
            Ok(CliAction::ToggleLauncher)
        );
        assert_eq!(parse_args(&args(&["--lock"])), Ok(CliAction::Lock));
        assert_eq!(parse_args(&args(&["--volume-up"])), Ok(CliAction::VolumeUp));
        assert_eq!(
            parse_args(&args(&["--volume-down"])),
            Ok(CliAction::VolumeDown)
        );
        assert_eq!(
            parse_args(&args(&["--volume-mute"])),
            Ok(CliAction::VolumeMute)
        );
        assert_eq!(
            parse_args(&args(&["--brightness-up"])),
            Ok(CliAction::BrightnessUp)
        );
        assert_eq!(
            parse_args(&args(&["--brightness-down"])),
            Ok(CliAction::BrightnessDown)
        );
        assert_eq!(parse_args(&args(&["--help"])), Ok(CliAction::Help));
        assert_eq!(parse_args(&args(&["-h"])), Ok(CliAction::Help));
        assert_eq!(parse_args(&args(&["--version"])), Ok(CliAction::Version));
        assert!(parse_args(&args(&["--toggle-launcher", "--lock"])).is_err());
        assert!(parse_args(&args(&["unknown"])).is_err());
    }
}
