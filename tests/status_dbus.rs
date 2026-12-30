//! NetworkManager, BlueZ, and logind brightness tests against private D-Bus
//! buses (`SPEC-SHELL-001` FR-SHELL-025/026/028).

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use foxycat_shell::bluetooth::{BluetoothCommand, BluetoothEvent};
use foxycat_shell::brightness::apply_step_on;
use foxycat_shell::network::{
    connect_network_on, disconnect_on, query_snapshot_on, request_scan_on, set_wifi_enabled_on,
};
use zbus::interface;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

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

async fn client_for(address: &str) -> zbus::Connection {
    zbus::connection::Builder::address(address)
        .unwrap()
        .build()
        .await
        .unwrap()
}

async fn server_for(address: &str) -> zbus::Connection {
    zbus::connection::Builder::address(address)
        .unwrap()
        .build()
        .await
        .unwrap()
}

#[derive(Default)]
struct NmState {
    enabled: bool,
    calls: Vec<String>,
    settings: Option<HashMap<String, HashMap<String, OwnedValue>>>,
    device: OwnedObjectPath,
    active_ap: OwnedObjectPath,
    access_points: Vec<OwnedObjectPath>,
}

fn nm_state() -> Arc<Mutex<NmState>> {
    Arc::new(Mutex::new(NmState {
        enabled: true,
        calls: Vec::new(),
        settings: None,
        device: OwnedObjectPath::try_from("/org/freedesktop/NetworkManager/Devices/1".to_owned())
            .unwrap(),
        active_ap: OwnedObjectPath::try_from(
            "/org/freedesktop/NetworkManager/AccessPoints/1".to_owned(),
        )
        .unwrap(),
        access_points: vec![
            OwnedObjectPath::try_from("/org/freedesktop/NetworkManager/AccessPoints/1".to_owned())
                .unwrap(),
            OwnedObjectPath::try_from("/org/freedesktop/NetworkManager/AccessPoints/2".to_owned())
                .unwrap(),
            OwnedObjectPath::try_from("/org/freedesktop/NetworkManager/AccessPoints/3".to_owned())
                .unwrap(),
            OwnedObjectPath::try_from("/org/freedesktop/NetworkManager/AccessPoints/4".to_owned())
                .unwrap(),
        ],
    }))
}

struct MockNmManager {
    state: Arc<Mutex<NmState>>,
}

#[interface(name = "org.freedesktop.NetworkManager")]
impl MockNmManager {
    fn get_devices(&self) -> Vec<OwnedObjectPath> {
        vec![self.state.lock().unwrap().device.clone()]
    }

    #[zbus(property)]
    fn wireless_enabled(&self) -> bool {
        self.state.lock().unwrap().enabled
    }

    #[zbus(property)]
    fn set_wireless_enabled(&mut self, value: bool) {
        let mut state = self.state.lock().unwrap();
        state.enabled = value;
        state.calls.push(format!("SetWirelessEnabled({value})"));
    }

    async fn add_and_activate_connection(
        &self,
        connection: HashMap<String, HashMap<String, OwnedValue>>,
        device: OwnedObjectPath,
        specific_object: OwnedObjectPath,
    ) -> zbus::fdo::Result<(OwnedObjectPath, OwnedObjectPath)> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!(
            "AddAndActivateConnection({},{})",
            device.as_str(),
            specific_object.as_str()
        ));
        state.settings = Some(connection);
        Ok((
            OwnedObjectPath::try_from("/org/freedesktop/NetworkManager/ActiveConnection/1")
                .unwrap(),
            OwnedObjectPath::try_from("/org/freedesktop/NetworkManager/Settings/1").unwrap(),
        ))
    }
}

struct MockNmDevice {
    state: Arc<Mutex<NmState>>,
}

#[interface(name = "org.freedesktop.NetworkManager.Device")]
impl MockNmDevice {
    #[zbus(property)]
    fn device_type(&self) -> u32 {
        2
    }

    async fn disconnect(&self) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push("Disconnect".to_owned());
        Ok(())
    }
}

