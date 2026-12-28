//! Desktop notifications daemon and toast model (`SPEC-SHELL-001` FR-SHELL-010).
//!
//! Owns `org.freedesktop.Notifications` at `/org/freedesktop/Notifications`
//! with `GetCapabilities`, `GetServerInformation`, `Notify`, and
//! `CloseNotification`. Up to five active notifications are kept (oldest
//! dismissed first on overflow), same-ID replacement updates in place, and
//! `-1` uses the five-second server default while `0` never expires. UI toast
//! dismissal and timer expiry emit `NotificationClosed` with Desktop
//! Notification reason codes (1 expired, 2 dismissed by user, 3 closed by
//! CloseNotification, 4 undefined/reserved).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use zbus::connection::Builder;
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::zvariant::OwnedValue;

pub const NOTIFICATIONS_SERVICE: &str = "org.freedesktop.Notifications";
pub const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";
pub const NOTIFICATIONS_INTERFACE: &str = "org.freedesktop.Notifications";
pub const DEFAULT_TIMEOUT_MS: i64 = 5000;
pub const MAX_VISIBLE: usize = 5;
const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_ICON_BYTES: usize = 4096;

pub const REASON_EXPIRED: u32 = 1;
pub const REASON_DISMISSED: u32 = 2;
pub const REASON_CLOSED: u32 = 3;
pub const REASON_UNDEFINED: u32 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationView {
    pub id: u32,
    pub app_name: String,
    pub app_icon: String,
    pub summary: String,
    pub body: String,
}

#[derive(Debug, Clone)]
struct NotificationRecord {
    view: NotificationView,
    generation: u64,
}

#[derive(Debug, Default)]
struct Registry {
    next_id: u32,
    next_generation: u64,
    order: VecDeque<u32>,
    records: HashMap<u32, NotificationRecord>,
}

impl Registry {
    fn bump_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1);
        self.next_generation
    }

    fn remove(&mut self, id: u32) -> bool {
        self.order.retain(|existing| *existing != id);
        self.records.remove(&id).is_some()
    }

    fn views(&self) -> Vec<NotificationView> {
        self.order
            .iter()
            .filter_map(|id| self.records.get(id).map(|record| record.view.clone()))
            .collect()
    }
}

#[derive(Clone)]
pub struct NotificationHub {
    registry: Arc<Mutex<Registry>>,
    ui: UnboundedSender<Vec<NotificationView>>,
    connection: Arc<Mutex<Option<zbus::Connection>>>,
}

impl NotificationHub {
    pub fn new(ui: UnboundedSender<Vec<NotificationView>>) -> Self {
        Self {
            registry: Arc::new(Mutex::new(Registry::default())),
            ui,
            connection: Arc::new(Mutex::new(None)),
        }
    }

    fn lock_registry(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn views(&self) -> Vec<NotificationView> {
        self.lock_registry().views()
    }

    fn publish(&self) {
        let views = self.views();
        let _ = self.ui.unbounded_send(views);
    }

    /// Records the D-Bus connection used to emit `NotificationClosed`.
    pub fn set_connection(&self, connection: &zbus::Connection) {
        *self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(connection.clone());
    }

    fn emit_closed(&self, id: u32, reason: u32) {
        let connection = self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(connection) = connection else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("foxycat-shell-notification-signal".to_owned())
            .spawn(move || {
                let result = zbus::block_on(async move {
                    let emitter =
                        zbus::object_server::SignalEmitter::new(&connection, NOTIFICATIONS_PATH)?;
                    emitter
                        .emit(NOTIFICATIONS_INTERFACE, "NotificationClosed", &(id, reason))
                        .await
                });
                if let Err(error) = result {
                    tracing::warn!(%error, "failed to emit NotificationClosed signal");
                }
            });
    }

    fn validate_fields(
        app_name: &str,
        app_icon: &str,
        summary: &str,
        body: &str,
    ) -> Result<(), String> {
        if app_name.len() > MAX_TEXT_BYTES
            || summary.len() > MAX_TEXT_BYTES
            || body.len() > MAX_TEXT_BYTES
        {
            return Err("notification text field exceeds 64 KiB".to_owned());
        }
        if app_icon.len() > MAX_ICON_BYTES {
            return Err("notification icon field exceeds 4 KiB".to_owned());
        }
        Ok(())
    }

    /// Adds a notification or replaces an active one with `replaces_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        expire_timeout: i64,
    ) -> Result<u32, String> {
        Self::validate_fields(&app_name, &app_icon, &summary, &body)?;
        let timeout_ms = if expire_timeout < 0 {
            DEFAULT_TIMEOUT_MS
        } else {
            expire_timeout
        };
        let view = NotificationView {
            id: 0,
            app_name,
            app_icon,
            summary,
            body,
        };
        let mut overflowed: Vec<u32> = Vec::new();
        let (id, generation) = {
            let mut registry = self.lock_registry();
            if replaces_id != 0 && registry.records.contains_key(&replaces_id) {
                let id = replaces_id;
                registry.order.retain(|existing| *existing != id);
                registry.order.push_back(id);
                let generation = registry.bump_generation();
                let mut replaced_view = view;
                replaced_view.id = id;
                registry.records.insert(
                    id,
                    NotificationRecord {
                        view: replaced_view,
                        generation,
                    },
                );
                (id, generation)
            } else {
                let id = registry.next_id.max(1);
                registry.next_id = id.wrapping_add(1).max(1);
                while registry.order.len() >= MAX_VISIBLE {
                    if let Some(oldest) = registry.order.pop_front() {
                        registry.records.remove(&oldest);
                        overflowed.push(oldest);
                    }
                }
                registry.order.push_back(id);
                let generation = registry.bump_generation();
                let mut new_view = view;
                new_view.id = id;
                registry.records.insert(
                    id,
                    NotificationRecord {
                        view: new_view,
                        generation,
                    },
                );
                (id, generation)
            }
        };
        if timeout_ms > 0 {
            let hub = self.clone();
            let duration = Duration::from_millis(timeout_ms as u64);
            let _ = std::thread::Builder::new()
                .name("foxycat-shell-notification-expiry".to_owned())
                .spawn(move || {
                    std::thread::sleep(duration);
                    hub.expire(id, generation);
                });
        }
        for old in overflowed {
            self.emit_closed(old, REASON_UNDEFINED);
        }
        self.publish();
        Ok(id)
    }

