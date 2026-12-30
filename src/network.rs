//! Wi-Fi status and control over the NetworkManager D-Bus API
//! (`SPEC-SHELL-001` FR-SHELL-025).
//!
//! The worker thread polls the system bus, deduplicates access points by SSID
//! keeping the strongest, and applies enable/scan/connect/disconnect commands.
//! Passwords are kept only in command/UI memory, redacted in `Debug`, and
//! never passed through a shell.

use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

use foxycat_ui::iced::futures::channel::mpsc::UnboundedReceiver;
use tracing::warn;
use zbus::Connection;
use zbus::zvariant::{OwnedObjectPath, Value};

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const NM_DEVICE_TYPE_WIFI: u32 = 2;
const NM_AP_FLAGS_PRIVACY: u32 = 0x1;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WifiNetwork {
    pub ssid: String,
    pub strength: u8,
    pub secured: bool,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkSnapshot {
    pub available: bool,
    pub enabled: bool,
    pub connected_ssid: Option<String>,
    pub networks: Vec<WifiNetwork>,
    pub error: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub enum NetworkCommand {
    Refresh,
    Scan,
    SetEnabled(bool),
    Connect {
        ssid: String,
        password: String,
        secured: bool,
    },
    Disconnect,
}

impl std::fmt::Debug for NetworkCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refresh => f.write_str("Refresh"),
            Self::Scan => f.write_str("Scan"),
            Self::SetEnabled(enabled) => {
                write!(f, "SetEnabled({enabled})")
            }
            Self::Connect {
                ssid,
                password: _,
                secured,
            } => f
                .debug_struct("Connect")
                .field("ssid", ssid)
                .field("password", &"***")
                .field("secured", secured)
                .finish(),
            Self::Disconnect => f.write_str("Disconnect"),
        }
    }
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager"
)]
trait NetworkManager {
    fn get_devices(&self) -> zbus::Result<Vec<OwnedObjectPath>>;

    #[zbus(property)]
    fn wireless_enabled(&self) -> zbus::Result<bool>;

    #[zbus(property)]
    fn set_wireless_enabled(&self, value: bool) -> zbus::Result<()>;

    fn add_and_activate_connection(
        &self,
        connection: HashMap<String, HashMap<String, Value<'static>>>,
        device: &OwnedObjectPath,
        specific_object: &OwnedObjectPath,
    ) -> zbus::Result<(OwnedObjectPath, OwnedObjectPath)>;
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.Device",
    default_service = "org.freedesktop.NetworkManager"
)]
trait Device {
    #[zbus(property)]
    fn device_type(&self) -> zbus::Result<u32>;

    fn disconnect(&self) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.Device.Wireless",
    default_service = "org.freedesktop.NetworkManager"
)]
trait Wireless {
    #[zbus(property)]
    fn active_access_point(&self) -> zbus::Result<OwnedObjectPath>;

    fn request_scan(&self, options: HashMap<String, Value<'static>>) -> zbus::Result<()>;

    fn get_access_points(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.AccessPoint",
    default_service = "org.freedesktop.NetworkManager"
)]
trait AccessPoint {
    #[zbus(property)]
    fn ssid(&self) -> zbus::Result<Vec<u8>>;

    #[zbus(property)]
    fn strength(&self) -> zbus::Result<u8>;

    #[zbus(property)]
    fn flags(&self) -> zbus::Result<u32>;

    #[zbus(property)]
    fn wpa_flags(&self) -> zbus::Result<u32>;

    #[zbus(property)]
    fn rsn_flags(&self) -> zbus::Result<u32>;
}

struct WifiDevice {
    device_path: OwnedObjectPath,
    device: DeviceProxy<'static>,
    wireless: WirelessProxy<'static>,
}

async fn device_proxy(
    connection: &Connection,
    path: &OwnedObjectPath,
) -> Result<DeviceProxy<'static>, String> {
    DeviceProxy::builder(connection)
        .path(path.clone())
        .map_err(|error| error.to_string())?
        .build()
        .await
        .map_err(|error| error.to_string())
}

async fn wireless_proxy(
    connection: &Connection,
    path: &OwnedObjectPath,
) -> Result<WirelessProxy<'static>, String> {
    WirelessProxy::builder(connection)
        .path(path.clone())
        .map_err(|error| error.to_string())?
        .build()
        .await
        .map_err(|error| error.to_string())
}

async fn access_point_proxy(
    connection: &Connection,
    path: &OwnedObjectPath,
) -> Result<AccessPointProxy<'static>, String> {
    AccessPointProxy::builder(connection)
        .path(path.clone())
        .map_err(|error| error.to_string())?
        .build()
        .await
        .map_err(|error| error.to_string())
}