struct MockNmWireless {
    state: Arc<Mutex<NmState>>,
}

#[interface(name = "org.freedesktop.NetworkManager.Device.Wireless")]
impl MockNmWireless {
    #[zbus(property)]
    fn active_access_point(&self) -> OwnedObjectPath {
        self.state.lock().unwrap().active_ap.clone()
    }

    async fn request_scan(&self, _options: HashMap<String, OwnedValue>) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push("RequestScan".to_owned());
        Ok(())
    }

    fn get_access_points(&self) -> Vec<OwnedObjectPath> {
        self.state.lock().unwrap().access_points.clone()
    }
}

struct MockAp {
    ssid: Vec<u8>,
    strength: u8,
    flags: u32,
    wpa_flags: u32,
    rsn_flags: u32,
}

#[interface(name = "org.freedesktop.NetworkManager.AccessPoint")]
impl MockAp {
    #[zbus(property)]
    fn ssid(&self) -> Vec<u8> {
        self.ssid.clone()
    }

    #[zbus(property)]
    fn strength(&self) -> u8 {
        self.strength
    }

    #[zbus(property)]
    fn flags(&self) -> u32 {
        self.flags
    }

    #[zbus(property)]
    fn wpa_flags(&self) -> u32 {
        self.wpa_flags
    }

    #[zbus(property)]
    fn rsn_flags(&self) -> u32 {
        self.rsn_flags
    }
}