    fn expire(&self, id: u32, generation: u64) {
        let removed = {
            let mut registry = self.lock_registry();
            if registry
                .records
                .get(&id)
                .is_some_and(|record| record.generation == generation)
            {
                registry.remove(id)
            } else {
                false
            }
        };
        if removed {
            self.publish();
            self.emit_closed(id, REASON_EXPIRED);
        }
    }

    pub fn close_notification(&self, id: u32) {
        let removed = self.lock_registry().remove(id);
        if removed {
            self.publish();
            self.emit_closed(id, REASON_CLOSED);
        }
    }

    pub fn dismiss_by_user(&self, id: u32) {
        let removed = self.lock_registry().remove(id);
        if removed {
            self.publish();
            self.emit_closed(id, REASON_DISMISSED);
        }
    }
}

pub struct NotificationsInterface {
    hub: NotificationHub,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl NotificationsInterface {
    #[zbus(name = "GetCapabilities")]
    async fn get_capabilities(&self) -> Vec<String> {
        vec![
            "body".to_owned(),
            "icon-static".to_owned(),
            "persistence".to_owned(),
        ]
    }

    #[zbus(name = "GetServerInformation")]
    async fn get_server_information(&self) -> (String, String, String, String) {
        (
            "FoxyCat".to_owned(),
            "FoxyCat".to_owned(),
            env!("CARGO_PKG_VERSION").to_owned(),
            "1.2".to_owned(),
        )
    }

    #[zbus(name = "Notify")]
    #[allow(clippy::too_many_arguments)]
    async fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        _actions: Vec<String>,
        _hints: HashMap<String, OwnedValue>,
        expire_timeout: i64,
    ) -> zbus::fdo::Result<u32> {
        self.hub
            .notify(
                app_name,
                replaces_id,
                app_icon,
                summary,
                body,
                expire_timeout,
            )
            .map_err(zbus::fdo::Error::InvalidArgs)
    }

    #[zbus(name = "CloseNotification")]
    async fn close_notification(&self, id: u32) {
        self.hub.close_notification(id);
    }
}

/// Connects to the session bus (or explicit address for tests) and claims
/// `org.freedesktop.Notifications`. Returns `Ok(None)` when another process
/// already owns the name so the shell can continue without notifications.
pub async fn connect_notification_service(
    address: Option<&str>,
    hub: NotificationHub,
) -> Result<Option<zbus::Connection>, String> {
    let builder = match address {
        Some(address) => {
            Builder::address(address).map_err(|error| format!("invalid D-Bus address: {error}"))?
        }
        None => Builder::session()
            .map_err(|error| format!("failed to initialize session D-Bus: {error}"))?,
    };
    let connection = builder
        .serve_at(
            NOTIFICATIONS_PATH,
            NotificationsInterface { hub: hub.clone() },
        )
        .map_err(|error| format!("failed to export notifications interface: {error}"))?
        .build()
        .await
        .map_err(|error| format!("failed to connect notifications service to D-Bus: {error}"))?;
    match connection
        .request_name_with_flags(NOTIFICATIONS_SERVICE, RequestNameFlags::DoNotQueue.into())
        .await
    {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
            hub.set_connection(&connection);
            Ok(Some(connection))
        }
        Ok(other) => {
            tracing::warn!(
                reply = %other,
                "org.freedesktop.Notifications is already owned; continuing without notifications"
            );
            Ok(None)
        }
        Err(zbus::Error::NameTaken) => {
            tracing::warn!(
                "org.freedesktop.Notifications is already owned; continuing without notifications"
            );
            Ok(None)
        }
        Err(error) => Err(format!(
            "failed to acquire org.freedesktop.Notifications: {error}"
        )),
    }
}

