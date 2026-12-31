//! Compositor IPC client and shell state (`SPEC-SHELL-001` FR-SHELL-002,
//! FR-SHELL-004/005).
//!
//! A background worker connects to `$XDG_RUNTIME_DIR/foxycat/wm.sock`,
//! performs the `hello`/`welcome` handshake, receives the initial snapshot,
//! streams workspace/output/toplevel/focus events, sends shell commands (for
//! example `activate_workspace`), and reconnects with exponential backoff when
//! the connection drops. The iced UI remains responsive throughout.

use std::collections::BTreeMap;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use foxycat_ipc::{
    ClientMessage, Command, FrameReadError, MessageReadError, OutputInfo, PROTOCOL_VERSION,
    Response, ServerMessage, Snapshot, ToplevelInfo, WorkspaceInfo, read_message,
    runtime_dir_from_env, socket_path, write_message,
};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};

const POLL_INTERVAL_MS: i32 = 50;
const MAX_BACKOFF: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Default)]
pub struct WindowSwitcherState {
    pub active: bool,
    pub selected_toplevel: Option<u64>,
    pub toplevels: Vec<ToplevelInfo>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ShellState {
    pub connected: bool,
    pub workspaces: BTreeMap<u64, WorkspaceInfo>,
    pub outputs: BTreeMap<u64, OutputInfo>,
    pub toplevels: BTreeMap<u64, ToplevelInfo>,
    pub focused_toplevel: Option<u64>,
    pub window_switcher: WindowSwitcherState,
}

impl ShellState {
    pub fn from_snapshot(snapshot: Snapshot) -> Self {
        let mut state = Self {
            connected: true,
            ..Default::default()
        };
        state.replace_with_snapshot(snapshot);
        state
    }

    fn replace_with_snapshot(&mut self, snapshot: Snapshot) {
        self.workspaces.clear();
        for workspace in snapshot.workspaces {
            self.workspaces.insert(workspace.id, workspace);
        }
        self.outputs.clear();
        for output in snapshot.outputs {
            self.outputs.insert(output.id, output);
        }
        self.toplevels.clear();
        for toplevel in snapshot.toplevels {
            self.toplevels.insert(toplevel.id, toplevel);
        }
        self.focused_toplevel = snapshot.focused_toplevel;
        self.window_switcher = WindowSwitcherState::default();
    }

    /// Applies one IPC event to the shell model.
    pub fn apply_event(&mut self, event: &WmIpcEvent) {
        match event {
            WmIpcEvent::Connected => self.connected = true,
            WmIpcEvent::Disconnected(_) => self.connected = false,
            WmIpcEvent::Snapshot(state) => *self = state.clone(),
            WmIpcEvent::WorkspaceUpdated { workspace } => {
                self.workspaces.insert(workspace.id, workspace.clone());
            }
            WmIpcEvent::WorkspaceRemoved { id } => {
                self.workspaces.remove(id);
            }
            WmIpcEvent::OutputUpdated { output } => {
                self.outputs.insert(output.id, output.clone());
            }
            WmIpcEvent::OutputRemoved { id } => {
                self.outputs.remove(id);
            }
            WmIpcEvent::ToplevelUpdated { toplevel } => {
                self.toplevels.insert(toplevel.id, toplevel.clone());
            }
            WmIpcEvent::ToplevelRemoved { id } => {
                self.toplevels.remove(id);
            }
            WmIpcEvent::FocusChanged { toplevel_id } => {
                self.focused_toplevel = *toplevel_id;
            }
            WmIpcEvent::WindowSwitcherUpdated {
                active,
                selected_toplevel,
                toplevels,
            } => {
                self.window_switcher = WindowSwitcherState {
                    active: *active,
                    selected_toplevel: *selected_toplevel,
                    toplevels: toplevels.clone(),
                };
            }
            WmIpcEvent::Response(_) | WmIpcEvent::ServerError { .. } => {}
        }
    }

