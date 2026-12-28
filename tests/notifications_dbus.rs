//! Desktop Notifications D-Bus service and signal tests against a private
//! session bus (`SPEC-SHELL-001` FR-SHELL-010).

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use foxycat_shell::notifications::{
    NOTIFICATIONS_INTERFACE, NOTIFICATIONS_PATH, NOTIFICATIONS_SERVICE, NotificationHub,
    NotificationView, connect_notification_service,
};
use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use zbus::MessageStream;
use zbus::zvariant::OwnedValue;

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

struct TestNotificationService {
    stop: mpsc::Sender<()>,
    join: Option<std::thread::JoinHandle<()>>,
    hub: NotificationHub,
    views: UnboundedReceiver<Vec<NotificationView>>,
}

impl TestNotificationService {
    fn start(address: String) -> Self {
        let (ui_tx, views) = unbounded();
        let hub = NotificationHub::new(ui_tx);
        let (ready_tx, ready_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let thread_hub = hub.clone();
        let join = std::thread::spawn(move || {
            let connection =
                match zbus::block_on(connect_notification_service(Some(&address), thread_hub)) {
                    Ok(Some(connection)) => {
                        let _ = ready_tx.send(Ok(()));
                        connection
                    }
                    Ok(None) => {
                        let _ =
                            ready_tx.send(Err("notifications name was already owned".to_owned()));
                        return;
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
            .expect("notification service did not become ready")
            .expect("notification service failed to start");
        Self {
            stop: stop_tx,
            join: Some(join),
            hub,
            views,
        }
    }

    fn shutdown(mut self) {
        let _ = self.stop.send(());
        if let Some(join) = self.join.take() {
            join.join().unwrap();
        }
    }
}

fn latest_views(receiver: &mut UnboundedReceiver<Vec<NotificationView>>) -> Vec<NotificationView> {
    let mut latest = None;
    loop {
        match receiver.try_recv() {
            Ok(views) => latest = Some(views),
            Err(futures::channel::mpsc::TryRecvError::Empty) => {
                return latest.unwrap_or_default();
            }
            Err(futures::channel::mpsc::TryRecvError::Closed) => return latest.unwrap_or_default(),
        }
    }
}

fn wait_for_views(
    receiver: &mut UnboundedReceiver<Vec<NotificationView>>,
    predicate: impl Fn(&[NotificationView]) -> bool,
) -> Vec<NotificationView> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let views = latest_views(receiver);
        if predicate(&views) {
            return views;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for views: {views:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_signal(receiver: &mpsc::Receiver<(String, u32, u32)>, expected: (u32, u32)) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match receiver.recv_timeout(Duration::from_millis(200)) {
            Ok((member, id, reason))
                if member == "NotificationClosed" && (id, reason) == expected =>
            {
                return;
            }
            Ok(_) => continue,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for {expected:?}"
                );
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("signal collector disconnected")
            }
        }
    }
}

fn spawn_signal_collector(connection: zbus::Connection) -> mpsc::Receiver<(String, u32, u32)> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = zbus::block_on(async move {
            let rule = zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(NOTIFICATIONS_INTERFACE)?
                .member("NotificationClosed")?
                .build();
            let mut stream = MessageStream::for_match_rule(rule, &connection, Some(16)).await?;
            while let Some(Ok(message)) = stream.next().await {
                let header = message.header();
                if let Some(member) = header.member().map(|member| member.as_str().to_owned())
                    && let Ok((id, reason)) = message.body().deserialize::<(u32, u32)>()
                {
                    let _ = tx.send((member, id, reason));
                }
            }
            Ok::<(), zbus::Error>(())
        });
    });
    rx
}

async fn notify(
    connection: &zbus::Connection,
    summary: &str,
    replaces_id: u32,
    timeout: i64,
) -> zbus::Result<u32> {
    let reply = connection
        .call_method(
            Some(NOTIFICATIONS_SERVICE),
            NOTIFICATIONS_PATH,
            Some(NOTIFICATIONS_INTERFACE),
            "Notify",
            &(
                "Org.Example.App",
                replaces_id,
                "dialog-information",
                summary,
                "Notification body",
                Vec::<String>::new(),
                HashMap::<String, OwnedValue>::new(),
                timeout,
            ),
        )
        .await?;
    reply.body().deserialize::<u32>()
}

