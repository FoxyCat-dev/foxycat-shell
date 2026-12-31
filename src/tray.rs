//! StatusNotifierWatcher host and StatusNotifierItem panel model
//! (`SPEC-SHELL-001` FR-SHELL-030).
//!
//! The watcher owns `org.kde.StatusNotifierWatcher` and records item
//! registrations; a worker thread queries item properties over a blocking
//! D-Bus connection, decodes `IconPixmap` ARGB32 network-order data into RGBA,
//! reacts to item signals and `NameOwnerChanged`, and publishes snapshots to
//! the shell UI. UI click/scroll commands are dispatched back to the owning
//! item asynchronously from the worker thread.

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use tracing::{debug, info, warn};
use zbus::blocking::{Connection, MessageIterator, Proxy as BlockingProxy};
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{Dict, OwnedObjectPath, Structure, Value};
use zbus::{MatchRule, message};

pub const WATCHER_SERVICE: &str = "org.kde.StatusNotifierWatcher";
pub const WATCHER_PATH: &str = "/StatusNotifierWatcher";
pub const WATCHER_INTERFACE: &str = "org.kde.StatusNotifierWatcher";
pub const ITEM_INTERFACE: &str = "org.kde.StatusNotifierItem";
pub const ITEM_PATH: &str = "/StatusNotifierItem";
pub const DBUSMENU_INTERFACE: &str = "com.canonical.dbusmenu";
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const TARGET_ICON_SIZE: u32 = 22;
const MAX_PIXMAP_DIMENSION: u32 = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayRegistration {
    pub identifier: String,
    pub service: String,
    pub object_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayPixmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayItem {
    pub key: String,
    pub id: String,
    pub title: String,
    pub status: String,
    pub icon_name: Option<String>,
    pub icon_theme_path: Option<String>,
    pub icon_pixmap: Option<TrayPixmap>,
    pub attention_icon_name: Option<String>,
    pub attention_icon_pixmap: Option<TrayPixmap>,
    pub item_is_menu: bool,
    pub menu: Option<String>,
}

impl TrayItem {
    pub fn needs_attention(&self) -> bool {
        self.status.eq_ignore_ascii_case("NeedsAttention")
    }

    pub fn preferred_icon_name(&self) -> Option<&str> {
        if self.needs_attention()
            && let Some(name) = self.attention_icon_name.as_deref()
        {
            return Some(name);
        }
        self.icon_name.as_deref()
    }

    pub fn preferred_pixmap(&self) -> Option<&TrayPixmap> {
        if self.needs_attention()
            && let Some(pixmap) = self.attention_icon_pixmap.as_ref()
        {
            return Some(pixmap);
        }
        self.icon_pixmap.as_ref()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenuItem {
    pub id: i32,
    pub label: String,
    pub item_type: String,
    pub enabled: bool,
    pub visible: bool,
    pub toggle_type: Option<String>,
    pub toggle_state: Option<i32>,
    pub children: Vec<TrayMenuItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayContextMenu {
    pub key: String,
    pub service: String,
    pub object_path: String,
    pub items: Vec<TrayMenuItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayMenuEvent {
    Open(TrayContextMenu),
    Close,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayCommand {
    Activate(String),
    SecondaryActivate(String),
    ContextMenu(String),
    MenuEvent {
        key: String,
        menu_path: String,
        item_id: i32,
    },
    Scroll {
        key: String,
        delta: i32,
    },
}

pub enum TrayEvent {
    Refresh,
    OwnerChanged { name: String, gone: bool },
    Command(TrayCommand),
}

#[derive(Clone)]
pub struct TrayHandle {
    events: Sender<TrayEvent>,
}

impl TrayHandle {
    pub fn dispatch(&self, command: TrayCommand) {
        let _ = self.events.send(TrayEvent::Command(command));
    }

    #[cfg(test)]
    pub(crate) fn inert() -> Self {
        let (events, _receiver) = mpsc::channel();
        Self { events }
    }
}

struct StatusNotifierWatcherInterface {
    shared: Arc<Mutex<Vec<TrayRegistration>>>,
    events: Sender<TrayEvent>,
}

impl StatusNotifierWatcherInterface {
    fn lock_registrations(&self) -> std::sync::MutexGuard<'_, Vec<TrayRegistration>> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl StatusNotifierWatcherInterface {
    #[zbus(name = "RegisterStatusNotifierItem")]
    async fn register_status_notifier_item(
        &self,
        service: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = header
            .sender()
            .map(ToString::to_string)
            .ok_or_else(|| zbus::fdo::Error::Failed("missing D-Bus sender".to_owned()))?;
        let service = service.trim().to_owned();
        if service.is_empty() {
            return Err(zbus::fdo::Error::InvalidArgs(
                "empty StatusNotifierItem service".to_owned(),
            ));
        }
        let (destination, object_path, identifier) = if service.starts_with('/') {
            (
                sender.clone(),
                service.clone(),
                format!("{sender}{service}"),
            )
        } else {
            (service.clone(), ITEM_PATH.to_owned(), service.clone())
        };
        let added = {
            let mut registrations = self.lock_registrations();
            if registrations
                .iter()
                .any(|existing| existing.identifier == identifier)
            {
                false
            } else {
                registrations.push(TrayRegistration {
                    identifier: identifier.clone(),
                    service: destination,
                    object_path,
                });
                true
            }
        };
        let _ = self.events.send(TrayEvent::Refresh);
        if added
            && let Err(error) = Self::status_notifier_item_registered(emitter, &identifier).await
        {
            warn!(%error, "failed to emit StatusNotifierItemRegistered");
        }
        Ok(())
    }

    #[zbus(name = "RegisterStatusNotifierHost")]
    async fn register_status_notifier_host(
        &self,
        _service: String,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        if let Err(error) = Self::status_notifier_host_registered(emitter).await {
            warn!(%error, "failed to emit StatusNotifierHostRegistered");
        }
        Ok(())
    }

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.lock_registrations()
            .iter()
            .map(|registration| registration.identifier.clone())
            .collect()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: SignalEmitter<'_>) -> zbus::Result<()>;
}

/// Connects to the session bus (or explicit private-bus address) and claims
/// `org.kde.StatusNotifierWatcher`. Returns `Ok(None)` if another process owns
/// the name so the shell can continue without a tray.
pub async fn connect_status_notifier_watcher(
    address: Option<&str>,
    shared: Arc<Mutex<Vec<TrayRegistration>>>,
    events: Sender<TrayEvent>,
) -> Result<Option<zbus::Connection>, String> {
    let builder = match address {
        Some(address) => zbus::connection::Builder::address(address)
            .map_err(|error| format!("invalid D-Bus address: {error}"))?,
        None => zbus::connection::Builder::session()
            .map_err(|error| format!("failed to initialize session D-Bus: {error}"))?,
    };
    let connection = builder
        .serve_at(
            WATCHER_PATH,
            StatusNotifierWatcherInterface { shared, events },
        )
        .map_err(|error| format!("failed to export StatusNotifierWatcher: {error}"))?
        .build()
        .await
        .map_err(|error| format!("failed to connect tray watcher to D-Bus: {error}"))?;
    match connection
        .request_name_with_flags(WATCHER_SERVICE, RequestNameFlags::DoNotQueue.into())
        .await
    {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
            if let Ok(emitter) = SignalEmitter::new(&connection, WATCHER_PATH)
                && let Err(error) = emitter
                    .emit(WATCHER_INTERFACE, "StatusNotifierHostRegistered", &())
                    .await
            {
                warn!(%error, "failed to emit StatusNotifierHostRegistered");
            }
            Ok(Some(connection))
        }
        Ok(other) => {
            warn!(
                reply = %other,
                "org.kde.StatusNotifierWatcher is already owned; continuing without system tray"
            );
            Ok(None)
        }
        Err(zbus::Error::NameTaken) => {
            warn!("org.kde.StatusNotifierWatcher is already owned; continuing without system tray");
            Ok(None)
        }
        Err(error) => Err(format!(
            "failed to acquire org.kde.StatusNotifierWatcher: {error}"
        )),
    }
}

/// Decodes an SNI `IconPixmap` payload: ARGB32 in network byte order
/// (`[A, R, G, B]` per pixel) into straight RGBA bytes.
pub fn decode_argb32(width: i32, height: i32, data: &[u8]) -> Result<Vec<u8>, String> {
    if width <= 0 || height <= 0 {
        return Err(format!("invalid pixmap dimensions {width}x{height}"));
    }
    let width_u32 = width as u32;
    let height_u32 = height as u32;
    if width_u32 > MAX_PIXMAP_DIMENSION || height_u32 > MAX_PIXMAP_DIMENSION {
        return Err(format!("pixmap dimensions {width}x{height} exceed limit"));
    }
    let pixel_count = (width_u32 as usize)
        .checked_mul(height_u32 as usize)
        .ok_or_else(|| "pixmap dimensions overflow".to_owned())?;
    let expected = pixel_count
        .checked_mul(4)
        .ok_or_else(|| "pixmap byte size overflow".to_owned())?;
    if data.len() < expected {
        return Err(format!(
            "pixmap payload too short: {} < {expected}",
            data.len()
        ));
    }
    let mut rgba = Vec::with_capacity(expected);
    for pixel in data[..expected].as_chunks::<4>().0 {
        rgba.push(pixel[1]);
        rgba.push(pixel[2]);
        rgba.push(pixel[3]);
        rgba.push(pixel[0]);
    }
    Ok(rgba)
}

fn best_pixmap(pixmaps: &[(i32, i32, Vec<u8>)], target: u32) -> Option<TrayPixmap> {
    let mut best_above: Option<(u32, u32, &[u8])> = None;
    let mut best_below: Option<(u32, u32, &[u8])> = None;
    for (width, height, data) in pixmaps {
        if *width <= 0 || *height <= 0 {
            continue;
        }
        let w = *width as u32;
        let h = *height as u32;
        if w > MAX_PIXMAP_DIMENSION || h > MAX_PIXMAP_DIMENSION {
            continue;
        }
        let expected = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        if data.len() < expected {
            continue;
        }
        if w >= target {
            if best_above.is_none_or(|(best_w, _, _)| w < best_w) {
                best_above = Some((w, h, data.as_slice()));
            }
        } else if best_below.is_none_or(|(best_w, _, _)| w > best_w) {
            best_below = Some((w, h, data.as_slice()));
        }
    }
    let (width, height, data) = best_above.or(best_below)?;
    let rgba = decode_argb32(width as i32, height as i32, data).ok()?;
    Some(TrayPixmap {
        width,
        height,
        rgba,
    })
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty())
}

fn fetch_item(
    connection: &Connection,
    registration: &TrayRegistration,
) -> Result<TrayItem, String> {
    let proxy = BlockingProxy::new(
        connection,
        registration.service.as_str(),
        registration.object_path.as_str(),
        ITEM_INTERFACE,
    )
    .map_err(|error| format!("item proxy unavailable: {error}"))?;
    let id: String = proxy.get_property("Id").unwrap_or_default();
    let title: String = proxy.get_property("Title").unwrap_or_default();
    let status: String = proxy
        .get_property("Status")
        .unwrap_or_else(|_| "Active".to_owned());
    let icon_name = non_empty(proxy.get_property::<String>("IconName").ok());
    let icon_theme_path = non_empty(proxy.get_property::<String>("IconThemePath").ok());
    let attention_icon_name = non_empty(proxy.get_property::<String>("AttentionIconName").ok());
    let icon_pixmap = proxy
        .get_property::<Vec<(i32, i32, Vec<u8>)>>("IconPixmap")
        .ok()
        .and_then(|pixmaps| best_pixmap(&pixmaps, TARGET_ICON_SIZE));
    let attention_icon_pixmap = proxy
        .get_property::<Vec<(i32, i32, Vec<u8>)>>("AttentionIconPixmap")
        .ok()
        .and_then(|pixmaps| best_pixmap(&pixmaps, TARGET_ICON_SIZE));
    let item_is_menu: bool = proxy.get_property("ItemIsMenu").unwrap_or(false);
    let menu = proxy
        .get_property::<OwnedObjectPath>("Menu")
        .ok()
        .map(|path| path.to_string());
    let status = match status.as_str() {
        "Passive" | "Active" | "NeedsAttention" => status,
        _ => "Active".to_owned(),
    };
    Ok(TrayItem {
        key: registration.identifier.clone(),
        id: if id.is_empty() {
            registration.identifier.clone()
        } else {
            id
        },
        title,
        status,
        icon_name,
        icon_theme_path,
        icon_pixmap,
        attention_icon_name,
        attention_icon_pixmap,
        item_is_menu,
        menu,
    })
}

fn refresh_items(
    connection: &Connection,
    shared: &Arc<Mutex<Vec<TrayRegistration>>>,
    last: &mut Option<Vec<TrayItem>>,
    ui: &UnboundedSender<Vec<TrayItem>>,
) {
    let registrations = shared
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let mut items = Vec::new();
    for registration in registrations {
        match fetch_item(connection, &registration) {
            Ok(item) => items.push(item),
            Err(error) => {
                debug!(
                    service = %registration.service,
                    path = %registration.object_path,
                    %error,
                    "StatusNotifierItem unavailable"
                );
            }
        }
    }
    items.sort_by(|a, b| {
        a.id.to_ascii_lowercase()
            .cmp(&b.id.to_ascii_lowercase())
            .then_with(|| a.key.cmp(&b.key))
    });
    if last.as_ref() != Some(&items) {
        *last = Some(items.clone());
        let _ = ui.unbounded_send(items);
    }
}

fn unwrap_variant<'a, 'v>(mut value: &'a Value<'v>) -> &'a Value<'v> {
    while let Value::Value(inner) = value {
        value = inner;
    }
    value
}

fn dict_prop<'a, 'v>(dict: &'a Dict<'_, 'v>, key: &str) -> Option<&'a Value<'v>> {
    dict.iter().find_map(|(candidate, value)| {
        matches!(unwrap_variant(candidate), Value::Str(name) if name.as_str() == key)
            .then_some(value)
    })
}

fn value_string(value: &Value<'_>) -> Option<String> {
    match unwrap_variant(value) {
        Value::Str(text) => Some(text.as_str().to_owned()),
        _ => None,
    }
}

fn value_bool(value: &Value<'_>) -> Option<bool> {
    match unwrap_variant(value) {
        Value::Bool(flag) => Some(*flag),
        _ => None,
    }
}

fn value_i32(value: &Value<'_>) -> Option<i32> {
    match unwrap_variant(value) {
        Value::I32(number) => Some(*number),
        Value::U32(number) => i32::try_from(*number).ok(),
        Value::I64(number) => i32::try_from(*number).ok(),
        _ => None,
    }
}

fn parse_menu_node(value: &Value<'_>) -> Option<TrayMenuItem> {
    let Value::Structure(structure) = unwrap_variant(value) else {
        return None;
    };
    let fields = structure.fields();
    let id = value_i32(fields.first()?)?;
    let props = match fields.get(1).map(unwrap_variant) {
        Some(Value::Dict(dict)) => dict,
        _ => return None,
    };
    let label = dict_prop(props, "label")
        .and_then(value_string)
        .unwrap_or_default();
    let item_type = dict_prop(props, "type")
        .and_then(value_string)
        .filter(|kind| !kind.is_empty())
        .unwrap_or_else(|| "standard".to_owned());
    let enabled = dict_prop(props, "enabled")
        .and_then(value_bool)
        .unwrap_or(true);
    let visible = dict_prop(props, "visible")
        .and_then(value_bool)
        .unwrap_or(true);
    let toggle_type = dict_prop(props, "toggle-type")
        .and_then(value_string)
        .filter(|kind| !kind.is_empty());
    let toggle_state = dict_prop(props, "toggle-state").and_then(value_i32);
    let children = match fields.get(2).map(unwrap_variant) {
        Some(Value::Array(children)) => children
            .inner()
            .iter()
            .filter_map(parse_menu_node)
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    Some(TrayMenuItem {
        id,
        label,
        item_type,
        enabled,
        visible,
        toggle_type,
        toggle_state,
        children,
    })
}

fn fetch_dbusmenu(
    connection: &Connection,
    registration: &TrayRegistration,
) -> Result<Option<TrayContextMenu>, String> {
    let item_proxy = BlockingProxy::new(
        connection,
        registration.service.as_str(),
        registration.object_path.as_str(),
        ITEM_INTERFACE,
    )
    .map_err(|error| format!("item proxy unavailable: {error}"))?;
    let menu_path = item_proxy
        .get_property::<OwnedObjectPath>("Menu")
        .ok()
        .map(|path| path.to_string())
        .filter(|path| !path.is_empty() && path != "/");
    let Some(menu_path) = menu_path else {
        return Ok(None);
    };
    let menu_proxy = BlockingProxy::new(
        connection,
        registration.service.as_str(),
        menu_path.as_str(),
        DBUSMENU_INTERFACE,
    )
    .map_err(|error| format!("DBusMenu proxy unavailable: {error}"))?;
    let _ = menu_proxy.call_method("AboutToShow", &(0i32,));
    let reply = menu_proxy
        .call_method(
            "GetLayout",
            &(
                0i32,
                -1i32,
                vec![
                    "label",
                    "enabled",
                    "visible",
                    "type",
                    "children-display",
                    "toggle-type",
                    "toggle-state",
                ],
            ),
        )
        .map_err(|error| format!("DBusMenu GetLayout failed: {error}"))?;
    let body = reply.body();
    let body_structure = body
        .deserialize::<Structure<'_>>()
        .map_err(|error| format!("DBusMenu GetLayout reply invalid: {error}"))?;
    let body_fields = body_structure.fields();
    let root_value = match body_fields {
        [_, root] => unwrap_variant(root),
        [only] => unwrap_variant(only),
        _ => return Err("DBusMenu GetLayout reply structure invalid".to_owned()),
    };
    let Value::Structure(root_structure) = root_value else {
        return Err("DBusMenu GetLayout root is not a structure".to_owned());
    };
    let fields = root_structure.fields();
    let items = match fields.get(2).map(unwrap_variant) {
        Some(Value::Array(children)) => children
            .inner()
            .iter()
            .filter_map(parse_menu_node)
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    Ok(Some(TrayContextMenu {
        key: registration.identifier.clone(),
        service: registration.service.clone(),
        object_path: menu_path.clone(),
        items,
    }))
}

fn dispatch_menu_event(
    connection: &Connection,
    registration: &TrayRegistration,
    menu_path: &str,
    item_id: i32,
) {
    let proxy = match BlockingProxy::new(
        connection,
        registration.service.as_str(),
        menu_path,
        DBUSMENU_INTERFACE,
    ) {
        Ok(proxy) => proxy,
        Err(error) => {
            warn!(service = %registration.service, %error, "DBusMenu proxy unavailable");
            return;
        }
    };
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as u32)
        .unwrap_or(0);
    let result = proxy.call_method("Event", &(item_id, "clicked", Value::from(0i32), timestamp));
    if let Err(error) = result {
        warn!(item_id, %error, "DBusMenu Event failed");
    }
}

fn dispatch_command(
    connection: &Connection,
    shared: &Arc<Mutex<Vec<TrayRegistration>>>,
    command: TrayCommand,
    menu_tx: Option<&UnboundedSender<TrayMenuEvent>>,
) {
    let key = match &command {
        TrayCommand::Activate(key)
        | TrayCommand::SecondaryActivate(key)
        | TrayCommand::ContextMenu(key)
        | TrayCommand::MenuEvent { key, .. }
        | TrayCommand::Scroll { key, .. } => key.clone(),
    };
    let registration = shared
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|registration| registration.identifier == key)
        .cloned();
    let Some(registration) = registration else {
        debug!(%key, "tray command for unknown item");
        return;
    };
    if let TrayCommand::MenuEvent {
        menu_path, item_id, ..
    } = command
    {
        dispatch_menu_event(connection, &registration, &menu_path, item_id);
        return;
    }
    let proxy = match BlockingProxy::new(
        connection,
        registration.service.as_str(),
        registration.object_path.as_str(),
        ITEM_INTERFACE,
    ) {
        Ok(proxy) => proxy,
        Err(error) => {
            warn!(%key, %error, "tray item proxy unavailable");
            return;
        }
    };
    let result = match command {
        TrayCommand::Activate(_) => proxy.call_method("Activate", &(0i32, 0i32)).map(|_| ()),
        TrayCommand::SecondaryActivate(_) => proxy
            .call_method("SecondaryActivate", &(0i32, 0i32))
            .map(|_| ()),
        TrayCommand::ContextMenu(_) => {
            let result = proxy.call_method("ContextMenu", &(0i32, 0i32)).map(|_| ());
            match result {
                Ok(()) => {
                    if let Some(menu_tx) = menu_tx {
                        let _ = menu_tx.unbounded_send(TrayMenuEvent::Close);
                    }
                    return;
                }
                Err(error) => {
                    debug!(%key, %error, "StatusNotifierItem ContextMenu unsupported; trying DBusMenu");
                    match fetch_dbusmenu(connection, &registration) {
                        Ok(Some(menu)) => {
                            if let Some(menu_tx) = menu_tx {
                                let _ = menu_tx.unbounded_send(TrayMenuEvent::Open(menu));
                            }
                        }
                        Ok(None) => {
                            if let Some(menu_tx) = menu_tx {
                                let _ = menu_tx.unbounded_send(TrayMenuEvent::Error(format!(
                                    "tray item {key} has no context menu"
                                )));
                            }
                        }
                        Err(menu_error) => {
                            warn!(%key, error = %menu_error, "DBusMenu context menu failed");
                            if let Some(menu_tx) = menu_tx {
                                let _ = menu_tx.unbounded_send(TrayMenuEvent::Error(menu_error));
                            }
                            return;
                        }
                    }
                    return;
                }
            }
        }
        TrayCommand::MenuEvent { .. } => unreachable!(),
        TrayCommand::Scroll { delta, .. } => proxy
            .call_method("Scroll", &(delta, "vertical".to_owned()))
            .map(|_| ()),
    };
    if let Err(error) = result {
        warn!(%key, %error, "StatusNotifierItem command failed");
    }
}

fn connect_blocking(address: Option<&str>) -> Result<Connection, String> {
    match address {
        Some(address) => zbus::blocking::connection::Builder::address(address)
            .map_err(|error| format!("invalid D-Bus address: {error}"))?
            .build()
            .map_err(|error| format!("failed to connect tray worker to D-Bus: {error}")),
        None => Connection::session()
            .map_err(|error| format!("failed to connect tray worker to session D-Bus: {error}")),
    }
}

fn spawn_watcher_thread(
    address: Option<String>,
    shared: Arc<Mutex<Vec<TrayRegistration>>>,
    events: Sender<TrayEvent>,
) {
    let _ = thread::Builder::new()
        .name("foxycat-shell-tray-watcher".to_owned())
        .spawn(
            move || match zbus::block_on(connect_status_notifier_watcher(
                address.as_deref(),
                shared,
                events,
            )) {
                Ok(Some(_connection)) => {
                    info!("owning org.kde.StatusNotifierWatcher");
                    loop {
                        thread::park();
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    warn!(%error, "StatusNotifierWatcher unavailable; continuing without system tray");
                }
            },
        );
}

fn spawn_item_signal_thread(address: Option<String>, events: Sender<TrayEvent>) {
    let _ = thread::Builder::new()
        .name("foxycat-shell-tray-item-signals".to_owned())
        .spawn(move || {
            let connection = match connect_blocking(address.as_deref()) {
                Ok(connection) => connection,
                Err(error) => {
                    debug!(%error, "tray signal monitor unavailable");
                    return;
                }
            };
            let rule = match MatchRule::builder()
                .msg_type(message::Type::Signal)
                .interface(ITEM_INTERFACE)
            {
                Ok(builder) => builder.build(),
                Err(error) => {
                    debug!(%error, "invalid tray item signal match rule");
                    return;
                }
            };
            let iterator = match MessageIterator::for_match_rule(rule, &connection, Some(32)) {
                Ok(iterator) => iterator,
                Err(error) => {
                    debug!(%error, "failed to watch tray item signals");
                    return;
                }
            };
            for message in iterator {
                if message.is_err() {
                    break;
                }
                if events.send(TrayEvent::Refresh).is_err() {
                    break;
                }
            }
        });
}

fn spawn_owner_signal_thread(address: Option<String>, events: Sender<TrayEvent>) {
    let _ = thread::Builder::new()
        .name("foxycat-shell-tray-owner-signals".to_owned())
        .spawn(move || {
            let connection = match connect_blocking(address.as_deref()) {
                Ok(connection) => connection,
                Err(error) => {
                    debug!(%error, "tray name-owner monitor unavailable");
                    return;
                }
            };
            let rule = match MatchRule::builder()
                .msg_type(message::Type::Signal)
                .sender("org.freedesktop.DBus")
                .and_then(|builder| builder.interface("org.freedesktop.DBus"))
                .and_then(|builder| builder.member("NameOwnerChanged"))
            {
                Ok(builder) => builder.build(),
                Err(error) => {
                    debug!(%error, "invalid tray name-owner match rule");
                    return;
                }
            };
            let iterator = match MessageIterator::for_match_rule(rule, &connection, Some(64)) {
                Ok(iterator) => iterator,
                Err(error) => {
                    debug!(%error, "failed to watch NameOwnerChanged");
                    return;
                }
            };
            for message in iterator {
                let Ok(message) = message else {
                    break;
                };
                let Ok((name, _old_owner, new_owner)) =
                    message.body().deserialize::<(String, String, String)>()
                else {
                    continue;
                };
                if events
                    .send(TrayEvent::OwnerChanged {
                        name,
                        gone: new_owner.is_empty(),
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
}

fn spawn_refresh_timer(events: Sender<TrayEvent>) {
    let _ = thread::Builder::new()
        .name("foxycat-shell-tray-refresh".to_owned())
        .spawn(move || {
            loop {
                thread::sleep(REFRESH_INTERVAL);
                if events.send(TrayEvent::Refresh).is_err() {
                    break;
                }
            }
        });
}

fn spawn_worker(
    address: Option<String>,
    shared: Arc<Mutex<Vec<TrayRegistration>>>,
    events: Receiver,
    ui: UnboundedSender<Vec<TrayItem>>,
    menu_tx: Option<UnboundedSender<TrayMenuEvent>>,
) {
    let _ = thread::Builder::new()
        .name("foxycat-shell-tray".to_owned())
        .spawn(move || {
            let connection = match connect_blocking(address.as_deref()) {
                Ok(connection) => connection,
                Err(error) => {
                    warn!(%error, "tray worker unavailable");
                    return;
                }
            };
            let mut last = None;
            loop {
                let event = match events.recv_timeout(Duration::from_millis(100)) {
                    Ok(event) => event,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                match event {
                    TrayEvent::Refresh => {
                        refresh_items(&connection, &shared, &mut last, &ui);
                    }
                    TrayEvent::OwnerChanged { name, gone } => {
                        let mut registrations =
                            shared.lock().unwrap_or_else(PoisonError::into_inner);
                        let before = registrations.len();
                        if gone {
                            registrations.retain(|registration| registration.service != name);
                        }
                        let relevant = registrations
                            .iter()
                            .any(|registration| registration.service == name);
                        let removed = registrations.len() != before;
                        drop(registrations);
                        if removed || relevant {
                            refresh_items(&connection, &shared, &mut last, &ui);
                        }
                    }
                    TrayEvent::Command(command) => {
                        dispatch_command(&connection, &shared, command, menu_tx.as_ref());
                    }
                }
            }
        });
}

type Receiver = mpsc::Receiver<TrayEvent>;

/// Starts the StatusNotifierWatcher host and panel tray worker for the session
/// bus. Returns a command handle and a snapshot receiver for the UI. D-Bus
/// failures are logged and leave the shell usable without tray icons.
pub fn spawn_tray_service() -> (TrayHandle, UnboundedReceiver<Vec<TrayItem>>) {
    let (handle, items, _menu) = spawn_tray_service_with_menu();
    (handle, items)
}

/// Starts the tray service and also returns the DBusMenu context-menu event
/// channel used by the shell UI for FR-SHELL-030 fallback menus.
pub fn spawn_tray_service_with_menu() -> (
    TrayHandle,
    UnboundedReceiver<Vec<TrayItem>>,
    UnboundedReceiver<TrayMenuEvent>,
) {
    spawn_tray_service_with_menu_at(None)
}

/// Starts the watcher and tray worker against an explicit D-Bus address (used
/// by private-bus tests); `None` uses the session bus.
pub fn spawn_tray_service_at(
    address: Option<String>,
) -> (TrayHandle, UnboundedReceiver<Vec<TrayItem>>) {
    let (handle, items, _menu) = spawn_tray_service_with_menu_at(address);
    (handle, items)
}

/// Starts the watcher and tray worker against an explicit D-Bus address and
/// exposes the DBusMenu context-menu event channel.
pub fn spawn_tray_service_with_menu_at(
    address: Option<String>,
) -> (
    TrayHandle,
    UnboundedReceiver<Vec<TrayItem>>,
    UnboundedReceiver<TrayMenuEvent>,
) {
    let shared = Arc::new(Mutex::new(Vec::new()));
    let (event_tx, event_rx) = mpsc::channel();
    let (ui_tx, ui_rx) = futures::channel::mpsc::unbounded();
    let (menu_tx, menu_rx) = futures::channel::mpsc::unbounded();
    spawn_watcher_thread(address.clone(), shared.clone(), event_tx.clone());
    spawn_item_signal_thread(address.clone(), event_tx.clone());
    spawn_owner_signal_thread(address.clone(), event_tx.clone());
    spawn_refresh_timer(event_tx.clone());
    spawn_worker(address, shared, event_rx, ui_tx, Some(menu_tx));
    (TrayHandle { events: event_tx }, ui_rx, menu_rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// REQ: FR-SHELL-030 — network-order ARGB32 pixmaps decode to straight RGBA
    /// and malformed payloads are rejected.
    #[test]
    fn decodes_network_order_argb32() {
        let data = [0x80, 0xFF, 0x80, 0x00, 0xFF, 0x11, 0x22, 0x33];
        let rgba = decode_argb32(2, 1, &data).unwrap();
        assert_eq!(rgba, vec![0xFF, 0x80, 0x00, 0x80, 0x11, 0x22, 0x33, 0xFF]);
        assert!(decode_argb32(0, 1, &data).is_err());
        assert!(decode_argb32(2, 2, &data).is_err());
    }

    /// REQ: FR-SHELL-030 — best pixmap chooses the closest resolution at or
    /// above target, otherwise the largest below target.
    #[test]
    fn chooses_best_pixmap() {
        let small = vec![0u8; 16 * 16 * 4];
        let near = vec![0u8; 24 * 24 * 4];
        let large = vec![0u8; 48 * 48 * 4];
        let pixmaps = vec![
            (16, 16, small),
            (48, 48, large),
            (24, 24, near),
            (0, 0, Vec::new()),
        ];
        let chosen = best_pixmap(&pixmaps, 22).unwrap();
        assert_eq!((chosen.width, chosen.height), (24, 24));
        let below = vec![(16, 16, vec![0u8; 16 * 16 * 4])];
        assert_eq!(best_pixmap(&below, 22).unwrap().width, 16);
    }
}