    /// Workspaces sorted numerically by `name` (non-numeric names last), with
    /// deterministic ID tie-break.
    pub fn sorted_workspaces(&self) -> Vec<WorkspaceInfo> {
        let mut workspaces: Vec<WorkspaceInfo> = self.workspaces.values().cloned().collect();
        workspaces.sort_by(|a, b| {
            let a_num = a.name.trim().parse::<u64>();
            let b_num = b.name.trim().parse::<u64>();
            match (a_num, b_num) {
                (Ok(a), Ok(b)) => a.cmp(&b),
                (Ok(_), Err(_)) => std::cmp::Ordering::Less,
                (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
                (Err(_), Err(_)) => a.name.cmp(&b.name),
            }
            .then_with(|| a.id.cmp(&b.id))
        });
        workspaces
    }

    pub fn active_workspace(&self) -> Option<&WorkspaceInfo> {
        self.workspaces.values().find(|workspace| workspace.active)
    }

    pub fn focused_title(&self) -> Option<&str> {
        let id = self.focused_toplevel?;
        self.toplevels
            .get(&id)
            .map(|toplevel| toplevel.title.as_str())
            .filter(|title| !title.is_empty())
    }

    pub fn primary_output_name(&self) -> Option<String> {
        self.outputs
            .values()
            .find(|output| output.primary)
            .map(|output| output.name.clone())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum WmIpcEvent {
    Connected,
    Snapshot(ShellState),
    WorkspaceUpdated {
        workspace: WorkspaceInfo,
    },
    WorkspaceRemoved {
        id: u64,
    },
    OutputUpdated {
        output: OutputInfo,
    },
    OutputRemoved {
        id: u64,
    },
    ToplevelUpdated {
        toplevel: ToplevelInfo,
    },
    ToplevelRemoved {
        id: u64,
    },
    FocusChanged {
        toplevel_id: Option<u64>,
    },
    WindowSwitcherUpdated {
        active: bool,
        selected_toplevel: Option<u64>,
        toplevels: Vec<ToplevelInfo>,
    },
    Response(Response),
    ServerError {
        code: String,
        message: String,
    },
    Disconnected(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WmIpcCommand {
    ActivateWorkspace(u64),
    FocusToplevel(u64),
    CloseToplevel(u64),
}

impl WmIpcCommand {
    fn into_protocol(self) -> Command {
        match self {
            Self::ActivateWorkspace(workspace_id) => Command::ActivateWorkspace { workspace_id },
            Self::FocusToplevel(toplevel_id) => Command::FocusToplevel { toplevel_id },
            Self::CloseToplevel(toplevel_id) => Command::CloseToplevel { toplevel_id },
        }
    }
}

fn wait_readable(stream: &UnixStream, timeout_ms: i32) -> io::Result<bool> {
    let mut poll_fd = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll_fd is a valid single pollfd for the call duration.
    let result = unsafe { libc::poll(&mut poll_fd, 1, timeout_ms) };
    if result < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(error);
    }
    Ok(result > 0 && poll_fd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0)
}

fn server_message_to_event(message: ServerMessage) -> Option<WmIpcEvent> {
    match message {
        ServerMessage::WorkspaceUpdated { workspace } => {
            Some(WmIpcEvent::WorkspaceUpdated { workspace })
        }
        ServerMessage::WorkspaceRemoved { id } => Some(WmIpcEvent::WorkspaceRemoved { id }),
        ServerMessage::OutputUpdated { output } => Some(WmIpcEvent::OutputUpdated { output }),
        ServerMessage::OutputRemoved { id } => Some(WmIpcEvent::OutputRemoved { id }),
        ServerMessage::ToplevelUpdated { toplevel } => {
            Some(WmIpcEvent::ToplevelUpdated { toplevel })
        }
        ServerMessage::ToplevelRemoved { id } => Some(WmIpcEvent::ToplevelRemoved { id }),
        ServerMessage::FocusChanged { toplevel_id } => {
            Some(WmIpcEvent::FocusChanged { toplevel_id })
        }
        ServerMessage::WindowSwitcherUpdated {
            active,
            selected_toplevel,
            toplevels,
        } => Some(WmIpcEvent::WindowSwitcherUpdated {
            active,
            selected_toplevel,
            toplevels,
        }),
        ServerMessage::Response(response) => Some(WmIpcEvent::Response(response)),
        ServerMessage::Error { code, message } => Some(WmIpcEvent::ServerError { code, message }),
        ServerMessage::Welcome { .. } | ServerMessage::Snapshot(_) => None,
        ServerMessage::Unknown(_) => None,
    }
}

struct Connection {
    stream: UnixStream,
    snapshot: ShellState,
}

fn connect_handshake(socket: &Result<PathBuf, String>) -> Result<Connection, String> {
    let path = socket.as_ref().map_err(Clone::clone)?;
    let mut stream = UnixStream::connect(path)
        .map_err(|error| format!("could not connect to {}: {error}", path.display()))?;
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    write_message(
        &mut stream,
        &ClientMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client: "foxycat-shell".to_owned(),
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
        },
    )
    .map_err(|error| format!("failed to send IPC hello: {error}"))?;

    match read_message::<_, ServerMessage>(&mut stream)
        .map_err(|error| format!("failed to read IPC welcome: {error}"))?
    {
        Some(ServerMessage::Welcome {
            protocol_version, ..
        }) => {
            if protocol_version != PROTOCOL_VERSION {
                return Err(format!(
                    "IPC protocol version {protocol_version} does not match {PROTOCOL_VERSION}"
                ));
            }
        }
        Some(other) => return Err(format!("unexpected IPC handshake message: {other:?}")),
        None => return Err("compositor closed the IPC connection during handshake".to_owned()),
    }
    let snapshot = match read_message::<_, ServerMessage>(&mut stream)
        .map_err(|error| format!("failed to read IPC snapshot: {error}"))?
    {
        Some(ServerMessage::Snapshot(snapshot)) => ShellState::from_snapshot(snapshot),
        Some(other) => return Err(format!("unexpected IPC snapshot message: {other:?}")),
        None => return Err("compositor closed the IPC connection before snapshot".to_owned()),
    };
    let _ = stream.set_read_timeout(None);
    Ok(Connection { stream, snapshot })
}

fn send_event(sender: &UnboundedSender<WmIpcEvent>, event: WmIpcEvent) -> bool {
    sender.unbounded_send(event).is_ok()
}

/// Spawns the long-lived WM IPC client thread with reconnect backoff.
pub fn spawn_wm_client(
    socket: Result<PathBuf, String>,
    initial_backoff: Duration,
    mut commands: UnboundedReceiver<WmIpcCommand>,
    events: UnboundedSender<WmIpcEvent>,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("foxycat-shell-wm-ipc".to_owned())
        .spawn(move || {
            let mut backoff = initial_backoff.max(Duration::from_millis(10));
            let mut next_request_id: u64 = 1;
            loop {
                match connect_handshake(&socket) {
                    Ok(connection) => {
                        let Connection { stream, snapshot } = connection;
                        backoff = initial_backoff.max(Duration::from_millis(10));
                        if !send_event(&events, WmIpcEvent::Connected) {
                            break;
                        }
                        if !send_event(&events, WmIpcEvent::Snapshot(snapshot)) {
                            break;
                        }
                        let mut stream = stream;
                        let disconnect_reason = 'connection: loop {
                            while let Ok(command) = commands.try_recv() {
                                let request_id = next_request_id;
                                next_request_id = next_request_id.wrapping_add(1).max(1);
                                let message = ClientMessage::Request {
                                    request_id,
                                    command: command.into_protocol(),
                                };
                                if let Err(error) = write_message(&mut stream, &message) {
                                    break 'connection format!(
                                        "failed to send IPC command: {error}"
                                    );
                                }
                            }
                            match wait_readable(&stream, POLL_INTERVAL_MS) {
                                Ok(false) => continue,
                                Err(error) => {
                                    break 'connection format!("IPC poll failed: {error}");
                                }
                                Ok(true) => {}
                            }
                            match read_message::<_, ServerMessage>(&mut stream) {
                                Ok(Some(ServerMessage::Welcome { .. }))
                                | Ok(Some(ServerMessage::Snapshot(_)))
                                | Ok(Some(ServerMessage::Unknown(_))) => {}
                                Ok(Some(message)) => {
                                    if let Some(event) = server_message_to_event(message)
                                        && !send_event(&events, event)
                                    {
                                        return;
                                    }
                                }
                                Ok(None) => {
                                    break 'connection "compositor closed the IPC connection"
                                        .to_owned();
                                }
                                Err(MessageReadError::Frame(FrameReadError::Eof)) => {
                                    break 'connection "compositor closed the IPC connection"
                                        .to_owned();
                                }
                                Err(error) => {
                                    break 'connection format!("IPC read failed: {error}");
                                }
                            }
                        };
                        if !send_event(&events, WmIpcEvent::Disconnected(disconnect_reason)) {
                            break;
                        }
                    }
                    Err(error) => {
                        if !send_event(&events, WmIpcEvent::Disconnected(error)) {
                            break;
                        }
                    }
                }
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        })
        .map(|_| ())
        .map_err(|error| format!("failed to spawn WM IPC client thread: {error}"))
}

/// Resolves the IPC socket from the current environment and starts the client.
pub fn spawn_wm_client_from_env(
    commands: UnboundedReceiver<WmIpcCommand>,
    events: UnboundedSender<WmIpcEvent>,
) -> Result<(), String> {
    let socket = runtime_dir_from_env()
        .map(|runtime_dir| socket_path(&runtime_dir))
        .map_err(|error| format!("XDG_RUNTIME_DIR unavailable for compositor IPC: {error}"));
    spawn_wm_client(socket, Duration::from_millis(250), commands, events)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(id: u64, name: &str, active: bool) -> WorkspaceInfo {
        WorkspaceInfo {
            id,
            name: name.to_owned(),
            active,
        }
    }

    fn output(id: u64, name: &str, primary: bool) -> OutputInfo {
        OutputInfo {
            id,
            name: name.to_owned(),
            primary,
            logical_width: 1920,
            logical_height: 1080,
            scale: 1.0,
        }
    }

    fn toplevel(id: u64, title: &str) -> ToplevelInfo {
        ToplevelInfo {
            id,
            app_id: "org.example.App".to_owned(),
            title: title.to_owned(),
            workspace_id: Some(1),
        }
    }

    /// REQ: FR-SHELL-002, FR-SHELL-004 — snapshots/events upsert state,
    /// workspaces sort numerically, and focused title/primary output resolve.
    #[test]
    fn shell_state_applies_events_and_sorts_workspaces() {
        let mut state = ShellState::from_snapshot(Snapshot {
            workspaces: vec![
                workspace(1, "10", false),
                workspace(2, "2", false),
                workspace(3, "1", true),
            ],
            outputs: vec![output(1, "DP-1", false), output(2, "HDMI-A-1", true)],
            toplevels: vec![toplevel(10, "Terminal")],
            focused_toplevel: None,
        });
        let sorted = state.sorted_workspaces();
        let names: Vec<&str> = sorted
            .iter()
            .map(|workspace| workspace.name.as_str())
            .collect();
        assert_eq!(names, vec!["1", "2", "10"]);
        assert_eq!(state.active_workspace().map(|w| w.id), Some(3));
        assert_eq!(state.primary_output_name().as_deref(), Some("HDMI-A-1"));
        assert_eq!(state.focused_title(), None);

        state.apply_event(&WmIpcEvent::FocusChanged {
            toplevel_id: Some(10),
        });
        assert_eq!(state.focused_title(), Some("Terminal"));
        state.apply_event(&WmIpcEvent::WorkspaceUpdated {
            workspace: workspace(4, "3", false),
        });
        state.apply_event(&WmIpcEvent::WorkspaceRemoved { id: 2 });
        let sorted = state.sorted_workspaces();
        let names: Vec<&str> = sorted
            .iter()
            .map(|workspace| workspace.name.as_str())
            .collect();
        assert_eq!(names, vec!["1", "3", "10"]);
        state.apply_event(&WmIpcEvent::ToplevelUpdated {
            toplevel: toplevel(10, "Renamed"),
        });
        assert_eq!(state.focused_title(), Some("Renamed"));
        state.apply_event(&WmIpcEvent::ToplevelRemoved { id: 10 });
        assert_eq!(state.focused_title(), None);
        state.apply_event(&WmIpcEvent::OutputUpdated {
            output: output(1, "DP-1", true),
        });
        assert_eq!(state.primary_output_name().as_deref(), Some("DP-1"));
        state.apply_event(&WmIpcEvent::Disconnected("lost".to_owned()));
        assert!(!state.connected);
        state.apply_event(&WmIpcEvent::Connected);
        assert!(state.connected);
    }

    /// REQ: FR-SHELL-002 — command mapping covers all supported commands.
    #[test]
    fn command_mapping() {
        assert_eq!(
            WmIpcCommand::ActivateWorkspace(7).into_protocol(),
            Command::ActivateWorkspace { workspace_id: 7 }
        );
        assert_eq!(
            WmIpcCommand::FocusToplevel(8).into_protocol(),
            Command::FocusToplevel { toplevel_id: 8 }
        );
        assert_eq!(
            WmIpcCommand::CloseToplevel(9).into_protocol(),
            Command::CloseToplevel { toplevel_id: 9 }
        );
    }
}