async fn find_wifi_device(connection: &Connection) -> Result<Option<WifiDevice>, String> {
    let manager = NetworkManagerProxy::new(connection)
        .await
        .map_err(|error| format!("NetworkManager unavailable: {error}"))?;
    let devices = manager
        .get_devices()
        .await
        .map_err(|error| format!("could not list NetworkManager devices: {error}"))?;
    for path in devices {
        let device = device_proxy(connection, &path).await?;
        let device_type = match device.device_type().await {
            Ok(device_type) => device_type,
            Err(_) => continue,
        };
        if device_type != NM_DEVICE_TYPE_WIFI {
            continue;
        }
        let wireless = wireless_proxy(connection, &path).await?;
        return Ok(Some(WifiDevice {
            device_path: path,
            device,
            wireless,
        }));
    }
    Ok(None)
}

fn access_point_ssid(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn access_point_secured(flags: u32, wpa_flags: u32, rsn_flags: u32) -> bool {
    flags & NM_AP_FLAGS_PRIVACY != 0 || wpa_flags != 0 || rsn_flags != 0
}

/// Builds the NetworkManager `AddAndActivateConnection` settings dictionary.
pub fn connection_settings(
    ssid: &str,
    password: &str,
    secured: bool,
) -> Result<HashMap<String, HashMap<String, Value<'static>>>, String> {
    if secured && password.is_empty() {
        return Err("a password is required for this network".to_owned());
    }
    let mut connection = HashMap::new();
    connection.insert("id".to_owned(), Value::from(ssid.to_owned()));
    connection.insert("type".to_owned(), Value::from("802-11-wireless".to_owned()));
    let mut wireless = HashMap::new();
    wireless.insert("ssid".to_owned(), Value::from(ssid.as_bytes().to_vec()));
    wireless.insert("mode".to_owned(), Value::from("infrastructure".to_owned()));
    let mut settings = HashMap::new();
    settings.insert("connection".to_owned(), connection);
    settings.insert("802-11-wireless".to_owned(), wireless);
    if secured {
        let mut security = HashMap::new();
        security.insert("key-mgmt".to_owned(), Value::from("wpa-psk".to_owned()));
        security.insert("psk".to_owned(), Value::from(password.to_owned()));
        settings.insert("802-11-wireless-security".to_owned(), security);
    }
    Ok(settings)
}