/// REQ: FR-SHELL-010 — D-Bus methods expose truthful capabilities/server info,
/// notify/replace/max-5/close/dismiss/expiry update UI views and emit
/// NotificationClosed reasons, oversized fields fail, and a second shell
/// cannot take the service name.
#[test]
fn notifications_dbus_methods_signals_and_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let (_bus, address) = spawn_private_bus(dir.path());
    let mut service = TestNotificationService::start(address.clone());

    zbus::block_on(async {
        let connection = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let signals = spawn_signal_collector(connection.clone());

        let reply = connection
            .call_method(
                Some(NOTIFICATIONS_SERVICE),
                NOTIFICATIONS_PATH,
                Some(NOTIFICATIONS_INTERFACE),
                "GetCapabilities",
                &(),
            )
            .await
            .unwrap();
        let capabilities: Vec<String> = reply.body().deserialize().unwrap();
        assert_eq!(capabilities, vec!["body", "icon-static", "persistence"]);

        let reply = connection
            .call_method(
                Some(NOTIFICATIONS_SERVICE),
                NOTIFICATIONS_PATH,
                Some(NOTIFICATIONS_INTERFACE),
                "GetServerInformation",
                &(),
            )
            .await
            .unwrap();
        let info: (String, String, String, String) = reply.body().deserialize().unwrap();
        assert_eq!(info.0, "FoxyCat");
        assert_eq!(info.1, "FoxyCat");
        assert_eq!(info.3, "1.2");

        assert_eq!(notify(&connection, "First", 0, 0).await.unwrap(), 1);
        let views = wait_for_views(&mut service.views, |views| views.len() == 1);
        assert_eq!(views[0].summary, "First");

        // Replacement keeps the same ID and updates content in place.
        assert_eq!(notify(&connection, "Replaced", 1, 0).await.unwrap(), 1);
        let views = wait_for_views(&mut service.views, |views| {
            views.len() == 1 && views[0].summary == "Replaced"
        });
        assert_eq!(views[0].id, 1);

        // Overflow keeps the newest five (oldest ID 1 is dropped).
        for index in 0..5 {
            let summary = format!("Batch {index}");
            assert!(notify(&connection, &summary, 0, 0).await.unwrap() >= 2);
        }
        let views = wait_for_views(&mut service.views, |views| views.len() == 5);
        let ids: Vec<u32> = views.iter().map(|view| view.id).collect();
        assert_eq!(
            ids,
            vec![2, 3, 4, 5, 6],
            "oldest notification must be dropped"
        );

        // CloseNotification emits reason 3 and removes the toast.
        connection
            .call_method(
                Some(NOTIFICATIONS_SERVICE),
                NOTIFICATIONS_PATH,
                Some(NOTIFICATIONS_INTERFACE),
                "CloseNotification",
                &(2u32,),
            )
            .await
            .unwrap();
        wait_for_signal(&signals, (2, 3));
        wait_for_views(&mut service.views, |views| {
            !views.iter().any(|view| view.id == 2)
        });

        // UI click dismiss emits reason 2.
        service.hub.dismiss_by_user(3);
        wait_for_signal(&signals, (3, 2));
        wait_for_views(&mut service.views, |views| {
            !views.iter().any(|view| view.id == 3)
        });

        // Positive timeout expires and emits reason 1.
        assert!(notify(&connection, "Expiring", 0, 40).await.unwrap() >= 7);
        wait_for_views(&mut service.views, |views| {
            views.iter().any(|view| view.summary == "Expiring")
        });
        let expiring_id = service
            .hub
            .views()
            .iter()
            .find(|view| view.summary == "Expiring")
            .map(|view| view.id)
            .unwrap();
        wait_for_signal(&signals, (expiring_id, 1));
        wait_for_views(&mut service.views, |views| {
            !views.iter().any(|view| view.id == expiring_id)
        });

        // -1 uses the server default and is accepted; oversized fields fail.
        let default_id = notify(&connection, "Default timeout", 0, -1).await.unwrap();
        assert!(default_id > 0);
        let too_long = "x".repeat(64 * 1024 + 1);
        assert!(notify(&connection, &too_long, 0, 0).await.is_err());

        // A second shell instance cannot claim the notifications service name.
        let (other_tx, _other_rx) = unbounded();
        let other_hub = NotificationHub::new(other_tx);
        let conflict = zbus::block_on(connect_notification_service(Some(&address), other_hub));
        assert!(
            matches!(conflict, Ok(None)),
            "name conflict must be graceful"
        );
    });

    service.shutdown();
}
