//! WM IPC client integration tests against a private `foxycat-ipc` server
//! (`SPEC-SHELL-001` FR-SHELL-002).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use foxycat_ipc::{
    Command, IpcServer, OutputInfo, RequestHandler, Response, ToplevelInfo, WorkspaceInfo,
};
use foxycat_shell::wm_ipc::{WmIpcCommand, WmIpcEvent, spawn_wm_client};
use futures::channel::mpsc::{UnboundedReceiver, unbounded};

struct RecordingHandler {
    commands: Arc<Mutex<Vec<Command>>>,
}

impl RequestHandler for RecordingHandler {
    fn handle_request(&self, request_id: u64, command: Command) -> Response {
        self.commands.lock().unwrap().push(command);
        Response::ok(request_id)
    }
}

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

fn next_event(receiver: &mut UnboundedReceiver<WmIpcEvent>) -> WmIpcEvent {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match receiver.try_recv() {
            Ok(event) => return event,
            Err(futures::channel::mpsc::TryRecvError::Empty) => {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for WM IPC event"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(futures::channel::mpsc::TryRecvError::Closed) => {
                panic!("WM IPC event channel closed unexpectedly")
            }
        }
    }
}

/// REQ: FR-SHELL-002, FR-SHELL-004 — client handshakes, loads snapshot, tracks
/// workspace/toplevel/focus events, sends activate_workspace, reports
/// disconnect and reconnects after the server restarts.
#[test]
fn wm_client_handshakes_tracks_events_sends_commands_and_reconnects() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("run");
    std::fs::create_dir(&runtime_dir).unwrap();

    let commands = Arc::new(Mutex::new(Vec::new()));
    let handler = Arc::new(RecordingHandler {
        commands: Arc::clone(&commands),
    });
    let server = IpcServer::bind_with_handler(&runtime_dir, handler).unwrap();
    let socket = server.socket_path().to_path_buf();
    let server_handle = server.handle();
    server_handle.upsert_workspace(workspace(1, "2", false));
    server_handle.upsert_workspace(workspace(2, "1", true));
    server_handle.upsert_output(output(1, "DP-1", true));
    server_handle.upsert_toplevel(toplevel(10, "Terminal"));
    server_handle.set_focus(Some(10));

    let (command_tx, command_rx) = unbounded();
    let (event_tx, mut event_rx) = unbounded();
    spawn_wm_client(Ok(socket), Duration::from_millis(30), command_rx, event_tx).unwrap();

    assert_eq!(next_event(&mut event_rx), WmIpcEvent::Connected);
    let snapshot = match next_event(&mut event_rx) {
        WmIpcEvent::Snapshot(state) => state,
        other => panic!("expected snapshot, got {other:?}"),
    };
    assert_eq!(snapshot.sorted_workspaces().len(), 2);
    assert_eq!(snapshot.primary_output_name().as_deref(), Some("DP-1"));
    assert_eq!(snapshot.focused_title(), Some("Terminal"));

    server_handle.upsert_workspace(workspace(3, "3", false));
    match next_event(&mut event_rx) {
        WmIpcEvent::WorkspaceUpdated { workspace } => assert_eq!(workspace.id, 3),
        other => panic!("expected workspace update, got {other:?}"),
    }
    server_handle.upsert_toplevel(toplevel(10, "Renamed"));
    match next_event(&mut event_rx) {
        WmIpcEvent::ToplevelUpdated { toplevel } => assert_eq!(toplevel.title, "Renamed"),
        other => panic!("expected toplevel update, got {other:?}"),
    }
    server_handle.remove_workspace(1);
    assert_eq!(
        next_event(&mut event_rx),
        WmIpcEvent::WorkspaceRemoved { id: 1 }
    );
    let switcher_toplevels = vec![toplevel(10, "Renamed")];
    server_handle.broadcast_window_switcher(true, Some(10), switcher_toplevels.clone());
    assert_eq!(
        next_event(&mut event_rx),
        WmIpcEvent::WindowSwitcherUpdated {
            active: true,
            selected_toplevel: Some(10),
            toplevels: switcher_toplevels,
        }
    );
    server_handle.broadcast_window_switcher(false, None, Vec::new());
    assert_eq!(
        next_event(&mut event_rx),
        WmIpcEvent::WindowSwitcherUpdated {
            active: false,
            selected_toplevel: None,
            toplevels: Vec::new(),
        }
    );

    command_tx
        .unbounded_send(WmIpcCommand::ActivateWorkspace(5))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if commands
            .lock()
            .unwrap()
            .iter()
            .any(|command| matches!(command, Command::ActivateWorkspace { workspace_id: 5 }))
        {
            break;
        }
        assert!(Instant::now() < deadline, "command was not delivered");
        std::thread::sleep(Duration::from_millis(5));
    }
    match next_event(&mut event_rx) {
        WmIpcEvent::Response(response) => {
            assert_eq!(response.request_id, 1);
            assert!(response.ok);
        }
        other => panic!("expected response event, got {other:?}"),
    }

    drop(server);
    match next_event(&mut event_rx) {
        WmIpcEvent::Disconnected(message) => assert!(!message.is_empty()),
        other => panic!("expected disconnect event, got {other:?}"),
    }

    let restarted = IpcServer::bind(&runtime_dir).unwrap();
    restarted.handle().upsert_workspace(workspace(9, "9", true));
    assert_eq!(next_event(&mut event_rx), WmIpcEvent::Connected);
    match next_event(&mut event_rx) {
        WmIpcEvent::Snapshot(state) => {
            let workspaces = state.sorted_workspaces();
            assert_eq!(workspaces.len(), 1);
            assert_eq!(workspaces[0].name, "9");
            assert!(workspaces[0].active);
        }
        other => panic!("expected reconnected snapshot, got {other:?}"),
    }
    drop(command_tx);
    drop(restarted);
}

/// REQ: FR-SHELL-002 — an unavailable socket reports a diagnostic instead of
/// panicking and retries until a server appears.
#[test]
fn wm_client_retries_when_server_starts_late() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("run");
    std::fs::create_dir(&runtime_dir).unwrap();
    let socket = runtime_dir.join("foxycat").join("wm.sock");
    let (command_tx, command_rx) = unbounded();
    let (event_tx, mut event_rx) = unbounded();
    spawn_wm_client(Ok(socket), Duration::from_millis(20), command_rx, event_tx).unwrap();
    match next_event(&mut event_rx) {
        WmIpcEvent::Disconnected(message) => {
            assert!(message.contains("could not connect"), "{message}");
        }
        other => panic!("expected connection failure, got {other:?}"),
    }
    let _server = IpcServer::bind(&runtime_dir).unwrap();
    assert_eq!(next_event(&mut event_rx), WmIpcEvent::Connected);
    assert!(matches!(next_event(&mut event_rx), WmIpcEvent::Snapshot(_)));
    drop(command_tx);
}