/// REQ: FR-SHELL-025 — query deduplicates APs by SSID keeping strongest,
/// flags secured/active, and enable/scan/disconnect/connect call the right
/// NetworkManager methods with the expected profile and secret handling.
#[test]
fn networkmanager_snapshot_and_actions() {
    let dir = tempfile::tempdir().unwrap();
    let (_bus, address) = spawn_private_bus(dir.path());
    let state = nm_state();
    let _server = zbus::block_on(async {
        let server = server_for(&address).await;
        let object_server = server.object_server();
        assert!(
            object_server
                .at(
                    "/org/freedesktop/NetworkManager",
                    MockNmManager {
                        state: state.clone()
                    }
                )
                .await
                .unwrap()
        );
        let device_path = "/org/freedesktop/NetworkManager/Devices/1";
        assert!(
            object_server
                .at(
                    device_path,
                    MockNmDevice {
                        state: state.clone()
                    }
                )
                .await
                .unwrap()
        );
        assert!(
            object_server
                .at(
                    device_path,
                    MockNmWireless {
                        state: state.clone()
                    }
                )
                .await
                .unwrap()
        );
        let access_points = [
            (
                "/org/freedesktop/NetworkManager/AccessPoints/1",
                MockAp {
                    ssid: b"Home".to_vec(),
                    strength: 60,
                    flags: 1,
                    wpa_flags: 0,
                    rsn_flags: 0,
                },
            ),
            (
                "/org/freedesktop/NetworkManager/AccessPoints/2",
                MockAp {
                    ssid: b"Home".to_vec(),
                    strength: 40,
                    flags: 1,
                    wpa_flags: 0,
                    rsn_flags: 0,
                },
            ),
            (
                "/org/freedesktop/NetworkManager/AccessPoints/3",
                MockAp {
                    ssid: b"Cafe".to_vec(),
                    strength: 75,
                    flags: 0,
                    wpa_flags: 0,
                    rsn_flags: 0,
                },
            ),
            (
                "/org/freedesktop/NetworkManager/AccessPoints/4",
                MockAp {
                    ssid: b"Office".to_vec(),
                    strength: 50,
                    flags: 0,
                    wpa_flags: 0x4,
                    rsn_flags: 0,
                },
            ),
        ];
        for (path, ap) in access_points {
            assert!(object_server.at(path, ap).await.unwrap());
        }
        server
            .request_name("org.freedesktop.NetworkManager")
            .await
            .unwrap();
        server
    });

    zbus::block_on(async {
        let client = client_for(&address).await;
        let snapshot = query_snapshot_on(&client).await.unwrap();
        assert!(snapshot.available);
        assert!(snapshot.enabled);
        assert_eq!(snapshot.connected_ssid.as_deref(), Some("Home"));
        let networks: Vec<(&str, u8, bool, bool)> = snapshot
            .networks
            .iter()
            .map(|network| {
                (
                    network.ssid.as_str(),
                    network.strength,
                    network.secured,
                    network.active,
                )
            })
            .collect();
        assert_eq!(
            networks,
            vec![
                ("Cafe", 75, false, false),
                ("Home", 60, true, true),
                ("Office", 50, true, false)
            ]
        );

        set_wifi_enabled_on(&client, false).await.unwrap();
        assert!(!query_snapshot_on(&client).await.unwrap().enabled);
        set_wifi_enabled_on(&client, true).await.unwrap();
        request_scan_on(&client).await.unwrap();
        disconnect_on(&client).await.unwrap();

        connect_network_on(&client, "Cafe", "", false)
            .await
            .unwrap();
        let settings = state.lock().unwrap().settings.clone().unwrap();
        assert!(!settings.contains_key("802-11-wireless-security"));
        assert_eq!(
            <&str>::try_from(&settings["802-11-wireless"]["mode"]).unwrap(),
            "infrastructure"
        );

        connect_network_on(&client, "Office", "top-secret", true)
            .await
            .unwrap();
        let settings = state.lock().unwrap().settings.clone().unwrap();
        let security = &settings["802-11-wireless-security"];
        assert_eq!(<&str>::try_from(&security["key-mgmt"]).unwrap(), "wpa-psk");
        assert_eq!(<&str>::try_from(&security["psk"]).unwrap(), "top-secret");
        assert!(
            connect_network_on(&client, "Missing", "", false)
                .await
                .is_err()
        );
        assert!(
            connect_network_on(&client, "Office", "", true)
                .await
                .is_err()
        );

        let calls = state.lock().unwrap().calls.clone();
        assert!(
            calls.contains(&"SetWirelessEnabled(false)".to_owned()),
            "{calls:?}"
        );
        assert!(
            calls.contains(&"SetWirelessEnabled(true)".to_owned()),
            "{calls:?}"
        );
        assert!(calls.contains(&"RequestScan".to_owned()), "{calls:?}");
        assert!(calls.contains(&"Disconnect".to_owned()), "{calls:?}");
        assert!(
            calls
                .iter()
                .any(|call| call
                    == "AddAndActivateConnection(/org/freedesktop/NetworkManager/Devices/1,/org/freedesktop/NetworkManager/AccessPoints/3)"),
            "{calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|call| call
                    == "AddAndActivateConnection(/org/freedesktop/NetworkManager/Devices/1,/org/freedesktop/NetworkManager/AccessPoints/4)"),
            "{calls:?}"
        );
    });
}

struct MockLoginManager {
    calls: Arc<Mutex<Vec<String>>>,
}

#[interface(name = "org.freedesktop.login1.Manager")]
impl MockLoginManager {
    #[zbus(name = "GetSessionByPID")]
    async fn get_session_by_pid(&self, pid: u32) -> zbus::fdo::Result<OwnedObjectPath> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("GetSessionByPID({pid})"));
        OwnedObjectPath::try_from("/org/freedesktop/login1/session/42")
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))
    }
}

struct MockLoginSession {
    calls: Arc<Mutex<Vec<String>>>,
}

#[interface(name = "org.freedesktop.login1.Session")]
impl MockLoginSession {
    async fn set_brightness(
        &self,
        subsystem: String,
        name: String,
        value: u32,
    ) -> zbus::fdo::Result<()> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("SetBrightness({subsystem},{name},{value})"));
        Ok(())
    }
}

fn write_backlight(root: &Path, current: &str, max: &str) {
    let dir = root.join("intel_backlight");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("brightness"), current).unwrap();
    std::fs::write(dir.join("max_brightness"), max).unwrap();
}

