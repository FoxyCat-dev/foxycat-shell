//! StatusNotifierWatcher and panel tray host tests against a private D-Bus bus
//! (`SPEC-SHELL-001` FR-SHELL-030).

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use foxycat_shell::tray::{
    ITEM_PATH, TrayCommand, TrayItem, WATCHER_INTERFACE, WATCHER_PATH, WATCHER_SERVICE,
    connect_status_notifier_watcher, spawn_tray_service_at,
};
use zbus::zvariant::OwnedObjectPath;

struct ProcessGuard(Child);

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_private_bus(config_dir: &Path) -> (ProcessGuard, String) {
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

#[derive(Clone)]
struct FakeItem {
    status: Arc<Mutex<String>>,
    title: Arc<Mutex<String>>,
    activation: Arc<AtomicUsize>,
    secondary: Arc<AtomicUsize>,
    menu: Arc<AtomicUsize>,
    scroll: Arc<Mutex<Option<(i32, String)>>>,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl FakeItem {
    #[zbus(property)]
    fn id(&self) -> String {
        "discord".to_owned()
    }

    #[zbus(property)]
    fn title(&self) -> String {
        self.title.lock().unwrap().clone()
    }

    #[zbus(property)]
    fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }

    #[zbus(property)]
    fn icon_name(&self) -> String {
        String::new()
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        vec![(
            1,
            1,
            vec![
                0x80, 0xFF, 0x80, 0x00, // ARGB network order: A=0x80 R=0xFF G=0x80 B=0x00
            ],
        )]
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> String {
        String::new()
    }

    #[zbus(property)]
    fn attention_icon_name(&self) -> String {
        String::new()
    }

    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        Vec::new()
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from("/").unwrap()
    }

    fn activate(&self, _x: i32, _y: i32) {
        self.activation.fetch_add(1, Ordering::SeqCst);
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        self.secondary.fetch_add(1, Ordering::SeqCst);
    }

    fn context_menu(&self, _x: i32, _y: i32) {
        self.menu.fetch_add(1, Ordering::SeqCst);
    }

    fn scroll(&self, delta: i32, orientation: String) {
        *self.scroll.lock().unwrap() = Some((delta, orientation));
    }
}

fn wait_for<T>(timeout: Duration, mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = check() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn blocking_client(address: &str) -> zbus::blocking::Connection {
    zbus::blocking::connection::Builder::address(address)
        .unwrap()
        .build()
        .unwrap()
}

fn wait_watcher(address: &str) -> zbus::blocking::Proxy<'static> {
    wait_for(Duration::from_secs(8), || {
        let connection = blocking_client(address);
        let proxy = zbus::blocking::Proxy::new(
            &connection,
            WATCHER_SERVICE,
            WATCHER_PATH,
            WATCHER_INTERFACE,
        )
        .ok()?;
        let version = proxy.get_property::<i32>("ProtocolVersion").ok()?;
        assert_eq!(version, 0);
        Some(proxy)
    })
    .expect("StatusNotifierWatcher did not appear")
}

fn latest_items(
    rx: &mut futures::channel::mpsc::UnboundedReceiver<Vec<TrayItem>>,
    latest: &mut Vec<TrayItem>,
) {
    while let Ok(items) = rx.try_recv() {
        *latest = items;
    }
}

/// REQ: FR-SHELL-030 — watcher properties, item registration/discovery,
/// IconPixmap decoding, command dispatch, change refresh, removal on owner
/// exit, and duplicate watcher name handling.
#[test]
fn watcher_registers_dispatches_and_cleans_up_items() {
    let temp = tempfile::tempdir().unwrap();
    let (_bus, address) = spawn_private_bus(temp.path());
    let (handle, mut rx) = spawn_tray_service_at(Some(address.clone()));
    let proxy = wait_watcher(&address);

    assert!(
        proxy
            .get_property::<bool>("IsStatusNotifierHostRegistered")
            .unwrap()
    );
    assert!(
        proxy
            .get_property::<Vec<String>>("RegisteredStatusNotifierItems")
            .unwrap()
            .is_empty()
    );

    let status = Arc::new(Mutex::new("Active".to_owned()));
    let title = Arc::new(Mutex::new("Discord".to_owned()));
    let activation = Arc::new(AtomicUsize::new(0));
    let secondary = Arc::new(AtomicUsize::new(0));
    let menu = Arc::new(AtomicUsize::new(0));
    let scroll = Arc::new(Mutex::new(None));
    let item = FakeItem {
        status: status.clone(),
        title: title.clone(),
        activation: activation.clone(),
        secondary: secondary.clone(),
        menu: menu.clone(),
        scroll: scroll.clone(),
    };
    let service_name = "org.foxycat.TestTrayItem";
    let item_connection = zbus::block_on(async {
        let connection = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .serve_at(ITEM_PATH, item)
            .unwrap()
            .build()
            .await
            .unwrap();
        connection.request_name(service_name).await.unwrap();
        connection
    });

    proxy
        .call_method("RegisterStatusNotifierHost", &("org.foxycat.TestHost",))
        .unwrap();
    proxy
        .call_method("RegisterStatusNotifierItem", &(service_name,))
        .unwrap();

    let mut latest = Vec::new();
    let discovered = wait_for(Duration::from_secs(5), || {
        latest_items(&mut rx, &mut latest);
        latest.iter().find(|item| item.id == "discord").cloned()
    })
    .expect("registered item did not reach the UI snapshot");
    assert_eq!(discovered.title, "Discord");
    assert_eq!(discovered.status, "Active");
    assert_eq!(discovered.key, service_name);
    let pixmap = discovered.icon_pixmap.expect("decoded icon pixmap");
    assert_eq!((pixmap.width, pixmap.height), (1, 1));
    assert_eq!(pixmap.rgba, vec![0xFF, 0x80, 0x00, 0x80]);

    let fresh_client = blocking_client(&address);
    let fresh_proxy = zbus::blocking::Proxy::new(
        &fresh_client,
        WATCHER_SERVICE,
        WATCHER_PATH,
        WATCHER_INTERFACE,
    )
    .unwrap();
    let registered = fresh_proxy
        .get_property::<Vec<String>>("RegisteredStatusNotifierItems")
        .unwrap();
    assert_eq!(registered, vec![service_name.to_owned()]);

    handle.dispatch(TrayCommand::Activate(service_name.to_owned()));
    handle.dispatch(TrayCommand::SecondaryActivate(service_name.to_owned()));
    handle.dispatch(TrayCommand::ContextMenu(service_name.to_owned()));
    handle.dispatch(TrayCommand::Scroll {
        key: service_name.to_owned(),
        delta: 2,
    });
    assert!(
        wait_for(Duration::from_secs(3), || {
            (activation.load(Ordering::SeqCst) == 1
                && secondary.load(Ordering::SeqCst) == 1
                && menu.load(Ordering::SeqCst) == 1
                && scroll.lock().unwrap().as_ref() == Some(&(2, "vertical".to_owned())))
            .then_some(())
        })
        .is_some(),
        "tray commands were not dispatched to the item"
    );

    *status.lock().unwrap() = "NeedsAttention".to_owned();
    *title.lock().unwrap() = "Discord — 2 new messages".to_owned();
    proxy
        .call_method("RegisterStatusNotifierItem", &(service_name,))
        .unwrap();
    let updated = wait_for(Duration::from_secs(5), || {
        latest_items(&mut rx, &mut latest);
        latest
            .iter()
            .find(|item| item.id == "discord" && item.status == "NeedsAttention")
            .cloned()
    })
    .expect("property changes were not refreshed");
    assert_eq!(updated.title, "Discord — 2 new messages");

    // A duplicate watcher must return Ok(None) rather than stealing the name.
    let shared = Arc::new(Mutex::new(Vec::new()));
    let (events, _events_rx) = std::sync::mpsc::channel();
    let duplicate = zbus::block_on(connect_status_notifier_watcher(
        Some(&address),
        shared,
        events,
    ))
    .unwrap();
    assert!(duplicate.is_none());

    // Releasing the item service name triggers NameOwnerChanged cleanup.
    zbus::block_on(item_connection.release_name(service_name)).unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || {
            latest_items(&mut rx, &mut latest);
            latest.is_empty().then_some(())
        })
        .is_some(),
        "exited tray item was not removed from the UI snapshot"
    );
    assert!(
        proxy
            .get_property::<Vec<String>>("RegisteredStatusNotifierItems")
            .unwrap()
            .is_empty()
    );
}
