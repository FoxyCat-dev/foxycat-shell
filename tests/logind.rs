//! logind session/power action tests against a private mock system bus
//! (`SPEC-SHELL-001` FR-SHELL-013).

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use foxycat_shell::logind::{SessionAction, perform_action_on};
use zbus::interface;
use zbus::zvariant::OwnedObjectPath;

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

struct MockLogind {
    calls: Arc<Mutex<Vec<String>>>,
    fail: Arc<AtomicBool>,
}

#[interface(name = "org.freedesktop.login1.Manager")]
impl MockLogind {
    #[zbus(name = "PowerOff")]
    async fn power_off(&self, interactive: bool) -> zbus::fdo::Result<()> {
        self.record(format!("PowerOff({interactive})"))
    }

    #[zbus(name = "Reboot")]
    async fn reboot(&self, interactive: bool) -> zbus::fdo::Result<()> {
        self.record(format!("Reboot({interactive})"))
    }

    #[zbus(name = "Suspend")]
    async fn suspend(&self, interactive: bool) -> zbus::fdo::Result<()> {
        self.record(format!("Suspend({interactive})"))
    }

    #[zbus(name = "GetSessionByPID")]
    async fn get_session_by_pid(&self, pid: u32) -> zbus::fdo::Result<OwnedObjectPath> {
        self.record(format!("GetSessionByPID({pid})"))?;
        OwnedObjectPath::try_from("/org/freedesktop/login1/session/1_42")
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))
    }

    #[zbus(name = "TerminateSession")]
    async fn terminate_session(&self, session_id: String) -> zbus::fdo::Result<()> {
        self.record(format!("TerminateSession({session_id})"))
    }
}

impl MockLogind {
    fn record(&self, call: String) -> zbus::fdo::Result<()> {
        self.calls.lock().unwrap().push(call);
        if self.fail.load(Ordering::Relaxed) {
            Err(zbus::fdo::Error::Failed("denied by policy".to_owned()))
        } else {
            Ok(())
        }
    }
}

/// REQ: FR-SHELL-013 — Log Out resolves XDG_SESSION_ID or GetSessionByPID and
/// terminates that session; Restart/Shut Down/Suspend call the matching logind
/// methods with interactive=false; failures return clear errors and leave the
/// connection usable.
#[test]
fn logind_session_and_power_actions() {
    let dir = tempfile::tempdir().unwrap();
    let (_bus, address) = spawn_private_bus(dir.path());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let fail = Arc::new(AtomicBool::new(false));
    let mock = MockLogind {
        calls: Arc::clone(&calls),
        fail: Arc::clone(&fail),
    };
    zbus::block_on(async {
        let connection = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        assert!(
            connection
                .object_server()
                .at("/org/freedesktop/login1", mock)
                .await
                .unwrap()
        );
        connection
            .request_name("org.freedesktop.login1")
            .await
            .unwrap();

        perform_action_on(&connection, SessionAction::Logout, None)
            .await
            .expect("logout resolves and terminates session");
        perform_action_on(&connection, SessionAction::Logout, Some("9_77"))
            .await
            .expect("logout uses XDG_SESSION_ID");
        perform_action_on(&connection, SessionAction::Restart, None)
            .await
            .unwrap();
        perform_action_on(&connection, SessionAction::Shutdown, None)
            .await
            .unwrap();
        perform_action_on(&connection, SessionAction::Suspend, None)
            .await
            .unwrap();

        let recorded = calls.lock().unwrap().clone();
        assert_eq!(recorded.len(), 6, "calls: {recorded:?}");
        assert!(recorded[0].starts_with("GetSessionByPID("));
        assert_eq!(recorded[1], "TerminateSession(1_42)");
        assert_eq!(recorded[2], "TerminateSession(9_77)");
        assert_eq!(recorded[3], "Reboot(false)");
        assert_eq!(recorded[4], "PowerOff(false)");
        assert_eq!(recorded[5], "Suspend(false)");

        fail.store(true, Ordering::Relaxed);
        let error = perform_action_on(&connection, SessionAction::Restart, None)
            .await
            .unwrap_err();
        assert!(error.contains("denied by policy"), "{error}");
        fail.store(false, Ordering::Relaxed);
        perform_action_on(&connection, SessionAction::Shutdown, None)
            .await
            .unwrap();
    });
}