/// REQ: FR-SHELL-028 — brightness steps call logind GetSessionByPID then
/// Session.SetBrightness and no-op at limits; missing backlight is an error.
#[test]
fn brightness_uses_logind_set_brightness() {
    let dir = tempfile::tempdir().unwrap();
    let (_bus, address) = spawn_private_bus(dir.path());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let _server = zbus::block_on(async {
        let server = server_for(&address).await;
        assert!(
            server
                .object_server()
                .at(
                    "/org/freedesktop/login1",
                    MockLoginManager {
                        calls: calls.clone()
                    }
                )
                .await
                .unwrap()
        );
        assert!(
            server
                .object_server()
                .at(
                    "/org/freedesktop/login1/session/42",
                    MockLoginSession {
                        calls: calls.clone()
                    }
                )
                .await
                .unwrap()
        );
        server.request_name("org.freedesktop.login1").await.unwrap();
        server
    });

    let root = dir.path().join("backlight");
    write_backlight(&root, "500", "1000");
    zbus::block_on(async {
        let client = client_for(&address).await;
        apply_step_on(&client, &root, 1).await.unwrap();
        write_backlight(&root, "1000", "1000");
        apply_step_on(&client, &root, 1).await.unwrap();
        write_backlight(&root, "500", "1000");
        apply_step_on(&client, &root, -1).await.unwrap();
        let error = apply_step_on(&client, &dir.path().join("missing"), 1)
            .await
            .unwrap_err();
        assert!(error.contains("no usable backlight"), "{error}");
    });
    let recorded = calls.lock().unwrap().clone();
    let pid = std::process::id();
    assert_eq!(
        recorded,
        vec![
            format!("GetSessionByPID({pid})"),
            "SetBrightness(backlight,intel_backlight,550)".to_owned(),
            format!("GetSessionByPID({pid})"),
            "SetBrightness(backlight,intel_backlight,450)".to_owned(),
        ]
    );
}

// --- BlueZ mock -----------------------------------------------------------

#[derive(Default)]
struct BlueZState {
    calls: Vec<String>,
    powered: bool,
    discovering: bool,
    registered_agent: Option<String>,
    devices: HashMap<String, (bool, bool)>,
}

impl BlueZState {
    fn device_status(&self, path: &str) -> (bool, bool) {
        self.devices.get(path).copied().unwrap_or((false, false))
    }
}

struct MockBlueZObjectManager {
    state: Arc<Mutex<BlueZState>>,
}

fn object_props(entries: &[(&str, OwnedValue)]) -> HashMap<String, OwnedValue> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn own_str(value: &str) -> OwnedValue {
    OwnedValue::try_from(Value::from(value.to_owned())).unwrap()
}

fn own_bool(value: bool) -> OwnedValue {
    OwnedValue::try_from(Value::from(value)).unwrap()
}

impl MockBlueZObjectManager {
    fn snapshot_objects(
        &self,
    ) -> HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>> {
        let state = self.state.lock().unwrap();
        let mut objects: HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>> =
            HashMap::new();
        let adapter_path = OwnedObjectPath::try_from("/org/bluez/hci0".to_owned()).unwrap();
        let adapter_props = object_props(&[
            ("Name", own_str("miku")),
            ("Alias", own_str("miku")),
            ("Address", own_str("AA:BB:CC:DD:EE:FF")),
            ("Powered", own_bool(state.powered)),
            ("Discovering", own_bool(state.discovering)),
        ]);
        let mut adapter_interfaces = HashMap::new();
        adapter_interfaces.insert("org.bluez.Adapter1".to_owned(), adapter_props);
        objects.insert(adapter_path, adapter_interfaces);

        let device = |path: &str, name: &str, address: &str| {
            let (paired, connected) = state.device_status(path);
            let mut props = HashMap::new();
            props.insert("Name".to_owned(), own_str(name));
            props.insert("Address".to_owned(), own_str(address));
            props.insert("Adapter".to_owned(), own_str("/org/bluez/hci0"));
            props.insert("Paired".to_owned(), own_bool(paired));
            props.insert("Connected".to_owned(), own_bool(connected));
            let mut interfaces = HashMap::new();
            interfaces.insert("org.bluez.Device1".to_owned(), props);
            (
                OwnedObjectPath::try_from(path.to_owned()).unwrap(),
                interfaces,
            )
        };
        objects.extend([
            device("/org/bluez/hci0/dev_11", "Keyboard", "11:11:11:11:11:11"),
            device("/org/bluez/hci0/dev_22", "Headset", "22:22:22:22:22:22"),
            device("/org/bluez/hci0/dev_33", "Speaker", "33:33:33:33:33:33"),
        ]);
        objects
    }
}

