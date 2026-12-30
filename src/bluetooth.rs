//! Bluetooth status, adapter/device control, and pairing agent over BlueZ
//! D-Bus (`SPEC-SHELL-001` FR-SHELL-026).
//!
//! The worker thread polls `org.bluez` via the D-Bus ObjectManager, registers
//! a `KeyboardDisplay` Agent1 implementation, and handles adapter power,
//! discovery, pairing/connect/disconnect commands. Agent prompts are sent to
//! the UI and resolved through a shared `AgentBroker` so the pending BlueZ
//! method call completes without blocking the iced runtime.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use foxycat_ui::iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use foxycat_ui::iced::futures::channel::oneshot;
use tracing::warn;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, interface};

const BLUEZ_SERVICE: &str = "org.bluez";
const BLUEZ_ROOT: &str = "/";
const OBJECT_MANAGER_INTERFACE: &str = "org.freedesktop.DBus.ObjectManager";
const ADAPTER_INTERFACE: &str = "org.bluez.Adapter1";
const DEVICE_INTERFACE: &str = "org.bluez.Device1";
const AGENT_MANAGER_INTERFACE: &str = "org.bluez.AgentManager1";
const AGENT_PATH: &str = "/org/foxycat/shell/agent";
const POLL_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BluetoothDevice {
    pub path: String,
    pub name: String,
    pub address: String,
    pub paired: bool,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BluetoothSnapshot {
    pub available: bool,
    pub adapter_path: Option<String>,
    pub adapter_name: String,
    pub address: String,
    pub powered: bool,
    pub discovering: bool,
    pub devices: Vec<BluetoothDevice>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BluetoothCommand {
    Refresh,
    SetPowered(bool),
    SetDiscovering(bool),
    Pair(String),
    Connect(String),
    Disconnect(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentPromptKind {
    Confirm { passkey: Option<u32>, service: bool },
    Passkey,
    PinCode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BluetoothPrompt {
    pub id: u64,
    pub device: String,
    pub kind: AgentPromptKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentReply {
    Confirm(bool),
    Passkey(Option<u32>),
    PinCode(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BluetoothNoticeKind {
    Passkey(u32),
    PinCode(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BluetoothEvent {
    Snapshot(BluetoothSnapshot),
    Prompt(BluetoothPrompt),
    Notice(BluetoothNoticeKind),
    PromptCancelled,
}

/// Shared broker resolving pending agent prompts from the UI thread.
#[derive(Clone, Default)]
pub struct AgentBroker {
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<AgentReply>>>>,
    next_id: Arc<AtomicU64>,
}

impl AgentBroker {
    fn register(&self) -> (u64, oneshot::Receiver<AgentReply>) {
        let (tx, rx) = oneshot::channel();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).max(1);
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, tx);
        (id, rx)
    }

    /// Resolves the prompt with `id`. Returns false when the prompt is stale.
    pub fn resolve(&self, id: u64, reply: AgentReply) -> bool {
        let sender = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        match sender {
            Some(sender) => sender.send(reply).is_ok(),
            None => false,
        }
    }

    fn clear(&self) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

struct BlueZAgent {
    broker: AgentBroker,
    events: UnboundedSender<BluetoothEvent>,
    device_names: Arc<Mutex<HashMap<String, String>>>,
}

impl BlueZAgent {
    fn device_label(&self, device: &OwnedObjectPath) -> String {
        let path = device.as_str();
        self.device_names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(path)
            .cloned()
            .unwrap_or_else(|| path.to_owned())
    }

    fn reject() -> zbus::fdo::Error {
        zbus::fdo::Error::Failed("pairing rejected by user".to_owned())
    }

    async fn prompt(&self, device: &OwnedObjectPath, kind: AgentPromptKind) -> Option<AgentReply> {
        let (id, rx) = self.broker.register();
        let prompt = BluetoothPrompt {
            id,
            device: self.device_label(device),
            kind,
        };
        let _ = self.events.unbounded_send(BluetoothEvent::Prompt(prompt));
        rx.await.ok()
    }
}

#[interface(name = "org.bluez.Agent1")]
impl BlueZAgent {
    #[zbus(name = "Release")]
    async fn release(&self) -> zbus::fdo::Result<()> {
        Ok(())
    }

    #[zbus(name = "RequestPinCode")]
    async fn request_pin_code(&self, device: OwnedObjectPath) -> zbus::fdo::Result<String> {
        match self.prompt(&device, AgentPromptKind::PinCode).await {
            Some(AgentReply::PinCode(Some(code))) if !code.is_empty() => Ok(code),
            _ => Err(Self::reject()),
        }
    }

    #[zbus(name = "DisplayPinCode")]
    async fn display_pin_code(
        &self,
        _device: OwnedObjectPath,
        pincode: String,
    ) -> zbus::fdo::Result<()> {
        let _ = self
            .events
            .unbounded_send(BluetoothEvent::Notice(BluetoothNoticeKind::PinCode(
                pincode,
            )));
        Ok(())
    }

    #[zbus(name = "RequestPasskey")]
    async fn request_passkey(&self, device: OwnedObjectPath) -> zbus::fdo::Result<u32> {
        match self.prompt(&device, AgentPromptKind::Passkey).await {
            Some(AgentReply::Passkey(Some(passkey))) => Ok(passkey),
            _ => Err(Self::reject()),
        }
    }

    #[zbus(name = "DisplayPasskey")]
    async fn display_passkey(
        &self,
        _device: OwnedObjectPath,
        passkey: u32,
        _entered: u16,
    ) -> zbus::fdo::Result<()> {
        let _ = self
            .events
            .unbounded_send(BluetoothEvent::Notice(BluetoothNoticeKind::Passkey(
                passkey,
            )));
        Ok(())
    }

    #[zbus(name = "RequestConfirmation")]
    async fn request_confirmation(
        &self,
        device: OwnedObjectPath,
        passkey: u32,
    ) -> zbus::fdo::Result<()> {
        match self
            .prompt(
                &device,
                AgentPromptKind::Confirm {
                    passkey: Some(passkey),
                    service: false,
                },
            )
            .await
        {
            Some(AgentReply::Confirm(true)) => Ok(()),
            _ => Err(Self::reject()),
        }
    }

    #[zbus(name = "RequestAuthorization")]
    async fn request_authorization(&self, device: OwnedObjectPath) -> zbus::fdo::Result<()> {
        match self
            .prompt(
                &device,
                AgentPromptKind::Confirm {
                    passkey: None,
                    service: false,
                },
            )
            .await
        {
            Some(AgentReply::Confirm(true)) => Ok(()),
            _ => Err(Self::reject()),
        }
    }

    #[zbus(name = "AuthorizeService")]
    async fn authorize_service(
        &self,
        device: OwnedObjectPath,
        _uuid: String,
    ) -> zbus::fdo::Result<()> {
        match self
            .prompt(
                &device,
                AgentPromptKind::Confirm {
                    passkey: None,
                    service: true,
                },
            )
            .await
        {
            Some(AgentReply::Confirm(true)) => Ok(()),
            _ => Err(Self::reject()),
        }
    }

    #[zbus(name = "Cancel")]
    async fn cancel(&self) -> zbus::fdo::Result<()> {
        self.broker.clear();
        let _ = self.events.unbounded_send(BluetoothEvent::PromptCancelled);
        Ok(())
    }
}

fn prop_bool(props: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    props.get(key).and_then(|value| bool::try_from(value).ok())
}

fn prop_string(props: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    props
        .get(key)
        .and_then(|value| <&str>::try_from(value).ok())
        .map(str::to_owned)
}

/// Parses BlueZ `GetManagedObjects` output into the adapter/device snapshot.
pub fn parse_managed_objects(
    objects: &HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>,
) -> BluetoothSnapshot {
    let mut adapters: Vec<(String, HashMap<String, OwnedValue>)> = Vec::new();
    let mut devices_raw: Vec<(String, HashMap<String, OwnedValue>)> = Vec::new();
    for (path, interfaces) in objects {
        if let Some(props) = interfaces.get(ADAPTER_INTERFACE) {
            adapters.push((path.as_str().to_owned(), props.clone()));
        }
        if let Some(props) = interfaces.get(DEVICE_INTERFACE) {
            devices_raw.push((path.as_str().to_owned(), props.clone()));
        }
    }
    adapters.sort_by(|a, b| a.0.cmp(&b.0));
    let Some((adapter_path, adapter_props)) = adapters.into_iter().next() else {
        return BluetoothSnapshot {
            available: true,
            ..Default::default()
        };
    };
    let adapter_name = prop_string(&adapter_props, "Alias")
        .or_else(|| prop_string(&adapter_props, "Name"))
        .unwrap_or_default();
    let address = prop_string(&adapter_props, "Address").unwrap_or_default();
    let powered = prop_bool(&adapter_props, "Powered").unwrap_or(false);
    let discovering = prop_bool(&adapter_props, "Discovering").unwrap_or(false);
    let mut devices = Vec::new();
    for (path, props) in devices_raw {
        let device_adapter = prop_string(&props, "Adapter");
        if let Some(device_adapter) = device_adapter.as_deref()
            && device_adapter != adapter_path
        {
            continue;
        }
        let address = prop_string(&props, "Address").unwrap_or_default();
        let name = prop_string(&props, "Alias")
            .filter(|name| !name.trim().is_empty())
            .or_else(|| prop_string(&props, "Name").filter(|name| !name.trim().is_empty()))
            .unwrap_or_else(|| address.clone());
        devices.push(BluetoothDevice {
            path,
            name,
            address,
            paired: prop_bool(&props, "Paired").unwrap_or(false),
            connected: prop_bool(&props, "Connected").unwrap_or(false),
        });
    }
    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.paired.cmp(&a.paired))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.address.cmp(&b.address))
    });
    BluetoothSnapshot {
        available: true,
        adapter_path: Some(adapter_path),
        adapter_name,
        address,
        powered,
        discovering,
        devices,
        error: None,
    }
}

async fn query_snapshot_on(connection: &Connection) -> Result<BluetoothSnapshot, String> {
    let reply = connection
        .call_method(
            Some(BLUEZ_SERVICE),
            BLUEZ_ROOT,
            Some(OBJECT_MANAGER_INTERFACE),
            "GetManagedObjects",
            &(),
        )
        .await
        .map_err(|error| format!("BlueZ unavailable: {error}"))?;
    let objects: HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>> = reply
        .body()
        .deserialize()
        .map_err(|error| format!("invalid BlueZ object manager reply: {error}"))?;
    Ok(parse_managed_objects(&objects))
}

fn object_path(path: &str) -> Result<OwnedObjectPath, String> {
    OwnedObjectPath::try_from(path.to_owned()).map_err(|error| error.to_string())
}

async fn adapter_call(
    connection: &Connection,
    adapter_path: &str,
    method: &str,
) -> Result<(), String> {
    let path = object_path(adapter_path)?;
    let reply = connection
        .call_method(
            Some(BLUEZ_SERVICE),
            path.as_str(),
            Some(ADAPTER_INTERFACE),
            method,
            &(),
        )
        .await
        .map_err(|error| format!("BlueZ {method} failed: {error}"))?;
    reply
        .body()
        .deserialize::<()>()
        .map_err(|error| error.to_string())
}

async fn set_adapter_powered(
    connection: &Connection,
    adapter_path: &str,
    powered: bool,
) -> Result<(), String> {
    let path = object_path(adapter_path)?;
    let reply = connection
        .call_method(
            Some(BLUEZ_SERVICE),
            path.as_str(),
            Some("org.freedesktop.DBus.Properties"),
            "Set",
            &(ADAPTER_INTERFACE, "Powered", Value::from(powered)),
        )
        .await
        .map_err(|error| format!("BlueZ power toggle failed: {error}"))?;
    reply
        .body()
        .deserialize::<()>()
        .map_err(|error| error.to_string())
}

async fn set_discovering(
    connection: &Connection,
    adapter_path: &str,
    discovering: bool,
) -> Result<(), String> {
    adapter_call(
        connection,
        adapter_path,
        if discovering {
            "StartDiscovery"
        } else {
            "StopDiscovery"
        },
    )
    .await
}

async fn device_call(
    connection: &Connection,
    device_path: &str,
    method: &str,
) -> Result<(), String> {
    let path = object_path(device_path)?;
    let reply = connection
        .call_method(
            Some(BLUEZ_SERVICE),
            path.as_str(),
            Some(DEVICE_INTERFACE),
            method,
            &(),
        )
        .await
        .map_err(|error| format!("BlueZ {method} failed: {error}"))?;
    reply
        .body()
        .deserialize::<()>()
        .map_err(|error| error.to_string())
}

async fn export_agent(
    connection: &Connection,
    broker: &AgentBroker,
    events: &UnboundedSender<BluetoothEvent>,
    device_names: &Arc<Mutex<HashMap<String, String>>>,
) -> Result<(), String> {
    connection
        .object_server()
        .at(
            AGENT_PATH,
            BlueZAgent {
                broker: broker.clone(),
                events: events.clone(),
                device_names: device_names.clone(),
            },
        )
        .await
        .map_err(|error| format!("failed to export pairing agent: {error}"))?;
    Ok(())
}

async fn register_bluez_agent(connection: &Connection) -> Result<(), String> {
    let agent_path = object_path(AGENT_PATH)?;
    let agent_path_ref = ObjectPath::try_from(AGENT_PATH).map_err(|error| error.to_string())?;
    let reply = connection
        .call_method(
            Some(BLUEZ_SERVICE),
            "/org/bluez",
            Some(AGENT_MANAGER_INTERFACE),
            "RegisterAgent",
            &(agent_path_ref, "KeyboardDisplay"),
        )
        .await
        .map_err(|error| format!("failed to register BlueZ agent: {error}"))?;
    reply
        .body()
        .deserialize::<()>()
        .map_err(|error| error.to_string())?;
    let reply = connection
        .call_method(
            Some(BLUEZ_SERVICE),
            "/org/bluez",
            Some(AGENT_MANAGER_INTERFACE),
            "RequestDefaultAgent",
            &(agent_path),
        )
        .await
        .map_err(|error| format!("failed to request default BlueZ agent: {error}"))?;
    reply
        .body()
        .deserialize::<()>()
        .map_err(|error| error.to_string())
}

fn update_device_names(store: &Arc<Mutex<HashMap<String, String>>>, snapshot: &BluetoothSnapshot) {
    let mut names = store.lock().unwrap_or_else(PoisonError::into_inner);
    names.clear();
    for device in &snapshot.devices {
        let label = if device.address.is_empty() {
            device.name.clone()
        } else if device.name == device.address {
            device.address.clone()
        } else {
            format!("{} ({})", device.name, device.address)
        };
        names.insert(device.path.clone(), label);
    }
}

/// Spawns the BlueZ worker thread with the real system bus.
pub fn spawn_bluetooth_service() -> (
    Sender<BluetoothCommand>,
    UnboundedReceiver<BluetoothEvent>,
    AgentBroker,
) {
    spawn_bluetooth_service_with_connector(|| {
        zbus::block_on(Connection::system()).map_err(|error| error.to_string())
    })
}

/// Spawns the BlueZ worker thread with a custom connection factory.
pub fn spawn_bluetooth_service_with_connector<F>(
    mut connect: F,
) -> (
    Sender<BluetoothCommand>,
    UnboundedReceiver<BluetoothEvent>,
    AgentBroker,
)
where
    F: FnMut() -> Result<Connection, String> + Send + 'static,
{
    let (command_tx, command_rx) = mpsc::channel();
    let (event_tx, event_rx) = futures::channel::mpsc::unbounded();
    let broker = AgentBroker::default();
    let worker_broker = broker.clone();
    let device_names = Arc::new(Mutex::new(HashMap::new()));
    let worker_names = device_names.clone();
    let event_tx_for_agent = event_tx.clone();
    let spawn_result = std::thread::Builder::new()
        .name("foxycat-shell-bluetooth".to_owned())
        .spawn(move || {
            let mut connection: Option<Connection> = None;
            let mut agent_exported = false;
            let mut agent_registered = false;
            let mut agent_attempted = false;
            let mut last_snapshot: Option<BluetoothSnapshot> = None;
            let mut action_error: Option<String> = None;
            let refresh =
                |connect: &mut F,
                 connection: &mut Option<Connection>,
                 agent_exported: &mut bool,
                 agent_registered: &mut bool,
                 agent_attempted: &mut bool,
                 action_error: &Option<String>,
                 last_snapshot: &mut Option<BluetoothSnapshot>| {
                    if connection.is_none() {
                        match connect() {
                            Ok(conn) => {
                                *connection = Some(conn);
                                *agent_exported = false;
                                *agent_registered = false;
                                *agent_attempted = false;
                            }
                            Err(error) => {
                                let snapshot = BluetoothSnapshot {
                                    available: false,
                                    error: Some(error),
                                    ..Default::default()
                                };
                                if last_snapshot.as_ref() != Some(&snapshot) {
                                    if let Some(error) = snapshot.error.as_deref() {
                                        warn!(%error, "Bluetooth connection error");
                                    }
                                    *last_snapshot = Some(snapshot.clone());
                                    let _ =
                                        event_tx.unbounded_send(BluetoothEvent::Snapshot(snapshot));
                                }
                                return;
                            }
                        }
                    }
                    if !*agent_exported && let Some(conn) = connection.as_ref() {
                        match zbus::block_on(export_agent(
                            conn,
                            &worker_broker,
                            &event_tx_for_agent,
                            &worker_names,
                        )) {
                            Ok(()) => *agent_exported = true,
                            Err(error) => {
                                warn!(%error, "could not export BlueZ pairing agent");
                                *agent_attempted = true;
                            }
                        }
                    }
                    if *agent_exported
                        && !*agent_registered
                        && !*agent_attempted
                        && let Some(conn) = connection.as_ref()
                    {
                        *agent_attempted = true;
                        match zbus::block_on(register_bluez_agent(conn)) {
                            Ok(()) => *agent_registered = true,
                            Err(error) => {
                                warn!(%error, "could not register BlueZ pairing agent");
                            }
                        }
                    }
                    let Some(conn) = connection.as_ref() else {
                        return;
                    };
                    let snapshot = match zbus::block_on(query_snapshot_on(conn)) {
                        // debug
                        Ok(mut snapshot) => {
                            update_device_names(&worker_names, &snapshot);
                            snapshot.error = action_error.clone();
                            snapshot
                        }
                        Err(error) => BluetoothSnapshot {
                            available: false,
                            error: Some(error),
                            ..Default::default()
                        },
                    };
                    if last_snapshot
                        .as_ref()
                        .and_then(|existing| existing.error.as_deref())
                        != snapshot.error.as_deref()
                        && let Some(error) = snapshot.error.as_deref()
                    {
                        warn!(%error, "Bluetooth status error");
                    }
                    if last_snapshot.as_ref() != Some(&snapshot) {
                        *last_snapshot = Some(snapshot.clone());
                        let _ = event_tx.unbounded_send(BluetoothEvent::Snapshot(snapshot));
                    }
                };

            refresh(
                &mut connect,
                &mut connection,
                &mut agent_exported,
                &mut agent_registered,
                &mut agent_attempted,
                &action_error,
                &mut last_snapshot,
            );
            loop {
                let event = command_rx.recv_timeout(POLL_INTERVAL);
                match event {
                    Ok(command) => {
                        if matches!(command, BluetoothCommand::Refresh) {
                            action_error = None;
                            refresh(
                                &mut connect,
                                &mut connection,
                                &mut agent_exported,
                                &mut agent_registered,
                                &mut agent_attempted,
                                &action_error,
                                &mut last_snapshot,
                            );
                            continue;
                        }
                        let ready = if connection.is_none() {
                            match connect() {
                                Ok(conn) => {
                                    connection = Some(conn);
                                    agent_exported = false;
                                    agent_registered = false;
                                    agent_attempted = false;
                                    Ok(())
                                }
                                Err(error) => Err(error),
                            }
                        } else {
                            Ok(())
                        };
                        if ready.is_ok()
                            && let Some(conn) = connection.as_ref()
                        {
                            if !agent_exported {
                                match zbus::block_on(export_agent(
                                    conn,
                                    &worker_broker,
                                    &event_tx_for_agent,
                                    &worker_names,
                                )) {
                                    Ok(()) => agent_exported = true,
                                    Err(error) => {
                                        warn!(%error, "could not export BlueZ pairing agent");
                                    }
                                }
                            }
                            if agent_exported && !agent_registered {
                                match zbus::block_on(register_bluez_agent(conn)) {
                                    Ok(()) => agent_registered = true,
                                    Err(error) => {
                                        warn!(%error, "could not register BlueZ pairing agent");
                                    }
                                }
                            }
                        }
                        let result = ready.and_then(|()| {
                            let conn = connection
                                .as_ref()
                                .ok_or_else(|| "system bus unavailable".to_owned())?;
                            zbus::block_on(async {
                                let snapshot = query_snapshot_on(conn).await?;
                                let Some(adapter_path) = snapshot.adapter_path.clone() else {
                                    return Err("no Bluetooth adapter is available".to_owned());
                                };
                                match command {
                                    BluetoothCommand::Refresh => Ok(()),
                                    BluetoothCommand::SetPowered(powered) => {
                                        set_adapter_powered(conn, &adapter_path, powered).await
                                    }
                                    BluetoothCommand::SetDiscovering(discovering) => {
                                        set_discovering(conn, &adapter_path, discovering).await
                                    }
                                    BluetoothCommand::Pair(path) => {
                                        device_call(conn, &path, "Pair").await?;
                                        device_call(conn, &path, "Connect").await
                                    }
                                    BluetoothCommand::Connect(path) => {
                                        device_call(conn, &path, "Connect").await
                                    }
                                    BluetoothCommand::Disconnect(path) => {
                                        device_call(conn, &path, "Disconnect").await
                                    }
                                }
                            })
                        });
                        action_error = result.err();
                        refresh(
                            &mut connect,
                            &mut connection,
                            &mut agent_exported,
                            &mut agent_registered,
                            &mut agent_attempted,
                            &action_error,
                            &mut last_snapshot,
                        );
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        refresh(
                            &mut connect,
                            &mut connection,
                            &mut agent_exported,
                            &mut agent_registered,
                            &mut agent_attempted,
                            &action_error,
                            &mut last_snapshot,
                        );
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        });
    if let Err(error) = spawn_result {
        warn!(%error, "failed to spawn Bluetooth worker thread");
    }
    (command_tx, event_rx, broker)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(value: &str) -> OwnedValue {
        OwnedValue::try_from(Value::from(value.to_owned())).unwrap()
    }

    fn bool_value(value: bool) -> OwnedValue {
        OwnedValue::try_from(Value::from(value)).unwrap()
    }

    fn object(
        interfaces: &[(&str, HashMap<String, OwnedValue>)],
    ) -> HashMap<String, HashMap<String, OwnedValue>> {
        interfaces
            .iter()
            .map(|(name, props)| ((*name).to_owned(), props.clone()))
            .collect()
    }

    /// REQ: FR-SHELL-026 — ObjectManager parsing selects adapter, filters
    /// foreign adapters, and orders connected/paired/name.
    #[test]
    fn parses_bluez_snapshot() {
        let mut objects: HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>> =
            HashMap::new();
        let mut adapter = HashMap::new();
        adapter.insert("Name".to_owned(), value("miku"));
        adapter.insert("Alias".to_owned(), value("miku-alias"));
        adapter.insert("Address".to_owned(), value("AA:BB:CC:DD:EE:FF"));
        adapter.insert("Powered".to_owned(), bool_value(true));
        adapter.insert("Discovering".to_owned(), bool_value(false));
        objects.insert(
            OwnedObjectPath::try_from("/org/bluez/hci0").unwrap(),
            object(&[(ADAPTER_INTERFACE, adapter.clone())]),
        );
        let make_device = |name: &str, address: &str, paired: bool, connected: bool| {
            let mut props = HashMap::new();
            props.insert("Name".to_owned(), value(name));
            props.insert("Address".to_owned(), value(address));
            props.insert("Adapter".to_owned(), value("/org/bluez/hci0"));
            props.insert("Paired".to_owned(), bool_value(paired));
            props.insert("Connected".to_owned(), bool_value(connected));
            object(&[(DEVICE_INTERFACE, props)])
        };
        objects.insert(
            OwnedObjectPath::try_from("/org/bluez/hci0/dev_1").unwrap(),
            make_device("Keyboard", "11:11:11:11:11:11", true, true),
        );
        objects.insert(
            OwnedObjectPath::try_from("/org/bluez/hci0/dev_2").unwrap(),
            make_device("Headset", "22:22:22:22:22:22", true, false),
        );
        objects.insert(
            OwnedObjectPath::try_from("/org/bluez/hci0/dev_3").unwrap(),
            make_device("Zebra", "33:33:33:33:33:33", false, false),
        );
        objects.insert(
            OwnedObjectPath::try_from("/org/bluez/hci0/dev_4").unwrap(),
            make_device("Alpha", "44:44:44:44:44:44", false, false),
        );
        let mut other_props = HashMap::new();
        other_props.insert("Name".to_owned(), value("Other"));
        other_props.insert("Address".to_owned(), value("55:55:55:55:55:55"));
        other_props.insert("Adapter".to_owned(), value("/org/bluez/hci1"));
        objects.insert(
            OwnedObjectPath::try_from("/org/bluez/hci1/dev_9").unwrap(),
            object(&[(DEVICE_INTERFACE, other_props)]),
        );

        let snapshot = parse_managed_objects(&objects);
        assert!(snapshot.available);
        assert_eq!(snapshot.adapter_path.as_deref(), Some("/org/bluez/hci0"));
        assert_eq!(snapshot.adapter_name, "miku-alias");
        assert_eq!(snapshot.address, "AA:BB:CC:DD:EE:FF");
        assert!(snapshot.powered);
        let names: Vec<&str> = snapshot
            .devices
            .iter()
            .map(|device| device.name.as_str())
            .collect();
        assert_eq!(names, vec!["Keyboard", "Headset", "Alpha", "Zebra"]);

        let empty = HashMap::new();
        let snapshot = parse_managed_objects(&empty);
        assert!(snapshot.available);
        assert!(snapshot.adapter_path.is_none());
    }

    /// REQ: FR-SHELL-026 — Agent1 prompts emit UI events, resolve through the
    /// broker, accept/return passkey and PIN, display codes, and reject on
    /// cancel/failure.
    #[test]
    fn blues_agent_prompt_flow() {
        let broker = AgentBroker::default();
        let (event_tx, mut event_rx) = futures::channel::mpsc::unbounded();
        let names = Arc::new(Mutex::new(HashMap::from([(
            "/org/bluez/hci0/dev_1".to_owned(),
            "Keyboard (11:11:11:11:11:11)".to_owned(),
        )])));
        let agent = BlueZAgent {
            broker: broker.clone(),
            events: event_tx,
            device_names: names,
        };
        let device = OwnedObjectPath::try_from("/org/bluez/hci0/dev_1".to_owned()).unwrap();

        let wait_prompt = |rx: &mut UnboundedReceiver<BluetoothEvent>| {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                match rx.try_recv() {
                    Ok(BluetoothEvent::Prompt(prompt)) => return prompt,
                    Ok(_) => continue,
                    Err(futures::channel::mpsc::TryRecvError::Empty) => {
                        assert!(std::time::Instant::now() < deadline, "prompt timeout");
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(futures::channel::mpsc::TryRecvError::Closed) => panic!("closed"),
                }
            }
        };

        // RequestConfirmation: accept.
        {
            let broker = broker.clone();
            let agent = BlueZAgent {
                broker: broker.clone(),
                events: agent.events.clone(),
                device_names: agent.device_names.clone(),
            };
            let device = device.clone();
            let handle = std::thread::spawn(move || {
                zbus::block_on(agent.request_confirmation(device, 123456))
            });
            let prompt = wait_prompt(&mut event_rx);
            assert_eq!(prompt.device, "Keyboard (11:11:11:11:11:11)");
            assert_eq!(
                prompt.kind,
                AgentPromptKind::Confirm {
                    passkey: Some(123456),
                    service: false
                }
            );
            assert!(broker.resolve(prompt.id, AgentReply::Confirm(true)));
            assert!(handle.join().unwrap().is_ok());
        }

        // RequestPasskey: return numeric passkey, and reject on None.
        {
            let events = agent.events.clone();
            let names = agent.device_names.clone();
            let agent_for_call = BlueZAgent {
                broker: broker.clone(),
                events: events.clone(),
                device_names: names.clone(),
            };
            let device_for_call = device.clone();
            let handle = std::thread::spawn(move || {
                zbus::block_on(agent_for_call.request_passkey(device_for_call))
            });
            let prompt = wait_prompt(&mut event_rx);
            assert_eq!(prompt.kind, AgentPromptKind::Passkey);
            assert!(broker.resolve(prompt.id, AgentReply::Passkey(Some(654321))));
            assert_eq!(handle.join().unwrap().unwrap(), 654321);

            let agent_for_call = BlueZAgent {
                broker: broker.clone(),
                events,
                device_names: names,
            };
            let device_for_call = device.clone();
            let handle = std::thread::spawn(move || {
                zbus::block_on(agent_for_call.request_passkey(device_for_call))
            });
            let prompt = wait_prompt(&mut event_rx);
            assert!(broker.resolve(prompt.id, AgentReply::Passkey(None)));
            assert!(handle.join().unwrap().is_err());
        }

        // RequestPinCode: return pin string.
        {
            let agent = BlueZAgent {
                broker: broker.clone(),
                events: agent.events.clone(),
                device_names: agent.device_names.clone(),
            };
            let device = device.clone();
            let handle = std::thread::spawn(move || zbus::block_on(agent.request_pin_code(device)));
            let prompt = wait_prompt(&mut event_rx);
            assert_eq!(prompt.kind, AgentPromptKind::PinCode);
            assert!(broker.resolve(prompt.id, AgentReply::PinCode(Some("0000".to_owned()))));
            assert_eq!(handle.join().unwrap().unwrap(), "0000");
        }

        // DisplayPasskey emits non-blocking notice; Cancel clears pending.
        zbus::block_on(agent.display_passkey(device.clone(), 42, 0)).unwrap();
        match event_rx.try_recv() {
            Ok(BluetoothEvent::Notice(BluetoothNoticeKind::Passkey(42))) => {}
            other => panic!("unexpected notice: {other:?}"),
        }
        zbus::block_on(async {
            agent.cancel().await.unwrap();
        });
        match event_rx.try_recv() {
            Ok(BluetoothEvent::PromptCancelled) => {}
            other => panic!("unexpected cancel event: {other:?}"),
        }
    }

    /// REQ: FR-SHELL-026 — broker resolves only live prompts and clears on
    /// cancel.
    #[test]
    fn agent_broker_prompt_lifecycle() {
        let broker = AgentBroker::default();
        let (id, rx) = broker.register();
        assert!(broker.resolve(id, AgentReply::Confirm(true)));
        let reply = futures::executor::block_on(rx).expect("reply");
        assert_eq!(reply, AgentReply::Confirm(true));
        assert!(!broker.resolve(id, AgentReply::Confirm(false)));
        let (other_id, other_rx) = broker.register();
        broker.clear();
        assert!(futures::executor::block_on(other_rx).is_err());
        assert!(!broker.resolve(other_id, AgentReply::Confirm(true)));
        let _ = (BLUEZ_SERVICE, AGENT_PATH);
    }
}