/// Queries the current NetworkManager Wi-Fi snapshot on an existing bus
/// connection.
pub async fn query_snapshot_on(connection: &Connection) -> Result<NetworkSnapshot, String> {
    let manager = NetworkManagerProxy::new(connection)
        .await
        .map_err(|error| format!("NetworkManager unavailable: {error}"))?;
    let enabled = manager
        .wireless_enabled()
        .await
        .map_err(|error| format!("could not read WirelessEnabled: {error}"))?;
    let Some(wifi) = find_wifi_device(connection).await? else {
        return Ok(NetworkSnapshot {
            available: true,
            enabled,
            connected_ssid: None,
            networks: Vec::new(),
            error: None,
        });
    };
    let active_ap = wifi
        .wireless
        .active_access_point()
        .await
        .map_err(|error| format!("could not read ActiveAccessPoint: {error}"))?;
    let active_path = active_ap.as_str().to_owned();
    let aps = wifi
        .wireless
        .get_access_points()
        .await
        .map_err(|error| format!("could not list access points: {error}"))?;
    let mut dedup: BTreeMap<String, WifiNetwork> = BTreeMap::new();
    for ap_path in aps {
        let Ok(ap) = access_point_proxy(connection, &ap_path).await else {
            continue;
        };
        let Ok(ssid_bytes) = ap.ssid().await else {
            continue;
        };
        let ssid = access_point_ssid(&ssid_bytes);
        if ssid.is_empty() {
            continue;
        }
        let strength = ap.strength().await.unwrap_or(0);
        let flags = ap.flags().await.unwrap_or(0);
        let wpa_flags = ap.wpa_flags().await.unwrap_or(0);
        let rsn_flags = ap.rsn_flags().await.unwrap_or(0);
        let active = ap_path.as_str() == active_path;
        let candidate = WifiNetwork {
            ssid: ssid.clone(),
            strength,
            secured: access_point_secured(flags, wpa_flags, rsn_flags),
            active,
        };
        match dedup.get(&ssid) {
            Some(existing) if existing.strength >= candidate.strength && !candidate.active => {}
            _ => {
                dedup.insert(ssid, candidate);
            }
        }
    }
    let mut networks: Vec<WifiNetwork> = dedup.into_values().collect();
    networks.sort_by(|a, b| {
        b.strength
            .cmp(&a.strength)
            .then_with(|| a.ssid.to_lowercase().cmp(&b.ssid.to_lowercase()))
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
    let connected_ssid = networks
        .iter()
        .find(|network| network.active)
        .map(|network| network.ssid.clone());
    Ok(NetworkSnapshot {
        available: true,
        enabled,
        connected_ssid,
        networks,
        error: None,
    })
}

pub async fn set_wifi_enabled_on(connection: &Connection, enabled: bool) -> Result<(), String> {
    let manager = NetworkManagerProxy::new(connection)
        .await
        .map_err(|error| format!("NetworkManager unavailable: {error}"))?;
    manager
        .set_wireless_enabled(enabled)
        .await
        .map_err(|error| format!("could not change Wi-Fi state: {error}"))
}

pub async fn request_scan_on(connection: &Connection) -> Result<(), String> {
    let Some(wifi) = find_wifi_device(connection).await? else {
        return Ok(());
    };
    wifi.wireless
        .request_scan(HashMap::new())
        .await
        .map_err(|error| format!("could not request a Wi-Fi scan: {error}"))
}

pub async fn disconnect_on(connection: &Connection) -> Result<(), String> {
    let Some(wifi) = find_wifi_device(connection).await? else {
        return Ok(());
    };
    wifi.device
        .disconnect()
        .await
        .map_err(|error| format!("could not disconnect Wi-Fi: {error}"))
}

pub async fn connect_network_on(
    connection: &Connection,
    ssid: &str,
    password: &str,
    secured: bool,
) -> Result<(), String> {
    if ssid.trim().is_empty() {
        return Err("network SSID is empty".to_owned());
    }
    let settings = connection_settings(ssid, password, secured)?;
    let Some(wifi) = find_wifi_device(connection).await? else {
        return Err("no Wi-Fi device is available".to_owned());
    };
    let aps = wifi
        .wireless
        .get_access_points()
        .await
        .map_err(|error| format!("could not list access points: {error}"))?;
    let mut selected: Option<(u8, OwnedObjectPath)> = None;
    for ap_path in aps {
        let Ok(ap) = access_point_proxy(connection, &ap_path).await else {
            continue;
        };
        let Ok(ssid_bytes) = ap.ssid().await else {
            continue;
        };
        if access_point_ssid(&ssid_bytes) != ssid {
            continue;
        }
        let strength = ap.strength().await.unwrap_or(0);
        if selected.as_ref().is_none_or(|(best, _)| strength > *best) {
            selected = Some((strength, ap_path));
        }
    }
    let Some((_, ap_path)) = selected else {
        return Err(format!("network {ssid:?} was not found"));
    };
    let manager = NetworkManagerProxy::new(connection)
        .await
        .map_err(|error| format!("NetworkManager unavailable: {error}"))?;
    manager
        .add_and_activate_connection(settings, &wifi.device_path, &ap_path)
        .await
        .map_err(|error| format!("could not connect to {ssid}: {error}"))?;
    Ok(())
}

fn unavailable_snapshot(error: String) -> NetworkSnapshot {
    NetworkSnapshot {
        available: false,
        error: Some(error),
        ..Default::default()
    }
}

fn snapshot_with_error(mut snapshot: NetworkSnapshot, error: Option<String>) -> NetworkSnapshot {
    snapshot.error = error;
    snapshot
}

/// Spawns the NetworkManager worker thread with the real system bus.
pub fn spawn_network_service() -> (Sender<NetworkCommand>, UnboundedReceiver<NetworkSnapshot>) {
    spawn_network_service_with_connector(|| {
        zbus::block_on(Connection::system()).map_err(|error| error.to_string())
    })
}

/// Spawns the NetworkManager worker with a custom connection factory (tests
/// can point at a private mock system bus).
pub fn spawn_network_service_with_connector<F>(
    mut connect: F,
) -> (Sender<NetworkCommand>, UnboundedReceiver<NetworkSnapshot>)
where
    F: FnMut() -> Result<Connection, String> + Send + 'static,
{
    let (command_tx, command_rx) = mpsc::channel();
    let (snapshot_tx, snapshot_rx) = futures::channel::mpsc::unbounded();
    let spawn_result = std::thread::Builder::new()
        .name("foxycat-shell-network".to_owned())
        .spawn(move || {
            let mut connection: Option<Connection> = None;
            let mut last: Option<NetworkSnapshot> = None;
            let mut action_error: Option<String> = None;
            let publish = |snapshot: NetworkSnapshot, last: &mut Option<NetworkSnapshot>| {
                let previous_error = last.as_ref().and_then(|existing| existing.error.as_deref());
                if previous_error != snapshot.error.as_deref()
                    && let Some(error) = snapshot.error.as_deref()
                {
                    warn!(%error, "NetworkManager status error");
                }
                if last.as_ref() != Some(&snapshot) {
                    *last = Some(snapshot.clone());
                    let _ = snapshot_tx.unbounded_send(snapshot);
                }
            };
            let get_snapshot = |connect: &mut F,
                                connection: &mut Option<Connection>,
                                action_error: &Option<String>|
             -> NetworkSnapshot {
                if connection.is_none() {
                    match connect() {
                        Ok(conn) => connection.replace(conn),
                        Err(error) => return unavailable_snapshot(error),
                    };
                }
                let Some(conn) = connection.as_ref() else {
                    return unavailable_snapshot("system bus unavailable".to_owned());
                };
                match zbus::block_on(query_snapshot_on(conn)) {
                    Ok(snapshot) => snapshot_with_error(snapshot, action_error.clone()),
                    Err(error) => unavailable_snapshot(error),
                }
            };

            let initial = get_snapshot(&mut connect, &mut connection, &action_error);
            publish(initial, &mut last);
            loop {
                let event = command_rx.recv_timeout(POLL_INTERVAL);
                match event {
                    Ok(command) => {
                        if matches!(command, NetworkCommand::Refresh) {
                            action_error = None;
                            let snapshot =
                                get_snapshot(&mut connect, &mut connection, &action_error);
                            publish(snapshot, &mut last);
                            continue;
                        }
                        let result = if connection.is_none() {
                            match connect() {
                                Ok(conn) => connection.replace(conn),
                                Err(_error) => None,
                            };
                            if connection.is_some() {
                                Ok(())
                            } else {
                                Err("system bus unavailable".to_owned())
                            }
                        } else {
                            Ok(())
                        };
                        let result = result.and_then(|()| {
                            let Some(conn) = connection.as_ref() else {
                                return Err("system bus unavailable".to_owned());
                            };
                            zbus::block_on(async {
                                match command {
                                    NetworkCommand::Refresh => Ok(()),
                                    NetworkCommand::Scan => request_scan_on(conn).await,
                                    NetworkCommand::SetEnabled(enabled) => {
                                        set_wifi_enabled_on(conn, enabled).await
                                    }
                                    NetworkCommand::Connect {
                                        ssid,
                                        password,
                                        secured,
                                    } => connect_network_on(conn, &ssid, &password, secured).await,
                                    NetworkCommand::Disconnect => disconnect_on(conn).await,
                                }
                            })
                        });
                        action_error = result.err();
                        let snapshot = get_snapshot(&mut connect, &mut connection, &action_error);
                        publish(snapshot, &mut last);
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        let snapshot = get_snapshot(&mut connect, &mut connection, &action_error);
                        publish(snapshot, &mut last);
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            if let Some(error) = action_error {
                warn!(%error, "network worker stopped with pending error");
            }
        });
    if let Err(error) = spawn_result {
        warn!(%error, "failed to spawn network worker thread");
    }
    (command_tx, snapshot_rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::OwnedValue;

    fn value_string(value: &Value<'static>) -> String {
        let owned = OwnedValue::try_from(value.clone()).unwrap();
        <&str>::try_from(&owned).unwrap().to_owned()
    }

    /// REQ: FR-SHELL-025 — settings dictionary builds open and WPA-PSK
    /// profiles and rejects empty secured passwords; Debug redacts secrets.
    #[test]
    fn connection_settings_and_secret_redaction() {
        let open = connection_settings("Cafe", "", false).unwrap();
        assert!(!open.contains_key("802-11-wireless-security"));
        assert_eq!(value_string(&open["connection"]["type"]), "802-11-wireless");
        let wireless = &open["802-11-wireless"];
        let owned = OwnedValue::try_from(wireless["ssid"].clone()).unwrap();
        assert_eq!(Vec::<u8>::try_from(owned).unwrap(), b"Cafe".to_vec());
        let secured = connection_settings("Home", "s3cret", true).unwrap();
        let security = &secured["802-11-wireless-security"];
        assert_eq!(value_string(&security["key-mgmt"]), "wpa-psk");
        assert_eq!(value_string(&security["psk"]), "s3cret");
        assert!(connection_settings("Home", "", true).is_err());

        let command = NetworkCommand::Connect {
            ssid: "Home".to_owned(),
            password: "top-secret".to_owned(),
            secured: true,
        };
        let debug = format!("{command:?}");
        assert!(!debug.contains("top-secret"), "{debug}");
        assert!(debug.contains("***"), "{debug}");
    }

    /// REQ: FR-SHELL-025 — secured detection covers privacy/wpa/rsn flags.
    #[test]
    fn access_point_security_flags() {
        assert!(!access_point_secured(0, 0, 0));
        assert!(access_point_secured(1, 0, 0));
        assert!(access_point_secured(0, 0x4, 0));
        assert!(access_point_secured(0, 0, 0x4));
        assert_eq!(access_point_ssid(b"Home"), "Home");
        assert_eq!(access_point_ssid(&[0xff, b'x']), "\u{fffd}x");
    }
}