#[interface(name = "org.freedesktop.DBus.ObjectManager")]
impl MockBlueZObjectManager {
    async fn get_managed_objects(
        &self,
    ) -> HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>> {
        self.snapshot_objects()
    }
}

struct MockBlueZAdapter {
    state: Arc<Mutex<BlueZState>>,
}

#[interface(name = "org.bluez.Adapter1")]
impl MockBlueZAdapter {
    #[zbus(property)]
    fn powered(&self) -> bool {
        self.state.lock().unwrap().powered
    }

    #[zbus(property)]
    fn set_powered(&mut self, value: bool) {
        self.state.lock().unwrap().powered = value;
    }

    #[zbus(property)]
    fn discovering(&self) -> bool {
        self.state.lock().unwrap().discovering
    }

    async fn start_discovery(&self) -> zbus::fdo::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.discovering = true;
        state.calls.push("StartDiscovery".to_owned());
        Ok(())
    }

    async fn stop_discovery(&self) -> zbus::fdo::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.discovering = false;
        state.calls.push("StopDiscovery".to_owned());
        Ok(())
    }
}

struct MockBlueZDevice {
    state: Arc<Mutex<BlueZState>>,
    path: String,
}

#[interface(name = "org.bluez.Device1")]
impl MockBlueZDevice {
    async fn pair(&self) -> zbus::fdo::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("Pair({})", self.path));
        state.devices.entry(self.path.clone()).or_default().0 = true;
        Ok(())
    }

    async fn connect(&self) -> zbus::fdo::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("Connect({})", self.path));
        state.devices.entry(self.path.clone()).or_default().1 = true;
        Ok(())
    }

    async fn disconnect(&self) -> zbus::fdo::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("Disconnect({})", self.path));
        if let Some(status) = state.devices.get_mut(&self.path) {
            status.1 = false;
        }
        Ok(())
    }
}

struct MockBlueZAgentManager {
    state: Arc<Mutex<BlueZState>>,
}

#[interface(name = "org.bluez.AgentManager1")]
impl MockBlueZAgentManager {
    async fn register_agent(
        &self,
        agent: OwnedObjectPath,
        capability: String,
    ) -> zbus::fdo::Result<()> {
        let mut state = self.state.lock().unwrap();
        state
            .calls
            .push(format!("RegisterAgent({},{capability})", agent.as_str()));
        state.registered_agent = Some(agent.as_str().to_owned());
        Ok(())
    }

    async fn request_default_agent(&self, agent: OwnedObjectPath) -> zbus::fdo::Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push(format!("RequestDefaultAgent({})", agent.as_str()));
        Ok(())
    }
}

