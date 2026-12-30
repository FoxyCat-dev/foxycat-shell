//! Single-instance shell control interface and CLI method delivery
//! (`SPEC-SHELL-001` FR-SHELL-006/011/014).
//!
//! The primary shell owns `org.foxycat.Shell1` at `/org/foxycat/Shell1` and
//! exposes `ToggleLauncher()` and `Lock()`. Helper invocations
//! (`foxycat-shell --toggle-launcher` / `--lock`) call these methods on the
//! running instance and exit; a second shell instance fails to claim the name
//! instead of duplicating panels.

use futures::channel::mpsc::UnboundedSender;
use zbus::connection::Builder;
use zbus::fdo::{RequestNameFlags, RequestNameReply};

pub const CONTROL_SERVICE_NAME: &str = "org.foxycat.Shell1";
pub const CONTROL_OBJECT_PATH: &str = "/org/foxycat/Shell1";
pub const CONTROL_INTERFACE: &str = "org.foxycat.Shell1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlAction {
    ToggleLauncher,
    Lock,
    VolumeUp,
    VolumeDown,
    VolumeMute,
    BrightnessUp,
    BrightnessDown,
}

impl ControlAction {
    pub fn method_name(self) -> &'static str {
        match self {
            Self::ToggleLauncher => "ToggleLauncher",
            Self::Lock => "Lock",
            Self::VolumeUp => "VolumeUp",
            Self::VolumeDown => "VolumeDown",
            Self::VolumeMute => "VolumeMute",
            Self::BrightnessUp => "BrightnessUp",
            Self::BrightnessDown => "BrightnessDown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlCommand {
    ToggleLauncher,
    Lock,
    VolumeUp,
    VolumeDown,
    VolumeMute,
    BrightnessUp,
    BrightnessDown,
}

#[derive(Clone)]
pub struct ShellControl {
    commands: UnboundedSender<ControlCommand>,
}

impl ShellControl {
    fn dispatch(&self, command: ControlCommand) -> zbus::fdo::Result<()> {
        self.commands
            .unbounded_send(command)
            .map_err(|_| zbus::fdo::Error::Failed("shell UI is no longer running".to_owned()))
    }
}

#[zbus::interface(name = "org.foxycat.Shell1")]
impl ShellControl {
    #[zbus(name = "ToggleLauncher")]
    async fn toggle_launcher(&self) -> zbus::fdo::Result<()> {
        self.dispatch(ControlCommand::ToggleLauncher)
    }

    #[zbus(name = "Lock")]
    async fn lock(&self) -> zbus::fdo::Result<()> {
        self.dispatch(ControlCommand::Lock)
    }

    #[zbus(name = "VolumeUp")]
    async fn volume_up(&self) -> zbus::fdo::Result<()> {
        self.dispatch(ControlCommand::VolumeUp)
    }

    #[zbus(name = "VolumeDown")]
    async fn volume_down(&self) -> zbus::fdo::Result<()> {
        self.dispatch(ControlCommand::VolumeDown)
    }

    #[zbus(name = "VolumeMute")]
    async fn volume_mute(&self) -> zbus::fdo::Result<()> {
        self.dispatch(ControlCommand::VolumeMute)
    }

    #[zbus(name = "BrightnessUp")]
    async fn brightness_up(&self) -> zbus::fdo::Result<()> {
        self.dispatch(ControlCommand::BrightnessUp)
    }

