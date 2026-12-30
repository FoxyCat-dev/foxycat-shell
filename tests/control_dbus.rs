//! Single-instance control service and helper CLI tests against a private
//! session bus (`SPEC-SHELL-001` FR-SHELL-014).

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use foxycat_shell::control::{
    ControlAction, ControlCommand, call_control, connect_control_service,
};
use futures::channel::mpsc::{UnboundedReceiver, unbounded};

struct ProcessGuard(Child);

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_private_bus(config_dir: &std::path::Path) -> (ProcessGuard, String) {
    let config_path = config_dir.join("bus.conf");
    std::fs::write(
        &config_path,
        "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n<busconfig><type>session</type><listen>unix:tmpdir=/tmp</listen><auth>EXTERNAL</auth>\n<policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/><allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>\n",
    )
    .unwrap();
    let mut daemon = Command::new("dbus-daemon")
        .arg("--nofork")
        .arg("--print-address=1")
        .arg(format!("--config-file={}", config_path.display()))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("dbus-daemon must be installed");
    let mut address = String::new();
    BufReader::new(daemon.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    (ProcessGuard(daemon), address.trim().to_owned())
}

fn next_command(receiver: &mut UnboundedReceiver<ControlCommand>) -> ControlCommand {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match receiver.try_recv() {
            Ok(command) => return command,
            Err(futures::channel::mpsc::TryRecvError::Empty) => {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for control command"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(futures::channel::mpsc::TryRecvError::Closed) => {
                panic!("control command channel closed unexpectedly")
            }
        }
    }
}

struct TestService {
    stop: mpsc::Sender<()>,
    join: Option<std::thread::JoinHandle<()>>,
    commands: UnboundedReceiver<ControlCommand>,
}

impl TestService {
    fn start(address: String) -> Self {
        let (commands_tx, commands) = unbounded();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let join = std::thread::spawn(move || {
            let connection =
                match zbus::block_on(connect_control_service(Some(&address), commands_tx)) {
                    Ok(connection) => {
                        let _ = ready_tx.send(Ok(()));
                        connection
                    }
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                        return;
                    }
                };
            let _ = stop_rx.recv();
            drop(connection);
        });
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("control service thread did not report readiness")
            .expect("control service failed to start");
        Self {
            stop: stop_tx,
            join: Some(join),
            commands,
        }
    }

    fn shutdown(mut self) {
        let _ = self.stop.send(());
        if let Some(join) = self.join.take() {
            join.join().unwrap();
        }
    }
}

/// REQ: FR-SHELL-014 — one primary instance owns `org.foxycat.Shell1`, D-Bus
/// methods deliver ToggleLauncher/Lock, a second instance fails to claim the
/// name, and the helper CLI delivers methods and exits non-zero without an
/// instance.
#[test]
fn control_service_single_instance_and_cli_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let (_bus, address) = spawn_private_bus(dir.path());

    // No instance yet: direct call fails with a clear error.
    let error =
        zbus::block_on(call_control(Some(&address), ControlAction::ToggleLauncher)).unwrap_err();
    assert!(
        error.contains("no running foxycat-shell instance"),
        "{error}"
    );

    let mut service = TestService::start(address.clone());

    zbus::block_on(call_control(Some(&address), ControlAction::ToggleLauncher)).unwrap();
    assert_eq!(
        next_command(&mut service.commands),
        ControlCommand::ToggleLauncher
    );
    for (action, expected) in [
        (ControlAction::Lock, ControlCommand::Lock),
        (ControlAction::VolumeUp, ControlCommand::VolumeUp),
        (ControlAction::VolumeDown, ControlCommand::VolumeDown),
        (ControlAction::VolumeMute, ControlCommand::VolumeMute),
        (ControlAction::BrightnessUp, ControlCommand::BrightnessUp),
        (
            ControlAction::BrightnessDown,
            ControlCommand::BrightnessDown,
        ),
    ] {
        zbus::block_on(call_control(Some(&address), action)).unwrap();
        assert_eq!(next_command(&mut service.commands), expected);
    }

    // A second primary instance cannot acquire the service name.
    let (duplicate_tx, _duplicate_rx) = unbounded();
    let duplicate = zbus::block_on(connect_control_service(Some(&address), duplicate_tx));
    assert!(
        duplicate.is_err(),
        "second shell instance must not claim the name"
    );

    // CLI helper invocations connect to the same private session bus.
    for (flag, expected) in [
        ("--toggle-launcher", ControlCommand::ToggleLauncher),
        ("--lock", ControlCommand::Lock),
        ("--volume-up", ControlCommand::VolumeUp),
        ("--volume-down", ControlCommand::VolumeDown),
        ("--volume-mute", ControlCommand::VolumeMute),
        ("--brightness-up", ControlCommand::BrightnessUp),
        ("--brightness-down", ControlCommand::BrightnessDown),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_foxycat-shell"))
            .arg(flag)
            .env("DBUS_SESSION_BUS_ADDRESS", &address)
            .output()
            .expect("run foxycat-shell helper");
        assert!(
            output.status.success(),
            "{flag} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(next_command(&mut service.commands), expected);
    }

    service.shutdown();
    let after_stop = Command::new(env!("CARGO_BIN_EXE_foxycat-shell"))
        .arg("--toggle-launcher")
        .env("DBUS_SESSION_BUS_ADDRESS", &address)
        .output()
        .expect("run foxycat-shell helper without instance");
    assert!(
        !after_stop.status.success(),
        "helper must exit non-zero when no instance is reachable"
    );
    assert!(
        String::from_utf8_lossy(&after_stop.stderr).contains("no running foxycat-shell instance")
    );

    let version = Command::new(env!("CARGO_BIN_EXE_foxycat-shell"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("foxycat-shell "));
    let help = Command::new(env!("CARGO_BIN_EXE_foxycat-shell"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--toggle-launcher"));
}