/// Starts the notifications service on a background thread. Failures are
/// logged as diagnostics and do not stop the shell.
pub fn spawn_notification_service() -> (NotificationHub, UnboundedReceiver<Vec<NotificationView>>) {
    let (ui_tx, ui_rx) = futures::channel::mpsc::unbounded();
    let hub = NotificationHub::new(ui_tx);
    let thread_hub = hub.clone();
    let spawn_result = std::thread::Builder::new()
        .name("foxycat-shell-notifications".to_owned())
        .spawn(move || match zbus::block_on(connect_notification_service(None, thread_hub)) {
            Ok(Some(_connection)) => {
                tracing::info!("owning org.freedesktop.Notifications");
                loop {
                    std::thread::park();
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, "notifications service unavailable; continuing without toasts");
            }
        });
    if let Err(error) = spawn_result {
        tracing::warn!(%error, "failed to spawn notifications service thread");
    }
    (hub, ui_rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::channel::mpsc::{TryRecvError, unbounded};

    fn sample(hub: &NotificationHub, summary: &str, timeout: i64) -> u32 {
        hub.notify(
            "Org.App".to_owned(),
            0,
            "app-icon".to_owned(),
            summary.to_owned(),
            "Body".to_owned(),
            timeout,
        )
        .unwrap()
    }

    fn latest_views(
        receiver: &mut UnboundedReceiver<Vec<NotificationView>>,
    ) -> Vec<NotificationView> {
        let mut latest = Vec::new();
        loop {
            match receiver.try_recv() {
                Ok(views) => latest = views,
                Err(TryRecvError::Empty) => return latest,
                Err(TryRecvError::Closed) => return latest,
            }
        }
    }

    /// REQ: FR-SHELL-010 — Notify adds/replaces IDs, CloseNotification and
    /// user dismissal remove entries, unknown IDs are no-op, and UI views are
    /// published in stack order.
    #[test]
    fn notify_replace_close_and_dismiss() {
        let (tx, mut rx) = unbounded();
        let hub = NotificationHub::new(tx);
        let first = sample(&hub, "First", 0);
        assert_eq!(first, 1);
        assert_eq!(latest_views(&mut rx).len(), 1);

        let replaced = hub
            .notify(
                "Org.App".to_owned(),
                first,
                "new-icon".to_owned(),
                "Updated".to_owned(),
                "New body".to_owned(),
                0,
            )
            .unwrap();
        assert_eq!(replaced, first);
        let views = latest_views(&mut rx);
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].summary, "Updated");
        assert_eq!(views[0].body, "New body");

        let second = sample(&hub, "Second", 0);
        assert_eq!(second, 2);
        assert_eq!(latest_views(&mut rx).len(), 2);

        hub.close_notification(first);
        let views = latest_views(&mut rx);
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].id, second);

        hub.dismiss_by_user(second);
        assert!(latest_views(&mut rx).is_empty());
        hub.close_notification(999);
        assert!(latest_views(&mut rx).is_empty());

        let missing_replace = hub
            .notify(
                "App".to_owned(),
                999,
                "icon".to_owned(),
                "New".to_owned(),
                "Body".to_owned(),
                0,
            )
            .unwrap();
        assert_eq!(missing_replace, 3);
    }

    /// REQ: FR-SHELL-010 — at most five notifications stay visible; overflow
    /// dismisses oldest first; `-1` expires via default timeout and `0` never
    /// expires; oversized fields return errors.
    #[test]
    fn max_visible_timeout_and_validation() {
        let (tx, mut rx) = unbounded();
        let hub = NotificationHub::new(tx);
        let ids: Vec<u32> = (0..6).map(|i| sample(&hub, &format!("N{i}"), 0)).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5, 6]);
        let views = latest_views(&mut rx);
        assert_eq!(views.len(), MAX_VISIBLE);
        assert_eq!(views[0].id, 2);
        assert_eq!(views[4].id, 6);

        let (tx, mut rx) = unbounded();
        let hub = NotificationHub::new(tx);
        let expiring = sample(&hub, "Expires", 30);
        assert_eq!(latest_views(&mut rx).len(), 1);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let views = latest_views(&mut rx);
            if views.is_empty() {
                break;
            }
            if std::time::Instant::now() > deadline {
                panic!("notification {expiring} did not expire");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        sample(&hub, "Persistent", 0);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(latest_views(&mut rx).len(), 1);

        let (tx, _rx) = unbounded();
        let hub = NotificationHub::new(tx);
        let too_long = "x".repeat(MAX_TEXT_BYTES + 1);
        assert!(
            hub.notify(
                "App".to_owned(),
                0,
                "icon".to_owned(),
                too_long,
                String::new(),
                0
            )
            .is_err()
        );
    }
}