    #[zbus(name = "BrightnessDown")]
    async fn brightness_down(&self) -> zbus::fdo::Result<()> {
        self.dispatch(ControlCommand::BrightnessDown)
    }
}

async fn connection_for_address(address: Option<&str>) -> Result<zbus::Connection, String> {
    match address {
        Some(address) => {
            let builder = Builder::address(address)
                .map_err(|error| format!("invalid D-Bus address: {error}"))?;
            builder
                .build()
                .await
                .map_err(|error| format!("failed to connect to D-Bus: {error}"))
        }
        None => zbus::Connection::session()
            .await
            .map_err(|error| format!("failed to connect to session D-Bus: {error}")),
    }
}

/// Connects to the session bus (or an explicit private bus address for tests),
/// exports the control interface, and claims `org.foxycat.Shell1` exclusively.
pub async fn connect_control_service(
    address: Option<&str>,
    commands: UnboundedSender<ControlCommand>,
) -> Result<zbus::Connection, String> {
    let builder = match address {
        Some(address) => {
            Builder::address(address).map_err(|error| format!("invalid D-Bus address: {error}"))?
        }
        None => Builder::session()
            .map_err(|error| format!("failed to initialize session D-Bus: {error}"))?,
    };
    let connection = builder
        .serve_at(CONTROL_OBJECT_PATH, ShellControl { commands })
        .map_err(|error| format!("failed to export shell control interface: {error}"))?
        .build()
        .await
        .map_err(|error| format!("failed to connect to D-Bus: {error}"))?;
    match connection
        .request_name_with_flags(CONTROL_SERVICE_NAME, RequestNameFlags::DoNotQueue.into())
        .await
    {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => Ok(connection),
        Ok(other) => Err(format!(
            "could not acquire {CONTROL_SERVICE_NAME}: {other}; another foxycat-shell instance is running"
        )),
        Err(error) => Err(format!(
            "could not acquire {CONTROL_SERVICE_NAME} (another foxycat-shell instance may be running): {error}"
        )),
    }
}

/// Calls one control method on the running shell. Used by the CLI flags.
pub async fn call_control(address: Option<&str>, action: ControlAction) -> Result<(), String> {
    let connection = connection_for_address(address).await?;
    let reply = connection
        .call_method(
            Some(CONTROL_SERVICE_NAME),
            CONTROL_OBJECT_PATH,
            Some(CONTROL_INTERFACE),
            action.method_name(),
            &(),
        )
        .await
        .map_err(|error| format!("no running foxycat-shell instance reachable: {error}"))?;
    reply
        .body()
        .deserialize::<()>()
        .map_err(|error| format!("invalid shell control reply: {error}"))
}

/// Starts the D-Bus control service on a background thread and waits until the
/// primary service name has been claimed. The thread keeps the connection alive
/// for the process lifetime.
pub fn spawn_control_service(commands: UnboundedSender<ControlCommand>) -> Result<(), String> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("foxycat-shell-control".to_owned())
        .spawn(
            move || match zbus::block_on(connect_control_service(None, commands)) {
                Ok(_connection) => {
                    let _ = ready_tx.send(Ok(()));
                    loop {
                        std::thread::park();
                    }
                }
                Err(error) => {
                    let _ = ready_tx.send(Err(error));
                }
            },
        )
        .map_err(|error| format!("failed to spawn shell control thread: {error}"))?;
    ready_rx
        .recv()
        .map_err(|_| "shell control thread stopped before reporting readiness".to_owned())?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// REQ: FR-SHELL-014 — control action names match the D-Bus interface.
    #[test]
    fn action_names() {
        assert_eq!(
            ControlAction::ToggleLauncher.method_name(),
            "ToggleLauncher"
        );
        assert_eq!(ControlAction::Lock.method_name(), "Lock");
        assert_eq!(ControlAction::VolumeUp.method_name(), "VolumeUp");
        assert_eq!(ControlAction::VolumeDown.method_name(), "VolumeDown");
        assert_eq!(ControlAction::VolumeMute.method_name(), "VolumeMute");
        assert_eq!(ControlAction::BrightnessUp.method_name(), "BrightnessUp");
        assert_eq!(
            ControlAction::BrightnessDown.method_name(),
            "BrightnessDown"
        );
        assert_eq!(CONTROL_SERVICE_NAME, "org.foxycat.Shell1");
        assert_eq!(CONTROL_OBJECT_PATH, "/org/foxycat/Shell1");
    }
}