/// REQ: FR-SHELL-026 — worker registers the pairing agent, parses devices in
/// connected/paired/name order, and dispatches power/discovery/device commands.
#[test]
fn bluetooth_worker_snapshot_and_commands() {
    let dir = tempfile::tempdir().unwrap();
    let (_bus, address) = spawn_private_bus(dir.path());
    let state = Arc::new(Mutex::new(BlueZState {
        powered: true,
        discovering: false,
        devices: HashMap::from([
            ("/org/bluez/hci0/dev_11".to_owned(), (true, true)),
            ("/org/bluez/hci0/dev_22".to_owned(), (true, false)),
            ("/org/bluez/hci0/dev_33".to_owned(), (false, false)),
        ]),
        ..Default::default()
    }));
    let _server = zbus::block_on(async {
        let server = server_for(&address).await;
        let object_server = server.object_server();
        assert!(
            object_server
                .at(
                    "/",
                    MockBlueZObjectManager {
                        state: state.clone()
                    }
                )
                .await
                .unwrap()
        );
        assert!(
            object_server
                .at(
                    "/org/bluez",
                    MockBlueZAgentManager {
                        state: state.clone()
                    }
                )
                .await
                .unwrap()
        );
        assert!(
            object_server
                .at(
                    "/org/bluez/hci0",
                    MockBlueZAdapter {
                        state: state.clone()
                    }
                )
                .await
                .unwrap()
        );
        for path in [
            "/org/bluez/hci0/dev_11",
            "/org/bluez/hci0/dev_22",
            "/org/bluez/hci0/dev_33",
        ] {
            assert!(
                object_server
                    .at(
                        path,
                        MockBlueZDevice {
                            state: state.clone(),
                            path: path.to_owned()
                        }
                    )
                    .await
                    .unwrap()
            );
        }
        server.request_name("org.bluez").await.unwrap();
        server
    });

    let address_clone = address.clone();
    let (tx, mut events, _broker) =
        foxycat_shell::bluetooth::spawn_bluetooth_service_with_connector(move || {
            zbus::block_on(async {
                zbus::connection::Builder::address(address_clone.as_str())
                    .map_err(|error| error.to_string())?
                    .build()
                    .await
                    .map_err(|error| error.to_string())
            })
        });
    let next_snapshot = |events: &mut futures::channel::mpsc::UnboundedReceiver<BluetoothEvent>| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match events.try_recv() {
                Ok(BluetoothEvent::Snapshot(snapshot)) => return snapshot,
                Ok(_) => continue,
                Err(futures::channel::mpsc::TryRecvError::Empty) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "timed out waiting for Bluetooth snapshot"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(futures::channel::mpsc::TryRecvError::Closed) => {
                    panic!("bluetooth event channel closed")
                }
            }
        }
    };
    let snapshot = next_snapshot(&mut events);
    assert!(snapshot.available, "{snapshot:?}");
    assert_eq!(snapshot.adapter_path.as_deref(), Some("/org/bluez/hci0"));
    assert!(snapshot.powered);
    let names: Vec<&str> = snapshot.devices.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, vec!["Keyboard", "Headset", "Speaker"]);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while state.lock().unwrap().registered_agent.is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "agent was not registered"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        state.lock().unwrap().registered_agent.as_deref(),
        Some("/org/foxycat/shell/agent")
    );

    tx.send(BluetoothCommand::SetPowered(false)).unwrap();
    let _ = next_snapshot(&mut events);
    tx.send(BluetoothCommand::SetPowered(true)).unwrap();
    let _ = next_snapshot(&mut events);
    tx.send(BluetoothCommand::SetDiscovering(true)).unwrap();
    let discovering = next_snapshot(&mut events);
    assert!(discovering.discovering);
    tx.send(BluetoothCommand::SetDiscovering(false)).unwrap();
    let _ = next_snapshot(&mut events);
    tx.send(BluetoothCommand::Connect(
        "/org/bluez/hci0/dev_22".to_owned(),
    ))
    .unwrap();
    let _ = next_snapshot(&mut events);
    tx.send(BluetoothCommand::Disconnect(
        "/org/bluez/hci0/dev_11".to_owned(),
    ))
    .unwrap();
    let _ = next_snapshot(&mut events);
    tx.send(BluetoothCommand::Pair("/org/bluez/hci0/dev_33".to_owned()))
        .unwrap();
    let _ = next_snapshot(&mut events);

    let calls = state.lock().unwrap().calls.clone();
    for expected in [
        "RegisterAgent(/org/foxycat/shell/agent,KeyboardDisplay)",
        "RequestDefaultAgent(/org/foxycat/shell/agent)",
        "StartDiscovery",
        "StopDiscovery",
        "Connect(/org/bluez/hci0/dev_22)",
        "Disconnect(/org/bluez/hci0/dev_11)",
        "Pair(/org/bluez/hci0/dev_33)",
        "Connect(/org/bluez/hci0/dev_33)",
    ] {
        assert!(
            calls.iter().any(|call| call == expected),
            "missing {expected} in {calls:?}"
        );
    }
}
