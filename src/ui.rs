//! iced + `foxycat-ui` shell UI foundation (`SPEC-SHELL-001` FR-SHELL-001..008,
//! FR-SHELL-014..016).
//!
//! The daemon creates a background layer and a panel layer on every connected
//! output, plus a centered launcher overlay on the primary output when toggled
//! from the panel button or the D-Bus control interface. Panels render the
//! launcher button, sorted workspace indicators, focused toplevel title,
//! locale-formatted clock/date, and keep keyboard interactivity off; launcher
//! overlay surfaces use exclusive keyboard focus, search/rank discovered
//! applications, support keyboard navigation, and launch applications without
//! a shell.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use components::ActionButtonOptions;
use foxycat_ui::iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use foxycat_ui::iced::futures::{StreamExt, stream::BoxStream};
use foxycat_ui::iced::keyboard::{Event as KeyboardEvent, Key, key::Named};
use foxycat_ui::iced::widget::operation;
use foxycat_ui::iced::widget::slider::{
    Handle as SliderHandle, HandleShape as SliderHandleShape, Rail as SliderRail,
    Style as SliderStyle,
};
use foxycat_ui::iced::widget::{
    Space, button, column, container, image as image_widget, mouse_area, row, scrollable, slider,
    stack, text,
};
use foxycat_ui::iced::{
    self, Alignment, Background, Border, Color, ContentFit, Element, Length, Point, Subscription,
    Task, Theme, window,
};
use foxycat_ui::outputs::{logical_position, logical_size};
use foxycat_ui::shell::{
    Anchor, ExWlSettings, ExWlShellCustomAction, ExWlShellCustomActionWithId,
    IcedXdgWindowSettings, KeyboardInteractivity, Layer, LayerShellSettings, LayerSize, Margin,
    NewLayerShellSettings, OutputOption, PixelSize, RedrawScope, ShellEvent, ShellReceiver,
    ShellType, StartMode, channel, daemon,
};
use foxycat_ui::theme::{Color as TokenColor, Theme as FoxyTheme};
use foxycat_ui::{components, icons, style, surfaces};
use tracing::{debug, info, warn};

use crate::audio::{AudioCommand, AudioSnapshot, spawn_audio_service};
use crate::bluetooth::{
    AgentBroker, AgentPromptKind, AgentReply, BluetoothCommand, BluetoothEvent,
    BluetoothNoticeKind, BluetoothPrompt, BluetoothSnapshot, spawn_bluetooth_service,
};
use crate::brightness::spawn_brightness_step;
use crate::config::{ShellConfig, load_shell_config, load_shell_config_from_dirs};
use crate::control::{ControlCommand, spawn_control_service};
use crate::desktop_icons::{
    DesktopIcon, DesktopIconKind, open_desktop_icon, spawn_desktop_icon_service,
};
use crate::launcher::{
    Application, discover_applications_from_env, discover_installed_applications_from_env,
    resolve_icon_path_from_env, search_applications, spawn_application, spawn_program,
};
use crate::locale::{DateSnapshot, Locale, ShellStrings, now_datetime};
use crate::logind::{SessionAction, SessionActionResult, spawn_action as spawn_session_action};
use crate::network::{NetworkCommand, NetworkSnapshot, spawn_network_service};
use crate::notifications::{NotificationHub, NotificationView, spawn_notification_service};
use crate::pam::{
    PamOutcome, PamPrompt, PamPromptEvent, PamReply, PamResultEvent, backoff_seconds, current_user,
    spawn_pam_auth,
};
use crate::settings::{
    KNOWN_ACTIONS, SettingsChordError, SettingsErrors, SettingsFieldError, SettingsForm,
    SettingsPaths, load_settings_form, signal_parent_sighup, validate_settings,
};
use crate::tray::{
    TrayCommand, TrayContextMenu, TrayHandle, TrayItem, TrayMenuEvent, TrayMenuItem,
    spawn_tray_service_with_menu,
};
use crate::wm_ipc::{ShellState, WmIpcCommand, WmIpcEvent, spawn_wm_client_from_env};

const MAX_TITLE_CHARS: usize = 48;
const PANEL_MIN_THICKNESS: f32 = 34.0;
const TOAST_HEIGHT: f32 = 88.0;
const NOTIFICATION_WIDTH: u32 = 380;
const SESSION_MENU_WIDTH: u32 = 300;
const SESSION_MENU_HEIGHT: u32 = 260;
pub const SETTINGS_APP_ID: &str = "foxycat-settings";
const DOCK_TERMINAL_ID: &str = "foxycat-terminal";
const DOCK_FILES_ID: &str = "foxycat-files";
const DOCK_MENU_WIDTH: f32 = 340.0;
const SETTINGS_WIDTH: u32 = 880;
const SETTINGS_HEIGHT: u32 = 540;
const SETTINGS_SIDEBAR_WIDTH: f32 = 210.0;
const SETTINGS_LABEL_WIDTH: f32 = 190.0;
const DOCK_HEIGHT: f32 = 80.0;
const DOCK_REVEAL_STRIP: f32 = 4.0;
const DOCK_ICON_SIZE: f32 = 40.0;
const DOCK_PADDING: f32 = 14.0;
const DOCK_RUNNING_DOT_SIZE: f32 = 4.0;
const DOCK_RUNNING_INDICATOR_HEIGHT: f32 = 4.0;
const DOCK_RUNNING_DOTS_MAX: usize = 4;
const DOCK_SLIDE_FRAMES: usize = 10;
const DOCK_SLIDE_INTERVAL: Duration = Duration::from_millis(16);
const DOCK_HIDE_DELAY: Duration = Duration::from_millis(300);
const DOCK_DRAG_THRESHOLD: f32 = 10.0;
const QUICK_PANEL_WIDTH: u32 = 420;
const QUICK_PANEL_HEIGHT_WIFI: u32 = 560;
const QUICK_PANEL_HEIGHT_BLUETOOTH: u32 = 560;
const QUICK_PANEL_HEIGHT_VOLUME: u32 = 250;
const DESKTOP_ICON_SIZE: f32 = 48.0;
const DESKTOP_CELL_WIDTH: f32 = 104.0;
const DESKTOP_DOUBLE_CLICK: Duration = Duration::from_millis(500);

type ReloadSignal = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
struct ChannelSlot<T>(Arc<Mutex<Option<UnboundedReceiver<T>>>>);

impl<T> ChannelSlot<T> {
    fn new(receiver: UnboundedReceiver<T>) -> Self {
        Self(Arc::new(Mutex::new(Some(receiver))))
    }
}

impl<T> Hash for ChannelSlot<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OutputSnapshot {
    id: u32,
    name: Option<String>,
    logical_position: (i32, i32),
    logical_size: (i32, i32),
}

impl OutputSnapshot {
    fn from_info(info: &foxycat_ui::outputs::ExWlOutputInfo) -> Self {
        Self {
            id: info.id,
            name: info.name.clone(),
            logical_position: logical_position(info).unwrap_or((0, 0)),
            logical_size: logical_size(info).unwrap_or((1280, 720)),
        }
    }

    fn width(&self) -> u32 {
        self.logical_size.0.max(1) as u32
    }
}

#[derive(Clone, PartialEq, Eq)]
struct SecretText(String);

impl std::fmt::Debug for SecretText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretText(***)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockPhase {
    Unlocked,
    Requesting,
    Locked,
    Unlocking,
}

struct LockState {
    phase: LockPhase,
    windows: BTreeMap<window::Id, Option<u32>>,
    username: String,
    display_name: String,
    prompt: Option<PamPrompt>,
    input: String,
    error: Option<String>,
    pending_auth: bool,
    failure_count: u32,
    backoff_remaining: u64,
    backoff_generation: u64,
    attempt_generation: u64,
    reply_tx: Option<std::sync::mpsc::Sender<PamReply>>,
}

impl LockState {
    fn unlocked() -> Self {
        Self {
            phase: LockPhase::Unlocked,
            windows: BTreeMap::new(),
            username: String::new(),
            display_name: String::new(),
            prompt: None,
            input: String::new(),
            error: None,
            pending_auth: false,
            failure_count: 0,
            backoff_remaining: 0,
            backoff_generation: 0,
            attempt_generation: 0,
            reply_tx: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DockEntryKind {
    Terminal,
    Files,
    Settings,
    Application(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DockDisplayKind {
    Terminal,
    Files,
    Settings,
    Application(usize),
    Running {
        key: String,
        toplevel: u64,
        app_index: Option<usize>,
    },
}

#[derive(Debug, Clone)]
struct DockDisplayEntry {
    kind: DockDisplayKind,
    focused: bool,
    open_windows: usize,
}

fn dock_running_indicator_dots(entry: &DockDisplayEntry) -> usize {
    entry.open_windows.min(DOCK_RUNNING_DOTS_MAX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuickPanelKind {
    Wifi,
    Bluetooth,
    Volume,
}

impl QuickPanelKind {
    fn height(self) -> u32 {
        match self {
            Self::Wifi => QUICK_PANEL_HEIGHT_WIFI,
            Self::Bluetooth => QUICK_PANEL_HEIGHT_BLUETOOTH,
            Self::Volume => QUICK_PANEL_HEIGHT_VOLUME,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DockTickKind {
    SlideUp,
    SlideDown,
    Hide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DockTick {
    generation: u64,
    kind: DockTickKind,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DockDrag {
    source: usize,
    start_x: f32,
    dragging: bool,
    target: usize,
}

#[derive(Debug, Default)]
struct DockState {
    hovered: bool,
    progress: f32,
    slide_generation: u64,
    hide_generation: u64,
    hovered_entry: Option<usize>,
    pointer: Option<(f32, f32)>,
    drag: Option<DockDrag>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum DockDisplayKey {
    Static(String),
    Running(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DockMenuTarget {
    Terminal,
    Files,
    Settings,
    Application(usize),
    Running {
        key: String,
        app_index: Option<usize>,
    },
}

#[derive(Debug, Default)]
struct DockMenuState {
    target: Option<DockMenuTarget>,
    anchor_x: f32,
}

struct WifiJoinState {
    ssid: String,
    secured: bool,
    password: String,
}

impl std::fmt::Debug for WifiJoinState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WifiJoinState")
            .field("ssid", &self.ssid)
            .field("secured", &self.secured)
            .field("password", &"***")
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowRole {
    Background {
        output_id: u32,
    },
    Panel {
        output_id: u32,
    },
    Dock {
        output_id: u32,
    },
    DockMenu {
        output_id: u32,
    },
    Switcher {
        output_id: u32,
    },
    TrayMenu {
        output_id: u32,
    },
    Launcher {
        output_id: u32,
    },
    Notifications {
        output_id: u32,
        notification_id: u32,
    },
    SessionMenu {
        output_id: u32,
    },
    QuickPanel {
        output_id: u32,
        kind: QuickPanelKind,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellKey {
    Escape,
    Previous,
    Next,
    Activate,
    FocusNext,
    FocusPrevious,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SettingsSection {
    #[default]
    Shell,
    Input,
    About,
}

#[derive(Debug, Clone, Default)]
struct SettingsWindowState {
    form: SettingsForm,
    errors: SettingsErrors,
    save_error: Option<String>,
    wm_reload_error: Option<String>,
    section: SettingsSection,
}

#[derive(Debug, Clone)]
enum Message {
    NewLayerShell {
        settings: NewLayerShellSettings,
        id: window::Id,
    },
    NewBaseWindow {
        settings: IcedXdgWindowSettings,
        id: window::Id,
    },
    Shell(ShellEvent),
    WindowClosed(window::Id),
    Wm(WmIpcEvent),
    Clock(DateSnapshot),
    Control(ControlCommand),
    KeyPressed {
        window: window::Id,
        key: ShellKey,
    },
    LauncherQueryChanged(String),
    LauncherSubmit,
    LauncherResult(usize),
    CloseLauncher,
    ToggleLauncher,
    WorkspaceActivated(u64),
    Notifications(Vec<NotificationView>),
    DismissNotification(u32),
    SessionMenuRequested,
    SessionMenuAction(SessionAction),
    SessionMenuConfirm,
    SessionMenuCancel,
    SessionMenuLock,
    SessionMenuSettings,
    SessionActionResult(SessionActionResult),
    SessionLockSurface(window::Id),
    LockAction,
    UnlockAction,
    PamPrompt {
        generation: u64,
        prompt: PamPrompt,
    },
    PamResult {
        generation: u64,
        outcome: PamOutcome,
    },
    LockInputChanged(SecretText),
    LockSubmit,
    LockTick {
        generation: u64,
    },
    SettingsBackgroundChanged(String),
    SettingsPanelPosition(String),
    SettingsKeyboardLayoutChanged(String),
    SettingsKeyboardVariantChanged(String),
    SettingsKeyboardOptionsChanged(String),
    SettingsKeybindingChanged {
        action: String,
        chord: String,
    },
    SettingsSave,
    SettingsCancel,
    SettingsSectionSelected(SettingsSection),
    DesktopIcons(Vec<DesktopIcon>),
    DesktopIconClicked(usize),
    LauncherPinToggled(usize),
    DockEntryActivated(usize),
    DockEntryPressed(usize),
    DockEntryHovered(usize),
    DockEntryUnhovered(usize),
    DockEntryContextMenu(usize),
    DockPointerEntered,
    DockPointerLeft,
    DockPointerMoved(Point),
    DockPointerReleased,
    CloseDockMenu,
    DockMenuOpen,
    DockMenuTogglePin,
    DockWindowFocus(u64),
    DockWindowClose(u64),
    DockTick(DockTick),
    DockMargin {
        window: window::Id,
        margin: Margin,
    },
    DockLayout {
        window: window::Id,
        width: u32,
    },
    Network(NetworkSnapshot),
    QuickPanelRequested(QuickPanelKind),
    CloseQuickPanel,
    WifiToggle,
    WifiScan,
    WifiDisconnect,
    WifiNetworkClicked(usize),
    WifiPasswordChanged(String),
    WifiJoinSubmit,
    WifiJoinCancel,
    Bluetooth(BluetoothEvent),
    BluetoothTogglePower,
    BluetoothToggleScan,
    BluetoothDeviceClicked(usize),
    BluetoothPromptInputChanged(String),
    BluetoothAgentConfirm,
    BluetoothAgentSubmit,
    BluetoothAgentCancel,
    Audio(AudioSnapshot),
    VolumeSliderChanged(f32),
    VolumeSliderReleased,
    VolumeMuteToggle,
    Tray(Vec<TrayItem>),
    TrayMenu(TrayMenuEvent),
    CloseTrayMenu,
    TrayMenuSelect(i32),
    TrayActivated(String),
    TraySecondaryActivate(String),
    TrayContextMenu(String),
    TrayScroll {
        key: String,
        delta: i32,
    },
}

impl TryInto<ExWlShellCustomActionWithId> for Message {
    type Error = Message;

    fn try_into(self) -> Result<ExWlShellCustomActionWithId, Self::Error> {
        match self {
            Self::NewLayerShell { settings, id } => Ok(ExWlShellCustomActionWithId::new(
                None,
                ExWlShellCustomAction::NewLayerShell { settings, id },
            )),
            Self::NewBaseWindow { settings, id } => Ok(ExWlShellCustomActionWithId::new(
                None,
                ExWlShellCustomAction::NewBaseWindow { settings, id },
            )),
            Self::LockAction => Ok(ExWlShellCustomActionWithId::new(
                None,
                ExWlShellCustomAction::Lock,
            )),
            Self::UnlockAction => Ok(ExWlShellCustomActionWithId::new(
                None,
                ExWlShellCustomAction::UnLock,
            )),
            Self::DockMargin { window, margin } => Ok(ExWlShellCustomActionWithId::new(
                Some(window),
                ExWlShellCustomAction::MarginChange(margin),
            )),
            Self::DockLayout { window, width } => Ok(ExWlShellCustomActionWithId::new(
                Some(window),
                ExWlShellCustomAction::LayoutChange {
                    anchor: Anchor::Bottom | Anchor::Left,
                    size: LayerSize::px(width, DOCK_HEIGHT as u32),
                },
            )),
            other => Err(other),
        }
    }
}

fn wm_stream(slot: &ChannelSlot<WmIpcEvent>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let value = receiver.next().await?;
        Some((Message::Wm(value), Some(receiver)))
    })
    .boxed()
}

fn clock_stream(slot: &ChannelSlot<DateSnapshot>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let value = receiver.next().await?;
        Some((Message::Clock(value), Some(receiver)))
    })
    .boxed()
}

fn control_stream(slot: &ChannelSlot<ControlCommand>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let value = receiver.next().await?;
        Some((Message::Control(value), Some(receiver)))
    })
    .boxed()
}

fn notification_stream(slot: &ChannelSlot<Vec<NotificationView>>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let value = receiver.next().await?;
        Some((Message::Notifications(value), Some(receiver)))
    })
    .boxed()
}

fn session_action_stream(slot: &ChannelSlot<SessionActionResult>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let value = receiver.next().await?;
        Some((Message::SessionActionResult(value), Some(receiver)))
    })
    .boxed()
}

fn pam_prompt_stream(slot: &ChannelSlot<PamPromptEvent>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let (generation, prompt) = receiver.next().await?;
        Some((Message::PamPrompt { generation, prompt }, Some(receiver)))
    })
    .boxed()
}

fn pam_result_stream(slot: &ChannelSlot<PamResultEvent>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let (generation, outcome) = receiver.next().await?;
        Some((
            Message::PamResult {
                generation,
                outcome,
            },
            Some(receiver),
        ))
    })
    .boxed()
}

fn lock_tick_stream(slot: &ChannelSlot<u64>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let generation = receiver.next().await?;
        Some((Message::LockTick { generation }, Some(receiver)))
    })
    .boxed()
}

fn dock_tick_stream(slot: &ChannelSlot<DockTick>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let tick = receiver.next().await?;
        Some((Message::DockTick(tick), Some(receiver)))
    })
    .boxed()
}

fn desktop_icon_stream(slot: &ChannelSlot<Vec<DesktopIcon>>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let icons = receiver.next().await?;
        Some((Message::DesktopIcons(icons), Some(receiver)))
    })
    .boxed()
}

fn network_stream(slot: &ChannelSlot<NetworkSnapshot>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let snapshot = receiver.next().await?;
        Some((Message::Network(snapshot), Some(receiver)))
    })
    .boxed()
}

fn bluetooth_stream(slot: &ChannelSlot<BluetoothEvent>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let event = receiver.next().await?;
        Some((Message::Bluetooth(event), Some(receiver)))
    })
    .boxed()
}

fn tray_stream(slot: &ChannelSlot<Vec<TrayItem>>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let items = receiver.next().await?;
        Some((Message::Tray(items), Some(receiver)))
    })
    .boxed()
}

fn tray_menu_stream(slot: &ChannelSlot<TrayMenuEvent>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let event = receiver.next().await?;
        Some((Message::TrayMenu(event), Some(receiver)))
    })
    .boxed()
}

fn audio_stream(slot: &ChannelSlot<AudioSnapshot>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let snapshot = receiver.next().await?;
        Some((Message::Audio(snapshot), Some(receiver)))
    })
    .boxed()
}

fn dock_entry_id<'a>(kind: &DockEntryKind, applications: &'a [Application]) -> Option<&'a str> {
    match kind {
        DockEntryKind::Terminal => Some(DOCK_TERMINAL_ID),
        DockEntryKind::Files => Some(DOCK_FILES_ID),
        DockEntryKind::Settings => Some(SETTINGS_APP_ID),
        DockEntryKind::Application(index) => {
            applications.get(*index).map(|app| app.desktop_id.as_str())
        }
    }
}

fn resolve_dock_entries(config: &ShellConfig, applications: &[Application]) -> Vec<DockEntryKind> {
    let mut entries = vec![
        DockEntryKind::Terminal,
        DockEntryKind::Files,
        DockEntryKind::Settings,
    ];
    let mut seen: HashSet<&str> = HashSet::new();
    for desktop_id in &config.dock.pinned {
        if !seen.insert(desktop_id.as_str()) {
            continue;
        }
        match applications
            .iter()
            .position(|application| application.desktop_id == *desktop_id)
        {
            Some(index) => entries.push(DockEntryKind::Application(index)),
            None => warn!(%desktop_id, "pinned dock application was not found; skipping"),
        }
    }
    if config.dock.order.is_empty() {
        return entries;
    }
    let canonical_keys: Vec<String> = entries
        .iter()
        .filter_map(|kind| dock_entry_id(kind, applications).map(str::to_owned))
        .collect();
    let mut order_positions: HashMap<&str, usize> = HashMap::new();
    for (position, id) in config.dock.order.iter().enumerate() {
        order_positions.entry(id.as_str()).or_insert(position);
    }
    for id in &config.dock.order {
        if !canonical_keys.iter().any(|key| key == id) {
            warn!(entry = %id, "dock order entry was not found; skipping");
        }
    }
    let mut indexed: Vec<(usize, usize, DockEntryKind)> = entries
        .into_iter()
        .enumerate()
        .map(|(canonical_index, kind)| {
            let position = dock_entry_id(&kind, applications)
                .and_then(|key| order_positions.get(key).copied())
                .unwrap_or(usize::MAX);
            (position, canonical_index, kind)
        })
        .collect();
    indexed.sort_by_key(|(position, canonical_index, _)| (*position, *canonical_index));
    indexed.into_iter().map(|(_, _, kind)| kind).collect()
}

fn cancel_agent_reply(kind: &AgentPromptKind) -> AgentReply {
    match kind {
        AgentPromptKind::Confirm { .. } => AgentReply::Confirm(false),
        AgentPromptKind::Passkey => AgentReply::Passkey(None),
        AgentPromptKind::PinCode => AgentReply::PinCode(None),
    }
}

fn raw_event_filter(
    event: iced::Event,
    _status: iced::event::Status,
    window: window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(KeyboardEvent::KeyPressed { key, modifiers, .. }) => match key {
            Key::Named(Named::Escape) => Some(Message::KeyPressed {
                window,
                key: ShellKey::Escape,
            }),
            Key::Named(Named::ArrowUp) => Some(Message::KeyPressed {
                window,
                key: ShellKey::Previous,
            }),
            Key::Named(Named::ArrowDown) => Some(Message::KeyPressed {
                window,
                key: ShellKey::Next,
            }),
            Key::Named(Named::Enter) | Key::Named(Named::Space) => Some(Message::KeyPressed {
                window,
                key: ShellKey::Activate,
            }),
            Key::Named(Named::Tab) => Some(Message::KeyPressed {
                window,
                key: if modifiers.shift() {
                    ShellKey::FocusPrevious
                } else {
                    ShellKey::FocusNext
                },
            }),
            _ => None,
        },
        _ => None,
    }
}

fn empty_view<'a>() -> Element<'a, Message> {
    container(column![])
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn changed_clock(last: &DateSnapshot, current: DateSnapshot) -> Option<DateSnapshot> {
    (current != *last).then_some(current)
}

fn spawn_clock(sender: UnboundedSender<DateSnapshot>, locale: Locale) {
    let _ = std::thread::Builder::new()
        .name("foxycat-shell-clock".to_owned())
        .spawn(move || {
            let mut last = now_datetime(locale);
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let current = now_datetime(locale);
                if let Some(next) = changed_clock(&last, current) {
                    last = next.clone();
                    if sender.unbounded_send(next).is_err() {
                        break;
                    }
                }
            }
        });
}

pub fn default_background_rgba(width: u32, height: u32, tokens: &FoxyTheme) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    let width_f = (width.max(1) - 1) as f32;
    let height_f = (height.max(1) - 1) as f32;
    for y in 0..height {
        let ny = y as f32 / height_f;
        for x in 0..width {
            let nx = x as f32 / width_f;
            let mut color = style::mix(
                tokens.colors.background,
                tokens.colors.surface,
                0.10 + 0.25 * ny,
            );
            let primary_glow = ((1.0 - nx) * 0.65 + ny * 0.35) * 0.22;
            let secondary_glow = (nx * 0.45 + (1.0 - ny) * 0.55) * 0.16;
            color = style::mix(color, tokens.colors.primary, primary_glow);
            color = style::mix(color, tokens.colors.secondary, secondary_glow);
            pixels.extend_from_slice(&[color.r, color.g, color.b, 255]);
        }
    }
    pixels
}

#[derive(Clone)]
struct BackgroundData {
    handle: image_widget::Handle,
}

impl BackgroundData {
    fn load(config: &ShellConfig, tokens: &FoxyTheme) -> Self {
        if let Some(path) = &config.background.image {
            if path.is_absolute()
                && image::image_dimensions(path).is_ok()
                && image::open(path).is_ok()
            {
                return Self {
                    handle: image_widget::Handle::from_path(path),
                };
            }
            warn!(
                path = %path.display(),
                "configured background image is unusable; using the default FoxyCat background"
            );
        }
        let width = 1280;
        let height = 720;
        let rgba = default_background_rgba(width, height, tokens);
        let handle = image_widget::Handle::from_rgba(width, height, rgba);
        Self { handle }
    }
}

/// Panel thickness in logical pixels (BreezeDark-style 40px panel). Anchored
/// flush to the configured screen edge with exclusive zone equal to panel height.
pub fn panel_height(tokens: &FoxyTheme) -> u32 {
    let thickness = (tokens.typography.font_size_body
        + tokens.typography.font_size_small
        + tokens.spacing.small * 2.0)
        .ceil()
        .max(PANEL_MIN_THICKNESS);
    thickness.ceil() as u32
}

/// Full-width compact menu-bar-style panel surface: borderless dark surface
/// flush to the configured screen edge. Square edges keep the bar attached.
fn panel_background(tokens: &FoxyTheme) -> iced::widget::container::Style {
    let surface = style::mix(tokens.colors.surface, tokens.colors.background, 0.12);
    iced::widget::container::Style {
        text_color: Some(style::to_iced_color(tokens.colors.text)),
        background: Some(Background::Color(style::to_iced_color(surface))),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

/// Rounded Dock panel drawn over a compositor-safe backdrop crop inside the
/// dock's opaque layer-shell surface.
fn rounded_panel_style(tokens: &FoxyTheme) -> iced::widget::container::Style {
    let fill = style::mix(tokens.colors.surface, tokens.colors.background, 0.12);
    let border = style::mix(tokens.colors.surface, tokens.colors.border, 0.36);
    iced::widget::container::Style {
        text_color: Some(style::to_iced_color(tokens.colors.text)),
        background: Some(Background::Color(style::to_iced_color(fill))),
        border: Border {
            color: style::to_iced_color(border),
            width: 1.0,
            radius: tokens.radii.large.into(),
        },
        ..Default::default()
    }
}

fn segmented_control_style(tokens: &FoxyTheme) -> iced::widget::container::Style {
    let fill = style::mix(tokens.colors.surface, tokens.colors.background, 0.38);
    let border = style::mix(tokens.colors.surface, tokens.colors.border, 0.30);
    iced::widget::container::Style {
        text_color: Some(style::to_iced_color(tokens.colors.text)),
        background: Some(Background::Color(style::to_iced_color(fill))),
        border: Border {
            color: style::to_iced_color(border),
            width: 1.0,
            radius: tokens.radii.medium.into(),
        },
        ..Default::default()
    }
}

fn grouped_list_style(tokens: &FoxyTheme) -> iced::widget::container::Style {
    let fill = style::mix(tokens.colors.surface, tokens.colors.background, 0.28);
    iced::widget::container::Style {
        text_color: Some(style::to_iced_color(tokens.colors.text)),
        background: Some(Background::Color(style::to_iced_color(fill))),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: tokens.radii.medium.into(),
        },
        ..Default::default()
    }
}

fn settings_sidebar_style(tokens: &FoxyTheme) -> iced::widget::container::Style {
    let fill = style::mix(tokens.colors.surface, tokens.colors.background, 0.30);
    iced::widget::container::Style {
        text_color: Some(style::to_iced_color(tokens.colors.text)),
        background: Some(Background::Color(style::to_iced_color(fill))),
        ..Default::default()
    }
}

fn settings_nav_button_style(
    tokens: &FoxyTheme,
    selected: bool,
    status: button::Status,
) -> button::Style {
    let colors = &tokens.colors;
    let base = colors.surface;
    let ink = colors.text;
    let (background, text_color) = match (selected, status) {
        (true, button::Status::Active) => (Some(style::mix(base, colors.secondary, 0.36)), ink),
        (true, button::Status::Hovered) => (Some(style::mix(base, colors.secondary, 0.44)), ink),
        (true, button::Status::Pressed) => (Some(style::mix(base, colors.secondary, 0.52)), ink),
        (true, button::Status::Disabled) => (None, colors.text_muted),
        (false, button::Status::Active) => (None, ink),
        (false, button::Status::Hovered) => (Some(style::mix(base, ink, 0.09)), ink),
        (false, button::Status::Pressed) => (Some(style::mix(base, ink, 0.15)), ink),
        (false, button::Status::Disabled) => (None, colors.text_muted),
    };
    button::Style {
        background: background.map(|color| Background::Color(style::to_iced_color(color))),
        text_color: style::to_iced_color(text_color),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: tokens.radii.medium.into(),
        },
        ..Default::default()
    }
}

fn notification_toast_style(tokens: &FoxyTheme, status: button::Status) -> button::Style {
    let colors = &tokens.colors;
    let background = match status {
        button::Status::Active => style::mix(colors.surface, colors.background, 0.08),
        button::Status::Hovered => style::mix(colors.surface, colors.text, 0.08),
        button::Status::Pressed => style::mix(colors.surface, colors.text, 0.14),
        button::Status::Disabled => style::mix(colors.surface, colors.background, 0.30),
    };
    button::Style {
        background: Some(Background::Color(style::to_iced_color(background))),
        text_color: style::to_iced_color(colors.text),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

/// Compact panel control: transparent at rest, subtle hover/pressed fill, and
/// a restrained secondary-blue tint for active workspace/launcher states.
fn panel_button_style(tokens: &FoxyTheme, active: bool, status: button::Status) -> button::Style {
    let colors = &tokens.colors;
    let base = colors.surface;
    let ink = colors.text;
    let (background, text_color) = match (active, status) {
        (true, button::Status::Active) => (
            Some(Background::Color(style::to_iced_color(style::mix(
                base,
                colors.secondary,
                0.28,
            )))),
            ink,
        ),
        (true, button::Status::Hovered) => (
            Some(Background::Color(style::to_iced_color(style::mix(
                base,
                colors.secondary,
                0.36,
            )))),
            ink,
        ),
        (true, button::Status::Pressed) => (
            Some(Background::Color(style::to_iced_color(style::mix(
                base,
                colors.secondary,
                0.46,
            )))),
            ink,
        ),
        (true, button::Status::Disabled) => (None, colors.text_muted),
        (false, button::Status::Active) => (None, ink),
        (false, button::Status::Hovered) => (
            Some(Background::Color(style::to_iced_color(style::mix(
                base, ink, 0.09,
            )))),
            ink,
        ),
        (false, button::Status::Pressed) => (
            Some(Background::Color(style::to_iced_color(style::mix(
                base, ink, 0.15,
            )))),
            ink,
        ),
        (false, button::Status::Disabled) => (None, colors.text_muted),
    };
    button::Style {
        background,
        text_color: style::to_iced_color(text_color),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: tokens.radii.medium.into(),
        },
        ..Default::default()
    }
}

fn dock_entry_style(
    tokens: &FoxyTheme,
    focused: bool,
    hovered: bool,
    drag_target: bool,
    dragging: bool,
) -> iced::widget::container::Style {
    let colors = &tokens.colors;
    let base = colors.surface;
    let background = if drag_target {
        Some(Background::Color(style::to_iced_color(style::mix(
            base,
            colors.primary,
            0.42,
        ))))
    } else if focused {
        Some(Background::Color(style::to_iced_color(style::mix(
            base,
            colors.secondary,
            if hovered { 0.36 } else { 0.28 },
        ))))
    } else if dragging {
        Some(Background::Color(style::to_iced_color(style::mix(
            base,
            colors.text,
            0.16,
        ))))
    } else if hovered {
        Some(Background::Color(style::to_iced_color(style::mix(
            base,
            colors.text,
            0.09,
        ))))
    } else {
        None
    };
    iced::widget::container::Style {
        text_color: Some(style::to_iced_color(colors.text)),
        background,
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: tokens.radii.medium.into(),
        },
        ..Default::default()
    }
}

fn dock_running_dot_style(tokens: &FoxyTheme) -> iced::widget::container::Style {
    iced::widget::container::Style {
        background: Some(Background::Color(style::to_iced_color(
            tokens.colors.primary,
        ))),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: tokens.radii.pill.into(),
        },
        ..Default::default()
    }
}

fn desktop_icon_style(tokens: &FoxyTheme, selected: bool, status: button::Status) -> button::Style {
    let colors = &tokens.colors;
    let base = colors.surface;
    let ink = colors.text;
    let background = match (selected, status) {
        (true, button::Status::Active) => Some(Background::Color(style::to_iced_color(
            style::mix(base, colors.secondary, 0.30),
        ))),
        (true, button::Status::Hovered) => Some(Background::Color(style::to_iced_color(
            style::mix(base, colors.secondary, 0.38),
        ))),
        (true, button::Status::Pressed) => Some(Background::Color(style::to_iced_color(
            style::mix(base, colors.secondary, 0.46),
        ))),
        (true, button::Status::Disabled) => None,
        (false, button::Status::Hovered) => Some(Background::Color(style::to_iced_color(
            style::mix(base, ink, 0.10),
        ))),
        (false, button::Status::Pressed) => Some(Background::Color(style::to_iced_color(
            style::mix(base, ink, 0.16),
        ))),
        (false, button::Status::Active | button::Status::Disabled) => None,
    };
    button::Style {
        background,
        text_color: style::to_iced_color(ink),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: tokens.radii.medium.into(),
        },
        ..Default::default()
    }
}

fn volume_slider_style(
    tokens: &FoxyTheme,
    status: foxycat_ui::iced::widget::slider::Status,
) -> SliderStyle {
    use foxycat_ui::iced::widget::slider::Status as SliderStatus;
    let colors = &tokens.colors;
    let accent = match status {
        SliderStatus::Active => colors.primary,
        SliderStatus::Hovered => style::mix(colors.primary, colors.text, 0.15),
        SliderStatus::Dragged => style::mix(colors.primary, colors.text, 0.28),
    };
    let rail_color = style::mix(colors.surface, colors.border, 0.55);
    SliderStyle {
        rail: SliderRail {
            backgrounds: (
                Background::Color(style::to_iced_color(accent)),
                Background::Color(style::to_iced_color(rail_color)),
            ),
            width: 4.0,
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: 2.0.into(),
            },
        },
        handle: SliderHandle {
            shape: SliderHandleShape::Circle { radius: 8.0 },
            background: Background::Color(style::to_iced_color(colors.text)),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}

pub fn truncate_title(title: &str, max_chars: usize) -> String {
    if title.chars().count() <= max_chars {
        return title.to_owned();
    }
    let mut truncated: String = title.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('\u{2026}');
    truncated
}

fn application_icon_sized(
    app: &Application,
    tokens: &FoxyTheme,
    size_px: u16,
) -> image_widget::Handle {
    if let Some(path) = resolve_icon_path_from_env(app.icon.as_deref())
        && image::image_dimensions(&path).is_ok()
    {
        return image_widget::Handle::from_path(path);
    }
    icons::icon_handle_sized(&tokens.icons.launcher, size_px)
}

fn application_icon(app: &Application, tokens: &FoxyTheme) -> image_widget::Handle {
    application_icon_sized(app, tokens, 24)
}

fn notification_icon(app_icon: &str, tokens: &FoxyTheme) -> image_widget::Handle {
    if !app_icon.trim().is_empty()
        && let Some(path) = resolve_icon_path_from_env(Some(app_icon))
        && image::image_dimensions(&path).is_ok()
    {
        return image_widget::Handle::from_path(path);
    }
    icons::icon_handle(&tokens.icons.launcher)
}

fn resolve_tray_icon_path(name: &str, theme_path: Option<&str>) -> Option<std::path::PathBuf> {
    if let Some(path) = resolve_icon_path_from_env(Some(name))
        && image::image_dimensions(&path).is_ok()
    {
        return Some(path);
    }
    let theme_path = theme_path?.trim();
    if theme_path.is_empty() || name.contains("..") || name.starts_with('/') {
        return None;
    }
    let base = std::path::Path::new(theme_path);
    let file_names: Vec<String> = if std::path::Path::new(name).extension().is_some() {
        vec![name.to_owned()]
    } else {
        ["png", "jpg", "jpeg", "webp"]
            .iter()
            .map(|extension| format!("{name}.{extension}"))
            .collect()
    };
    let candidates = [
        "",
        "apps",
        "22x22/apps",
        "24x24/apps",
        "32x32/apps",
        "48x48/apps",
        "hicolor/22x22/apps",
        "hicolor/24x24/apps",
        "hicolor/32x32/apps",
        "hicolor/48x48/apps",
    ];
    for candidate in candidates {
        let directory = if candidate.is_empty() {
            base.to_path_buf()
        } else {
            base.join(candidate)
        };
        for file_name in &file_names {
            let path = directory.join(file_name);
            if path.is_file() && image::image_dimensions(&path).is_ok() {
                return Some(path);
            }
        }
    }
    fn scan(
        directory: &std::path::Path,
        file_names: &[String],
        depth: usize,
    ) -> Option<std::path::PathBuf> {
        if depth == 0 {
            return None;
        }
        let entries = std::fs::read_dir(directory).ok()?;
        for entry in entries.flatten().take(256) {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = scan(&path, file_names, depth - 1) {
                    return Some(found);
                }
            } else if let Some(file_name) = path.file_name().and_then(|name| name.to_str())
                && file_names
                    .iter()
                    .any(|candidate| file_name.eq_ignore_ascii_case(candidate))
                && image::image_dimensions(&path).is_ok()
            {
                return Some(path);
            }
        }
        None
    }
    scan(base, &file_names, 3)
}

fn tray_icon_handle(item: &TrayItem, tokens: &FoxyTheme, size_px: u16) -> image_widget::Handle {
    if let Some(name) = item.preferred_icon_name()
        && let Some(path) = resolve_tray_icon_path(name, item.icon_theme_path.as_deref())
    {
        return image_widget::Handle::from_path(path);
    }
    if let Some(pixmap) = item.preferred_pixmap()
        && pixmap.width > 0
        && pixmap.height > 0
        && pixmap.rgba.len() == (pixmap.width as usize * pixmap.height as usize * 4)
    {
        return image_widget::Handle::from_rgba(pixmap.width, pixmap.height, pixmap.rgba.clone());
    }
    icons::icon_handle_sized(&tokens.icons.launcher, size_px)
}

fn notification_overlay_settings(
    tokens: &FoxyTheme,
    panel_bottom: bool,
    panel_height: u32,
    primary_output: u32,
    index: usize,
) -> NewLayerShellSettings {
    let height = TOAST_HEIGHT.ceil() as u32;
    let mut settings = corner_overlay_settings(
        tokens,
        panel_bottom,
        panel_height,
        primary_output,
        NOTIFICATION_WIDTH,
        height,
        KeyboardInteractivity::None,
    );
    let stack_offset = (index as f32 * (TOAST_HEIGHT + tokens.spacing.medium)).ceil() as i32;
    if let Some(margin) = &mut settings.margin {
        if panel_bottom {
            margin.bottom += stack_offset;
        } else {
            margin.top += stack_offset;
        }
    }
    settings
}

fn corner_overlay_settings(
    tokens: &FoxyTheme,
    panel_bottom: bool,
    _panel_height: u32,
    primary_output: u32,
    width: u32,
    height: u32,
    keyboard_interactivity: KeyboardInteractivity,
) -> NewLayerShellSettings {
    // Layer-shell surfaces without an exclusive zone are placed inside the
    // output's non-exclusive zone (already below/above the panel), so only a
    // small gap is needed here rather than adding the panel height again.
    let offset = tokens.spacing.medium.ceil() as i32;
    let anchor = if panel_bottom {
        Anchor::Bottom | Anchor::Right
    } else {
        Anchor::Top | Anchor::Right
    };
    let margin = Margin {
        top: if panel_bottom { 0 } else { offset },
        right: tokens.spacing.small.ceil() as i32,
        bottom: if panel_bottom { offset } else { 0 },
        left: 0,
    };
    NewLayerShellSettings {
        size: LayerSize::px(width, height),
        layer: Layer::Overlay,
        anchor,
        exclusive_zone: None,
        margin: Some(margin),
        keyboard_interactivity,
        output_option: OutputOption::GlobalName(primary_output),
        ..Default::default()
    }
}

fn session_action_label(strings: &ShellStrings, action: SessionAction) -> &'static str {
    match action {
        SessionAction::Logout => strings.session_logout,
        SessionAction::Restart => strings.session_restart,
        SessionAction::Shutdown => strings.session_shutdown,
        SessionAction::Suspend => strings.session_suspend,
    }
}

fn session_action_confirm(strings: &ShellStrings, action: SessionAction) -> &'static str {
    match action {
        SessionAction::Logout => strings.logout_confirm,
        SessionAction::Restart => strings.restart_confirm,
        SessionAction::Shutdown => strings.shutdown_confirm,
        SessionAction::Suspend => strings.suspend_confirm,
    }
}

fn session_menu_button<'a>(
    tokens: &'a FoxyTheme,
    icon_handle: image_widget::Handle,
    label: String,
    selected: bool,
    message: Message,
) -> Element<'a, Message> {
    components::icon_menu_row(tokens, icon_handle, 18.0, label, None, selected, message).into()
}

fn menu_separator<'a>(tokens: &'a FoxyTheme) -> Element<'a, Message> {
    let tokens = tokens.clone();
    container(Space::new().width(Length::Fill).height(Length::Fill))
        .width(Length::Fill)
        .height(Length::Fixed(1.0))
        .style(move |_| iced::widget::container::Style {
            background: Some(Background::Color(style::to_iced_color(style::mix(
                tokens.colors.surface,
                tokens.colors.border,
                0.32,
            )))),
            ..Default::default()
        })
        .into()
}

fn info_banner<'a>(
    tokens: &'a FoxyTheme,
    message: String,
    color: TokenColor,
) -> Element<'a, Message> {
    components::banner(tokens, message, color).into()
}

fn settings_error_text<'a>(tokens: &FoxyTheme, message: String) -> Element<'a, Message> {
    let color = tokens.colors.error;
    let size = tokens.typography.font_size_small;
    text(message)
        .size(size)
        .style(move |_| style::colored_text_style(color))
        .into()
}

fn settings_text_input<'a>(
    tokens: &'a FoxyTheme,
    placeholder: &'a str,
    value: &'a str,
    on_input: fn(String) -> Message,
) -> Element<'a, Message> {
    components::text_input(tokens, placeholder, value)
        .on_input(on_input)
        .on_submit(Message::SettingsSave)
        .into()
}

fn settings_field<'a>(
    tokens: &'a FoxyTheme,
    label: &'static str,
    placeholder: &'a str,
    value: &'a str,
    on_input: fn(String) -> Message,
    error: Option<String>,
) -> Element<'a, Message> {
    components::form_field(
        tokens,
        label,
        settings_text_input(tokens, placeholder, value, on_input),
        error,
    )
}

fn settings_keybinding_row<'a>(
    tokens: &'a FoxyTheme,
    label: &'static str,
    action: &'static str,
    chord: &'a str,
    placeholder: &'static str,
    error: Option<String>,
) -> Element<'a, Message> {
    let label_color = tokens.colors.text_muted;
    let label_size = tokens.typography.font_size_small;
    let label_widget = text(label)
        .size(label_size)
        .width(Length::Fixed(SETTINGS_LABEL_WIDTH))
        .style(move |_| style::colored_text_style(label_color));
    let input = components::text_input(tokens, placeholder, chord)
        .on_input(move |value| Message::SettingsKeybindingChanged {
            action: action.to_owned(),
            chord: value,
        })
        .on_submit(Message::SettingsSave);
    let mut right: Vec<Element<'a, Message>> = vec![input.into()];
    if let Some(error) = error {
        right.push(settings_error_text(tokens, error));
    }
    row![
        label_widget,
        column(right).spacing(tokens.spacing.xs).width(Length::Fill)
    ]
    .spacing(tokens.spacing.medium)
    .align_y(Alignment::Start)
    .width(Length::Fill)
    .into()
}

fn settings_field_error_label(strings: ShellStrings, error: SettingsFieldError) -> &'static str {
    match error {
        SettingsFieldError::InvalidPanelPosition => strings.settings_error_panel_position,
        SettingsFieldError::InvalidBackgroundImage => strings.settings_error_background_image,
        SettingsFieldError::EmptyKeyboardLayout => strings.settings_error_keyboard_layout,
        SettingsFieldError::ControlCharacters => strings.settings_error_control_characters,
    }
}

fn settings_chord_error_label(strings: ShellStrings, error: SettingsChordError) -> &'static str {
    match error {
        SettingsChordError::InvalidSyntax => strings.settings_error_chord_syntax,
        SettingsChordError::Duplicate => strings.settings_error_chord_duplicate,
    }
}

fn keybinding_action_label(strings: ShellStrings, action: &str) -> &'static str {
    match action {
        "spawn_terminal" => strings.keybinding_spawn_terminal,
        "spawn_files" => strings.keybinding_spawn_files,
        "toggle_launcher" => strings.keybinding_toggle_launcher,
        "lock_session" => strings.keybinding_lock_session,
        "cycle_next_window" => strings.keybinding_cycle_next_window,
        "cycle_prev_window" => strings.keybinding_cycle_prev_window,
        "close_window" => strings.keybinding_close_window,
        "workspace_next" => strings.keybinding_workspace_next,
        "workspace_prev" => strings.keybinding_workspace_prev,
        "move_window_to_next_workspace" => strings.keybinding_move_window_to_next_workspace,
        "move_window_to_prev_workspace" => strings.keybinding_move_window_to_prev_workspace,
        "snap_left" => strings.keybinding_snap_left,
        "snap_right" => strings.keybinding_snap_right,
        "toggle_maximize" => strings.keybinding_toggle_maximize,
        "restore_or_minimize" => strings.keybinding_restore_or_minimize,
        "volume_down" => strings.keybinding_volume_down,
        "volume_up" => strings.keybinding_volume_up,
        "volume_mute" => strings.keybinding_volume_mute,
        "brightness_down" => strings.keybinding_brightness_down,
        "brightness_up" => strings.keybinding_brightness_up,
        _ => strings.settings_keybindings_heading,
    }
}

struct LauncherState {
    open: bool,
    query: String,
    results: Vec<usize>,
    selected: usize,
    error: Option<String>,
}

impl LauncherState {
    fn new() -> Self {
        Self {
            open: false,
            query: String::new(),
            results: Vec::new(),
            selected: 0,
            error: None,
        }
    }
}

#[derive(Debug, Default)]
struct SessionMenuState {
    open: bool,
    selected: usize,
    confirm_selected: usize,
    confirmation: Option<SessionAction>,
    pending: Option<SessionAction>,
    notice: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct RedrawIds {
    background: Option<window::Id>,
    panel: Option<window::Id>,
    panel_count: usize,
    dock: Option<window::Id>,
    quick_panel: Option<window::Id>,
    settings: Option<window::Id>,
}

struct ShellApp {
    shell_events: ShellReceiver,
    tokens: FoxyTheme,
    iced_theme: Theme,
    strings: ShellStrings,
    config: ShellConfig,
    applications: Vec<Application>,
    /// Number of leading entries in `applications` visible in the launcher
    /// (entries after this are installed `NoDisplay=true` entries used for
    /// running-window/dock metadata and icons).
    launcher_app_count: usize,
    dock_entries: Vec<DockEntryKind>,
    dock_runtime_order: Vec<DockDisplayKey>,
    launcher: LauncherState,
    wm_state: ShellState,
    wm_commands: UnboundedSender<WmIpcCommand>,
    wm_slot: ChannelSlot<WmIpcEvent>,
    clock_slot: ChannelSlot<DateSnapshot>,
    control_slot: ChannelSlot<ControlCommand>,
    notification_hub: NotificationHub,
    notifications: Vec<NotificationView>,
    notification_slot: ChannelSlot<Vec<NotificationView>>,
    session_action_tx: UnboundedSender<SessionActionResult>,
    session_action_slot: ChannelSlot<SessionActionResult>,
    pam_prompt_tx: UnboundedSender<PamPromptEvent>,
    pam_result_tx: UnboundedSender<PamResultEvent>,
    lock_tick_tx: UnboundedSender<u64>,
    pam_prompt_slot: ChannelSlot<PamPromptEvent>,
    pam_result_slot: ChannelSlot<PamResultEvent>,
    lock_tick_slot: ChannelSlot<u64>,
    lock: LockState,
    lock_input_id: iced::widget::Id,
    env_session_id: Option<String>,
    background: BackgroundData,
    panel_height: u32,
    outputs: BTreeMap<u32, OutputSnapshot>,
    windows: HashMap<window::Id, WindowRole>,
    redraw_ids: Arc<Mutex<RedrawIds>>,
    launcher_window: Option<window::Id>,
    notification_windows: Vec<(u32, window::Id)>,
    session_menu_window: Option<window::Id>,
    session_menu: SessionMenuState,
    quick_panel: Option<QuickPanelKind>,
    quick_panel_window: Option<window::Id>,
    wifi_join: Option<WifiJoinState>,
    wifi_password_input_id: iced::widget::Id,
    bluetooth_prompt: Option<BluetoothPrompt>,
    bluetooth_prompt_input: String,
    bluetooth_prompt_error: Option<String>,
    bluetooth_notice: Option<BluetoothNoticeKind>,
    bluetooth_prompt_input_id: iced::widget::Id,
    volume_slider: f32,
    dock: DockState,
    dock_margin: Option<Margin>,
    dock_size: Option<u32>,
    dock_menu: DockMenuState,
    dock_menu_window: Option<window::Id>,
    dock_tick_tx: UnboundedSender<DockTick>,
    dock_tick_slot: ChannelSlot<DockTick>,
    desktop_icons: Vec<DesktopIcon>,
    desktop_icon_slot: ChannelSlot<Vec<DesktopIcon>>,
    desktop_selected: Option<usize>,
    desktop_last_click: Option<(usize, Instant)>,
    network_tx: Sender<NetworkCommand>,
    network_snapshot: NetworkSnapshot,
    network_slot: ChannelSlot<NetworkSnapshot>,
    bluetooth_tx: Sender<BluetoothCommand>,
    bluetooth_snapshot: BluetoothSnapshot,
    bluetooth_slot: ChannelSlot<BluetoothEvent>,
    bluetooth_broker: AgentBroker,
    audio_tx: Sender<AudioCommand>,
    audio_snapshot: AudioSnapshot,
    audio_slot: ChannelSlot<AudioSnapshot>,
    tray_items: Vec<TrayItem>,
    tray_handle: TrayHandle,
    tray_slot: ChannelSlot<Vec<TrayItem>>,
    tray_menu: Option<TrayContextMenu>,
    tray_menu_window: Option<window::Id>,
    tray_menu_slot: ChannelSlot<TrayMenuEvent>,
    clock: DateSnapshot,
    launcher_input_id: iced::widget::Id,
    settings_paths: SettingsPaths,
    settings_window: Option<window::Id>,
    settings: SettingsWindowState,
    reload_signal: ReloadSignal,
    brightness_step: Arc<dyn Fn(i32) + Send + Sync>,
}

impl ShellApp {
    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            self.shell_events.listen().map(Message::Shell),
            iced::window::close_events().map(Message::WindowClosed),
            iced::event::listen_raw(raw_event_filter),
            Subscription::run_with(self.wm_slot.clone(), wm_stream),
            Subscription::run_with(self.clock_slot.clone(), clock_stream),
            Subscription::run_with(self.control_slot.clone(), control_stream),
            Subscription::run_with(self.notification_slot.clone(), notification_stream),
            Subscription::run_with(self.session_action_slot.clone(), session_action_stream),
            Subscription::run_with(self.pam_prompt_slot.clone(), pam_prompt_stream),
            Subscription::run_with(self.pam_result_slot.clone(), pam_result_stream),
            Subscription::run_with(self.lock_tick_slot.clone(), lock_tick_stream),
            Subscription::run_with(self.dock_tick_slot.clone(), dock_tick_stream),
            Subscription::run_with(self.desktop_icon_slot.clone(), desktop_icon_stream),
            Subscription::run_with(self.network_slot.clone(), network_stream),
            Subscription::run_with(self.bluetooth_slot.clone(), bluetooth_stream),
            Subscription::run_with(self.audio_slot.clone(), audio_stream),
            Subscription::run_with(self.tray_slot.clone(), tray_stream),
            Subscription::run_with(self.tray_menu_slot.clone(), tray_menu_stream),
        ])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::NewLayerShell { .. }
            | Message::NewBaseWindow { .. }
            | Message::DockMargin { .. }
            | Message::DockLayout { .. } => Task::none(),
            Message::Shell(event) => self.handle_shell_event(event),
            Message::WindowClosed(window) => {
                self.lock.windows.remove(&window);
                if self.settings_window == Some(window) {
                    self.settings_window = None;
                    self.settings = SettingsWindowState::default();
                }
                if let Some(role) = self.windows.remove(&window) {
                    match role {
                        WindowRole::Launcher { .. } if self.launcher_window == Some(window) => {
                            self.launcher_window = None;
                            self.launcher.open = false;
                            self.launcher.error = None;
                        }
                        WindowRole::Notifications {
                            notification_id, ..
                        } => {
                            self.notification_windows
                                .retain(|(_, existing)| *existing != window);
                            let _ = notification_id;
                        }
                        WindowRole::SessionMenu { .. }
                            if self.session_menu_window == Some(window) =>
                        {
                            self.session_menu_window = None;
                            self.session_menu.open = false;
                            self.session_menu.confirmation = None;
                        }
                        WindowRole::QuickPanel { .. } => {
                            if self.quick_panel_window == Some(window) {
                                self.quick_panel_window = None;
                                self.quick_panel = None;
                                self.clear_quick_panel_state();
                            }
                        }
                        WindowRole::Dock { .. } => {
                            self.dock_margin = None;
                            self.dock_size = None;
                        }
                        WindowRole::DockMenu { .. } if self.dock_menu_window == Some(window) => {
                            self.dock_menu_window = None;
                            self.dock_menu.target = None;
                            self.dock_menu.anchor_x = 0.0;
                            self.dock.hovered_entry = None;
                        }
                        WindowRole::TrayMenu { .. } if self.tray_menu_window == Some(window) => {
                            self.tray_menu_window = None;
                            self.tray_menu = None;
                        }
                        _ => {}
                    }
                }
                Task::none()
            }
            Message::Wm(event) => {
                let affected_surfaces = matches!(
                    event,
                    WmIpcEvent::Connected
                        | WmIpcEvent::Disconnected(_)
                        | WmIpcEvent::Snapshot(_)
                        | WmIpcEvent::OutputUpdated { .. }
                        | WmIpcEvent::OutputRemoved { .. }
                        | WmIpcEvent::ToplevelUpdated { .. }
                        | WmIpcEvent::ToplevelRemoved { .. }
                        | WmIpcEvent::FocusChanged { .. }
                        | WmIpcEvent::WindowSwitcherUpdated { .. }
                );
                self.wm_state.apply_event(&event);
                if affected_surfaces {
                    self.reconcile_windows()
                } else {
                    Task::none()
                }
            }
            Message::Clock(clock) => {
                self.clock = clock;
                Task::none()
            }
            Message::Tray(items) => {
                self.tray_items = items;
                Task::none()
            }
            Message::TrayMenu(event) => match event {
                TrayMenuEvent::Open(menu) => self.open_tray_menu(menu),
                TrayMenuEvent::Close => self.close_tray_menu(),
                TrayMenuEvent::Error(error) => {
                    warn!(%error, "tray context menu unavailable");
                    self.notify_error(self.strings.tray_menu_failed, error);
                    self.close_tray_menu()
                }
            },
            Message::CloseTrayMenu => self.close_tray_menu(),
            Message::TrayMenuSelect(item_id) => self.select_tray_menu_item(item_id),
            Message::TrayActivated(key) => {
                self.tray_handle.dispatch(TrayCommand::Activate(key));
                self.close_tray_menu()
            }
            Message::TraySecondaryActivate(key) => {
                self.tray_handle
                    .dispatch(TrayCommand::SecondaryActivate(key));
                Task::none()
            }
            Message::TrayContextMenu(key) => {
                self.tray_handle.dispatch(TrayCommand::ContextMenu(key));
                Task::none()
            }
            Message::TrayScroll { key, delta } => {
                self.tray_handle
                    .dispatch(TrayCommand::Scroll { key, delta });
                Task::none()
            }
            Message::Control(command) => match command {
                ControlCommand::ToggleLauncher => self.toggle_launcher(),
                ControlCommand::Lock => self.request_lock(),
                ControlCommand::VolumeUp => {
                    self.send_audio_command(AudioCommand::Adjust(1));
                    Task::none()
                }
                ControlCommand::VolumeDown => {
                    self.send_audio_command(AudioCommand::Adjust(-1));
                    Task::none()
                }
                ControlCommand::VolumeMute => {
                    self.send_audio_command(AudioCommand::ToggleMute);
                    Task::none()
                }
                ControlCommand::BrightnessUp => {
                    (self.brightness_step)(1);
                    Task::none()
                }
                ControlCommand::BrightnessDown => {
                    (self.brightness_step)(-1);
                    Task::none()
                }
            },
            Message::ToggleLauncher => self.toggle_launcher(),
            Message::KeyPressed { window, key } => {
                if self.settings_window == Some(window) {
                    return match key {
                        ShellKey::Escape => self.close_settings_window(),
                        ShellKey::Activate => self.save_settings(),
                        ShellKey::FocusNext => operation::focus_next(),
                        ShellKey::FocusPrevious => operation::focus_previous(),
                        _ => Task::none(),
                    };
                }
                if self.launcher_window == Some(window) && self.launcher.open {
                    return match key {
                        ShellKey::Escape => self.close_launcher(),
                        ShellKey::Previous => {
                            self.move_launcher_selection(false);
                            Task::none()
                        }
                        ShellKey::Next => {
                            self.move_launcher_selection(true);
                            Task::none()
                        }
                        _ => Task::none(),
                    };
                }
                if self.session_menu_window == Some(window) && self.session_menu.open {
                    if self.session_menu.pending.is_some() {
                        return Task::none();
                    }
                    if self.session_menu.confirmation.is_some() {
                        return match key {
                            ShellKey::Escape => {
                                self.session_menu.confirmation = None;
                                self.session_menu.notice = None;
                                self.session_menu.error = None;
                                Task::none()
                            }
                            ShellKey::Previous
                            | ShellKey::Next
                            | ShellKey::FocusNext
                            | ShellKey::FocusPrevious => {
                                self.session_menu.confirm_selected =
                                    1 - self.session_menu.confirm_selected;
                                Task::none()
                            }
                            ShellKey::Activate => {
                                if self.session_menu.confirm_selected == 1 {
                                    if let Some(action) = self.session_menu.confirmation.take() {
                                        self.start_session_action(action)
                                    } else {
                                        Task::none()
                                    }
                                } else {
                                    self.session_menu.confirmation = None;
                                    self.session_menu.notice = None;
                                    self.session_menu.error = None;
                                    Task::none()
                                }
                            }
                        };
                    }
                    return match key {
                        ShellKey::Escape => self.close_session_menu(),
                        ShellKey::Previous | ShellKey::FocusPrevious => {
                            self.move_session_menu_selection(false);
                            Task::none()
                        }
                        ShellKey::Next | ShellKey::FocusNext => {
                            self.move_session_menu_selection(true);
                            Task::none()
                        }
                        ShellKey::Activate => self.activate_session_menu_selection(),
                    };
                }
                if self.dock_menu_window == Some(window) && self.dock_menu.target.is_some() {
                    if key == ShellKey::Escape {
                        return self.close_dock_menu();
                    }
                    return Task::none();
                }
                if self.tray_menu_window == Some(window) && self.tray_menu.is_some() {
                    if key == ShellKey::Escape {
                        return self.close_tray_menu();
                    }
                    return Task::none();
                }
                if self.quick_panel_window == Some(window) && self.quick_panel.is_some() {
                    if key == ShellKey::Escape {
                        return self.close_quick_panel();
                    }
                    return Task::none();
                }
                if self.lock.windows.contains_key(&window) && key == ShellKey::Activate {
                    return self.submit_lock();
                }
                Task::none()
            }
            Message::LauncherQueryChanged(query) => {
                self.launcher.query = query;
                self.refresh_launcher_results();
                Task::none()
            }
            Message::LauncherSubmit => self.launch_selected(),
            Message::LauncherResult(position) => self.launch_result(position),
            Message::CloseLauncher => self.close_launcher(),
            Message::WorkspaceActivated(workspace_id) => {
                if self
                    .wm_commands
                    .unbounded_send(WmIpcCommand::ActivateWorkspace(workspace_id))
                    .is_err()
                {
                    warn!(workspace_id, "compositor IPC command channel is closed");
                }
                Task::none()
            }
            Message::Notifications(notifications) => {
                self.notifications = notifications;
                let mut tasks = Vec::new();
                for (_, window) in self.notification_windows.drain(..) {
                    self.windows.remove(&window);
                    tasks.push(iced::window::close(window));
                }
                tasks.push(self.reconcile_windows());
                Task::batch(tasks)
            }
            Message::DismissNotification(id) => {
                self.notification_hub.dismiss_by_user(id);
                Task::none()
            }
            Message::SessionMenuRequested => self.toggle_session_menu(),
            Message::SessionMenuAction(action) => match action {
                SessionAction::Logout | SessionAction::Restart | SessionAction::Shutdown => {
                    self.session_menu.confirmation = Some(action);
                    self.session_menu.confirm_selected = 1;
                    self.session_menu.notice = None;
                    self.session_menu.error = None;
                    Task::none()
                }
                SessionAction::Suspend => self.start_session_action(action),
            },
            Message::SessionMenuConfirm => {
                if let Some(action) = self.session_menu.confirmation.take() {
                    self.start_session_action(action)
                } else {
                    Task::none()
                }
            }
            Message::SessionMenuCancel => {
                self.session_menu.confirmation = None;
                self.session_menu.notice = None;
                self.session_menu.error = None;
                Task::none()
            }
            Message::SessionMenuLock => self.request_lock(),
            Message::SessionMenuSettings => self.open_settings(),
            Message::SessionActionResult(result) => {
                if self.lock.phase != LockPhase::Unlocked {
                    self.session_menu.pending = None;
                    return Task::none();
                }
                self.session_menu.pending = None;
                self.session_menu.confirmation = None;
                match result.result {
                    Ok(()) => {
                        self.session_menu.notice = None;
                        self.session_menu.error = None;
                        self.close_session_menu()
                    }
                    Err(error) => {
                        warn!(
                            action = result.action.label_key(),
                            %error,
                            "session/power action failed"
                        );
                        self.session_menu.open = true;
                        self.session_menu.notice = None;
                        self.session_menu.error =
                            Some(format!("{}: {error}", self.strings.session_error));
                        self.reconcile_windows()
                    }
                }
            }
            Message::SessionLockSurface(window) => {
                if self.lock.phase != LockPhase::Unlocked {
                    self.lock.windows.entry(window).or_insert(None);
                }
                Task::none()
            }
            Message::LockAction | Message::UnlockAction => Task::none(),
            Message::PamPrompt { generation, prompt } => {
                if self.lock.phase != LockPhase::Locked
                    || generation != self.lock.attempt_generation
                    || self.lock.backoff_remaining > 0
                {
                    return Task::none();
                }
                let needs_focus = prompt.requires_input();
                self.lock.prompt = Some(prompt);
                self.lock.pending_auth = false;
                self.lock.input.clear();
                self.lock.error = None;
                if needs_focus {
                    operation::focus(self.lock_input_id.clone())
                } else {
                    Task::none()
                }
            }
            Message::PamResult {
                generation,
                outcome,
            } => self.handle_pam_outcome(generation, outcome),
            Message::LockInputChanged(value) => {
                if self.lock.phase == LockPhase::Locked
                    && self.lock.backoff_remaining == 0
                    && self
                        .lock
                        .prompt
                        .as_ref()
                        .is_some_and(PamPrompt::requires_input)
                    && value.0.len() <= 4096
                    && !value.0.chars().any(char::is_control)
                {
                    self.lock.input = value.0;
                }
                Task::none()
            }
            Message::LockSubmit => self.submit_lock(),
            Message::LockTick { generation } => {
                if self.lock.phase == LockPhase::Locked
                    && generation == self.lock.backoff_generation
                    && self.lock.backoff_remaining > 0
                {
                    self.lock.backoff_remaining -= 1;
                    if self.lock.backoff_remaining == 0 {
                        return self.start_pam_attempt();
                    }
                }
                Task::none()
            }
            Message::SettingsBackgroundChanged(value) => {
                if self.settings_window.is_some() {
                    self.settings.form.background_image = value;
                    self.settings.errors.background_image = None;
                    self.clear_settings_banners();
                }
                Task::none()
            }
            Message::SettingsPanelPosition(position) => {
                if self.settings_window.is_some() {
                    self.settings.form.panel_position = position;
                    self.settings.errors.panel_position = None;
                    self.clear_settings_banners();
                }
                Task::none()
            }
            Message::SettingsKeyboardLayoutChanged(value) => {
                if self.settings_window.is_some() {
                    self.settings.form.keyboard_layout = value;
                    self.settings.errors.keyboard_layout = None;
                    self.clear_settings_banners();
                }
                Task::none()
            }
            Message::SettingsKeyboardVariantChanged(value) => {
                if self.settings_window.is_some() {
                    self.settings.form.keyboard_variant = value;
                    self.settings.errors.keyboard_variant = None;
                    self.clear_settings_banners();
                }
                Task::none()
            }
            Message::SettingsKeyboardOptionsChanged(value) => {
                if self.settings_window.is_some() {
                    self.settings.form.keyboard_options = value;
                    self.settings.errors.keyboard_options = None;
                    self.clear_settings_banners();
                }
                Task::none()
            }
            Message::SettingsKeybindingChanged { action, chord } => {
                if self.settings_window.is_some() {
                    self.settings.form.keybindings.insert(action.clone(), chord);
                    self.settings.errors.keybindings.remove(&action);
                    self.clear_settings_banners();
                }
                Task::none()
            }
            Message::SettingsSave => self.save_settings(),
            Message::SettingsCancel => self.close_settings_window(),
            Message::SettingsSectionSelected(section) => {
                if self.settings_window.is_some() {
                    self.settings.section = section;
                }
                Task::none()
            }
            Message::DesktopIcons(icons) => self.update_desktop_icons(icons),
            Message::DesktopIconClicked(index) => self.click_desktop_icon(index),
            Message::LauncherPinToggled(index) => self.toggle_launcher_pin(index),
            Message::DockEntryActivated(index) => self.activate_dock_entry(index),
            Message::DockEntryPressed(index) => {
                self.dock_entry_pressed(index);
                Task::none()
            }
            Message::DockEntryHovered(index) => {
                self.dock.hovered_entry = Some(index);
                Task::none()
            }
            Message::DockEntryUnhovered(index) => {
                if self.dock.hovered_entry == Some(index) {
                    self.dock.hovered_entry = None;
                }
                Task::none()
            }
            Message::DockEntryContextMenu(index) => self.open_dock_menu(index),
            Message::DockPointerEntered => self.dock_pointer_entered(),
            Message::DockPointerLeft => self.dock_pointer_left(),
            Message::DockPointerMoved(point) => {
                self.dock_pointer_moved(point);
                Task::none()
            }
            Message::DockPointerReleased => self.dock_pointer_released(),
            Message::CloseDockMenu => self.close_dock_menu(),
            Message::DockMenuOpen => self.dock_menu_open(),
            Message::DockMenuTogglePin => self.dock_menu_toggle_pin(),
            Message::DockWindowFocus(toplevel) => {
                if self
                    .wm_commands
                    .unbounded_send(WmIpcCommand::FocusToplevel(toplevel))
                    .is_err()
                {
                    warn!(toplevel, "compositor IPC command channel is closed");
                }
                self.close_dock_menu()
            }
            Message::DockWindowClose(toplevel) => {
                if self
                    .wm_commands
                    .unbounded_send(WmIpcCommand::CloseToplevel(toplevel))
                    .is_err()
                {
                    warn!(toplevel, "compositor IPC command channel is closed");
                }
                self.close_dock_menu()
            }
            Message::DockTick(tick) => self.handle_dock_tick(tick),
            Message::Network(snapshot) => {
                self.network_snapshot = snapshot;
                Task::none()
            }
            Message::QuickPanelRequested(kind) => self.request_quick_panel(kind),
            Message::CloseQuickPanel => self.close_quick_panel(),
            Message::WifiToggle => {
                if self.quick_panel == Some(QuickPanelKind::Wifi) && self.network_snapshot.available
                {
                    let enabled = !self.network_snapshot.enabled;
                    self.send_network_command(NetworkCommand::SetEnabled(enabled));
                }
                Task::none()
            }
            Message::WifiScan => {
                if self.quick_panel == Some(QuickPanelKind::Wifi) && self.network_snapshot.available
                {
                    self.send_network_command(NetworkCommand::Scan);
                }
                Task::none()
            }
            Message::WifiDisconnect => {
                if self.quick_panel == Some(QuickPanelKind::Wifi)
                    && self.network_snapshot.available
                    && self.network_snapshot.connected_ssid.is_some()
                {
                    self.send_network_command(NetworkCommand::Disconnect);
                }
                Task::none()
            }
            Message::WifiNetworkClicked(index) => self.click_wifi_network(index),
            Message::WifiPasswordChanged(value) => {
                if let Some(join) = &mut self.wifi_join
                    && value.len() <= 256
                    && !value.chars().any(char::is_control)
                {
                    join.password = value;
                }
                Task::none()
            }
            Message::WifiJoinSubmit => self.submit_wifi_join(),
            Message::WifiJoinCancel => {
                self.wifi_join = None;
                Task::none()
            }
            Message::Bluetooth(event) => self.handle_bluetooth_event(event),
            Message::BluetoothTogglePower => {
                if self.quick_panel == Some(QuickPanelKind::Bluetooth)
                    && self.bluetooth_snapshot.available
                {
                    let powered = !self.bluetooth_snapshot.powered;
                    self.send_bluetooth_command(BluetoothCommand::SetPowered(powered));
                }
                Task::none()
            }
            Message::BluetoothToggleScan => {
                if self.quick_panel == Some(QuickPanelKind::Bluetooth)
                    && self.bluetooth_snapshot.available
                    && self.bluetooth_snapshot.powered
                {
                    let discovering = !self.bluetooth_snapshot.discovering;
                    self.send_bluetooth_command(BluetoothCommand::SetDiscovering(discovering));
                }
                Task::none()
            }
            Message::BluetoothDeviceClicked(index) => self.click_bluetooth_device(index),
            Message::BluetoothPromptInputChanged(value) => {
                if self.bluetooth_prompt.is_some()
                    && value.len() <= 64
                    && !value.chars().any(char::is_control)
                {
                    self.bluetooth_prompt_input = value;
                    self.bluetooth_prompt_error = None;
                }
                Task::none()
            }
            Message::BluetoothAgentConfirm => self.confirm_bluetooth_prompt(),
            Message::BluetoothAgentSubmit => self.submit_bluetooth_prompt(),
            Message::BluetoothAgentCancel => self.cancel_bluetooth_prompt(),
            Message::Audio(snapshot) => {
                self.volume_slider = f32::from(snapshot.volume_percent);
                self.audio_snapshot = snapshot;
                Task::none()
            }
            Message::VolumeSliderChanged(value) => {
                if self.quick_panel == Some(QuickPanelKind::Volume) {
                    self.volume_slider = value.clamp(0.0, 100.0);
                }
                Task::none()
            }
            Message::VolumeSliderReleased => {
                if self.quick_panel == Some(QuickPanelKind::Volume) && self.audio_snapshot.available
                {
                    let percent = self.volume_slider.round().clamp(0.0, 100.0) as u8;
                    self.send_audio_command(AudioCommand::SetVolume(percent));
                }
                Task::none()
            }
            Message::VolumeMuteToggle => {
                if self.quick_panel == Some(QuickPanelKind::Volume) && self.audio_snapshot.available
                {
                    self.send_audio_command(AudioCommand::ToggleMute);
                }
                Task::none()
            }
        }
    }

    fn notify_error(&self, heading: &str, detail: String) {
        if let Err(error) = self.notification_hub.notify(
            "FoxyCat".to_owned(),
            0,
            String::new(),
            heading.to_owned(),
            detail,
            3000,
        ) {
            warn!(%error, "failed to post error notification");
        }
    }

    fn send_network_command(&self, command: NetworkCommand) {
        if self.network_tx.send(command).is_err() {
            warn!("network worker command channel is closed");
            self.notify_error(
                self.strings.status_error,
                self.strings.status_wifi_unavailable.to_owned(),
            );
        }
    }

    fn send_bluetooth_command(&self, command: BluetoothCommand) {
        if self.bluetooth_tx.send(command).is_err() {
            warn!("Bluetooth worker command channel is closed");
            self.notify_error(
                self.strings.status_error,
                self.strings.status_bluetooth_unavailable.to_owned(),
            );
        }
    }

    fn send_audio_command(&self, command: AudioCommand) {
        if self.audio_tx.send(command).is_err() {
            warn!("audio worker command channel is closed");
            self.notify_error(
                self.strings.status_error,
                self.strings.status_audio_unavailable.to_owned(),
            );
        }
    }

    fn clear_quick_panel_state(&mut self) {
        self.wifi_join = None;
        if let Some(prompt) = self.bluetooth_prompt.take() {
            self.bluetooth_broker
                .resolve(prompt.id, cancel_agent_reply(&prompt.kind));
        }
        self.bluetooth_prompt_input.clear();
        self.bluetooth_prompt_error = None;
        self.bluetooth_notice = None;
    }

    fn close_quick_panel(&mut self) -> Task<Message> {
        let was_bluetooth = self.quick_panel == Some(QuickPanelKind::Bluetooth);
        self.clear_quick_panel_state();
        if was_bluetooth && self.bluetooth_snapshot.discovering {
            self.send_bluetooth_command(BluetoothCommand::SetDiscovering(false));
        }
        self.quick_panel = None;
        if let Some(window) = self.quick_panel_window.take() {
            self.windows.remove(&window);
            iced::window::close(window)
        } else {
            Task::none()
        }
    }

    fn request_quick_panel(&mut self, kind: QuickPanelKind) -> Task<Message> {
        if self.lock.phase != LockPhase::Unlocked {
            return Task::none();
        }
        if self.quick_panel == Some(kind) {
            return self.close_quick_panel();
        }
        let mut tasks = vec![
            self.close_quick_panel(),
            self.close_launcher(),
            self.close_session_menu(),
            self.close_dock_menu(),
            self.close_tray_menu(),
        ];
        self.quick_panel = Some(kind);
        self.clear_quick_panel_state();
        match kind {
            QuickPanelKind::Wifi => {
                if self.network_snapshot.available {
                    self.send_network_command(NetworkCommand::Refresh);
                }
            }
            QuickPanelKind::Bluetooth => {
                if self.bluetooth_snapshot.available {
                    self.send_bluetooth_command(BluetoothCommand::Refresh);
                }
            }
            QuickPanelKind::Volume => {
                self.send_audio_command(AudioCommand::Refresh);
            }
        }
        tasks.push(self.reconcile_windows());
        Task::batch(tasks)
    }

    fn click_wifi_network(&mut self, index: usize) -> Task<Message> {
        if self.quick_panel != Some(QuickPanelKind::Wifi) || !self.network_snapshot.available {
            return Task::none();
        }
        let Some(network) = self.network_snapshot.networks.get(index).cloned() else {
            return Task::none();
        };
        if network.active {
            return Task::none();
        }
        if network.secured {
            self.wifi_join = Some(WifiJoinState {
                ssid: network.ssid,
                secured: true,
                password: String::new(),
            });
            return operation::focus(self.wifi_password_input_id.clone());
        }
        self.send_network_command(NetworkCommand::Connect {
            ssid: network.ssid,
            password: String::new(),
            secured: false,
        });
        Task::none()
    }

    fn submit_wifi_join(&mut self) -> Task<Message> {
        let Some(join) = self.wifi_join.take() else {
            return Task::none();
        };
        let WifiJoinState {
            ssid,
            secured,
            password,
        } = join;
        self.send_network_command(NetworkCommand::Connect {
            ssid,
            password,
            secured,
        });
        Task::none()
    }

    fn handle_bluetooth_event(&mut self, event: BluetoothEvent) -> Task<Message> {
        match event {
            BluetoothEvent::Snapshot(snapshot) => {
                self.bluetooth_snapshot = snapshot;
                Task::none()
            }
            BluetoothEvent::Notice(kind) => {
                self.bluetooth_notice = Some(kind);
                Task::none()
            }
            BluetoothEvent::PromptCancelled => {
                self.bluetooth_prompt = None;
                self.bluetooth_prompt_input.clear();
                self.bluetooth_prompt_error = None;
                Task::none()
            }
            BluetoothEvent::Prompt(prompt) => {
                if self.quick_panel != Some(QuickPanelKind::Bluetooth) {
                    self.bluetooth_broker
                        .resolve(prompt.id, cancel_agent_reply(&prompt.kind));
                    return Task::none();
                }
                let needs_input = matches!(
                    prompt.kind,
                    AgentPromptKind::Passkey | AgentPromptKind::PinCode
                );
                self.bluetooth_prompt = Some(prompt);
                self.bluetooth_prompt_input.clear();
                self.bluetooth_prompt_error = None;
                self.bluetooth_notice = None;
                if needs_input {
                    operation::focus(self.bluetooth_prompt_input_id.clone())
                } else {
                    Task::none()
                }
            }
        }
    }

    fn click_bluetooth_device(&mut self, index: usize) -> Task<Message> {
        if self.quick_panel != Some(QuickPanelKind::Bluetooth) || !self.bluetooth_snapshot.available
        {
            return Task::none();
        }
        let Some(device) = self.bluetooth_snapshot.devices.get(index).cloned() else {
            return Task::none();
        };
        self.bluetooth_notice = None;
        let command = if device.connected {
            BluetoothCommand::Disconnect(device.path)
        } else if device.paired {
            BluetoothCommand::Connect(device.path)
        } else {
            BluetoothCommand::Pair(device.path)
        };
        self.send_bluetooth_command(command);
        Task::none()
    }

    fn resolve_bluetooth_prompt(&mut self, reply: AgentReply) {
        if let Some(prompt) = self.bluetooth_prompt.take() {
            self.bluetooth_broker.resolve(prompt.id, reply);
        }
        self.bluetooth_prompt_input.clear();
        self.bluetooth_prompt_error = None;
    }

    fn confirm_bluetooth_prompt(&mut self) -> Task<Message> {
        if self
            .bluetooth_prompt
            .as_ref()
            .is_some_and(|prompt| matches!(prompt.kind, AgentPromptKind::Confirm { .. }))
        {
            self.resolve_bluetooth_prompt(AgentReply::Confirm(true));
        }
        Task::none()
    }

    fn submit_bluetooth_prompt(&mut self) -> Task<Message> {
        let Some(kind) = self
            .bluetooth_prompt
            .as_ref()
            .map(|prompt| prompt.kind.clone())
        else {
            return Task::none();
        };
        match kind {
            AgentPromptKind::Confirm { .. } => {
                self.resolve_bluetooth_prompt(AgentReply::Confirm(true));
            }
            AgentPromptKind::Passkey => match self.bluetooth_prompt_input.trim().parse::<u32>() {
                Ok(passkey) => {
                    self.resolve_bluetooth_prompt(AgentReply::Passkey(Some(passkey)));
                }
                Err(_) => {
                    self.bluetooth_prompt_error = Some(self.strings.status_error.to_owned());
                }
            },
            AgentPromptKind::PinCode => {
                let pin = self.bluetooth_prompt_input.trim();
                if pin.is_empty() {
                    self.bluetooth_prompt_error = Some(self.strings.status_error.to_owned());
                } else {
                    self.resolve_bluetooth_prompt(AgentReply::PinCode(Some(pin.to_owned())));
                }
            }
        }
        Task::none()
    }

    fn cancel_bluetooth_prompt(&mut self) -> Task<Message> {
        if let Some(prompt) = self.bluetooth_prompt.take() {
            self.bluetooth_broker
                .resolve(prompt.id, cancel_agent_reply(&prompt.kind));
        }
        self.bluetooth_prompt_input.clear();
        self.bluetooth_prompt_error = None;
        Task::none()
    }

    fn update_desktop_icons(&mut self, icons: Vec<DesktopIcon>) -> Task<Message> {
        let selected_path = self
            .desktop_selected
            .and_then(|index| self.desktop_icons.get(index).map(|icon| icon.path.clone()));
        self.desktop_icons = icons;
        self.desktop_selected = selected_path
            .and_then(|path| self.desktop_icons.iter().position(|icon| icon.path == path));
        self.desktop_last_click = None;
        Task::none()
    }

    fn click_desktop_icon(&mut self, index: usize) -> Task<Message> {
        if self.desktop_icons.get(index).is_none() {
            return Task::none();
        }
        let now = Instant::now();
        let double_click = self.desktop_selected == Some(index)
            && self
                .desktop_last_click
                .is_some_and(|(last_index, last_time)| {
                    last_index == index
                        && now.saturating_duration_since(last_time) <= DESKTOP_DOUBLE_CLICK
                });
        self.desktop_selected = Some(index);
        if double_click {
            self.desktop_last_click = None;
            return self.open_desktop_icon_at(index);
        }
        self.desktop_last_click = Some((index, now));
        Task::none()
    }

    fn open_desktop_icon_at(&mut self, index: usize) -> Task<Message> {
        let Some(icon) = self.desktop_icons.get(index).cloned() else {
            return Task::none();
        };
        if let Err(error) = open_desktop_icon(&icon) {
            warn!(
                path = %icon.path.display(),
                %error,
                "failed to open desktop item"
            );
            self.notify_error(self.strings.desktop_open_failed, error);
        }
        Task::none()
    }

    fn focus_toplevel_or_launch(
        &mut self,
        match_app_ids: &[&str],
        program: &str,
        args: &[&str],
    ) -> Task<Message> {
        if let Some(toplevel) = self.wm_state.toplevels.values().find(|toplevel| {
            match_app_ids
                .iter()
                .any(|candidate| toplevel.app_id.eq_ignore_ascii_case(candidate))
        }) {
            if self
                .wm_commands
                .unbounded_send(WmIpcCommand::FocusToplevel(toplevel.id))
                .is_err()
            {
                warn!("compositor IPC command channel is closed");
            }
            return Task::none();
        }
        if let Err(error) = spawn_program(program, args) {
            warn!(program, %error, "dock application launch failed");
            self.notify_error(self.strings.launch_failed, error);
        }
        Task::none()
    }

    fn app_matches_id(app: &Application, app_id: &str) -> bool {
        app.matches_window_app_id(app_id)
    }

    fn dock_display_key(
        kind: &DockDisplayKind,
        applications: &[Application],
    ) -> Option<DockDisplayKey> {
        match kind {
            DockDisplayKind::Terminal => Some(DockDisplayKey::Static(DOCK_TERMINAL_ID.to_owned())),
            DockDisplayKind::Files => Some(DockDisplayKey::Static(DOCK_FILES_ID.to_owned())),
            DockDisplayKind::Settings => Some(DockDisplayKey::Static(SETTINGS_APP_ID.to_owned())),
            DockDisplayKind::Application(index) => applications
                .get(*index)
                .map(|app| DockDisplayKey::Static(app.desktop_id.clone())),
            DockDisplayKind::Running { key, .. } => Some(DockDisplayKey::Running(key.clone())),
        }
    }

    fn dock_entry_matches_app_id(&self, kind: &DockEntryKind, app_id: &str) -> bool {
        let app_id = app_id.trim();
        if app_id.is_empty() {
            return false;
        }
        match kind {
            DockEntryKind::Terminal => app_id.eq_ignore_ascii_case(DOCK_TERMINAL_ID),
            DockEntryKind::Files => app_id.eq_ignore_ascii_case(DOCK_FILES_ID),
            DockEntryKind::Settings => app_id.eq_ignore_ascii_case(SETTINGS_APP_ID),
            DockEntryKind::Application(index) => self
                .applications
                .get(*index)
                .is_some_and(|app| Self::app_matches_id(app, app_id)),
        }
    }

    fn static_dock_entry_focused(
        &self,
        kind: &DockEntryKind,
        focused_app_id: Option<&str>,
    ) -> bool {
        focused_app_id.is_some_and(|focused| self.dock_entry_matches_app_id(kind, focused))
    }

    fn dock_display_entries(&self) -> Vec<DockDisplayEntry> {
        let focused_toplevel = self.wm_state.focused_toplevel;
        let focused_app_id = focused_toplevel
            .and_then(|id| self.wm_state.toplevels.get(&id))
            .map(|toplevel| toplevel.app_id.trim().to_ascii_lowercase())
            .filter(|app_id| !app_id.is_empty());
        let mut entries = Vec::new();
        for kind in &self.dock_entries {
            let display_kind = match kind {
                DockEntryKind::Terminal => DockDisplayKind::Terminal,
                DockEntryKind::Files => DockDisplayKind::Files,
                DockEntryKind::Settings => DockDisplayKind::Settings,
                DockEntryKind::Application(index) => DockDisplayKind::Application(*index),
            };
            entries.push(DockDisplayEntry {
                kind: display_kind,
                focused: self.static_dock_entry_focused(kind, focused_app_id.as_deref()),
                open_windows: self
                    .wm_state
                    .toplevels
                    .values()
                    .filter(|toplevel| self.dock_entry_matches_app_id(kind, &toplevel.app_id))
                    .count(),
            });
        }
        struct RunningGroup {
            key: String,
            app_index: Option<usize>,
            label: String,
            toplevels: Vec<(u64, bool)>,
        }
        let mut groups: Vec<RunningGroup> = Vec::new();
        for toplevel in self.wm_state.toplevels.values() {
            let raw_app_id = toplevel.app_id.trim();
            if raw_app_id.is_empty() {
                continue;
            }
            let normalized = raw_app_id.to_ascii_lowercase();
            if self
                .dock_entries
                .iter()
                .any(|kind| self.dock_entry_matches_app_id(kind, raw_app_id))
            {
                continue;
            }
            let app_index = self
                .applications
                .iter()
                .position(|app| Self::app_matches_id(app, raw_app_id));
            let label = app_index
                .and_then(|index| self.applications.get(index))
                .map(|app| app.name.clone())
                .unwrap_or_else(|| raw_app_id.to_owned());
            if let Some(group) = groups.iter_mut().find(|group| group.key == normalized) {
                group
                    .toplevels
                    .push((toplevel.id, focused_toplevel == Some(toplevel.id)));
            } else {
                groups.push(RunningGroup {
                    key: normalized,
                    app_index,
                    label,
                    toplevels: vec![(toplevel.id, focused_toplevel == Some(toplevel.id))],
                });
            }
        }
        groups.sort_by(|a, b| {
            a.label
                .to_ascii_lowercase()
                .cmp(&b.label.to_ascii_lowercase())
                .then_with(|| a.key.cmp(&b.key))
        });
        for group in groups {
            let focused = group.toplevels.iter().any(|(_, focused)| *focused);
            let toplevel = group
                .toplevels
                .iter()
                .find(|(_, focused)| *focused)
                .map(|(id, _)| *id)
                .or_else(|| group.toplevels.iter().map(|(id, _)| *id).min());
            let Some(toplevel) = toplevel else {
                continue;
            };
            entries.push(DockDisplayEntry {
                kind: DockDisplayKind::Running {
                    key: group.key,
                    toplevel,
                    app_index: group.app_index,
                },
                focused,
                open_windows: group.toplevels.len(),
            });
        }
        if !self.dock_runtime_order.is_empty() {
            let order: HashMap<&DockDisplayKey, usize> = self
                .dock_runtime_order
                .iter()
                .enumerate()
                .map(|(position, key)| (key, position))
                .collect();
            entries.sort_by_key(|entry| {
                Self::dock_display_key(&entry.kind, &self.applications)
                    .and_then(|key| order.get(&key).copied())
                    .unwrap_or(usize::MAX)
            });
        }
        entries
    }

    fn activate_dock_entry(&mut self, index: usize) -> Task<Message> {
        let entries = self.dock_display_entries();
        let Some(entry) = entries.get(index) else {
            return Task::none();
        };
        match entry.kind.clone() {
            DockDisplayKind::Terminal => {
                self.focus_toplevel_or_launch(&["foxycat-terminal"], "foxycat-terminal", &[])
            }
            DockDisplayKind::Files => {
                self.focus_toplevel_or_launch(&["foxycat-files"], "foxycat-files", &[])
            }
            DockDisplayKind::Settings => {
                if let Some(toplevel) = self
                    .wm_state
                    .toplevels
                    .values()
                    .find(|toplevel| toplevel.app_id.eq_ignore_ascii_case(SETTINGS_APP_ID))
                {
                    if self
                        .wm_commands
                        .unbounded_send(WmIpcCommand::FocusToplevel(toplevel.id))
                        .is_err()
                    {
                        warn!("compositor IPC command channel is closed");
                    }
                    Task::none()
                } else {
                    self.open_settings()
                }
            }
            DockDisplayKind::Application(app_index) => {
                let Some(app) = self.applications.get(app_index).cloned() else {
                    return Task::none();
                };
                if let Some(toplevel) = self
                    .wm_state
                    .toplevels
                    .values()
                    .find(|toplevel| Self::app_matches_id(&app, &toplevel.app_id))
                {
                    if self
                        .wm_commands
                        .unbounded_send(WmIpcCommand::FocusToplevel(toplevel.id))
                        .is_err()
                    {
                        warn!("compositor IPC command channel is closed");
                    }
                    return Task::none();
                }
                if let Err(error) = spawn_application(&app) {
                    warn!(desktop_id = %app.desktop_id, %error, "dock application launch failed");
                    self.notify_error(self.strings.launch_failed, error);
                }
                Task::none()
            }
            DockDisplayKind::Running { toplevel, .. } => {
                if self
                    .wm_commands
                    .unbounded_send(WmIpcCommand::FocusToplevel(toplevel))
                    .is_err()
                {
                    warn!("compositor IPC command channel is closed");
                }
                Task::none()
            }
        }
    }

    fn toggle_launcher_pin(&mut self, app_index: usize) -> Task<Message> {
        let Some(app) = self.applications.get(app_index).cloned() else {
            return Task::none();
        };
        if Self::app_is_builtin(&app) {
            return Task::none();
        }
        let should_pin = !self.is_app_pinned(app_index);
        match self.set_app_pinned(app_index, should_pin) {
            Ok(()) => {
                self.launcher.error = None;
                self.reconcile_windows()
            }
            Err(error) => {
                warn!(desktop_id = %app.desktop_id, %error, "failed to update dock pinning");
                self.launcher.error = Some(format!("{}: {error}", self.strings.dock_update_failed));
                Task::none()
            }
        }
    }

    fn app_is_builtin(app: &Application) -> bool {
        Self::app_matches_id(app, DOCK_TERMINAL_ID)
            || Self::app_matches_id(app, DOCK_FILES_ID)
            || Self::app_matches_id(app, SETTINGS_APP_ID)
    }

    fn is_app_pinned(&self, app_index: usize) -> bool {
        self.applications.get(app_index).is_some_and(|app| {
            self.config
                .dock
                .pinned
                .iter()
                .any(|desktop_id| desktop_id == &app.desktop_id)
        })
    }

    fn dock_static_order_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .dock_entries
            .iter()
            .filter_map(|kind| dock_entry_id(kind, &self.applications).map(str::to_owned))
            .collect();
        for desktop_id in &self.config.dock.pinned {
            if !keys.iter().any(|key| key == desktop_id) {
                keys.push(desktop_id.clone());
            }
        }
        keys
    }

    fn set_app_pinned(&mut self, app_index: usize, should_pin: bool) -> Result<(), String> {
        let Some(app) = self.applications.get(app_index) else {
            return Err("application is no longer available".to_owned());
        };
        if Self::app_is_builtin(app) {
            return Ok(());
        }
        let desktop_id = app.desktop_id.clone();
        let mut pinned = self.config.dock.pinned.clone();
        let mut order = self.dock_static_order_keys();
        if should_pin {
            if !pinned.iter().any(|id| id == &desktop_id) {
                pinned.push(desktop_id.clone());
            }
            if !order.iter().any(|id| id == &desktop_id) {
                order.push(desktop_id.clone());
            }
        } else {
            pinned.retain(|id| id != &desktop_id);
            order.retain(|id| id != &desktop_id);
        }
        crate::settings::save_dock_config(&self.settings_paths, &pinned, &order)?;
        self.config.dock.pinned = pinned;
        self.config.dock.order = order;
        self.dock_entries = resolve_dock_entries(&self.config, &self.applications);
        self.dock_runtime_order.clear();
        Ok(())
    }

    fn dock_item_extent(&self) -> f32 {
        DOCK_ICON_SIZE + 2.0 * (self.tokens.spacing.small + self.tokens.spacing.xs)
    }

    fn primary_output_width(&self) -> u32 {
        self.primary_output_id()
            .and_then(|id| self.outputs.get(&id))
            .map(OutputSnapshot::width)
            .unwrap_or(1280)
    }

    fn dock_left_offset(&self, output_width: u32) -> f32 {
        (output_width.saturating_sub(self.dock_width(output_width)) / 2) as f32
    }

    fn dock_slot_center_in_output_x(&self, output_width: u32, index: usize) -> Option<f32> {
        self.dock_slot_center_x(output_width, index)
            .map(|local| self.dock_left_offset(output_width) + local)
    }

    fn dock_slot_center_x(&self, output_width: u32, index: usize) -> Option<f32> {
        let count = self.dock_display_entries().len();
        if index >= count {
            return None;
        }
        let dock_width = self.dock_width(output_width) as f32;
        let item = self.dock_item_extent();
        let spacing = self.tokens.spacing.medium;
        let row_width = item * count as f32 + spacing * count.saturating_sub(1) as f32;
        let available = (dock_width - DOCK_PADDING * 2.0).max(0.0);
        let start = DOCK_PADDING + ((available - row_width) / 2.0).max(0.0);
        Some(start + index as f32 * (item + spacing) + item / 2.0)
    }

    fn dock_slot_at_x(&self, output_width: u32, x: f32) -> usize {
        let count = self.dock_display_entries().len();
        if count == 0 {
            return 0;
        }
        let dock_width = self.dock_width(output_width) as f32;
        let item = self.dock_item_extent();
        let spacing = self.tokens.spacing.medium;
        let row_width = item * count as f32 + spacing * count.saturating_sub(1) as f32;
        let available = (dock_width - DOCK_PADDING * 2.0).max(0.0);
        let start = DOCK_PADDING + ((available - row_width) / 2.0).max(0.0);
        let stride = item + spacing;
        let raw = ((x - (start + item / 2.0)) / stride).round();
        raw.clamp(0.0, (count - 1) as f32) as usize
    }

    fn dock_entry_pressed(&mut self, index: usize) {
        if self.lock.phase != LockPhase::Unlocked || !self.config.dock.enabled {
            return;
        }
        let entries = self.dock_display_entries();
        if index >= entries.len() {
            return;
        }
        let output_width = self.primary_output_width();
        let start_x = self
            .dock
            .pointer
            .map(|(x, _)| x)
            .or_else(|| self.dock_slot_center_x(output_width, index))
            .unwrap_or(0.0);
        self.dock.drag = Some(DockDrag {
            source: index,
            start_x,
            dragging: false,
            target: index,
        });
    }

    fn dock_pointer_moved(&mut self, point: Point) {
        self.dock.pointer = Some((point.x, point.y));
        let Some(mut drag) = self.dock.drag else {
            return;
        };
        let entry_count = self.dock_display_entries().len();
        if entry_count == 0 {
            return;
        }
        if !drag.dragging && (point.x - drag.start_x).abs() >= DOCK_DRAG_THRESHOLD {
            drag.dragging = true;
        }
        if drag.dragging {
            let output_width = self.primary_output_width();
            drag.target = self
                .dock_slot_at_x(output_width, point.x)
                .min(entry_count - 1);
        }
        self.dock.drag = Some(drag);
    }

    fn dock_pointer_released(&mut self) -> Task<Message> {
        let Some(drag) = self.dock.drag.take() else {
            return Task::none();
        };
        if drag.dragging {
            let entry_count = self.dock_display_entries().len();
            if drag.source < entry_count && drag.target < entry_count && drag.source != drag.target
            {
                return self.reorder_dock_entries(drag.source, drag.target);
            }
            return Task::none();
        }
        let output_width = self.primary_output_width();
        let release_index = self
            .dock
            .pointer
            .map(|(x, _)| self.dock_slot_at_x(output_width, x))
            .unwrap_or(drag.source);
        if release_index == drag.source {
            Task::done(Message::DockEntryActivated(drag.source))
        } else {
            Task::none()
        }
    }

    fn reorder_dock_entries(&mut self, source: usize, target: usize) -> Task<Message> {
        let entries = self.dock_display_entries();
        if source >= entries.len() || target >= entries.len() || source == target {
            return Task::none();
        }
        let mut keys: Vec<DockDisplayKey> = entries
            .iter()
            .filter_map(|entry| Self::dock_display_key(&entry.kind, &self.applications))
            .collect();
        if source >= keys.len() {
            return Task::none();
        }
        let moved = keys.remove(source);
        keys.insert(target.min(keys.len()), moved);
        let resolved_static_keys: Vec<String> = keys
            .iter()
            .filter_map(|key| match key {
                DockDisplayKey::Static(id) => Some(id.clone()),
                DockDisplayKey::Running(_) => None,
            })
            .collect();
        let current_static_keys: Vec<String> = self
            .dock_entries
            .iter()
            .filter_map(|kind| dock_entry_id(kind, &self.applications).map(str::to_owned))
            .collect();
        let static_order_changed = resolved_static_keys != current_static_keys;
        if static_order_changed {
            let mut order = resolved_static_keys;
            for id in self.dock_static_order_keys() {
                if !order.contains(&id) {
                    order.push(id);
                }
            }
            if let Err(error) = crate::settings::save_dock_config(
                &self.settings_paths,
                &self.config.dock.pinned.clone(),
                &order,
            ) {
                warn!(%error, "failed to save dock order");
                self.notify_error(self.strings.dock_update_failed, error);
                return Task::none();
            }
            self.config.dock.order = order;
            self.dock_entries = resolve_dock_entries(&self.config, &self.applications);
        }
        self.dock_runtime_order = keys;
        self.launcher.error = None;
        self.reconcile_windows()
    }

    fn dock_menu_target_for_display(display: &DockDisplayKind) -> DockMenuTarget {
        match display {
            DockDisplayKind::Terminal => DockMenuTarget::Terminal,
            DockDisplayKind::Files => DockMenuTarget::Files,
            DockDisplayKind::Settings => DockMenuTarget::Settings,
            DockDisplayKind::Application(index) => DockMenuTarget::Application(*index),
            DockDisplayKind::Running { key, app_index, .. } => DockMenuTarget::Running {
                key: key.clone(),
                app_index: *app_index,
            },
        }
    }

    fn dock_menu_target_for_entry(&self, index: usize) -> Option<DockMenuTarget> {
        self.dock_display_entries()
            .get(index)
            .map(|entry| Self::dock_menu_target_for_display(&entry.kind))
    }

    fn dock_menu_entry_index(&self, target: &DockMenuTarget) -> Option<usize> {
        self.dock_display_entries()
            .iter()
            .position(|entry| match (&entry.kind, target) {
                (DockDisplayKind::Terminal, DockMenuTarget::Terminal)
                | (DockDisplayKind::Files, DockMenuTarget::Files)
                | (DockDisplayKind::Settings, DockMenuTarget::Settings) => true,
                (DockDisplayKind::Application(left), DockMenuTarget::Application(right)) => {
                    left == right
                }
                (
                    DockDisplayKind::Running { key: left, .. },
                    DockMenuTarget::Running { key: right, .. },
                ) => left == right,
                _ => false,
            })
    }

    fn open_tray_menu(&mut self, menu: TrayContextMenu) -> Task<Message> {
        if self.lock.phase != LockPhase::Unlocked {
            return Task::none();
        }
        let mut tasks = vec![
            self.close_launcher(),
            self.close_quick_panel(),
            self.close_session_menu(),
            self.close_dock_menu(),
        ];
        self.tray_menu = Some(menu);
        tasks.push(self.reconcile_windows());
        Task::batch(tasks)
    }

    fn close_tray_menu(&mut self) -> Task<Message> {
        self.tray_menu = None;
        if let Some(window) = self.tray_menu_window.take() {
            self.windows.remove(&window);
            iced::window::close(window)
        } else {
            Task::none()
        }
    }

    fn select_tray_menu_item(&mut self, item_id: i32) -> Task<Message> {
        let Some(menu) = self.tray_menu.take() else {
            return Task::none();
        };
        let close = if let Some(window) = self.tray_menu_window.take() {
            self.windows.remove(&window);
            iced::window::close(window)
        } else {
            Task::none()
        };
        self.tray_handle.dispatch(TrayCommand::MenuEvent {
            key: menu.key,
            menu_path: menu.object_path,
            item_id,
        });
        close
    }

    fn open_dock_menu(&mut self, index: usize) -> Task<Message> {
        if self.lock.phase != LockPhase::Unlocked || !self.config.dock.enabled {
            return Task::none();
        }
        let Some(target) = self.dock_menu_target_for_entry(index) else {
            return Task::none();
        };
        let output_width = self.primary_output_width();
        let anchor_x = self
            .dock_slot_center_in_output_x(output_width, index)
            .unwrap_or(output_width as f32 / 2.0);
        let mut tasks = vec![
            self.close_launcher(),
            self.close_quick_panel(),
            self.close_session_menu(),
            self.close_tray_menu(),
        ];
        self.dock_menu = DockMenuState {
            target: Some(target),
            anchor_x,
        };
        self.dock.hovered = false;
        self.dock.hovered_entry = None;
        self.dock.pointer = None;
        self.dock.drag = None;
        tasks.push(self.reconcile_windows());
        Task::batch(tasks)
    }

    fn close_dock_menu(&mut self) -> Task<Message> {
        let was_open = self.dock_menu.target.take().is_some();
        self.dock_menu.anchor_x = 0.0;
        self.dock.hovered_entry = None;
        let task = if let Some(window) = self.dock_menu_window.take() {
            self.windows.remove(&window);
            iced::window::close(window)
        } else {
            Task::none()
        };
        if was_open && !self.dock.hovered {
            self.schedule_dock_hide_timer();
        }
        task
    }

    fn schedule_dock_hide_timer(&mut self) {
        self.dock.hide_generation = self.dock.hide_generation.wrapping_add(1).max(1);
        let generation = self.dock.hide_generation;
        let sender = self.dock_tick_tx.clone();
        let _ = std::thread::Builder::new()
            .name("foxycat-shell-dock-hide".to_owned())
            .spawn(move || {
                std::thread::sleep(DOCK_HIDE_DELAY);
                let _ = sender.unbounded_send(DockTick {
                    generation,
                    kind: DockTickKind::Hide,
                });
            });
    }

    fn dock_menu_open(&mut self) -> Task<Message> {
        let Some(target) = self.dock_menu.target.clone() else {
            return Task::none();
        };
        let Some(index) = self.dock_menu_entry_index(&target) else {
            return self.close_dock_menu();
        };
        let close = self.close_dock_menu();
        let activate = self.activate_dock_entry(index);
        Task::batch([close, activate])
    }

    fn dock_menu_toggle_pin(&mut self) -> Task<Message> {
        let Some(target) = self.dock_menu.target.clone() else {
            return Task::none();
        };
        let app_index = match target {
            DockMenuTarget::Application(index)
            | DockMenuTarget::Running {
                app_index: Some(index),
                ..
            } => index,
            _ => return Task::none(),
        };
        let should_pin = !self.is_app_pinned(app_index);
        match self.set_app_pinned(app_index, should_pin) {
            Ok(()) => {
                let close = self.close_dock_menu();
                let reconcile = self.reconcile_windows();
                Task::batch([close, reconcile])
            }
            Err(error) => {
                warn!(%error, "failed to update dock pinning from dock menu");
                self.notify_error(self.strings.dock_update_failed, error);
                Task::none()
            }
        }
    }

    fn dock_menu_target_static(target: &DockMenuTarget) -> bool {
        matches!(
            target,
            DockMenuTarget::Terminal
                | DockMenuTarget::Files
                | DockMenuTarget::Settings
                | DockMenuTarget::Application(_)
        )
    }

    fn dock_menu_windows(
        &self,
        target: &DockMenuTarget,
    ) -> Vec<(u64, String, Option<String>, bool)> {
        let focused = self.wm_state.focused_toplevel;
        let mut windows: Vec<(u64, String, Option<String>, bool)> = self
            .wm_state
            .toplevels
            .values()
            .filter(|toplevel| {
                let app_id = toplevel.app_id.trim();
                match target {
                    DockMenuTarget::Terminal => app_id.eq_ignore_ascii_case(DOCK_TERMINAL_ID),
                    DockMenuTarget::Files => app_id.eq_ignore_ascii_case(DOCK_FILES_ID),
                    DockMenuTarget::Settings => app_id.eq_ignore_ascii_case(SETTINGS_APP_ID),
                    DockMenuTarget::Application(index) => self
                        .applications
                        .get(*index)
                        .is_some_and(|app| Self::app_matches_id(app, app_id)),
                    DockMenuTarget::Running { key, app_index } => {
                        app_id.eq_ignore_ascii_case(key)
                            || (*app_index)
                                .and_then(|index| self.applications.get(index))
                                .is_some_and(|app| Self::app_matches_id(app, app_id))
                    }
                }
            })
            .map(|toplevel| {
                let title = if toplevel.title.trim().is_empty() {
                    self.strings.dock_untitled_window.to_owned()
                } else {
                    truncate_title(toplevel.title.trim(), MAX_TITLE_CHARS)
                };
                let workspace = toplevel
                    .workspace_id
                    .and_then(|id| self.wm_state.workspaces.get(&id))
                    .map(|workspace| workspace.name.clone());
                (toplevel.id, title, workspace, focused == Some(toplevel.id))
            })
            .collect();
        windows.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.0.cmp(&b.0)));
        windows
    }

    fn dock_width(&self, output_width: u32) -> u32 {
        let count = self.dock_display_entries().len().max(1) as f32;
        let spacing = self.tokens.spacing.medium * (count - 1.0);
        let item = self.dock_item_extent();
        let needed = DOCK_PADDING * 2.0 + item * count + spacing;
        let maximum = output_width.saturating_sub(24).max(120) as f32;
        needed.ceil().clamp(160.0, maximum) as u32
    }

    fn dock_layer_settings(&self, output_id: u32, output_width: u32) -> NewLayerShellSettings {
        NewLayerShellSettings {
            size: LayerSize::px(self.dock_width(output_width), DOCK_HEIGHT as u32),
            layer: Layer::Top,
            anchor: Anchor::Bottom | Anchor::Left,
            exclusive_zone: None,
            margin: Some(self.dock_margin_for()),
            keyboard_interactivity: KeyboardInteractivity::None,
            output_option: OutputOption::GlobalName(output_id),
            ..Default::default()
        }
    }

    fn dock_margin_for(&self) -> Margin {
        let width = self
            .primary_output_id()
            .and_then(|id| self.outputs.get(&id))
            .map(OutputSnapshot::width)
            .unwrap_or(1280);
        let dock_width = self.dock_width(width);
        let left = ((width.saturating_sub(dock_width)) / 2) as i32;
        let hidden = -(DOCK_HEIGHT - DOCK_REVEAL_STRIP);
        let shown = if self.config.panel.is_bottom() {
            self.panel_height as f32 + 8.0
        } else {
            8.0
        };
        let bottom = hidden + (shown - hidden) * self.dock.progress;
        Margin {
            top: 0,
            right: 0,
            bottom: bottom.round() as i32,
            left,
        }
    }

    fn apply_dock_margin(&mut self) -> Task<Message> {
        let margin = self.dock_margin_for();
        self.dock_margin = Some(margin);
        let dock_window = self
            .windows
            .iter()
            .find_map(|(window, role)| matches!(role, WindowRole::Dock { .. }).then_some(*window));
        if let Some(window) = dock_window {
            Task::done(Message::DockMargin { window, margin })
        } else {
            Task::none()
        }
    }

    fn start_dock_slide(&mut self, show: bool) {
        self.dock.slide_generation = self.dock.slide_generation.wrapping_add(1).max(1);
        let generation = self.dock.slide_generation;
        let kind = if show {
            DockTickKind::SlideUp
        } else {
            DockTickKind::SlideDown
        };
        let sender = self.dock_tick_tx.clone();
        let _ = std::thread::Builder::new()
            .name("foxycat-shell-dock-slide".to_owned())
            .spawn(move || {
                for _ in 0..DOCK_SLIDE_FRAMES {
                    std::thread::sleep(DOCK_SLIDE_INTERVAL);
                    if sender
                        .unbounded_send(DockTick { generation, kind })
                        .is_err()
                    {
                        break;
                    }
                }
            });
    }

    fn dock_pointer_entered(&mut self) -> Task<Message> {
        if self.lock.phase != LockPhase::Unlocked || !self.config.dock.enabled {
            return Task::none();
        }
        self.dock.hovered = true;
        self.dock.hide_generation = self.dock.hide_generation.wrapping_add(1).max(1);
        if self.dock.progress < 1.0 {
            self.start_dock_slide(true);
        }
        Task::none()
    }

    fn dock_pointer_left(&mut self) -> Task<Message> {
        self.dock.hovered = false;
        self.dock.hovered_entry = None;
        self.dock.pointer = None;
        self.dock.drag = None;
        self.schedule_dock_hide_timer();
        Task::none()
    }

    fn handle_dock_tick(&mut self, tick: DockTick) -> Task<Message> {
        const STEP: f32 = 1.0 / DOCK_SLIDE_FRAMES as f32;
        match tick.kind {
            DockTickKind::Hide => {
                if tick.generation == self.dock.hide_generation
                    && !self.dock.hovered
                    && self.dock_menu.target.is_none()
                    && self.dock.drag.is_none()
                    && self.lock.phase == LockPhase::Unlocked
                    && self.dock.progress > 0.0
                {
                    self.start_dock_slide(false);
                }
                Task::none()
            }
            DockTickKind::SlideUp => {
                if tick.generation != self.dock.slide_generation {
                    return Task::none();
                }
                self.dock.progress = (self.dock.progress + STEP).min(1.0);
                self.apply_dock_margin()
            }
            DockTickKind::SlideDown => {
                if tick.generation != self.dock.slide_generation {
                    return Task::none();
                }
                self.dock.progress = (self.dock.progress - STEP).max(0.0);
                self.apply_dock_margin()
            }
        }
    }

    fn reset_dock_hidden(&mut self) {
        self.dock.hovered = false;
        self.dock.hovered_entry = None;
        self.dock.pointer = None;
        self.dock.drag = None;
        self.dock.progress = 0.0;
        self.dock.slide_generation = self.dock.slide_generation.wrapping_add(1).max(1);
        self.dock.hide_generation = self.dock.hide_generation.wrapping_add(1).max(1);
        self.dock_margin = None;
    }

    fn clear_settings_banners(&mut self) {
        self.settings.save_error = None;
        self.settings.wm_reload_error = None;
    }

    fn open_settings(&mut self) -> Task<Message> {
        if self.lock.phase != LockPhase::Unlocked {
            return Task::none();
        }
        let close_overlays = Task::batch([
            self.close_quick_panel(),
            self.close_session_menu(),
            self.close_dock_menu(),
            self.close_tray_menu(),
        ]);
        if self.settings_window.is_some() {
            return close_overlays;
        }
        let form = load_settings_form(&self.settings_paths, |key| std::env::var_os(key));
        self.settings = SettingsWindowState {
            form,
            errors: SettingsErrors::default(),
            save_error: None,
            wm_reload_error: None,
            section: SettingsSection::Shell,
        };
        let id = window::Id::unique();
        self.settings_window = Some(id);
        info!(
            window = ?id,
            user_config = %self.settings_paths.user_dir.display(),
            "opening settings window"
        );
        let settings = IcedXdgWindowSettings {
            size: Some(PixelSize::px(SETTINGS_WIDTH, SETTINGS_HEIGHT)),
            app_id: Some(SETTINGS_APP_ID.to_owned()),
            ..Default::default()
        };
        Task::batch([
            close_overlays,
            Task::done(Message::NewBaseWindow { settings, id }),
        ])
    }

    fn close_settings_window(&mut self) -> Task<Message> {
        let Some(window) = self.settings_window.take() else {
            self.clear_settings_banners();
            return Task::none();
        };
        self.settings = SettingsWindowState::default();
        iced::window::close(window)
    }

    fn save_settings(&mut self) -> Task<Message> {
        if self.settings_window.is_none() {
            return Task::none();
        }
        let edits = self.settings.form.edits();
        let errors = validate_settings(&self.settings_paths, &edits);
        if !errors.is_empty() {
            self.settings.errors = errors;
            self.clear_settings_banners();
            return Task::none();
        }
        self.settings.errors = SettingsErrors::default();
        if let Err(error) = crate::settings::save_settings(&self.settings_paths, &edits) {
            warn!(%error, "failed to save settings");
            self.settings.wm_reload_error = None;
            self.settings.save_error =
                Some(format!("{}: {error}", self.strings.settings_save_failed));
            return Task::none();
        }
        let apply_task = self.apply_saved_shell_config();
        match (self.reload_signal)() {
            Ok(()) => {
                let confirmation = self.strings.settings_saved.to_owned();
                let _ = self.notification_hub.notify(
                    "FoxyCat".to_owned(),
                    0,
                    String::new(),
                    confirmation,
                    String::new(),
                    3000,
                );
                self.settings.save_error = None;
                self.settings.wm_reload_error = None;
                let close_task = self.close_settings_window();
                Task::batch([apply_task, close_task])
            }
            Err(error) => {
                warn!(%error, "failed to signal window manager configuration reload");
                self.settings.save_error = None;
                self.settings.wm_reload_error = Some(format!(
                    "{}: {error}",
                    self.strings.settings_wm_reload_failed
                ));
                apply_task
            }
        }
    }

    fn apply_saved_shell_config(&mut self) -> Task<Message> {
        let loaded = load_shell_config_from_dirs(
            &self.settings_paths.system_dir,
            &self.settings_paths.user_dir,
        );
        if loaded.has_errors() {
            warn!(
                errors = loaded.errors().count(),
                "saved shell configuration had errors; built-in defaults applied"
            );
        }
        self.config = loaded.config;
        self.background = BackgroundData::load(&self.config, &self.tokens);
        self.panel_height = panel_height(&self.tokens);
        self.dock_entries = resolve_dock_entries(&self.config, &self.applications);
        self.dock_runtime_order.clear();
        self.reset_dock_hidden();
        let close_menu = self.close_dock_menu();
        let close_tray = self.close_tray_menu();

        let mut tasks = vec![close_menu, close_tray];
        let stale_layers: Vec<window::Id> = self
            .windows
            .iter()
            .filter_map(|(window, role)| match role {
                WindowRole::Background { .. }
                | WindowRole::Panel { .. }
                | WindowRole::Dock { .. } => Some(*window),
                _ => None,
            })
            .collect();
        for window in stale_layers {
            self.windows.remove(&window);
            tasks.push(iced::window::close(window));
        }
        for (_, window) in self.notification_windows.drain(..) {
            if self.windows.remove(&window).is_some() {
                tasks.push(iced::window::close(window));
            }
        }
        tasks.push(self.reconcile_windows());
        Task::batch(tasks)
    }

    fn request_lock(&mut self) -> Task<Message> {
        if self.lock.phase != LockPhase::Unlocked || self.session_menu.pending.is_some() {
            return Task::none();
        }
        let (username, display_name) = current_user();
        self.lock = LockState {
            phase: LockPhase::Requesting,
            username,
            display_name,
            ..LockState::unlocked()
        };
        let mut tasks = vec![
            self.close_launcher(),
            self.close_session_menu(),
            self.close_settings_window(),
            self.close_quick_panel(),
            self.close_dock_menu(),
            self.close_tray_menu(),
        ];
        self.reset_dock_hidden();
        for (_, window) in self.notification_windows.drain(..) {
            self.windows.remove(&window);
            tasks.push(iced::window::close(window));
        }
        tasks.push(Task::done(Message::LockAction));
        tasks.push(self.reconcile_windows());
        Task::batch(tasks)
    }

    fn start_pam_attempt(&mut self) -> Task<Message> {
        if self.lock.phase != LockPhase::Locked {
            return Task::none();
        }
        self.lock.attempt_generation = self.lock.attempt_generation.wrapping_add(1).max(1);
        let generation = self.lock.attempt_generation;
        self.lock.pending_auth = false;
        self.lock.prompt = None;
        self.lock.input.clear();
        self.lock.error = None;
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        self.lock.reply_tx = Some(reply_tx);
        if let Err(error) = spawn_pam_auth(
            generation,
            self.lock.username.clone(),
            self.pam_prompt_tx.clone(),
            reply_rx,
            self.pam_result_tx.clone(),
        ) {
            self.lock.error = Some(format!("{}: {error}", self.strings.lock_failed));
            self.lock.reply_tx = None;
        }
        Task::none()
    }

    fn submit_lock(&mut self) -> Task<Message> {
        if self.lock.phase != LockPhase::Locked
            || self.lock.backoff_remaining > 0
            || self.lock.pending_auth
        {
            return Task::none();
        }
        let Some(prompt) = self.lock.prompt.as_ref() else {
            return Task::none();
        };
        let reply = if prompt.requires_input() {
            PamReply::Input(std::mem::take(&mut self.lock.input))
        } else {
            PamReply::Continue
        };
        let sent = self
            .lock
            .reply_tx
            .as_ref()
            .is_some_and(|sender| sender.send(reply).is_ok());
        if sent {
            self.lock.pending_auth = true;
            self.lock.prompt = None;
        } else {
            self.lock.error = Some(self.strings.lock_failed.to_owned());
        }
        Task::none()
    }

    fn handle_pam_outcome(&mut self, generation: u64, outcome: PamOutcome) -> Task<Message> {
        if self.lock.phase != LockPhase::Locked || generation != self.lock.attempt_generation {
            return Task::none();
        }
        self.lock.pending_auth = false;
        self.lock.reply_tx = None;
        self.lock.prompt = None;
        self.lock.input.clear();
        match outcome {
            PamOutcome::Success => {
                self.lock.failure_count = 0;
                self.lock.backoff_remaining = 0;
                self.lock.error = None;
                self.lock.phase = LockPhase::Unlocking;
                Task::done(Message::UnlockAction)
            }
            PamOutcome::Failed(message) | PamOutcome::Error(message) => {
                warn!("lock authentication failed");
                self.lock.error = Some(if message.trim().is_empty() {
                    self.strings.lock_failed.to_owned()
                } else {
                    format!("{}: {message}", self.strings.lock_failed)
                });
                self.lock.failure_count = self.lock.failure_count.saturating_add(1);
                let delay = backoff_seconds(self.lock.failure_count);
                self.lock.backoff_remaining = delay;
                self.lock.backoff_generation = self.lock.backoff_generation.wrapping_add(1);
                let tick_generation = self.lock.backoff_generation;
                let tick_sender = self.lock_tick_tx.clone();
                let _ = std::thread::Builder::new()
                    .name("foxycat-shell-lock-backoff".to_owned())
                    .spawn(move || {
                        for _ in 0..delay {
                            std::thread::sleep(Duration::from_secs(1));
                            if tick_sender.unbounded_send(tick_generation).is_err() {
                                break;
                            }
                        }
                    });
                Task::none()
            }
        }
    }

    fn reset_lock(&mut self) {
        self.lock = LockState::unlocked();
    }

    fn start_session_action(&mut self, action: SessionAction) -> Task<Message> {
        self.session_menu.confirmation = None;
        self.session_menu.notice = None;
        self.session_menu.error = None;
        self.session_menu.pending = Some(action);
        spawn_session_action(
            action,
            self.env_session_id.clone(),
            self.session_action_tx.clone(),
        );
        Task::none()
    }

    fn toggle_session_menu(&mut self) -> Task<Message> {
        if self.session_menu.pending.is_some() {
            return Task::none();
        }
        if self.session_menu.open {
            self.close_session_menu()
        } else {
            self.session_menu.open = true;
            self.session_menu.selected = 0;
            self.session_menu.confirm_selected = 1;
            self.session_menu.confirmation = None;
            self.session_menu.notice = None;
            self.session_menu.error = None;
            let close_panel = self.close_quick_panel();
            let close_menu = self.close_dock_menu();
            let close_tray = self.close_tray_menu();
            Task::batch([
                close_panel,
                close_menu,
                close_tray,
                self.reconcile_windows(),
            ])
        }
    }

    fn move_session_menu_selection(&mut self, forward: bool) {
        const MENU_ITEMS: usize = 6;
        let current = self.session_menu.selected.min(MENU_ITEMS - 1);
        self.session_menu.selected = if forward {
            (current + 1) % MENU_ITEMS
        } else {
            (current + MENU_ITEMS - 1) % MENU_ITEMS
        };
    }

    fn activate_session_menu_selection(&mut self) -> Task<Message> {
        match self.session_menu.selected {
            0 => self.request_lock(),
            1 => {
                self.session_menu.confirmation = Some(SessionAction::Logout);
                self.session_menu.confirm_selected = 1;
                self.session_menu.notice = None;
                self.session_menu.error = None;
                Task::none()
            }
            2 => {
                self.session_menu.confirmation = Some(SessionAction::Restart);
                self.session_menu.confirm_selected = 1;
                self.session_menu.notice = None;
                self.session_menu.error = None;
                Task::none()
            }
            3 => {
                self.session_menu.confirmation = Some(SessionAction::Shutdown);
                self.session_menu.confirm_selected = 1;
                self.session_menu.notice = None;
                self.session_menu.error = None;
                Task::none()
            }
            4 => self.start_session_action(SessionAction::Suspend),
            5 => self.open_settings(),
            _ => Task::none(),
        }
    }

    fn close_session_menu(&mut self) -> Task<Message> {
        self.session_menu.open = false;
        self.session_menu.selected = 0;
        self.session_menu.confirm_selected = 1;
        self.session_menu.confirmation = None;
        self.session_menu.notice = None;
        self.session_menu.error = None;
        if let Some(window) = self.session_menu_window.take() {
            self.windows.remove(&window);
            iced::window::close(window)
        } else {
            Task::none()
        }
    }

    fn handle_shell_event(&mut self, event: ShellEvent) -> Task<Message> {
        match event {
            ShellEvent::OutputAdded(output) | ShellEvent::OutputUpdated(output) => {
                let snapshot = OutputSnapshot::from_info(&output);
                self.outputs.insert(snapshot.id, snapshot);
                self.reconcile_windows()
            }
            ShellEvent::OutputRemoved(output) => {
                self.outputs.remove(&output.id);
                self.reconcile_windows()
            }
            ShellEvent::NewShell(info) => {
                if info.shell == ShellType::SessionLock && self.lock.phase != LockPhase::Unlocked {
                    self.lock.windows.entry(info.window).or_insert(None);
                }
                if self.launcher.open && self.launcher_window == Some(info.window) {
                    operation::focus(self.launcher_input_id.clone())
                } else {
                    Task::none()
                }
            }
            ShellEvent::Closed(window) => {
                self.lock.windows.remove(&window);
                Task::none()
            }
            ShellEvent::WindowOutputChanged { window, output } => {
                if self.lock.windows.contains_key(&window)
                    && let Some(output) = output
                {
                    let snapshot = OutputSnapshot::from_info(&output);
                    let id = snapshot.id;
                    self.outputs.insert(id, snapshot);
                    self.lock.windows.insert(window, Some(id));
                }
                Task::none()
            }
            ShellEvent::Locked => {
                if self.lock.phase == LockPhase::Requesting {
                    self.lock.phase = LockPhase::Locked;
                    info!("session lock engaged");
                    return self.start_pam_attempt();
                }
                Task::none()
            }
            ShellEvent::LockDenied => {
                if self.lock.phase != LockPhase::Unlocked {
                    warn!("compositor denied session lock request");
                    self.reset_lock();
                    return self.reconcile_windows();
                }
                Task::none()
            }
            ShellEvent::LockedFinished => {
                if self.lock.phase != LockPhase::Unlocked {
                    info!("session lock finished");
                    self.reset_lock();
                    return self.reconcile_windows();
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn primary_output_id(&self) -> Option<u32> {
        if let Some(primary) = self.wm_state.primary_output_name()
            && let Some(output) = self
                .outputs
                .values()
                .find(|output| output.name.as_deref() == Some(primary.as_str()))
        {
            return Some(output.id);
        }
        if let Some(output) = self
            .outputs
            .values()
            .find(|output| output.logical_position == (0, 0))
        {
            return Some(output.id);
        }
        self.outputs.values().next().map(|output| output.id)
    }

    fn refresh_launcher_results(&mut self) {
        let visible = self
            .applications
            .get(..self.launcher_app_count.min(self.applications.len()))
            .unwrap_or(&self.applications);
        self.launcher.results = search_applications(visible, &self.launcher.query);
        self.launcher.selected = 0;
        self.launcher.error = None;
    }

    fn toggle_launcher(&mut self) -> Task<Message> {
        if self.launcher.open {
            debug!("closing launcher");
            self.close_launcher()
        } else {
            debug!(
                outputs = self.outputs.len(),
                primary = ?self.primary_output_id(),
                applications = self.applications.len(),
                "opening launcher"
            );
            self.launcher.open = true;
            self.launcher.query.clear();
            self.refresh_launcher_results();
            let close_panel = self.close_quick_panel();
            let close_menu = self.close_dock_menu();
            let close_tray = self.close_tray_menu();
            Task::batch([
                close_panel,
                close_menu,
                close_tray,
                self.reconcile_windows(),
            ])
        }
    }

    fn close_launcher(&mut self) -> Task<Message> {
        self.launcher.open = false;
        self.launcher.error = None;
        if let Some(window) = self.launcher_window.take() {
            self.windows.remove(&window);
            iced::window::close(window)
        } else {
            Task::none()
        }
    }

    fn move_launcher_selection(&mut self, forward: bool) {
        let len = self.launcher.results.len();
        if len == 0 {
            self.launcher.selected = 0;
            return;
        }
        if forward {
            self.launcher.selected = (self.launcher.selected + 1) % len;
        } else {
            self.launcher.selected = if self.launcher.selected == 0 {
                len - 1
            } else {
                self.launcher.selected - 1
            };
        }
    }

    fn launch_selected(&mut self) -> Task<Message> {
        let Some(app_index) = self.launcher.results.get(self.launcher.selected).copied() else {
            return Task::none();
        };
        self.launch_app(app_index)
    }

    fn launch_result(&mut self, position: usize) -> Task<Message> {
        let Some(app_index) = self.launcher.results.get(position).copied() else {
            return Task::none();
        };
        self.launcher.selected = position;
        self.launch_app(app_index)
    }

    fn launch_app(&mut self, app_index: usize) -> Task<Message> {
        let Some(app) = self.applications.get(app_index).cloned() else {
            return Task::none();
        };
        match spawn_application(&app) {
            Ok(()) => self.close_launcher(),
            Err(error) => {
                warn!(desktop_id = %app.desktop_id, %error, "application launch failed");
                self.launcher.error = Some(format!("{}: {error}", self.strings.launch_failed));
                Task::none()
            }
        }
    }

    fn reconcile_windows(&mut self) -> Task<Message> {
        let unlocked = self.lock.phase == LockPhase::Unlocked;
        let desired_primary = self.primary_output_id();
        let mut tasks = Vec::new();
        let mut remove = Vec::new();
        for (window, role) in &self.windows {
            let valid = match *role {
                WindowRole::Background { output_id } | WindowRole::Panel { output_id } => {
                    self.outputs.contains_key(&output_id)
                }
                WindowRole::Dock { output_id } => {
                    unlocked
                        && self.config.dock.enabled
                        && desired_primary == Some(output_id)
                        && self.outputs.contains_key(&output_id)
                }
                WindowRole::DockMenu { output_id } => {
                    unlocked
                        && self.config.dock.enabled
                        && desired_primary == Some(output_id)
                        && self.outputs.contains_key(&output_id)
                        && self
                            .dock_menu
                            .target
                            .as_ref()
                            .is_some_and(|target| self.dock_menu_entry_index(target).is_some())
                }
                WindowRole::Switcher { output_id } => {
                    unlocked
                        && self.wm_state.window_switcher.active
                        && desired_primary == Some(output_id)
                        && self.outputs.contains_key(&output_id)
                }
                WindowRole::TrayMenu { output_id } => {
                    unlocked
                        && self.tray_menu.is_some()
                        && desired_primary == Some(output_id)
                        && self.outputs.contains_key(&output_id)
                }
                WindowRole::Launcher { output_id } => {
                    unlocked && self.launcher.open && desired_primary == Some(output_id)
                }
                WindowRole::Notifications {
                    output_id,
                    notification_id,
                } => {
                    unlocked
                        && desired_primary == Some(output_id)
                        && self
                            .notifications
                            .iter()
                            .any(|notification| notification.id == notification_id)
                }
                WindowRole::SessionMenu { output_id } => {
                    unlocked && self.session_menu.open && desired_primary == Some(output_id)
                }
                WindowRole::QuickPanel { output_id, kind } => {
                    unlocked && self.quick_panel == Some(kind) && desired_primary == Some(output_id)
                }
            };
            if !valid {
                remove.push(*window);
            }
        }
        for window in remove {
            if let Some(role) = self.windows.remove(&window) {
                match role {
                    WindowRole::Launcher { .. } if self.launcher_window == Some(window) => {
                        self.launcher_window = None;
                    }
                    WindowRole::Notifications { .. } => {
                        self.notification_windows
                            .retain(|(_, existing)| *existing != window);
                    }
                    WindowRole::SessionMenu { .. } if self.session_menu_window == Some(window) => {
                        self.session_menu_window = None;
                    }
                    WindowRole::QuickPanel { .. } => {
                        if self.quick_panel_window == Some(window) {
                            self.quick_panel_window = None;
                        }
                        self.quick_panel = None;
                        self.clear_quick_panel_state();
                    }
                    WindowRole::Dock { .. } => {
                        self.dock_margin = None;
                    }
                    WindowRole::DockMenu { .. } => {
                        self.dock_menu_window = None;
                        self.dock_menu.target = None;
                        self.dock_menu.anchor_x = 0.0;
                        if !self.dock.hovered {
                            self.schedule_dock_hide_timer();
                        }
                    }
                    WindowRole::TrayMenu { .. } => {
                        self.tray_menu_window = None;
                        self.tray_menu = None;
                    }
                    _ => {}
                }
                tasks.push(iced::window::close(window));
            }
        }

        if self.launcher.open && desired_primary.is_none() {
            self.launcher.open = false;
            self.launcher.error = None;
            if let Some(window) = self.launcher_window.take() {
                self.windows.remove(&window);
                tasks.push(iced::window::close(window));
            }
        }
        if self.session_menu.open && desired_primary.is_none() {
            self.session_menu.open = false;
            self.session_menu.confirmation = None;
            self.session_menu.notice = None;
            self.session_menu.error = None;
            if let Some(window) = self.session_menu_window.take() {
                self.windows.remove(&window);
                tasks.push(iced::window::close(window));
            }
        }
        if self.quick_panel.is_some() && desired_primary.is_none() {
            self.quick_panel = None;
            self.quick_panel_window = None;
            self.clear_quick_panel_state();
        }

        let output_ids: Vec<u32> = self.outputs.keys().copied().collect();
        if unlocked {
            for output_id in output_ids {
                let has_background = self.windows.values().any(
                |role| matches!(role, WindowRole::Background { output_id: id } if *id == output_id),
            );
                if !has_background {
                    let id = window::Id::unique();
                    let settings = surfaces::background_layer(OutputOption::GlobalName(output_id));
                    self.windows
                        .insert(id, WindowRole::Background { output_id });
                    tasks.push(Task::done(Message::NewLayerShell { settings, id }));
                }
                let has_panel = self.windows.values().any(
                    |role| matches!(role, WindowRole::Panel { output_id: id } if *id == output_id),
                );
                if !has_panel {
                    let id = window::Id::unique();
                    let edge = if self.config.panel.is_bottom() {
                        surfaces::VerticalEdge::Bottom
                    } else {
                        surfaces::VerticalEdge::Top
                    };
                    let settings = surfaces::panel_layer(
                        edge,
                        self.panel_height,
                        OutputOption::GlobalName(output_id),
                    );
                    self.windows.insert(id, WindowRole::Panel { output_id });
                    tasks.push(Task::done(Message::NewLayerShell { settings, id }));
                }
            }
        }

        if unlocked
            && self.launcher.open
            && let Some(primary) = desired_primary
            && self.launcher_window.is_none()
        {
            let id = window::Id::unique();
            let settings = surfaces::overlay_layer(
                KeyboardInteractivity::Exclusive,
                OutputOption::GlobalName(primary),
            );
            self.launcher_window = Some(id);
            debug!(window = ?id, output_id = primary, "creating launcher overlay surface");
            self.windows
                .insert(id, WindowRole::Launcher { output_id: primary });
            tasks.push(Task::done(Message::NewLayerShell { settings, id }));
        }
        if unlocked && let Some(primary) = desired_primary {
            for (index, notification) in self.notifications.iter().enumerate() {
                let already_created = self
                    .notification_windows
                    .iter()
                    .any(|(id, _)| *id == notification.id);
                if already_created {
                    continue;
                }
                let id = window::Id::unique();
                let settings = notification_overlay_settings(
                    &self.tokens,
                    self.config.panel.is_bottom(),
                    self.panel_height,
                    primary,
                    index,
                );
                self.notification_windows.push((notification.id, id));
                self.windows.insert(
                    id,
                    WindowRole::Notifications {
                        output_id: primary,
                        notification_id: notification.id,
                    },
                );
                tasks.push(Task::done(Message::NewLayerShell { settings, id }));
            }
        }
        if unlocked
            && self.session_menu.open
            && let Some(primary) = desired_primary
            && self.session_menu_window.is_none()
        {
            let id = window::Id::unique();
            let settings = corner_overlay_settings(
                &self.tokens,
                self.config.panel.is_bottom(),
                self.panel_height,
                primary,
                SESSION_MENU_WIDTH,
                SESSION_MENU_HEIGHT,
                KeyboardInteractivity::Exclusive,
            );
            self.session_menu_window = Some(id);
            self.windows
                .insert(id, WindowRole::SessionMenu { output_id: primary });
            tasks.push(Task::done(Message::NewLayerShell { settings, id }));
        }
        if unlocked
            && self.config.dock.enabled
            && let Some(primary) = desired_primary
        {
            let output_width = self
                .outputs
                .get(&primary)
                .map(OutputSnapshot::width)
                .unwrap_or(1280);
            let existing_dock = self.windows.iter().find_map(|(window, role)| {
                matches!(
                    role,
                    WindowRole::Dock { output_id } if *output_id == primary
                )
                .then_some(*window)
            });
            if let Some(window) = existing_dock {
                let desired_width = self.dock_width(output_width);
                if self.dock_size != Some(desired_width) {
                    self.dock_size = Some(desired_width);
                    tasks.push(Task::done(Message::DockLayout {
                        window,
                        width: desired_width,
                    }));
                }
                let desired = self.dock_margin_for();
                if self.dock_margin != Some(desired) {
                    self.dock_margin = Some(desired);
                    tasks.push(Task::done(Message::DockMargin {
                        window,
                        margin: desired,
                    }));
                }
            } else {
                let id = window::Id::unique();
                let desired_width = self.dock_width(output_width);
                let settings = self.dock_layer_settings(primary, output_width);
                self.dock_margin = settings.margin;
                self.dock_size = Some(desired_width);
                self.windows
                    .insert(id, WindowRole::Dock { output_id: primary });
                tasks.push(Task::done(Message::NewLayerShell { settings, id }));
            }
        }
        if unlocked
            && self.wm_state.window_switcher.active
            && let Some(primary) = desired_primary
            && !self.windows.values().any(
                |role| matches!(role, WindowRole::Switcher { output_id } if *output_id == primary),
            )
        {
            let id = window::Id::unique();
            let settings = surfaces::overlay_layer(
                KeyboardInteractivity::None,
                OutputOption::GlobalName(primary),
            );
            self.windows
                .insert(id, WindowRole::Switcher { output_id: primary });
            tasks.push(Task::done(Message::NewLayerShell { settings, id }));
        }
        if unlocked
            && self.tray_menu.is_some()
            && let Some(primary) = desired_primary
            && !self.windows.values().any(
                |role| matches!(role, WindowRole::TrayMenu { output_id } if *output_id == primary),
            )
        {
            let id = window::Id::unique();
            let settings = surfaces::overlay_layer(
                KeyboardInteractivity::Exclusive,
                OutputOption::GlobalName(primary),
            );
            self.tray_menu_window = Some(id);
            self.windows
                .insert(id, WindowRole::TrayMenu { output_id: primary });
            tasks.push(Task::done(Message::NewLayerShell { settings, id }));
        }
        if unlocked
            && self.config.dock.enabled
            && let Some(target) = self.dock_menu.target.clone()
            && let Some(primary) = desired_primary
            && let Some(index) = self.dock_menu_entry_index(&target)
        {
            let output_width = self
                .outputs
                .get(&primary)
                .map(OutputSnapshot::width)
                .unwrap_or(1280);
            if let Some(anchor) = self.dock_slot_center_in_output_x(output_width, index) {
                self.dock_menu.anchor_x = anchor;
            }
            let existing_menu = self.windows.iter().find_map(|(window, role)| {
                matches!(
                    role,
                    WindowRole::DockMenu { output_id } if *output_id == primary
                )
                .then_some(*window)
            });
            if let Some(window) = existing_menu {
                self.dock_menu_window = Some(window);
            } else if self.dock_menu_window.is_none() {
                let id = window::Id::unique();
                let settings = surfaces::overlay_layer(
                    KeyboardInteractivity::Exclusive,
                    OutputOption::GlobalName(primary),
                );
                self.dock_menu_window = Some(id);
                self.windows
                    .insert(id, WindowRole::DockMenu { output_id: primary });
                tasks.push(Task::done(Message::NewLayerShell { settings, id }));
            }
        }
        if unlocked
            && let Some(kind) = self.quick_panel
            && let Some(primary) = desired_primary
        {
            let existing_panel = self.windows.iter().find_map(|(window, role)| {
                matches!(
                    role,
                    WindowRole::QuickPanel { output_id, kind: panel_kind }
                        if *output_id == primary && *panel_kind == kind
                )
                .then_some(*window)
            });
            if let Some(window) = existing_panel {
                self.quick_panel_window = Some(window);
            } else if self.quick_panel_window.is_none() {
                let id = window::Id::unique();
                let settings = corner_overlay_settings(
                    &self.tokens,
                    self.config.panel.is_bottom(),
                    self.panel_height,
                    primary,
                    QUICK_PANEL_WIDTH,
                    kind.height(),
                    KeyboardInteractivity::Exclusive,
                );
                self.quick_panel_window = Some(id);
                self.windows.insert(
                    id,
                    WindowRole::QuickPanel {
                        output_id: primary,
                        kind,
                    },
                );
                tasks.push(Task::done(Message::NewLayerShell { settings, id }));
            }
        }
        Task::batch(tasks)
    }

    fn window_title(&self, window: window::Id) -> Option<String> {
        (self.settings_window == Some(window)).then(|| self.strings.settings_title.to_owned())
    }

    fn sync_redraw_ids(&self) {
        let primary = self.primary_output_id();
        let mut panel_ids = self.windows.iter().filter_map(|(window, role)| {
            matches!(role, WindowRole::Panel { output_id } if Some(*output_id) == primary)
                .then_some(*window)
        });
        let panel = panel_ids.next();
        let panel_count = panel_ids.count() + usize::from(panel.is_some());
        let background = self.windows.iter().find_map(|(window, role)| {
            matches!(role, WindowRole::Background { output_id } if Some(*output_id) == primary)
                .then_some(*window)
        });
        let dock = self
            .windows
            .iter()
            .find_map(|(window, role)| matches!(role, WindowRole::Dock { .. }).then_some(*window));
        let mut ids = self
            .redraw_ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *ids = RedrawIds {
            background,
            panel,
            panel_count,
            dock,
            quick_panel: self.quick_panel_window,
            settings: self.settings_window,
        };
    }

    fn view(&self, window: window::Id) -> Element<'_, Message> {
        self.sync_redraw_ids();
        if self.settings_window == Some(window) {
            return self.settings_view();
        }
        if let Some(lock_output) = self.lock.windows.get(&window) {
            let interactive = match lock_output {
                Some(output_id) => Some(*output_id) == self.primary_output_id(),
                None => self.lock.windows.len() == 1,
            };
            return if interactive {
                self.lock_interactive_view()
            } else {
                self.background_view(None)
            };
        }
        match self.windows.get(&window) {
            Some(WindowRole::Background { output_id }) => self.background_view(Some(*output_id)),
            Some(WindowRole::Panel { .. }) => self.panel_view(),
            Some(WindowRole::Dock { .. }) => self.dock_view(),
            Some(WindowRole::DockMenu { .. }) => self.dock_menu_view(),
            Some(WindowRole::Switcher { .. }) => self.window_switcher_view(),
            Some(WindowRole::TrayMenu { .. }) => self.tray_menu_view(),
            Some(WindowRole::Launcher { .. }) => self.launcher_view(),
            Some(WindowRole::Notifications {
                notification_id, ..
            }) => self.notifications_view(*notification_id),
            Some(WindowRole::SessionMenu { .. }) => self.session_menu_view(),
            Some(WindowRole::QuickPanel { kind, .. }) => self.quick_panel_view(*kind),
            None => empty_view(),
        }
    }

    fn settings_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let spacing = &tokens.spacing;

        let sidebar = self.settings_sidebar_view();
        let divider_tokens = tokens.clone();
        let divider = container(Space::new().width(Length::Fill).height(Length::Fill))
            .width(Length::Fixed(1.0))
            .height(Length::Fill)
            .style(move |_| iced::widget::container::Style {
                background: Some(Background::Color(style::to_iced_color(style::mix(
                    divider_tokens.colors.surface,
                    divider_tokens.colors.border,
                    0.30,
                )))),
                ..Default::default()
            });
        let pane_tokens = tokens.clone();
        let pane = container(self.settings_pane_view())
            .padding([spacing.xl, spacing.xl + spacing.medium])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| style::background(&pane_tokens));

        row![sidebar, divider, pane]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn settings_sidebar_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let strings = self.strings;
        let spacing = &tokens.spacing;
        let entries = [
            (strings.settings_section_shell, SettingsSection::Shell),
            (strings.settings_section_input, SettingsSection::Input),
            (strings.settings_section_about, SettingsSection::About),
        ];
        let mut items: Vec<Element<'_, Message>> = Vec::new();
        for (label, section) in entries {
            let selected = self.settings.section == section;
            let style_tokens = tokens.clone();
            let label_tokens = tokens.clone();
            let label_font = if selected {
                style::medium_font(tokens)
            } else {
                style::ui_font(tokens)
            };
            items.push(
                button(
                    row![
                        text(label)
                            .size(tokens.typography.font_size_body)
                            .font(label_font)
                            .style(move |_| style::text_style(&label_tokens))
                    ]
                    .width(Length::Fill)
                    .align_y(Alignment::Center)
                    .padding([spacing.small, spacing.medium]),
                )
                .on_press(Message::SettingsSectionSelected(section))
                .padding(0)
                .width(Length::Fill)
                .style(move |_, status| settings_nav_button_style(&style_tokens, selected, status))
                .into(),
            );
        }
        let sidebar_tokens = tokens.clone();
        container(column(items).spacing(spacing.xs).width(Length::Fill))
            .padding([tokens.spacing.xl, tokens.spacing.large])
            .width(Length::Fixed(SETTINGS_SIDEBAR_WIDTH))
            .height(Length::Fill)
            .style(move |_| settings_sidebar_style(&sidebar_tokens))
            .into()
    }

    fn settings_pane_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let strings = self.strings;
        let spacing = &tokens.spacing;
        let gap_small = spacing.small;
        let gap_medium = spacing.medium;
        let gap_large = spacing.large;
        let size_body = tokens.typography.font_size_body;
        let size_small = tokens.typography.font_size_small;
        let size_large = tokens.typography.font_size_large;
        let form = &self.settings.form;
        let errors = &self.settings.errors;

        let section_title = match self.settings.section {
            SettingsSection::Shell => strings.settings_section_shell,
            SettingsSection::Input => strings.settings_section_input,
            SettingsSection::About => strings.settings_section_about,
        };
        let heading_tokens = tokens.clone();
        let heading = text(section_title)
            .size(size_large)
            .font(style::bold_font(tokens))
            .style(move |_| style::text_style(&heading_tokens));

        let mut pane_items: Vec<Element<'_, Message>> = vec![heading.into()];
        if let Some(error) = &self.settings.save_error {
            pane_items.push(info_banner(tokens, error.clone(), tokens.colors.error));
        }
        if let Some(error) = &self.settings.wm_reload_error {
            pane_items.push(info_banner(tokens, error.clone(), tokens.colors.error));
        }

        let content: Element<'_, Message> = match self.settings.section {
            SettingsSection::Shell => {
                let background_field = settings_field(
                    tokens,
                    strings.settings_background_label,
                    strings.settings_background_placeholder,
                    &form.background_image,
                    Message::SettingsBackgroundChanged,
                    errors
                        .background_image
                        .map(|error| settings_field_error_label(strings, error).to_owned()),
                );
                let label_tokens = tokens.clone();
                let position_label = text(strings.settings_panel_position_label)
                    .size(size_small)
                    .style(move |_| style::muted_text_style(&label_tokens));
                let top_selected = form.panel_position == "top";
                let bottom_selected = form.panel_position == "bottom";
                let top_button = components::toggle_button(
                    tokens,
                    strings.settings_panel_top,
                    Message::SettingsPanelPosition("top".to_owned()),
                    top_selected,
                )
                .width(Length::Fill);
                let bottom_button = components::toggle_button(
                    tokens,
                    strings.settings_panel_bottom,
                    Message::SettingsPanelPosition("bottom".to_owned()),
                    bottom_selected,
                )
                .width(Length::Fill);
                let track_tokens = tokens.clone();
                let segmented = container(
                    row![top_button, bottom_button]
                        .spacing(gap_small)
                        .width(Length::Fill),
                )
                .padding(spacing.xs)
                .width(Length::Fill)
                .style(move |_| segmented_control_style(&track_tokens));
                let mut position_items: Vec<Element<'_, Message>> =
                    vec![position_label.into(), segmented.into()];
                if let Some(error) = errors.panel_position {
                    position_items.push(settings_error_text(
                        tokens,
                        settings_field_error_label(strings, error).to_owned(),
                    ));
                }
                let position_block = column(position_items)
                    .spacing(gap_small)
                    .width(Length::Fill);
                let card = components::card(
                    tokens,
                    column![background_field, position_block]
                        .spacing(spacing.xl)
                        .width(Length::Fill),
                )
                .height(Length::Shrink);
                column![card]
                    .width(Length::Fill)
                    .height(Length::Shrink)
                    .into()
            }
            SettingsSection::Input => {
                let mut keyboard_fields: Vec<Element<'_, Message>> = vec![
                    settings_field(
                        tokens,
                        strings.settings_keyboard_layout_label,
                        strings.settings_keyboard_layout_placeholder,
                        &form.keyboard_layout,
                        Message::SettingsKeyboardLayoutChanged,
                        errors
                            .keyboard_layout
                            .map(|error| settings_field_error_label(strings, error).to_owned()),
                    ),
                    settings_field(
                        tokens,
                        strings.settings_keyboard_variant_label,
                        strings.settings_keyboard_variant_placeholder,
                        &form.keyboard_variant,
                        Message::SettingsKeyboardVariantChanged,
                        errors
                            .keyboard_variant
                            .map(|error| settings_field_error_label(strings, error).to_owned()),
                    ),
                    settings_field(
                        tokens,
                        strings.settings_keyboard_options_label,
                        strings.settings_keyboard_options_placeholder,
                        &form.keyboard_options,
                        Message::SettingsKeyboardOptionsChanged,
                        errors
                            .keyboard_options
                            .map(|error| settings_field_error_label(strings, error).to_owned()),
                    ),
                ];
                let keyboard_card = components::card(
                    tokens,
                    column(std::mem::take(&mut keyboard_fields))
                        .spacing(spacing.xl)
                        .width(Length::Fill),
                )
                .height(Length::Shrink);

                let hint_tokens = tokens.clone();
                let keybindings_heading = text(strings.settings_keybindings_heading)
                    .size(size_small)
                    .font(style::medium_font(tokens))
                    .style(move |_| style::colored_text_style(hint_tokens.colors.text));
                let hint_tokens = tokens.clone();
                let hint = text(strings.settings_chord_hint)
                    .size(size_small)
                    .style(move |_| style::muted_text_style(&hint_tokens));

                let mut keybinding_rows: Vec<Element<'_, Message>> = Vec::new();
                for action in KNOWN_ACTIONS {
                    let chord = form
                        .keybindings
                        .get(action)
                        .map(String::as_str)
                        .unwrap_or("");
                    let error = errors
                        .keybindings
                        .get(action)
                        .map(|error| settings_chord_error_label(strings, *error).to_owned());
                    keybinding_rows.push(settings_keybinding_row(
                        tokens,
                        keybinding_action_label(strings, action),
                        action,
                        chord,
                        strings.settings_keybinding_placeholder,
                        error,
                    ));
                }
                let keybindings_card = components::card(
                    tokens,
                    column(keybinding_rows)
                        .spacing(gap_large)
                        .width(Length::Fill),
                )
                .height(Length::Shrink);

                column![keyboard_card, keybindings_heading, hint, keybindings_card,]
                    .spacing(gap_medium)
                    .width(Length::Fill)
                    .into()
            }
            SettingsSection::About => {
                let version = format!(
                    "{}: {}",
                    strings.settings_version_label,
                    env!("CARGO_PKG_VERSION")
                );
                let app_name_tokens = tokens.clone();
                let app_name = text(strings.settings_app_name)
                    .size(tokens.typography.font_size_large)
                    .font(style::bold_font(tokens))
                    .style(move |_| style::text_style(&app_name_tokens));
                let version_tokens = tokens.clone();
                let version_text = text(version)
                    .size(size_body)
                    .style(move |_| style::muted_text_style(&version_tokens));
                let about_card = components::card(
                    tokens,
                    column![
                        icons::icon_sized_from(tokens, 64, |icons| &icons.settings)
                            .width(Length::Fixed(64.0))
                            .height(Length::Fixed(64.0)),
                        app_name,
                        version_text,
                    ]
                    .spacing(gap_medium)
                    .align_x(Alignment::Center)
                    .width(Length::Fill),
                )
                .width(Length::Fixed(420.0))
                .height(Length::Shrink);
                container(about_card)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .center_x(Length::Fill)
                    .center_y(Length::Fill)
                    .into()
            }
        };

        let scroll = scrollable(content).height(Length::Fill).width(Length::Fill);
        let separator_tokens = tokens.clone();
        let separator = container(Space::new().width(Length::Fill).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fixed(1.0))
            .style(move |_| iced::widget::container::Style {
                background: Some(Background::Color(style::to_iced_color(style::mix(
                    separator_tokens.colors.surface,
                    separator_tokens.colors.border,
                    0.30,
                )))),
                ..Default::default()
            });
        let footer = row![
            Space::new().width(Length::Fill),
            components::secondary_button(tokens, strings.settings_cancel, Message::SettingsCancel),
            components::primary_button(tokens, strings.settings_save, Message::SettingsSave),
        ]
        .spacing(gap_small)
        .align_y(Alignment::Center)
        .width(Length::Fill);

        pane_items.push(scroll.into());
        pane_items.push(separator.into());
        pane_items.push(footer.into());
        column(pane_items)
            .spacing(gap_medium)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn background_view(&self, output_id: Option<u32>) -> Element<'_, Message> {
        let background = image_widget(self.background.handle.clone())
            .width(Length::Fill)
            .height(Length::Fill)
            .content_fit(ContentFit::Cover);
        let show_icons = output_id.is_some_and(|output_id| {
            self.config.desktop.show_icons
                && self.primary_output_id() == Some(output_id)
                && !self.desktop_icons.is_empty()
        });
        if !show_icons {
            return background.into();
        }
        let tokens = &self.tokens;
        let output_width = output_id
            .and_then(|id| self.outputs.get(&id))
            .map(OutputSnapshot::width)
            .unwrap_or(1280) as f32;
        let columns = (((output_width - 32.0) / DESKTOP_CELL_WIDTH).floor() as usize).max(1);
        let mut rows: Vec<Element<'_, Message>> = Vec::new();
        for row_start in (0..self.desktop_icons.len()).step_by(columns) {
            let mut items: Vec<Element<'_, Message>> = Vec::new();
            for index in row_start..(row_start + columns).min(self.desktop_icons.len()) {
                let icon = &self.desktop_icons[index];
                let selected = self.desktop_selected == Some(index);
                let icon_widget: Element<'_, Message> = match &icon.kind {
                    DesktopIconKind::Application(app) => image_widget(application_icon_sized(
                        app,
                        tokens,
                        DESKTOP_ICON_SIZE as u16,
                    ))
                    .width(DESKTOP_ICON_SIZE)
                    .height(DESKTOP_ICON_SIZE)
                    .into(),
                    DesktopIconKind::Directory | DesktopIconKind::File => image_widget(
                        icons::icon_handle_sized(&tokens.icons.files, DESKTOP_ICON_SIZE as u16),
                    )
                    .width(DESKTOP_ICON_SIZE)
                    .height(DESKTOP_ICON_SIZE)
                    .into(),
                };
                let label_tokens = tokens.clone();
                let label = truncate_title(&icon.label, 12);
                let content = column![
                    container(icon_widget)
                        .width(Length::Fill)
                        .center_x(Length::Fill),
                    container(
                        text(label)
                            .size(tokens.typography.font_size_small)
                            .style(move |_| style::text_style(&label_tokens)),
                    )
                    .width(Length::Fill)
                    .center_x(Length::Fill),
                ]
                .spacing(tokens.spacing.small)
                .align_x(Alignment::Center)
                .width(Length::Fill);
                let button_tokens = tokens.clone();
                items.push(
                    button(content)
                        .on_press(Message::DesktopIconClicked(index))
                        .padding([
                            tokens.spacing.small + tokens.spacing.xs,
                            tokens.spacing.small,
                        ])
                        .width(Length::Fixed(DESKTOP_CELL_WIDTH - 8.0))
                        .style(move |_, status| {
                            desktop_icon_style(&button_tokens, selected, status)
                        })
                        .into(),
                );
            }
            rows.push(
                row(items)
                    .spacing(tokens.spacing.small)
                    .width(Length::Fill)
                    .into(),
            );
        }
        let top_padding = if self.config.panel.is_bottom() {
            tokens.spacing.large
        } else {
            self.panel_height as f32 + tokens.spacing.large
        };
        let grid = container(
            column(rows)
                .spacing(tokens.spacing.medium)
                .width(Length::Fill),
        )
        .padding([top_padding, tokens.spacing.xl])
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Start)
        .align_y(Alignment::Start);
        stack([background.into(), grid.into()])
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn lock_interactive_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let strings = &self.strings;
        let spacing = &tokens.spacing;
        let size_body = tokens.typography.font_size_body;
        let size_small = tokens.typography.font_size_small;
        let size_large = tokens.typography.font_size_large;

        let clock_tokens = tokens.clone();
        let clock = column![
            text(&self.clock.time)
                .size(tokens.typography.font_size_title * 2.0)
                .font(style::medium_font(tokens))
                .style(move |_| style::text_style(&clock_tokens)),
            text(&self.clock.date)
                .size(size_body)
                .style(move |_| style::muted_text_style(tokens)),
        ]
        .align_x(Alignment::Center)
        .spacing(spacing.xs);
        let user = text(self.lock.display_name.clone())
            .size(size_large)
            .font(style::medium_font(tokens));
        let status = text(strings.lock_title)
            .size(size_small)
            .style(move |_| style::muted_text_style(tokens));

        let mut items: Vec<Element<'_, Message>> = Vec::new();
        if let Some(error) = &self.lock.error {
            items.push(info_banner(tokens, error.clone(), tokens.colors.error));
        }
        if self.lock.backoff_remaining > 0 {
            let retry = format!(
                "{}{}{}",
                strings.lock_retry_prefix, self.lock.backoff_remaining, strings.lock_retry_suffix
            );
            items.push(
                text(retry)
                    .size(size_body)
                    .style(move |_| style::muted_text_style(tokens))
                    .into(),
            );
        } else if let Some(prompt) = &self.lock.prompt {
            if prompt.requires_input() {
                items.push(
                    text(prompt.message().to_owned())
                        .size(size_small)
                        .style(move |_| style::muted_text_style(tokens))
                        .into(),
                );
                items.push(
                    components::text_input(
                        tokens,
                        strings.lock_password_placeholder,
                        &self.lock.input,
                    )
                    .id(self.lock_input_id.clone())
                    .secure(prompt.is_secret())
                    .on_input(|value| Message::LockInputChanged(SecretText(value)))
                    .on_submit(Message::LockSubmit)
                    .into(),
                );
                items.push(
                    components::primary_button(tokens, strings.lock_unlock, Message::LockSubmit)
                        .width(Length::Fill)
                        .into(),
                );
            } else {
                let color = if matches!(prompt, PamPrompt::Error(_)) {
                    tokens.colors.error
                } else {
                    tokens.colors.text
                };
                items.push(
                    text(prompt.message().to_owned())
                        .size(size_body)
                        .style(move |_| style::colored_text_style(color))
                        .into(),
                );
                items.push(
                    components::primary_button(tokens, strings.lock_continue, Message::LockSubmit)
                        .width(Length::Fill)
                        .into(),
                );
            }
        } else {
            items.push(
                text(strings.lock_authenticating)
                    .size(size_body)
                    .style(move |_| style::muted_text_style(tokens))
                    .into(),
            );
        }

        let card = components::card(
            tokens,
            column(items)
                .spacing(spacing.medium)
                .width(Length::Fill)
                .align_x(Alignment::Center),
        )
        .width(Length::Fixed(380.0));
        let card_layer = container(card)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill);
        let center = column![clock, user, status, card_layer,]
            .spacing(spacing.medium)
            .align_x(Alignment::Center)
            .width(Length::Fill)
            .height(Length::Fill);
        let center = container(center)
            .padding(tokens.spacing.xl * 2.0)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Alignment::Center);
        let background = image_widget(self.background.handle.clone())
            .width(Length::Fill)
            .height(Length::Fill)
            .content_fit(ContentFit::Cover);
        let scrim_tokens = tokens.clone();
        let scrim = container(Space::new().width(Length::Fill).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| style::scrim(&scrim_tokens));
        stack([background.into(), scrim.into(), center.into()])
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn panel_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let spacing = &tokens.spacing;
        let size_small = tokens.typography.font_size_small;
        let size_body = tokens.typography.font_size_body;

        let launcher_tokens = tokens.clone();
        let launcher_active = self.launcher.open;
        let launcher_button = button(
            icons::icon_from(tokens, |icons| &icons.launcher)
                .width(18)
                .height(18),
        )
        .on_press(Message::ToggleLauncher)
        .padding([spacing.small + spacing.xs, spacing.small + spacing.xs])
        .style(move |_, status| panel_button_style(&launcher_tokens, launcher_active, status));

        let mut workspace_buttons: Vec<Element<'_, Message>> = Vec::new();
        for workspace in self.wm_state.sorted_workspaces() {
            let active = workspace.active;
            let button_tokens = tokens.clone();
            let label = workspace.name.clone();
            workspace_buttons.push(
                button(
                    text(label)
                        .size(size_small)
                        .font(style::medium_font(tokens)),
                )
                .on_press(Message::WorkspaceActivated(workspace.id))
                .padding([spacing.small, spacing.medium])
                .style(move |_, status| panel_button_style(&button_tokens, active, status))
                .into(),
            );
        }
        let workspace_row = row(workspace_buttons)
            .spacing(spacing.xs)
            .align_y(Alignment::Center);

        let title = self
            .wm_state
            .focused_title()
            .map(|title| truncate_title(title, MAX_TITLE_CHARS))
            .unwrap_or_default();
        let title_tokens = tokens.clone();
        let title_text = container(
            text(title)
                .size(size_body)
                .font(style::medium_font(tokens))
                .width(Length::Fill)
                .style(move |_| style::text_style(&title_tokens)),
        )
        .padding([0.0, spacing.medium])
        .width(Length::Fill)
        .align_y(Alignment::Center);

        let network = &self.network_snapshot;
        let wifi_active = self.quick_panel == Some(QuickPanelKind::Wifi)
            || (network.available && network.enabled && network.connected_ssid.is_some());
        let wifi_tokens = tokens.clone();
        let mut wifi_content: Vec<Element<'_, Message>> = vec![
            icons::icon_from(tokens, |icons| &icons.network)
                .width(18)
                .height(18)
                .into(),
        ];
        if network.available
            && network.enabled
            && let Some(ssid) = &network.connected_ssid
        {
            let ssid_tokens = tokens.clone();
            let ssid = truncate_title(ssid, 12);
            wifi_content.push(
                text(ssid)
                    .size(size_small)
                    .style(move |_| style::muted_text_style(&ssid_tokens))
                    .into(),
            );
        }
        let wifi_button = button(
            row(wifi_content)
                .spacing(spacing.xs)
                .align_y(Alignment::Center),
        )
        .on_press(Message::QuickPanelRequested(QuickPanelKind::Wifi))
        .padding([spacing.small, spacing.small + spacing.xs])
        .style(move |_, status| panel_button_style(&wifi_tokens, wifi_active, status));

        let bluetooth = &self.bluetooth_snapshot;
        let bluetooth_active = self.quick_panel == Some(QuickPanelKind::Bluetooth)
            || (bluetooth.available
                && bluetooth.powered
                && bluetooth.devices.iter().any(|device| device.connected));
        let bluetooth_tokens = tokens.clone();
        let bluetooth_button = button(
            icons::icon_from(tokens, |icons| &icons.bluetooth)
                .width(18)
                .height(18),
        )
        .on_press(Message::QuickPanelRequested(QuickPanelKind::Bluetooth))
        .padding([spacing.small, spacing.small + spacing.xs])
        .style(move |_, status| panel_button_style(&bluetooth_tokens, bluetooth_active, status));

        let audio = &self.audio_snapshot;
        let volume_active =
            self.quick_panel == Some(QuickPanelKind::Volume) || (audio.available && audio.muted);
        let volume_muted = audio.muted;
        let volume_tokens = tokens.clone();
        let mut volume_content: Vec<Element<'_, Message>> = vec![
            icons::icon_from(tokens, move |icons| {
                if volume_muted {
                    &icons.volume_muted
                } else {
                    &icons.volume
                }
            })
            .width(18)
            .height(18)
            .into(),
        ];
        if audio.available {
            let percent_tokens = tokens.clone();
            volume_content.push(
                text(format!("{}%", audio.volume_percent))
                    .size(size_small)
                    .style(move |_| style::muted_text_style(&percent_tokens))
                    .into(),
            );
        }
        let volume_button = button(
            row(volume_content)
                .spacing(spacing.xs)
                .align_y(Alignment::Center),
        )
        .on_press(Message::QuickPanelRequested(QuickPanelKind::Volume))
        .padding([spacing.small, spacing.small + spacing.xs])
        .style(move |_, status| panel_button_style(&volume_tokens, volume_active, status));

        let mut tray_buttons: Vec<Element<'_, Message>> = Vec::new();
        for item in &self.tray_items {
            let icon = tray_icon_handle(item, tokens, 18);
            let button_tokens = tokens.clone();
            let attention = item.needs_attention();
            let item_menu = item.item_is_menu;
            let left_key = item.key.clone();
            let right_key = item.key.clone();
            let middle_key = item.key.clone();
            let scroll_key = item.key.clone();
            let icon_button = button(
                container(image_widget(icon).width(18).height(18))
                    .width(Length::Fixed(18.0))
                    .height(Length::Fixed(18.0)),
            )
            .on_press(Message::TrayActivated(left_key))
            .padding([spacing.small, spacing.small + spacing.xs])
            .style(move |_, status| panel_button_style(&button_tokens, attention, status));
            let right_message = if item_menu {
                Message::TrayActivated(right_key)
            } else {
                Message::TrayContextMenu(right_key)
            };
            tray_buttons.push(
                mouse_area(icon_button)
                    .on_right_press(right_message)
                    .on_middle_press(Message::TraySecondaryActivate(middle_key))
                    .on_scroll(move |delta| {
                        let delta = match delta {
                            iced::mouse::ScrollDelta::Lines { y, .. } => {
                                if y > 0.0 {
                                    1
                                } else if y < 0.0 {
                                    -1
                                } else {
                                    0
                                }
                            }
                            iced::mouse::ScrollDelta::Pixels { y, .. } => {
                                if y > 0.0 {
                                    1
                                } else if y < 0.0 {
                                    -1
                                } else {
                                    0
                                }
                            }
                        };
                        Message::TrayScroll {
                            key: scroll_key.clone(),
                            delta,
                        }
                    })
                    .into(),
            );
        }
        let tray_row = row(tray_buttons)
            .spacing(spacing.xs)
            .align_y(Alignment::Center);
        let clock_tokens = tokens.clone();
        let clock_column = column![
            text(&self.clock.time).size(size_body),
            text(&self.clock.date)
                .size(size_small)
                .style(move |_| style::muted_text_style(&clock_tokens)),
        ]
        .align_x(Alignment::End)
        .spacing(0.0);

        let session_tokens = tokens.clone();
        let session_active = self.session_menu.open;
        let session_button = button(
            icons::icon_from(tokens, |icons| &icons.power)
                .width(18)
                .height(18),
        )
        .on_press(Message::SessionMenuRequested)
        .padding([spacing.small + spacing.xs, spacing.small + spacing.xs])
        .style(move |_, status| panel_button_style(&session_tokens, session_active, status));

        let surface_tokens = tokens.clone();
        let separator_tokens = tokens.clone();
        let separator = container(Space::new().width(Length::Fill).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fixed(1.0))
            .style(move |_| iced::widget::container::Style {
                background: Some(Background::Color(style::to_iced_color(style::mix(
                    separator_tokens.colors.surface,
                    separator_tokens.colors.border,
                    0.35,
                )))),
                ..Default::default()
            });
        let status_items: Vec<Element<'_, Message>> = vec![
            wifi_button.into(),
            bluetooth_button.into(),
            volume_button.into(),
            tray_row.into(),
        ];
        let content_row = row![
            launcher_button,
            workspace_row,
            title_text,
            row(status_items)
                .spacing(spacing.xs)
                .align_y(Alignment::Center),
            clock_column,
            session_button,
        ]
        .spacing(spacing.medium)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .height(Length::Fill);

        container(
            column![content_row, separator]
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .padding([0.0, spacing.large])
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| panel_background(&surface_tokens))
        .into()
    }

    fn dock_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let spacing = &tokens.spacing;
        let entries = self.dock_display_entries();
        let mut children: Vec<Element<'_, Message>> = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            let icon: Element<'_, Message> = match &entry.kind {
                DockDisplayKind::Terminal => {
                    icons::icon_sized_from(tokens, DOCK_ICON_SIZE as u16, |icons| &icons.terminal)
                        .width(DOCK_ICON_SIZE)
                        .height(DOCK_ICON_SIZE)
                        .into()
                }
                DockDisplayKind::Files => {
                    icons::icon_sized_from(tokens, DOCK_ICON_SIZE as u16, |icons| &icons.files)
                        .width(DOCK_ICON_SIZE)
                        .height(DOCK_ICON_SIZE)
                        .into()
                }
                DockDisplayKind::Settings => {
                    icons::icon_sized_from(tokens, DOCK_ICON_SIZE as u16, |icons| &icons.settings)
                        .width(DOCK_ICON_SIZE)
                        .height(DOCK_ICON_SIZE)
                        .into()
                }
                DockDisplayKind::Application(app_index) => {
                    if let Some(app) = self.applications.get(*app_index) {
                        image_widget(application_icon_sized(app, tokens, DOCK_ICON_SIZE as u16))
                            .width(DOCK_ICON_SIZE)
                            .height(DOCK_ICON_SIZE)
                            .into()
                    } else {
                        icons::icon_sized_from(tokens, DOCK_ICON_SIZE as u16, |icons| {
                            &icons.launcher
                        })
                        .width(DOCK_ICON_SIZE)
                        .height(DOCK_ICON_SIZE)
                        .into()
                    }
                }
                DockDisplayKind::Running { app_index, .. } => {
                    if let Some(app) = app_index.and_then(|index| self.applications.get(index)) {
                        image_widget(application_icon_sized(app, tokens, DOCK_ICON_SIZE as u16))
                            .width(DOCK_ICON_SIZE)
                            .height(DOCK_ICON_SIZE)
                            .into()
                    } else {
                        icons::icon_sized_from(tokens, DOCK_ICON_SIZE as u16, |icons| {
                            &icons.launcher
                        })
                        .width(DOCK_ICON_SIZE)
                        .height(DOCK_ICON_SIZE)
                        .into()
                    }
                }
            };
            let style_tokens = tokens.clone();
            let focused = entry.focused;
            let hovered = self.dock.hovered_entry == Some(index);
            let dragging = self
                .dock
                .drag
                .is_some_and(|drag| drag.dragging && drag.source == index);
            let drag_target = self
                .dock
                .drag
                .is_some_and(|drag| drag.dragging && drag.target == index && drag.source != index);
            let dot_count = dock_running_indicator_dots(entry);
            let indicator: Element<'_, Message> = if dot_count == 0 {
                Space::new()
                    .width(Length::Fixed(DOCK_ICON_SIZE))
                    .height(Length::Fixed(DOCK_RUNNING_INDICATOR_HEIGHT))
                    .into()
            } else {
                let mut dots: Vec<Element<'_, Message>> = Vec::with_capacity(dot_count);
                for _ in 0..dot_count {
                    let dot_tokens = tokens.clone();
                    dots.push(
                        container(
                            Space::new()
                                .width(Length::Fixed(DOCK_RUNNING_DOT_SIZE))
                                .height(Length::Fixed(DOCK_RUNNING_DOT_SIZE)),
                        )
                        .width(Length::Fixed(DOCK_RUNNING_DOT_SIZE))
                        .height(Length::Fixed(DOCK_RUNNING_DOT_SIZE))
                        .style(move |_| dock_running_dot_style(&dot_tokens))
                        .into(),
                    );
                }
                container(row(dots).spacing(spacing.xs).align_y(Alignment::Center))
                    .width(Length::Fixed(DOCK_ICON_SIZE))
                    .height(Length::Fixed(DOCK_RUNNING_INDICATOR_HEIGHT))
                    .center_x(Length::Fill)
                    .center_y(Length::Fill)
                    .into()
            };
            let entry_content = column![icon, indicator]
                .spacing(spacing.small)
                .align_x(Alignment::Center)
                .width(Length::Fixed(DOCK_ICON_SIZE));
            let styled_entry = container(entry_content)
                .padding([spacing.small + spacing.xs, spacing.small + spacing.xs])
                .style(move |_| {
                    dock_entry_style(&style_tokens, focused, hovered, drag_target, dragging)
                });
            children.push(
                mouse_area(styled_entry)
                    .on_press(Message::DockEntryPressed(index))
                    .on_right_press(Message::DockEntryContextMenu(index))
                    .on_enter(Message::DockEntryHovered(index))
                    .on_exit(Message::DockEntryUnhovered(index))
                    .into(),
            );
        }
        let entries_row = row(children)
            .spacing(spacing.medium)
            .align_y(Alignment::Center);
        let panel_tokens = tokens.clone();
        let panel = container(entries_row)
            .padding([spacing.medium, DOCK_PADDING])
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(move |_| rounded_panel_style(&panel_tokens));
        mouse_area(panel)
            .on_enter(Message::DockPointerEntered)
            .on_exit(Message::DockPointerLeft)
            .on_move(Message::DockPointerMoved)
            .on_release(Message::DockPointerReleased)
            .into()
    }

    fn dock_menu_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let strings = self.strings;
        let spacing = &tokens.spacing;
        let size_body = tokens.typography.font_size_body;
        let size_small = tokens.typography.font_size_small;
        let Some(target) = &self.dock_menu.target else {
            return empty_view();
        };
        let (title, icon_handle) = match target {
            DockMenuTarget::Terminal => (
                strings.dock_terminal_title.to_owned(),
                icons::icon_handle_sized(&tokens.icons.terminal, 28),
            ),
            DockMenuTarget::Files => (
                strings.dock_files_title.to_owned(),
                icons::icon_handle_sized(&tokens.icons.files, 28),
            ),
            DockMenuTarget::Settings => (
                strings.dock_settings_title.to_owned(),
                icons::icon_handle_sized(&tokens.icons.settings, 28),
            ),
            DockMenuTarget::Application(index)
            | DockMenuTarget::Running {
                app_index: Some(index),
                ..
            } => {
                if let Some(app) = self.applications.get(*index) {
                    (app.name.clone(), application_icon_sized(app, tokens, 28))
                } else {
                    (
                        strings.dock_untitled_window.to_owned(),
                        icons::icon_handle_sized(&tokens.icons.launcher, 28),
                    )
                }
            }
            DockMenuTarget::Running {
                key,
                app_index: None,
            } => (
                key.clone(),
                icons::icon_handle_sized(&tokens.icons.launcher, 28),
            ),
        };
        let mut children: Vec<Element<'_, Message>> = Vec::new();
        let title_tokens = tokens.clone();
        children.push(
            row![
                image_widget(icon_handle.clone()).width(28).height(28),
                text(title)
                    .size(tokens.typography.font_size_large)
                    .font(style::medium_font(tokens))
                    .style(move |_| style::text_style(&title_tokens)),
            ]
            .spacing(spacing.small)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .into(),
        );
        let windows = self.dock_menu_windows(target);
        if windows.is_empty() {
            let empty_tokens = tokens.clone();
            children.push(
                container(
                    text(strings.dock_no_windows)
                        .size(size_body)
                        .style(move |_| style::muted_text_style(&empty_tokens)),
                )
                .padding([spacing.small, spacing.small])
                .width(Length::Fill)
                .into(),
            );
        } else {
            let heading_tokens = tokens.clone();
            children.push(
                text(strings.dock_windows)
                    .size(size_small)
                    .font(style::medium_font(tokens))
                    .style(move |_| style::muted_text_style(&heading_tokens))
                    .into(),
            );
            let mut rows: Vec<Element<'_, Message>> = Vec::new();
            for (toplevel, window_title, workspace, focused) in windows.iter() {
                let window_button = components::icon_menu_row(
                    tokens,
                    icon_handle.clone(),
                    20.0,
                    window_title.clone(),
                    workspace.clone(),
                    *focused,
                    Message::DockWindowFocus(*toplevel),
                )
                .width(Length::Fill);
                let close_button = components::icon_button_sized(
                    tokens,
                    icons::icon_handle_sized(&tokens.icons.close, 14),
                    14.0,
                    6.0,
                    Message::DockWindowClose(*toplevel),
                    false,
                );
                rows.push(
                    row![window_button, close_button]
                        .spacing(spacing.xs)
                        .align_y(Alignment::Center)
                        .width(Length::Fill)
                        .into(),
                );
            }
            let list_height = (windows.len() as f32 * 48.0).clamp(48.0, 216.0);
            children.push(
                scrollable(column(rows).spacing(spacing.xs).width(Length::Fill))
                    .height(Length::Fixed(list_height))
                    .into(),
            );
        }
        if windows.is_empty() && Self::dock_menu_target_static(target) {
            children.push(
                components::action_button(
                    tokens,
                    text(strings.dock_open)
                        .size(size_body)
                        .font(style::medium_font(tokens)),
                    Message::DockMenuOpen,
                    ActionButtonOptions::primary(),
                )
                .width(Length::Fill)
                .into(),
            );
        }
        let pin_index = match target {
            DockMenuTarget::Application(index)
            | DockMenuTarget::Running {
                app_index: Some(index),
                ..
            } => Some(*index),
            _ => None,
        };
        if let Some(index) = pin_index
            && let Some(app) = self.applications.get(index)
            && !Self::app_is_builtin(app)
        {
            let pinned = self.is_app_pinned(index);
            let label = if pinned {
                strings.dock_unpin
            } else {
                strings.dock_pin
            };
            children.push(
                components::action_button(
                    tokens,
                    text(label).size(size_body).font(style::medium_font(tokens)),
                    Message::DockMenuTogglePin,
                    ActionButtonOptions::secondary(),
                )
                .width(Length::Fill)
                .into(),
            );
        }
        let card = components::card(
            tokens,
            column(children).spacing(spacing.medium).width(Length::Fill),
        )
        .width(Length::Fixed(DOCK_MENU_WIDTH))
        .height(Length::Shrink);

        let output_width = self.primary_output_width() as f32;
        let output_height = self
            .primary_output_id()
            .and_then(|id| self.outputs.get(&id))
            .map(|output| output.logical_size.1.max(1) as f32)
            .unwrap_or(720.0);
        let left = (self.dock_menu.anchor_x - DOCK_MENU_WIDTH / 2.0)
            .clamp(8.0, (output_width - DOCK_MENU_WIDTH - 8.0).max(8.0));
        let dock_bottom = if self.config.panel.is_bottom() {
            self.panel_height as f32 + 8.0
        } else {
            8.0
        };
        let bottom_gap = (dock_bottom + DOCK_HEIGHT + 8.0).min((output_height - 80.0).max(8.0));
        let card_layer = column![
            Space::new().height(Length::Fill),
            row![Space::new().width(Length::Fixed(left)), card].width(Length::Fill),
            Space::new().height(Length::Fixed(bottom_gap)),
        ]
        .width(Length::Fill)
        .height(Length::Fill);
        let scrim_surface = container(Space::new().width(Length::Fill).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill);
        let scrim = mouse_area(scrim_surface).on_press(Message::CloseDockMenu);
        stack([scrim.into(), card_layer.into()])
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn tray_menu_view(&self) -> Element<'_, Message> {
        let Some(menu) = &self.tray_menu else {
            return empty_view();
        };
        let tokens = &self.tokens;
        let strings = self.strings;
        let spacing = &tokens.spacing;
        let size_body = tokens.typography.font_size_body;
        let mut rows: Vec<(usize, &TrayMenuItem, bool)> = Vec::new();
        fn collect<'a>(
            items: &'a [TrayMenuItem],
            depth: usize,
            rows: &mut Vec<(usize, &'a TrayMenuItem, bool)>,
        ) {
            for item in items {
                if !item.visible {
                    continue;
                }
                let is_separator = item.item_type.eq_ignore_ascii_case("separator");
                if is_separator {
                    rows.push((depth, item, false));
                    continue;
                }
                if !item.label.trim().is_empty() {
                    rows.push((depth, item, !item.children.is_empty()));
                }
                if !item.children.is_empty() {
                    collect(&item.children, depth + 1, rows);
                }
            }
        }
        collect(&menu.items, 0, &mut rows);

        let mut items: Vec<Element<'_, Message>> = Vec::new();
        for (depth, item, has_children) in &rows {
            if item.item_type.eq_ignore_ascii_case("separator") {
                let separator_tokens = tokens.clone();
                items.push(
                    container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
                        .width(Length::Fill)
                        .height(Length::Fixed(1.0))
                        .style(move |_| iced::widget::container::Style {
                            background: Some(Background::Color(style::to_iced_color(style::mix(
                                separator_tokens.colors.surface,
                                separator_tokens.colors.border,
                                0.35,
                            )))),
                            ..Default::default()
                        })
                        .into(),
                );
                continue;
            }
            let active = item.toggle_state == Some(1);
            let clickable = item.enabled && !*has_children;
            let label_tokens = tokens.clone();
            let button_tokens = tokens.clone();
            let indent = spacing.small + spacing.xs + (*depth as f32) * spacing.medium;
            items.push(
                button(
                    text(item.label.clone())
                        .size(size_body)
                        .width(Length::Fill)
                        .style(move |_| style::text_style(&label_tokens)),
                )
                .on_press_maybe(clickable.then_some(Message::TrayMenuSelect(item.id)))
                .padding([spacing.small, indent])
                .width(Length::Fill)
                .style(move |_, status| panel_button_style(&button_tokens, active, status))
                .into(),
            );
        }
        let list: Element<'_, Message> = if items.is_empty() {
            let empty_tokens = tokens.clone();
            container(
                text(strings.tray_menu_empty)
                    .size(size_body)
                    .style(move |_| style::muted_text_style(&empty_tokens)),
            )
            .padding([spacing.small, spacing.medium])
            .width(Length::Fill)
            .into()
        } else {
            let height = (rows.len() as f32 * 36.0).clamp(36.0, 384.0);
            scrollable(column(items).spacing(spacing.xs).width(Length::Fill))
                .height(Length::Fixed(height))
                .into()
        };
        let card_tokens = tokens.clone();
        let card = container(list)
            .padding(spacing.medium)
            .width(Length::Fixed(300.0))
            .height(Length::Shrink)
            .style(move |_| rounded_panel_style(&card_tokens));
        let card_row = row![
            Space::new().width(Length::Fill),
            card,
            Space::new().width(Length::Fixed(8.0)),
        ]
        .width(Length::Fill);
        let panel_gap = self.panel_height as f32 + 8.0;
        let card_layer: Element<'_, Message> = if self.config.panel.is_bottom() {
            column![
                Space::new().height(Length::Fill),
                card_row,
                Space::new().height(Length::Fixed(panel_gap)),
            ]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        } else {
            column![
                Space::new().height(Length::Fixed(panel_gap)),
                card_row,
                Space::new().height(Length::Fill),
            ]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        };
        let scrim_surface = container(Space::new().width(Length::Fill).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill);
        let scrim = mouse_area(scrim_surface).on_press(Message::CloseTrayMenu);
        stack([scrim.into(), card_layer])
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn window_switcher_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let strings = self.strings;
        let spacing = &tokens.spacing;
        let switcher = &self.wm_state.window_switcher;
        if !switcher.active || switcher.toplevels.is_empty() {
            return empty_view();
        }
        let columns = switcher.toplevels.len().clamp(1, 4);
        let mut rows: Vec<Element<'_, Message>> = Vec::new();
        for chunk in switcher.toplevels.chunks(columns) {
            let mut tiles: Vec<Element<'_, Message>> = Vec::new();
            for toplevel in chunk {
                let app = self
                    .applications
                    .iter()
                    .find(|app| Self::app_matches_id(app, &toplevel.app_id));
                let icon = app
                    .map(|app| application_icon_sized(app, tokens, 48))
                    .unwrap_or_else(|| icons::icon_handle_sized(&tokens.icons.launcher, 48));
                let title = if toplevel.title.trim().is_empty() {
                    strings.dock_untitled_window.to_owned()
                } else {
                    truncate_title(toplevel.title.trim(), 28)
                };
                let workspace = toplevel
                    .workspace_id
                    .and_then(|id| self.wm_state.workspaces.get(&id))
                    .map(|workspace| workspace.name.clone());
                let title_tokens = tokens.clone();
                let workspace_tokens = tokens.clone();
                let mut labels: Vec<Element<'_, Message>> = vec![
                    text(title)
                        .size(tokens.typography.font_size_small)
                        .font(style::medium_font(tokens))
                        .width(Length::Fill)
                        .align_x(Alignment::Center)
                        .style(move |_| style::text_style(&title_tokens))
                        .into(),
                ];
                if let Some(workspace) = workspace {
                    labels.push(
                        text(workspace)
                            .size(tokens.typography.font_size_small)
                            .width(Length::Fill)
                            .align_x(Alignment::Center)
                            .style(move |_| style::muted_text_style(&workspace_tokens))
                            .into(),
                    );
                }
                let selected = switcher.selected_toplevel == Some(toplevel.id);
                let style_tokens = tokens.clone();
                let tile = container(
                    column![
                        container(
                            image_widget(icon)
                                .width(Length::Fixed(48.0))
                                .height(Length::Fixed(48.0))
                        )
                        .width(Length::Fill)
                        .center_x(Length::Fill),
                        column(labels)
                            .spacing(spacing.xs / 2.0)
                            .width(Length::Fill)
                            .align_x(Alignment::Center),
                    ]
                    .spacing(spacing.xs)
                    .width(Length::Fill)
                    .align_x(Alignment::Center),
                )
                .padding([spacing.small, spacing.small + spacing.xs])
                .width(Length::Fixed(180.0))
                .style(move |_| dock_entry_style(&style_tokens, selected, false, false, false));
                tiles.push(tile.into());
            }
            rows.push(
                row(tiles)
                    .spacing(spacing.small)
                    .align_y(Alignment::Center)
                    .into(),
            );
        }
        let card_tokens = tokens.clone();
        let card = container(
            column(rows)
                .spacing(spacing.small)
                .align_x(Alignment::Center),
        )
        .padding([spacing.large, spacing.large])
        .style(move |_| rounded_panel_style(&card_tokens));
        let card_layer = container(card)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill);
        let scrim_tokens = tokens.clone();
        let scrim_surface = container(Space::new().width(Length::Fill).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| style::scrim(&scrim_tokens));
        stack([scrim_surface.into(), card_layer.into()])
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn quick_panel_header(
        &self,
        kind: QuickPanelKind,
        title: &'static str,
    ) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let icon_ref = match kind {
            QuickPanelKind::Wifi => &tokens.icons.network,
            QuickPanelKind::Bluetooth => &tokens.icons.bluetooth,
            QuickPanelKind::Volume => {
                if self.audio_snapshot.muted {
                    &tokens.icons.volume_muted
                } else {
                    &tokens.icons.volume
                }
            }
        };
        let title_tokens = tokens.clone();
        row![
            icons::icon(icon_ref).width(20).height(20),
            text(title)
                .size(tokens.typography.font_size_large)
                .font(style::medium_font(tokens))
                .style(move |_| style::text_style(&title_tokens)),
            Space::new().width(Length::Fill),
            components::icon_button_sized(
                tokens,
                icons::icon_handle(&tokens.icons.close),
                14.0,
                6.0,
                Message::CloseQuickPanel,
                false,
            ),
        ]
        .spacing(tokens.spacing.small)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .into()
    }

    fn quick_panel_view(&self, kind: QuickPanelKind) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let title = match kind {
            QuickPanelKind::Wifi => self.strings.quick_wifi_title,
            QuickPanelKind::Bluetooth => self.strings.quick_bluetooth_title,
            QuickPanelKind::Volume => self.strings.quick_volume_title,
        };
        let header = self.quick_panel_header(kind, title);
        let body = match kind {
            QuickPanelKind::Wifi => self.wifi_panel_view(),
            QuickPanelKind::Bluetooth => self.bluetooth_panel_view(),
            QuickPanelKind::Volume => self.volume_panel_view(),
        };
        let root_tokens = tokens.clone();
        container(
            column![header, body]
                .spacing(tokens.spacing.medium)
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .padding(tokens.spacing.xl + tokens.spacing.small)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| rounded_panel_style(&root_tokens))
        .into()
    }

    fn wifi_panel_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let strings = self.strings;
        let spacing = &tokens.spacing;
        let size_body = tokens.typography.font_size_body;
        let size_small = tokens.typography.font_size_small;
        let snapshot = &self.network_snapshot;
        let mut items: Vec<Element<'_, Message>> = Vec::new();
        if !snapshot.available {
            items.push(
                components::banner(
                    tokens,
                    strings.status_wifi_unavailable.to_owned(),
                    tokens.colors.error,
                )
                .into(),
            );
            if let Some(error) = &snapshot.error {
                items.push(
                    text(error.clone())
                        .size(size_small)
                        .style(move |_| style::muted_text_style(tokens))
                        .into(),
                );
            }
        } else {
            let status_label = if snapshot.enabled {
                strings.wifi_on
            } else {
                strings.wifi_off
            };
            let toggle_label = if snapshot.enabled {
                strings.wifi_turn_off
            } else {
                strings.wifi_turn_on
            };
            items.push(
                row![
                    text(status_label).size(size_body),
                    Space::new().width(Length::Fill),
                    components::secondary_button(tokens, toggle_label, Message::WifiToggle),
                ]
                .spacing(spacing.small)
                .align_y(Alignment::Center)
                .width(Length::Fill)
                .into(),
            );
            if let Some(ssid) = &snapshot.connected_ssid {
                items.push(
                    row![
                        text(format!("{}: {}", strings.wifi_connected, ssid))
                            .size(size_small)
                            .width(Length::Fill),
                        components::secondary_button(
                            tokens,
                            strings.wifi_disconnect,
                            Message::WifiDisconnect,
                        ),
                    ]
                    .spacing(spacing.small)
                    .align_y(Alignment::Center)
                    .width(Length::Fill)
                    .into(),
                );
            } else {
                items.push(
                    text(strings.wifi_disconnected)
                        .size(size_small)
                        .style(move |_| style::muted_text_style(tokens))
                        .into(),
                );
            }
            if let Some(error) = &snapshot.error {
                items.push(
                    components::banner(
                        tokens,
                        format!("{}: {error}", strings.status_error),
                        tokens.colors.error,
                    )
                    .into(),
                );
            }
            if let Some(join) = &self.wifi_join {
                let label = format!("{}: {}", strings.wifi_password_for, join.ssid);
                let input = components::text_input(
                    tokens,
                    strings.wifi_password_placeholder,
                    &join.password,
                )
                .id(self.wifi_password_input_id.clone())
                .secure(true)
                .on_input(Message::WifiPasswordChanged)
                .on_submit(Message::WifiJoinSubmit);
                items.push(
                    text(label)
                        .size(size_small)
                        .style(move |_| style::muted_text_style(tokens))
                        .into(),
                );
                items.push(input.into());
                items.push(
                    row![
                        Space::new().width(Length::Fill),
                        components::secondary_button(
                            tokens,
                            strings.wifi_cancel,
                            Message::WifiJoinCancel,
                        ),
                        components::primary_button(
                            tokens,
                            strings.wifi_connect,
                            Message::WifiJoinSubmit,
                        ),
                    ]
                    .spacing(spacing.small)
                    .align_y(Alignment::Center)
                    .into(),
                );
            } else {
                items.push(
                    row![
                        text(strings.wifi_networks)
                            .size(size_small)
                            .style(move |_| style::muted_text_style(tokens)),
                        Space::new().width(Length::Fill),
                        components::secondary_button(tokens, strings.wifi_scan, Message::WifiScan),
                    ]
                    .spacing(spacing.small)
                    .align_y(Alignment::Center)
                    .width(Length::Fill)
                    .into(),
                );
                if snapshot.networks.is_empty() {
                    items.push(
                        container(
                            text(strings.wifi_no_networks)
                                .size(size_body)
                                .style(move |_| style::muted_text_style(tokens)),
                        )
                        .width(Length::Fill)
                        .height(Length::Fixed(100.0))
                        .center_x(Length::Fill)
                        .center_y(Length::Fill)
                        .into(),
                    );
                } else {
                    let mut rows: Vec<Element<'_, Message>> = Vec::new();
                    for (index, network) in snapshot.networks.iter().enumerate() {
                        let state = match (network.active, network.secured) {
                            (true, true) => format!(
                                "{} · {}",
                                strings.wifi_connected_badge, strings.wifi_secured
                            ),
                            (true, false) => strings.wifi_connected_badge.to_owned(),
                            (false, true) => strings.wifi_secured.to_owned(),
                            (false, false) => strings.wifi_open.to_owned(),
                        };
                        rows.push(
                            components::icon_menu_row(
                                tokens,
                                icons::icon_handle(&tokens.icons.network),
                                18.0,
                                network.ssid.clone(),
                                Some(format!("{state} · {}%", network.strength)),
                                network.active,
                                Message::WifiNetworkClicked(index),
                            )
                            .into(),
                        );
                    }
                    let list_tokens = tokens.clone();
                    items.push(
                        container(
                            scrollable(column(rows).spacing(spacing.xs).width(Length::Fill))
                                .height(Length::Fill),
                        )
                        .padding(spacing.small)
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .style(move |_| grouped_list_style(&list_tokens))
                        .into(),
                    );
                }
            }
        }
        column(items)
            .spacing(spacing.medium)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn bluetooth_panel_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let strings = self.strings;
        let spacing = &tokens.spacing;
        let size_body = tokens.typography.font_size_body;
        let size_small = tokens.typography.font_size_small;
        let snapshot = &self.bluetooth_snapshot;
        let mut items: Vec<Element<'_, Message>> = Vec::new();
        if !snapshot.available {
            items.push(
                components::banner(
                    tokens,
                    strings.status_bluetooth_unavailable.to_owned(),
                    tokens.colors.error,
                )
                .into(),
            );
            if let Some(error) = &snapshot.error {
                items.push(
                    text(error.clone())
                        .size(size_small)
                        .style(move |_| style::muted_text_style(tokens))
                        .into(),
                );
            }
        } else {
            let status_label = if snapshot.powered {
                strings.bluetooth_on
            } else {
                strings.bluetooth_off
            };
            let power_label = if snapshot.powered {
                strings.bluetooth_turn_off
            } else {
                strings.bluetooth_turn_on
            };
            let scan_label = if snapshot.discovering {
                strings.bluetooth_stop_scan
            } else {
                strings.bluetooth_scan
            };
            let mut status_children: Vec<Element<'_, Message>> = vec![
                text(status_label).size(size_body).into(),
                Space::new().width(Length::Fill).into(),
            ];
            if snapshot.powered {
                status_children.push(
                    components::secondary_button(tokens, scan_label, Message::BluetoothToggleScan)
                        .into(),
                );
            }
            status_children.push(
                components::secondary_button(tokens, power_label, Message::BluetoothTogglePower)
                    .into(),
            );
            items.push(
                row(status_children)
                    .spacing(spacing.small)
                    .align_y(Alignment::Center)
                    .width(Length::Fill)
                    .into(),
            );
            if let Some(error) = &snapshot.error {
                items.push(
                    components::banner(
                        tokens,
                        format!("{}: {error}", strings.status_error),
                        tokens.colors.error,
                    )
                    .into(),
                );
            }
            if self.bluetooth_prompt.is_none()
                && let Some(notice) = &self.bluetooth_notice
            {
                let notice_text = match notice {
                    BluetoothNoticeKind::Passkey(passkey) => {
                        format!("{}: {passkey}", strings.bluetooth_passkey_label)
                    }
                    BluetoothNoticeKind::PinCode(pin) => {
                        format!("{}: {pin}", strings.bluetooth_pin_label)
                    }
                };
                items.push(components::banner(tokens, notice_text, tokens.colors.warning).into());
            }
            if let Some(prompt) = &self.bluetooth_prompt {
                match &prompt.kind {
                    AgentPromptKind::Confirm { passkey, service } => {
                        let heading = if *service {
                            format!("{} {}", strings.bluetooth_service_prompt, prompt.device)
                        } else {
                            format!("{} {}", strings.bluetooth_pair_with, prompt.device)
                        };
                        items.push(text(heading).size(size_body).into());
                        if let Some(passkey) = passkey {
                            items.push(
                                text(format!("{}: {passkey}", strings.bluetooth_passkey_label))
                                    .size(size_body)
                                    .into(),
                            );
                        }
                        items.push(
                            row![
                                Space::new().width(Length::Fill),
                                components::secondary_button(
                                    tokens,
                                    strings.bluetooth_cancel,
                                    Message::BluetoothAgentCancel,
                                ),
                                components::primary_button(
                                    tokens,
                                    strings.bluetooth_confirm,
                                    Message::BluetoothAgentConfirm,
                                ),
                            ]
                            .spacing(spacing.small)
                            .align_y(Alignment::Center)
                            .into(),
                        );
                    }
                    AgentPromptKind::Passkey | AgentPromptKind::PinCode => {
                        let is_passkey = matches!(prompt.kind, AgentPromptKind::Passkey);
                        let heading = if is_passkey {
                            format!("{} {}", strings.bluetooth_passkey_prompt, prompt.device)
                        } else {
                            format!("{} {}", strings.bluetooth_pin_prompt, prompt.device)
                        };
                        let placeholder = if is_passkey {
                            strings.bluetooth_passkey_placeholder
                        } else {
                            strings.bluetooth_pin_placeholder
                        };
                        items.push(text(heading).size(size_body).into());
                        items.push(
                            components::text_input(
                                tokens,
                                placeholder,
                                &self.bluetooth_prompt_input,
                            )
                            .id(self.bluetooth_prompt_input_id.clone())
                            .on_input(Message::BluetoothPromptInputChanged)
                            .on_submit(Message::BluetoothAgentSubmit)
                            .into(),
                        );
                        if let Some(error) = &self.bluetooth_prompt_error {
                            items.push(
                                text(error.clone())
                                    .size(size_small)
                                    .style(move |_| style::colored_text_style(tokens.colors.error))
                                    .into(),
                            );
                        }
                        items.push(
                            row![
                                Space::new().width(Length::Fill),
                                components::secondary_button(
                                    tokens,
                                    strings.bluetooth_cancel,
                                    Message::BluetoothAgentCancel,
                                ),
                                components::primary_button(
                                    tokens,
                                    strings.bluetooth_confirm,
                                    Message::BluetoothAgentSubmit,
                                ),
                            ]
                            .spacing(spacing.small)
                            .align_y(Alignment::Center)
                            .into(),
                        );
                    }
                }
            } else {
                items.push(
                    text(strings.bluetooth_devices)
                        .size(size_small)
                        .style(move |_| style::muted_text_style(tokens))
                        .into(),
                );
                if snapshot.devices.is_empty() {
                    items.push(
                        container(
                            text(strings.bluetooth_no_devices)
                                .size(size_body)
                                .style(move |_| style::muted_text_style(tokens)),
                        )
                        .width(Length::Fill)
                        .height(Length::Fixed(120.0))
                        .center_x(Length::Fill)
                        .center_y(Length::Fill)
                        .into(),
                    );
                } else {
                    let mut rows: Vec<Element<'_, Message>> = Vec::new();
                    for (index, device) in snapshot.devices.iter().enumerate() {
                        let state = if device.connected {
                            strings.bluetooth_connected
                        } else if device.paired {
                            strings.bluetooth_paired
                        } else {
                            strings.bluetooth_available
                        };
                        let secondary = if device.address.is_empty() {
                            state.to_owned()
                        } else {
                            format!("{state} — {}", device.address)
                        };
                        rows.push(
                            components::icon_menu_row(
                                tokens,
                                icons::icon_handle(&tokens.icons.bluetooth),
                                18.0,
                                device.name.clone(),
                                Some(secondary),
                                device.connected,
                                Message::BluetoothDeviceClicked(index),
                            )
                            .into(),
                        );
                    }
                    let list_tokens = tokens.clone();
                    items.push(
                        container(
                            scrollable(column(rows).spacing(spacing.xs).width(Length::Fill))
                                .height(Length::Fill),
                        )
                        .padding(spacing.small)
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .style(move |_| grouped_list_style(&list_tokens))
                        .into(),
                    );
                }
            }
        }
        column(items)
            .spacing(spacing.medium)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn volume_panel_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let strings = self.strings;
        let spacing = &tokens.spacing;
        let size_small = tokens.typography.font_size_small;
        let snapshot = &self.audio_snapshot;
        let mut items: Vec<Element<'_, Message>> = Vec::new();
        if !snapshot.available {
            items.push(
                components::banner(
                    tokens,
                    strings.status_audio_unavailable.to_owned(),
                    tokens.colors.error,
                )
                .into(),
            );
            if let Some(error) = &snapshot.error {
                items.push(
                    text(error.clone())
                        .size(size_small)
                        .style(move |_| style::muted_text_style(tokens))
                        .into(),
                );
            }
        } else {
            let percent = self.volume_slider.round().clamp(0.0, 100.0) as u8;
            let percent_tokens = tokens.clone();
            items.push(
                container(
                    text(format!("{percent}%"))
                        .size(tokens.typography.font_size_title)
                        .font(style::medium_font(tokens))
                        .style(move |_| style::text_style(&percent_tokens)),
                )
                .width(Length::Fill)
                .center_x(Length::Fill)
                .into(),
            );
            let slider_tokens = tokens.clone();
            let slider = slider(
                0.0..=100.0,
                self.volume_slider,
                Message::VolumeSliderChanged,
            )
            .step(5.0_f32)
            .on_release(Message::VolumeSliderReleased)
            .style(move |_, status| volume_slider_style(&slider_tokens, status));
            let muted = snapshot.muted;
            let mute_icon = icons::icon_handle(if muted {
                &tokens.icons.volume_muted
            } else {
                &tokens.icons.volume
            });
            let mute_button =
                components::icon_button(tokens, mute_icon, Message::VolumeMuteToggle, muted);
            items.push(
                row![slider, mute_button]
                    .spacing(spacing.small)
                    .align_y(Alignment::Center)
                    .width(Length::Fill)
                    .into(),
            );
            if muted {
                items.push(
                    text(strings.volume_muted)
                        .size(size_small)
                        .style(move |_| style::muted_text_style(tokens))
                        .into(),
                );
            }
            if let Some(error) = &snapshot.error {
                items.push(
                    components::banner(
                        tokens,
                        format!("{}: {error}", strings.status_error),
                        tokens.colors.error,
                    )
                    .into(),
                );
            }
        }
        column(items)
            .spacing(spacing.medium)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn launcher_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let spacing = &tokens.spacing;
        let size_body = tokens.typography.font_size_body;
        let size_small = tokens.typography.font_size_small;

        let search = components::text_input(
            tokens,
            self.strings.launcher_placeholder,
            &self.launcher.query,
        )
        .id(self.launcher_input_id.clone())
        .on_input(Message::LauncherQueryChanged)
        .on_submit(Message::LauncherSubmit);

        let mut items: Vec<Element<'_, Message>> = Vec::new();
        items.push(
            row![
                icons::icon_from(tokens, |icons| &icons.search)
                    .width(18)
                    .height(18),
                search,
            ]
            .spacing(spacing.small)
            .align_y(Alignment::Center)
            .into(),
        );
        items.push(
            text(self.strings.applications)
                .size(size_small)
                .font(style::medium_font(tokens))
                .style(move |_| style::muted_text_style(tokens))
                .into(),
        );
        if let Some(error) = &self.launcher.error {
            items.push(components::banner(tokens, error.clone(), tokens.colors.error).into());
        }

        let list: Element<'_, Message> = if self.launcher.results.is_empty() {
            container(
                text(self.strings.no_applications)
                    .size(size_body)
                    .style(move |_| style::muted_text_style(tokens)),
            )
            .width(Length::Fill)
            .height(Length::Fixed(320.0))
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into()
        } else {
            let mut rows: Vec<Element<'_, Message>> = Vec::new();
            for (position, app_index) in self.launcher.results.iter().copied().enumerate() {
                let Some(app) = self.applications.get(app_index) else {
                    continue;
                };
                let selected = position == self.launcher.selected;
                let row_button = components::icon_menu_row(
                    tokens,
                    application_icon(app, tokens),
                    24.0,
                    app.name.clone(),
                    app.comment.clone(),
                    selected,
                    Message::LauncherResult(position),
                )
                .width(Length::Fill);
                if Self::app_is_builtin(app) {
                    rows.push(row_button.into());
                } else {
                    let pinned = self.is_app_pinned(app_index);
                    let pin_button = components::icon_button_sized(
                        tokens,
                        icons::icon_handle_sized(&tokens.icons.pin, 16),
                        16.0,
                        6.0,
                        Message::LauncherPinToggled(app_index),
                        pinned,
                    );
                    rows.push(
                        row![row_button, pin_button]
                            .spacing(spacing.xs)
                            .align_y(Alignment::Center)
                            .width(Length::Fill)
                            .into(),
                    );
                }
            }
            scrollable(column(rows).spacing(spacing.xs).width(Length::Fill))
                .height(Length::Fixed(340.0))
                .into()
        };
        items.push(list);

        let card = components::card(
            tokens,
            column(items).spacing(spacing.medium).width(Length::Fill),
        )
        .width(Length::Fixed(640.0))
        .height(Length::Shrink);

        let card_layer = container(card)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill);

        let scrim_tokens = tokens.clone();
        let scrim_surface = container(Space::new().width(Length::Fill).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| style::scrim(&scrim_tokens));
        let scrim = mouse_area(scrim_surface).on_press(Message::CloseLauncher);

        stack([scrim.into(), card_layer.into()])
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn notifications_view(&self, notification_id: u32) -> Element<'_, Message> {
        let Some(notification) = self
            .notifications
            .iter()
            .find(|notification| notification.id == notification_id)
        else {
            return empty_view();
        };
        let tokens = &self.tokens;
        let spacing = &tokens.spacing;
        let size_body = tokens.typography.font_size_body;
        let size_small = tokens.typography.font_size_small;
        let id = notification.id;

        let app_tokens = tokens.clone();
        let app_name = text(notification.app_name.clone())
            .size(size_small)
            .style(move |_| style::muted_text_style(&app_tokens));
        let summary = text(notification.summary.clone())
            .size(size_body)
            .font(style::medium_font(tokens));
        let body_tokens = tokens.clone();
        let body = text(notification.body.clone())
            .size(size_small)
            .style(move |_| style::muted_text_style(&body_tokens));
        let content = row![
            image_widget(notification_icon(&notification.app_icon, tokens))
                .width(32)
                .height(32),
            column![app_name, summary, body]
                .spacing(spacing.xs)
                .width(Length::Fill),
        ]
        .spacing(spacing.medium)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .padding([spacing.medium, spacing.medium + spacing.xs]);
        let toast_tokens = tokens.clone();
        button(content)
            .on_press(Message::DismissNotification(id))
            .padding(0)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_, status| notification_toast_style(&toast_tokens, status))
            .into()
    }

    fn session_menu_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let strings = &self.strings;
        let spacing = &tokens.spacing;
        let size_body = tokens.typography.font_size_body;
        let size_small = tokens.typography.font_size_small;

        let mut children: Vec<Element<'_, Message>> = Vec::new();
        if let Some(error) = &self.session_menu.error {
            children.push(info_banner(tokens, error.clone(), tokens.colors.error));
        } else if let Some(notice) = &self.session_menu.notice {
            children.push(info_banner(tokens, notice.clone(), tokens.colors.warning));
        }

        if let Some(pending) = self.session_menu.pending {
            children.push(
                text(strings.session_working)
                    .size(size_body)
                    .font(style::medium_font(tokens))
                    .style(move |_| style::muted_text_style(tokens))
                    .into(),
            );
            children.push(
                text(session_action_label(strings, pending))
                    .size(size_small)
                    .style(move |_| style::muted_text_style(tokens))
                    .into(),
            );
        } else if let Some(action) = self.session_menu.confirmation {
            children.push(
                text(session_action_confirm(strings, action))
                    .size(size_body)
                    .font(style::medium_font(tokens))
                    .into(),
            );
            let confirm = components::action_button(
                tokens,
                text(strings.session_confirm)
                    .size(size_body)
                    .font(style::medium_font(tokens)),
                Message::SessionMenuConfirm,
                ActionButtonOptions::destructive().focused(self.session_menu.confirm_selected == 1),
            )
            .width(Length::Fill);
            let cancel = components::action_button(
                tokens,
                text(strings.session_cancel)
                    .size(size_body)
                    .font(style::medium_font(tokens)),
                Message::SessionMenuCancel,
                ActionButtonOptions::secondary().focused(self.session_menu.confirm_selected == 0),
            )
            .width(Length::Fill);
            children.push(confirm.into());
            children.push(cancel.into());
        } else {
            let selected = self.session_menu.selected;
            children.push(session_menu_button(
                tokens,
                icons::icon_handle(&tokens.icons.lock),
                strings.session_lock.to_owned(),
                selected == 0,
                Message::SessionMenuLock,
            ));
            children.push(session_menu_button(
                tokens,
                icons::icon_handle(&tokens.icons.logout),
                strings.session_logout.to_owned(),
                selected == 1,
                Message::SessionMenuAction(SessionAction::Logout),
            ));
            children.push(menu_separator(tokens));
            children.push(session_menu_button(
                tokens,
                icons::icon_handle(&tokens.icons.reboot),
                strings.session_restart.to_owned(),
                selected == 2,
                Message::SessionMenuAction(SessionAction::Restart),
            ));
            children.push(session_menu_button(
                tokens,
                icons::icon_handle(&tokens.icons.power),
                strings.session_shutdown.to_owned(),
                selected == 3,
                Message::SessionMenuAction(SessionAction::Shutdown),
            ));
            children.push(session_menu_button(
                tokens,
                icons::icon_handle(&tokens.icons.suspend),
                strings.session_suspend.to_owned(),
                selected == 4,
                Message::SessionMenuAction(SessionAction::Suspend),
            ));
            children.push(menu_separator(tokens));
            children.push(session_menu_button(
                tokens,
                icons::icon_handle(&tokens.icons.settings),
                strings.session_settings.to_owned(),
                selected == 5,
                Message::SessionMenuSettings,
            ));
        }

        let root_tokens = tokens.clone();
        container(
            column(children)
                .spacing(spacing.xs)
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .padding(spacing.medium)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| rounded_panel_style(&root_tokens))
        .into()
    }
}

fn redraw_scope_for(message: &Message, ids: &RedrawIds) -> RedrawScope {
    let window_or_all = |window: Option<window::Id>| match window {
        Some(window) => RedrawScope::Window(window),
        None => RedrawScope::All,
    };
    match message {
        Message::DockTick(_)
        | Message::DockPointerEntered
        | Message::DockPointerLeft
        | Message::DockPointerMoved(_)
        | Message::DockPointerReleased
        | Message::DockEntryActivated(_)
        | Message::DockEntryPressed(_)
        | Message::DockEntryHovered(_)
        | Message::DockEntryUnhovered(_) => match ids.dock {
            Some(window) => RedrawScope::Window(window),
            None => RedrawScope::None,
        },
        Message::DockMargin { window, .. } | Message::DockLayout { window, .. } => {
            RedrawScope::Window(*window)
        }
        Message::DesktopIcons(_) | Message::DesktopIconClicked(_) => window_or_all(ids.background),
        Message::Clock(_) => {
            if ids.panel_count == 1 {
                window_or_all(ids.panel)
            } else {
                RedrawScope::All
            }
        }
        Message::Network(_) | Message::Audio(_) | Message::Bluetooth(_) => {
            if ids.quick_panel.is_some() {
                RedrawScope::All
            } else {
                window_or_all(ids.panel)
            }
        }
        Message::Tray(_) => {
            if ids.panel_count == 1 {
                window_or_all(ids.panel)
            } else {
                RedrawScope::All
            }
        }
        Message::TrayActivated(_)
        | Message::TraySecondaryActivate(_)
        | Message::TrayContextMenu(_)
        | Message::TrayScroll { .. } => RedrawScope::None,
        Message::SettingsBackgroundChanged(_)
        | Message::SettingsPanelPosition(_)
        | Message::SettingsKeyboardLayoutChanged(_)
        | Message::SettingsKeyboardVariantChanged(_)
        | Message::SettingsKeyboardOptionsChanged(_)
        | Message::SettingsKeybindingChanged { .. }
        | Message::SettingsCancel
        | Message::SettingsSectionSelected(_) => window_or_all(ids.settings),
        Message::SettingsSave => RedrawScope::All,
        Message::KeyPressed { window, .. } => RedrawScope::Window(*window),
        _ => RedrawScope::All,
    }
}

pub fn run_shell(locale: Locale) -> Result<(), String> {
    let config = load_shell_config();
    let strings = ShellStrings::for_locale(locale);
    let mut applications = discover_applications_from_env(locale);
    let launcher_app_count = applications.len();
    for installed in discover_installed_applications_from_env(locale) {
        if !applications
            .iter()
            .any(|application| application.desktop_id == installed.desktop_id)
        {
            applications.push(installed);
        }
    }
    tracing::info!(
        applications = launcher_app_count,
        installed_desktop_entries = applications.len(),
        "discovered desktop applications"
    );

    let (wm_command_tx, wm_command_rx) = iced::futures::channel::mpsc::unbounded();
    let (wm_event_tx, wm_event_rx) = iced::futures::channel::mpsc::unbounded();
    spawn_wm_client_from_env(wm_command_rx, wm_event_tx)?;

    let (control_tx, control_rx) = iced::futures::channel::mpsc::unbounded();
    spawn_control_service(control_tx)?;

    let (notification_hub, notification_rx) = spawn_notification_service();
    let (session_action_tx, session_action_rx) = iced::futures::channel::mpsc::unbounded();
    let (pam_prompt_tx, pam_prompt_rx) = iced::futures::channel::mpsc::unbounded();
    let (pam_result_tx, pam_result_rx) = iced::futures::channel::mpsc::unbounded();
    let (lock_tick_tx, lock_tick_rx) = iced::futures::channel::mpsc::unbounded();

    let (clock_tx, clock_rx) = iced::futures::channel::mpsc::unbounded();
    spawn_clock(clock_tx, locale);

    let (network_tx, network_rx) = spawn_network_service();
    let (bluetooth_tx, bluetooth_rx, bluetooth_broker) = spawn_bluetooth_service();
    let (audio_tx, audio_rx) = spawn_audio_service();
    let (tray_handle, tray_rx, tray_menu_rx) = spawn_tray_service_with_menu();
    let desktop_icon_rx = spawn_desktop_icon_service(locale);
    let (dock_tick_tx, dock_tick_rx) = iced::futures::channel::mpsc::unbounded();

    let tokens = FoxyTheme::default();
    let iced_theme = style::iced_theme(&tokens);
    let background = BackgroundData::load(&config, &tokens);
    let height = panel_height(&tokens);
    let initial_clock = now_datetime(locale);
    let (shell_broadcast, shell_events) = channel();

    let wm_slot = ChannelSlot::new(wm_event_rx);
    let clock_slot = ChannelSlot::new(clock_rx);
    let control_slot = ChannelSlot::new(control_rx);
    let notification_slot = ChannelSlot::new(notification_rx);
    let session_action_slot = ChannelSlot::new(session_action_rx);
    let pam_prompt_slot = ChannelSlot::new(pam_prompt_rx);
    let pam_result_slot = ChannelSlot::new(pam_result_rx);
    let lock_tick_slot = ChannelSlot::new(lock_tick_rx);
    let dock_tick_slot = ChannelSlot::new(dock_tick_rx);
    let desktop_icon_slot = ChannelSlot::new(desktop_icon_rx);
    let network_slot = ChannelSlot::new(network_rx);
    let bluetooth_slot = ChannelSlot::new(bluetooth_rx);
    let audio_slot = ChannelSlot::new(audio_rx);
    let tray_slot = ChannelSlot::new(tray_rx);
    let tray_menu_slot = ChannelSlot::new(tray_menu_rx);

    let redraw_ids = Arc::new(Mutex::new(RedrawIds::default()));
    let redraw_ids_for_boot = redraw_ids.clone();
    let boot = move || {
        let mut launcher = LauncherState::new();
        launcher.results = (0..launcher_app_count).collect();
        let dock_entries = resolve_dock_entries(&config, &applications);
        let app = ShellApp {
            shell_events: shell_events.clone(),
            tokens: tokens.clone(),
            iced_theme: iced_theme.clone(),
            strings,
            config: config.clone(),
            applications: applications.clone(),
            launcher_app_count,
            dock_entries,
            dock_runtime_order: Vec::new(),
            launcher,
            redraw_ids: redraw_ids_for_boot.clone(),
            wm_state: ShellState::default(),
            wm_commands: wm_command_tx.clone(),
            wm_slot: wm_slot.clone(),
            clock_slot: clock_slot.clone(),
            control_slot: control_slot.clone(),
            notification_hub: notification_hub.clone(),
            notifications: Vec::new(),
            notification_slot: notification_slot.clone(),
            session_action_tx: session_action_tx.clone(),
            session_action_slot: session_action_slot.clone(),
            pam_prompt_tx: pam_prompt_tx.clone(),
            pam_result_tx: pam_result_tx.clone(),
            lock_tick_tx: lock_tick_tx.clone(),
            pam_prompt_slot: pam_prompt_slot.clone(),
            pam_result_slot: pam_result_slot.clone(),
            lock_tick_slot: lock_tick_slot.clone(),
            lock: LockState::unlocked(),
            lock_input_id: iced::widget::Id::unique(),
            env_session_id: std::env::var("XDG_SESSION_ID").ok(),
            background: background.clone(),
            panel_height: height,
            outputs: BTreeMap::new(),
            windows: HashMap::new(),
            launcher_window: None,
            notification_windows: Vec::new(),
            session_menu_window: None,
            session_menu: SessionMenuState::default(),
            quick_panel: None,
            quick_panel_window: None,
            wifi_join: None,
            wifi_password_input_id: iced::widget::Id::unique(),
            bluetooth_prompt: None,
            bluetooth_prompt_input: String::new(),
            bluetooth_prompt_error: None,
            bluetooth_notice: None,
            bluetooth_prompt_input_id: iced::widget::Id::unique(),
            volume_slider: 0.0,
            dock: DockState::default(),
            dock_margin: None,
            dock_size: None,
            dock_menu: DockMenuState::default(),
            dock_menu_window: None,
            dock_tick_tx: dock_tick_tx.clone(),
            dock_tick_slot: dock_tick_slot.clone(),
            desktop_icons: Vec::new(),
            desktop_icon_slot: desktop_icon_slot.clone(),
            desktop_selected: None,
            desktop_last_click: None,
            network_tx: network_tx.clone(),
            network_snapshot: NetworkSnapshot::default(),
            network_slot: network_slot.clone(),
            bluetooth_tx: bluetooth_tx.clone(),
            bluetooth_snapshot: BluetoothSnapshot::default(),
            bluetooth_slot: bluetooth_slot.clone(),
            bluetooth_broker: bluetooth_broker.clone(),
            audio_tx: audio_tx.clone(),
            audio_snapshot: AudioSnapshot::default(),
            audio_slot: audio_slot.clone(),
            tray_items: Vec::new(),
            tray_handle: tray_handle.clone(),
            tray_slot: tray_slot.clone(),
            tray_menu: None,
            tray_menu_window: None,
            tray_menu_slot: tray_menu_slot.clone(),
            clock: initial_clock.clone(),
            launcher_input_id: iced::widget::Id::unique(),
            settings_paths: SettingsPaths::from_env(|key| std::env::var_os(key)),
            settings_window: None,
            settings: SettingsWindowState::default(),
            reload_signal: Arc::new(signal_parent_sighup),
            brightness_step: Arc::new(spawn_brightness_step),
        };
        (app, Task::none())
    };

    daemon(boot, "foxycat-shell", ShellApp::update, ShellApp::view)
        .redraw_scope(move |message| {
            let ids = redraw_ids
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            redraw_scope_for(message, &ids)
        })
        .theme(|state: &ShellApp, _| state.iced_theme.clone())
        .style(|state: &ShellApp, _: &Theme| iced::theme::Style {
            background_color: Color::TRANSPARENT,
            text_color: style::to_iced_color(state.tokens.colors.text),
        })
        .subscription(ShellApp::subscription)
        .title(ShellApp::window_title)
        .on_new_shell(|info| {
            matches!(info.shell, ShellType::SessionLock)
                .then_some(Message::SessionLockSurface(info.window))
        })
        .wl_settings(ExWlSettings {
            layer_settings: LayerShellSettings {
                start_mode: StartMode::Background,
                ..Default::default()
            },
            shell_broadcast,
            keep_compositor_alive: true,
            ..Default::default()
        })
        .run()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    use foxycat_ipc::{OutputInfo, Snapshot, ToplevelInfo, WorkspaceInfo};
    use foxycat_ui::shell::{Anchor, Layer};
    use futures::channel::mpsc::TryRecvError;

    fn output_snapshot(id: u32, name: &str, position: (i32, i32)) -> OutputSnapshot {
        OutputSnapshot {
            id,
            name: Some(name.to_owned()),
            logical_position: position,
            logical_size: (1280, 720),
        }
    }

    fn write_png(path: &std::path::Path) {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[255, 138, 31, 255]).unwrap();
        }
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn test_app() -> ShellApp {
        let tokens = FoxyTheme::default();
        let iced_theme = style::iced_theme(&tokens);
        let strings = ShellStrings::for_locale(Locale::En);
        let (shell_tx, shell_events) = channel();
        let _ = shell_tx;
        let (wm_commands, _wm_command_rx) = iced::futures::channel::mpsc::unbounded();
        let (_wm_tx, wm_rx) = iced::futures::channel::mpsc::unbounded();
        let (_clock_tx, clock_rx) = iced::futures::channel::mpsc::unbounded();
        let (_control_tx, control_rx) = iced::futures::channel::mpsc::unbounded();
        let (notification_hub_tx, _notification_hub_rx) = iced::futures::channel::mpsc::unbounded();
        let notification_hub = NotificationHub::new(notification_hub_tx);
        let (_notification_tx, notification_rx) = iced::futures::channel::mpsc::unbounded();
        let (session_action_tx, session_action_rx) = iced::futures::channel::mpsc::unbounded();
        let (pam_prompt_tx, pam_prompt_rx) = iced::futures::channel::mpsc::unbounded();
        let (pam_result_tx, pam_result_rx) = iced::futures::channel::mpsc::unbounded();
        let (lock_tick_tx, lock_tick_rx) = iced::futures::channel::mpsc::unbounded();
        let (dock_tick_tx, dock_tick_rx) = iced::futures::channel::mpsc::unbounded();
        let (_desktop_tx, desktop_icon_rx) =
            iced::futures::channel::mpsc::unbounded::<Vec<DesktopIcon>>();
        let (_network_update_tx, network_rx) =
            iced::futures::channel::mpsc::unbounded::<NetworkSnapshot>();
        let (_bluetooth_update_tx, bluetooth_rx) =
            iced::futures::channel::mpsc::unbounded::<BluetoothEvent>();
        let (_audio_update_tx, audio_rx) =
            iced::futures::channel::mpsc::unbounded::<AudioSnapshot>();
        let (_tray_update_tx, tray_rx) = iced::futures::channel::mpsc::unbounded::<Vec<TrayItem>>();
        let (_tray_menu_tx, tray_menu_rx) =
            iced::futures::channel::mpsc::unbounded::<TrayMenuEvent>();
        let (network_tx, network_rx_cmd) = mpsc::channel::<NetworkCommand>();
        std::mem::forget(network_rx_cmd);
        let (bluetooth_tx, bluetooth_rx_cmd) = mpsc::channel::<BluetoothCommand>();
        std::mem::forget(bluetooth_rx_cmd);
        let (audio_tx, audio_rx_cmd) = mpsc::channel::<AudioCommand>();
        std::mem::forget(audio_rx_cmd);
        let applications = vec![
            Application {
                desktop_id: "app-a".to_owned(),
                name: "Alpha".to_owned(),
                comment: Some("First app".to_owned()),
                keywords: vec!["one".to_owned()],
                exec: vec!["/bin/true".to_owned()],
                icon: None,
                terminal: false,
                path: None,
                startup_wm_class: None,
            },
            Application {
                desktop_id: "app-b".to_owned(),
                name: "Beta".to_owned(),
                comment: None,
                keywords: vec![],
                exec: vec!["/bin/true".to_owned()],
                icon: None,
                terminal: false,
                path: None,
                startup_wm_class: None,
            },
        ];
        let config = ShellConfig::default();
        let dock_entries = resolve_dock_entries(&config, &applications);
        let launcher_app_count = applications.len();
        ShellApp {
            shell_events,
            tokens: tokens.clone(),
            iced_theme,
            strings,
            config,
            dock_entries,
            dock_runtime_order: Vec::new(),
            launcher: LauncherState {
                open: false,
                query: String::new(),
                results: (0..applications.len()).collect(),
                selected: 0,
                error: None,
            },
            applications,
            launcher_app_count,
            redraw_ids: Arc::new(Mutex::new(RedrawIds::default())),
            wm_state: ShellState::default(),
            wm_commands,
            wm_slot: ChannelSlot::new(wm_rx),
            clock_slot: ChannelSlot::new(clock_rx),
            control_slot: ChannelSlot::new(control_rx),
            notification_hub,
            notifications: Vec::new(),
            notification_slot: ChannelSlot::new(notification_rx),
            session_action_tx,
            session_action_slot: ChannelSlot::new(session_action_rx),
            pam_prompt_tx,
            pam_result_tx,
            lock_tick_tx,
            pam_prompt_slot: ChannelSlot::new(pam_prompt_rx),
            pam_result_slot: ChannelSlot::new(pam_result_rx),
            lock_tick_slot: ChannelSlot::new(lock_tick_rx),
            lock: LockState::unlocked(),
            lock_input_id: iced::widget::Id::unique(),
            env_session_id: None,
            background: BackgroundData::load(&ShellConfig::default(), &tokens),
            panel_height: panel_height(&tokens),
            outputs: BTreeMap::new(),
            windows: HashMap::new(),
            launcher_window: None,
            notification_windows: Vec::new(),
            session_menu_window: None,
            session_menu: SessionMenuState::default(),
            quick_panel: None,
            quick_panel_window: None,
            wifi_join: None,
            wifi_password_input_id: iced::widget::Id::unique(),
            bluetooth_prompt: None,
            bluetooth_prompt_input: String::new(),
            bluetooth_prompt_error: None,
            bluetooth_notice: None,
            bluetooth_prompt_input_id: iced::widget::Id::unique(),
            volume_slider: 0.0,
            dock: DockState::default(),
            dock_margin: None,
            dock_size: None,
            dock_menu: DockMenuState::default(),
            dock_menu_window: None,
            dock_tick_tx,
            dock_tick_slot: ChannelSlot::new(dock_tick_rx),
            desktop_icons: Vec::new(),
            desktop_icon_slot: ChannelSlot::new(desktop_icon_rx),
            desktop_selected: None,
            desktop_last_click: None,
            network_tx,
            network_snapshot: NetworkSnapshot::default(),
            network_slot: ChannelSlot::new(network_rx),
            bluetooth_tx,
            bluetooth_snapshot: BluetoothSnapshot::default(),
            bluetooth_slot: ChannelSlot::new(bluetooth_rx),
            bluetooth_broker: AgentBroker::default(),
            audio_tx,
            audio_snapshot: AudioSnapshot::default(),
            audio_slot: ChannelSlot::new(audio_rx),
            tray_items: Vec::new(),
            tray_handle: TrayHandle::inert(),
            tray_slot: ChannelSlot::new(tray_rx),
            tray_menu: None,
            tray_menu_window: None,
            tray_menu_slot: ChannelSlot::new(tray_menu_rx),
            clock: DateSnapshot::default(),
            launcher_input_id: iced::widget::Id::unique(),
            settings_paths: SettingsPaths::for_test_root(std::path::Path::new(
                "/nonexistent/foxycat-shell-test",
            )),
            settings_window: None,
            settings: SettingsWindowState::default(),
            reload_signal: Arc::new(|| Ok(())),
            brightness_step: Arc::new(|_| {}),
        }
    }

    fn workspace(id: u64, name: &str, active: bool) -> WorkspaceInfo {
        WorkspaceInfo {
            id,
            name: name.to_owned(),
            active,
        }
    }

    /// REQ: FR-SHELL-003..005, FR-SHELL-015 — every output has one background
    /// and panel layer; panel edge follows config; launcher overlay targets the
    /// primary output with exclusive keyboard focus.
    #[test]
    fn windows_reconcile_for_outputs_and_launcher() {
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        app.outputs
            .insert(2, output_snapshot(2, "HDMI-A-1", (1920, 0)));
        app.wm_state
            .apply_event(&WmIpcEvent::Snapshot(ShellState::from_snapshot(Snapshot {
                workspaces: vec![],
                outputs: vec![
                    OutputInfo {
                        id: 1,
                        name: "DP-1".to_owned(),
                        primary: false,
                        logical_width: 1920,
                        logical_height: 1080,
                        scale: 1.0,
                    },
                    OutputInfo {
                        id: 2,
                        name: "HDMI-A-1".to_owned(),
                        primary: true,
                        logical_width: 1920,
                        logical_height: 1080,
                        scale: 1.0,
                    },
                ],
                toplevels: vec![],
                focused_toplevel: None,
            })));
        let _ = app.reconcile_windows();
        assert_eq!(app.windows.len(), 5);
        assert_eq!(
            app.windows
                .values()
                .filter(|role| matches!(role, WindowRole::Background { .. }))
                .count(),
            2
        );
        assert_eq!(
            app.windows
                .values()
                .filter(|role| matches!(role, WindowRole::Panel { .. }))
                .count(),
            2
        );
        assert_eq!(
            app.windows
                .values()
                .filter(|role| matches!(role, WindowRole::Dock { output_id: 2 }))
                .count(),
            1
        );
        assert_eq!(app.primary_output_id(), Some(2));

        app.launcher.open = true;
        let _ = app.reconcile_windows();
        let launcher_window = app.launcher_window.expect("launcher window");
        assert!(matches!(
            app.windows.get(&launcher_window),
            Some(WindowRole::Launcher { output_id: 2 })
        ));

        let _ = app.close_launcher();
        assert!(app.launcher_window.is_none());
        assert!(!app.windows.contains_key(&launcher_window));

        app.outputs.remove(&2);
        let _ = app.reconcile_windows();
        assert_eq!(app.primary_output_id(), Some(1));
        assert_eq!(app.windows.len(), 3);
    }

    /// REQ: FR-SHELL-002, FR-SHELL-004 — workspace clicks send
    /// `activate_workspace` IPC commands and launcher toggling/search/selection
    /// stay consistent.
    #[test]
    fn updates_send_workspace_commands_and_toggle_launcher() {
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let (wm_commands, mut wm_command_rx) = iced::futures::channel::mpsc::unbounded();
        app.wm_commands = wm_commands;
        app.wm_state
            .apply_event(&WmIpcEvent::Snapshot(ShellState::from_snapshot(Snapshot {
                workspaces: vec![workspace(1, "2", false), workspace(2, "1", true)],
                outputs: vec![OutputInfo {
                    id: 1,
                    name: "DP-1".to_owned(),
                    primary: true,
                    logical_width: 1920,
                    logical_height: 1080,
                    scale: 1.0,
                }],
                toplevels: vec![ToplevelInfo {
                    id: 10,
                    app_id: "org.example.App".to_owned(),
                    title: "A very long window title".to_owned(),
                    workspace_id: Some(2),
                }],
                focused_toplevel: Some(10),
            })));
        let names: Vec<String> = app
            .wm_state
            .sorted_workspaces()
            .into_iter()
            .map(|workspace| workspace.name)
            .collect();
        assert_eq!(names, vec!["1", "2"]);
        let _ = app.update(Message::WorkspaceActivated(7));
        assert_eq!(
            wm_command_rx.try_recv(),
            Ok(WmIpcCommand::ActivateWorkspace(7))
        );
        assert!(matches!(wm_command_rx.try_recv(), Err(TryRecvError::Empty)));

        let _ = app.update(Message::ToggleLauncher);
        assert!(app.launcher.open);
        assert_eq!(app.launcher.results.len(), 2);
        let _ = app.update(Message::LauncherQueryChanged("be".to_owned()));
        assert_eq!(app.launcher.results, vec![1]);
        let _ = app.update(Message::LauncherQueryChanged(String::new()));
        let _ = app.update(Message::KeyPressed {
            window: window::Id::unique(),
            key: ShellKey::Next,
        });
        assert_eq!(app.launcher.selected, 0, "wrong window must not navigate");
        let launcher_window = app.launcher_window.expect("launcher surface");
        let _ = app.update(Message::KeyPressed {
            window: launcher_window,
            key: ShellKey::Next,
        });
        assert_eq!(app.launcher.selected, 1);
        let _ = app.update(Message::KeyPressed {
            window: launcher_window,
            key: ShellKey::Previous,
        });
        assert_eq!(app.launcher.selected, 0);
        let _ = app.update(Message::KeyPressed {
            window: launcher_window,
            key: ShellKey::Escape,
        });
        assert!(!app.launcher.open);
    }

    /// REQ: FR-SHELL-002 — control D-Bus commands toggle the launcher; lock
    /// requests are accepted without crashing.
    #[test]
    fn control_commands_are_handled() {
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.update(Message::Control(ControlCommand::ToggleLauncher));
        assert!(app.launcher.open);
        let _ = app.update(Message::Control(ControlCommand::ToggleLauncher));
        assert!(!app.launcher.open);
        let _ = app.update(Message::Control(ControlCommand::Lock));
        assert_eq!(app.lock.phase, LockPhase::Requesting);
    }

    /// REQ: FR-SHELL-009 — launching from the launcher closes it on success
    /// and shows a localized error while remaining open on spawn failure.
    #[test]
    fn launcher_launch_success_and_failure() {
        let mut app = test_app();
        app.launcher.open = true;
        app.launcher.results = vec![0];
        let _ = app.update(Message::LauncherResult(0));
        assert!(!app.launcher.open, "successful launch closes launcher");
        assert!(app.launcher.error.is_none());

        let mut app = test_app();
        app.applications[0].exec = vec!["/no/such/foxycat-app-binary".to_owned()];
        app.launcher.open = true;
        app.launcher.results = vec![0];
        let _ = app.update(Message::LauncherResult(0));
        assert!(app.launcher.open, "failed launch keeps launcher usable");
        let error = app.launcher.error.as_deref().unwrap_or("");
        assert!(error.contains("Could not launch application"), "{error}");
    }

    /// REQ: FR-SHELL-004, FR-SHELL-016 — titles truncate with ellipsis, panel
    /// layer settings use configured edge/exclusive zone/no keyboard focus.
    #[test]
    fn title_truncation_and_panel_layer_settings() {
        assert_eq!(truncate_title("short", 10), "short");
        assert_eq!(truncate_title("abcdefghij", 5), "abcd\u{2026}");
        let tokens = FoxyTheme::default();
        let height = panel_height(&tokens);
        assert!(
            height >= 32,
            "compact menu-bar panel height derives from tokens"
        );
        for edge in [surfaces::VerticalEdge::Top, surfaces::VerticalEdge::Bottom] {
            let panel =
                surfaces::panel_layer(edge, height, OutputOption::OutputName("DP-1".to_owned()));
            assert_eq!(panel.layer, Layer::Top);
            assert_eq!(panel.exclusive_zone, Some(height as i32));
            assert_eq!(panel.keyboard_interactivity, KeyboardInteractivity::None);
            assert_eq!(panel.margin, None);
            assert!(panel.anchor.contains(Anchor::Left));
            assert!(panel.anchor.contains(Anchor::Right));
        }
        assert_eq!(
            surfaces::background_layer(OutputOption::LastOutput).layer,
            Layer::Background
        );
        let launcher =
            surfaces::overlay_layer(KeyboardInteractivity::Exclusive, OutputOption::LastOutput);
        assert_eq!(launcher.layer, Layer::Overlay);
        assert_eq!(
            launcher.keyboard_interactivity,
            KeyboardInteractivity::Exclusive
        );
    }

    /// REQ: FR-SHELL-016 — clock updates only emit when displayed text
    /// changes, and default background generation produces opaque pixels.
    #[test]
    fn clock_and_default_background() {
        let first = DateSnapshot {
            time: "12:34".to_owned(),
            date: "Monday, December 28, 2026".to_owned(),
        };
        assert!(changed_clock(&first, first.clone()).is_none());
        let next = DateSnapshot {
            time: "12:35".to_owned(),
            date: first.date.clone(),
        };
        assert_eq!(changed_clock(&first, next.clone()), Some(next));
        let pixels = default_background_rgba(8, 4, &FoxyTheme::default());
        assert_eq!(pixels.len(), 8 * 4 * 4);
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[3] == 255)
        );
    }

    /// REQ: FR-SHELL-010 — notification updates create/remove one primary
    /// no-focus toast stack surface sized for up to five toasts; click dismissal
    /// is forwarded to the notification hub.
    #[test]
    fn notifications_reconcile_toast_surface() {
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let tokens = FoxyTheme::default();
        let first = notification_overlay_settings(&tokens, false, 36, 1, 0);
        let second = notification_overlay_settings(&tokens, false, 36, 1, 1);
        assert_eq!(first.layer, Layer::Overlay);
        assert_eq!(first.keyboard_interactivity, KeyboardInteractivity::None);
        assert_eq!(
            first.size,
            LayerSize::px(NOTIFICATION_WIDTH, TOAST_HEIGHT as u32)
        );
        assert!(first.anchor.contains(Anchor::Top | Anchor::Right));
        assert!(
            second.margin.unwrap().top > first.margin.unwrap().top,
            "toast cards stack with separate surface gaps"
        );

        let notification = |id: u32| NotificationView {
            id,
            app_name: "Org.App".to_owned(),
            app_icon: "icon".to_owned(),
            summary: format!("Hello {id}"),
            body: "World".to_owned(),
        };
        let _ = app.update(Message::Notifications(vec![
            notification(1),
            notification(2),
        ]));
        assert_eq!(app.notification_windows.len(), 2);
        assert_eq!(app.windows.len(), 5);
        for (_, window) in &app.notification_windows {
            assert!(matches!(
                app.windows.get(window),
                Some(WindowRole::Notifications { output_id: 1, .. })
            ));
        }
        let _ = app.update(Message::DismissNotification(1));
        let _ = app.update(Message::Notifications(vec![notification(2)]));
        assert_eq!(app.notification_windows.len(), 1);
        assert_eq!(app.windows.len(), 4);
        let _ = app.update(Message::Notifications(Vec::new()));
        assert!(app.notification_windows.is_empty());
        assert_eq!(app.windows.len(), 3);
    }

    /// REQ: FR-SHELL-013 — session menu opens on primary output, requires
    /// confirmation for Logout/Restart/Shut Down, shows pending notices for
    /// Lock/Settings placeholders, handles Escape, and turns logind failures
    /// into visible errors while staying usable.
    #[test]
    fn session_menu_state_transitions() {
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.update(Message::SessionMenuRequested);
        assert!(app.session_menu.open);
        let menu_window = app.session_menu_window.expect("session menu surface");
        assert!(matches!(
            app.windows.get(&menu_window),
            Some(WindowRole::SessionMenu { output_id: 1 })
        ));

        let _ = app.update(Message::SessionMenuAction(SessionAction::Logout));
        assert_eq!(app.session_menu.confirmation, Some(SessionAction::Logout));
        let _ = app.update(Message::SessionMenuCancel);
        assert_eq!(app.session_menu.confirmation, None);
        let _ = app.update(Message::SessionMenuAction(SessionAction::Restart));
        assert_eq!(app.session_menu.confirmation, Some(SessionAction::Restart));
        let _ = app.update(Message::SessionMenuCancel);
        let _ = app.update(Message::SessionMenuAction(SessionAction::Shutdown));
        assert_eq!(app.session_menu.confirmation, Some(SessionAction::Shutdown));
        let _ = app.update(Message::SessionMenuCancel);

        let _ = app.update(Message::SessionMenuRequested);
        let _ = app.update(Message::SessionMenuSettings);
        let settings_window = app.settings_window.expect("settings window opened");
        assert!(!app.session_menu.open);
        let _ = app.update(Message::KeyPressed {
            window: settings_window,
            key: ShellKey::Escape,
        });
        assert!(app.settings_window.is_none());

        let _ = app.update(Message::SessionMenuConfirm);
        assert!(
            app.session_menu.pending.is_none(),
            "without confirmation no action"
        );

        let _ = app.update(Message::SessionActionResult(SessionActionResult {
            action: SessionAction::Suspend,
            result: Err("denied by polkit".to_owned()),
        }));
        assert!(app.session_menu.open);
        assert!(app.session_menu.pending.is_none());
        assert!(
            app.session_menu
                .error
                .as_deref()
                .is_some_and(|error| error.contains("denied by polkit"))
        );
        let _ = app.update(Message::SessionActionResult(SessionActionResult {
            action: SessionAction::Suspend,
            result: Ok(()),
        }));
        assert!(!app.session_menu.open);
        assert!(app.session_menu.error.is_none());
        assert!(app.session_menu_window.is_none());

        let _ = app.update(Message::SessionMenuRequested);
        let menu_window = app.session_menu_window.expect("session menu surface");
        let _ = app.update(Message::KeyPressed {
            window: menu_window,
            key: ShellKey::Escape,
        });
        assert!(!app.session_menu.open);
        assert!(app.session_menu_window.is_none());

        // REQ: FR-SHELL-017 — session menu list supports arrow navigation and
        // Enter activation, and confirmation dialogs toggle/confirm by keyboard.
        let _ = app.update(Message::SessionMenuRequested);
        let menu_window = app.session_menu_window.expect("session menu surface");
        assert_eq!(app.session_menu.selected, 0);
        let _ = app.update(Message::KeyPressed {
            window: menu_window,
            key: ShellKey::Next,
        });
        assert_eq!(app.session_menu.selected, 1);
        let _ = app.update(Message::KeyPressed {
            window: menu_window,
            key: ShellKey::Previous,
        });
        assert_eq!(app.session_menu.selected, 0);
        let _ = app.update(Message::KeyPressed {
            window: menu_window,
            key: ShellKey::Previous,
        });
        assert_eq!(app.session_menu.selected, 5);
        let _ = app.update(Message::KeyPressed {
            window: menu_window,
            key: ShellKey::Next,
        });
        assert_eq!(app.session_menu.selected, 0);
        let _ = app.update(Message::KeyPressed {
            window: menu_window,
            key: ShellKey::Next,
        });
        let _ = app.update(Message::KeyPressed {
            window: menu_window,
            key: ShellKey::Activate,
        });
        assert_eq!(app.session_menu.confirmation, Some(SessionAction::Logout));
        assert_eq!(app.session_menu.confirm_selected, 1);
        let _ = app.update(Message::KeyPressed {
            window: menu_window,
            key: ShellKey::FocusNext,
        });
        assert_eq!(app.session_menu.confirm_selected, 0);
        let _ = app.update(Message::KeyPressed {
            window: menu_window,
            key: ShellKey::Activate,
        });
        assert_eq!(app.session_menu.confirmation, None);
        let _ = app.update(Message::KeyPressed {
            window: menu_window,
            key: ShellKey::Escape,
        });
        assert!(!app.session_menu.open);
    }

    /// REQ: FR-SHELL-011/012/014 — lock requests dismiss overlays, send the
    /// protocol Lock action, accept PAM prompts with redacted secret input,
    /// forward replies, apply failure backoff, unlock only after PAM success,
    /// and reset cleanly when the compositor finishes the lock.
    #[test]
    fn lock_request_pam_prompts_backoff_and_unlock_flow() {
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.update(Message::Notifications(vec![NotificationView {
            id: 1,
            app_name: "Org.App".to_owned(),
            app_icon: "icon".to_owned(),
            summary: "Hello".to_owned(),
            body: "Body".to_owned(),
        }]));
        let _ = app.update(Message::ToggleLauncher);
        let _ = app.update(Message::SessionMenuRequested);
        let _ = app.update(Message::Control(ControlCommand::Lock));
        assert_eq!(app.lock.phase, LockPhase::Requesting);
        assert!(!app.launcher.open);
        assert!(!app.session_menu.open);
        assert!(app.notification_windows.is_empty());
        assert!(app.launcher_window.is_none());
        assert!(app.session_menu_window.is_none());

        let lock: ExWlShellCustomActionWithId =
            Message::LockAction.try_into().expect("Lock action");
        assert!(format!("{lock:?}").contains("Lock"));
        let unlock: ExWlShellCustomActionWithId =
            Message::UnlockAction.try_into().expect("UnLock action");
        assert!(format!("{unlock:?}").contains("UnLock"));

        // Simulate the compositor lock confirmation without invoking a real
        // PAM transaction in the unit test.
        app.lock.phase = LockPhase::Locked;
        app.lock.attempt_generation = 1;
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        app.lock.reply_tx = Some(reply_tx);
        let _ = app.update(Message::PamPrompt {
            generation: 1,
            prompt: PamPrompt::Secret("Password:".to_owned()),
        });
        assert!(matches!(app.lock.prompt, Some(PamPrompt::Secret(_))));
        assert!(!app.lock.pending_auth);
        let _ = app.update(Message::LockInputChanged(SecretText("s3cret".to_owned())));
        assert_eq!(app.lock.input, "s3cret");
        let formatted = format!("{:?}", SecretText("top-secret".to_owned()));
        assert!(!formatted.contains("top-secret"), "{formatted}");
        let _ = app.update(Message::LockSubmit);
        assert!(app.lock.pending_auth);
        match reply_rx.recv().unwrap() {
            PamReply::Input(value) => assert_eq!(value, "s3cret"),
            other => panic!("expected input reply, got {other:?}"),
        }

        app.lock.attempt_generation = 2;
        app.lock.reply_tx = None;
        let _ = app.update(Message::PamResult {
            generation: 2,
            outcome: PamOutcome::Failed("Invalid password".to_owned()),
        });
        assert_eq!(app.lock.phase, LockPhase::Locked);
        assert_eq!(app.lock.failure_count, 1);
        assert_eq!(app.lock.backoff_remaining, 1);
        assert!(
            app.lock
                .error
                .as_deref()
                .is_some_and(|error| error.contains("Invalid password"))
        );

        app.lock.backoff_remaining = 2;
        app.lock.backoff_generation = 9;
        let _ = app.update(Message::LockTick { generation: 9 });
        assert_eq!(app.lock.backoff_remaining, 1);
        let _ = app.update(Message::LockTick { generation: 8 });
        assert_eq!(app.lock.backoff_remaining, 1, "stale tick ignored");

        app.lock.backoff_remaining = 0;
        app.lock.reply_tx = None;
        let _ = app.update(Message::PamResult {
            generation: 2,
            outcome: PamOutcome::Success,
        });
        assert_eq!(app.lock.phase, LockPhase::Unlocking);
        assert!(app.lock.error.is_none());

        let _ = app.handle_shell_event(ShellEvent::LockedFinished);
        assert_eq!(app.lock.phase, LockPhase::Unlocked);
        assert!(app.lock.windows.is_empty());
        assert_eq!(
            app.windows.len(),
            4,
            "background, panel, dock, and still-active toast are reconciled after unlock"
        );
    }

    /// REQ: FR-SHELL-011 — session lock surfaces created for outputs are
    /// tracked separately from layer-shell windows and cleared when closed.
    #[test]
    fn lock_surface_tracking() {
        let mut app = test_app();
        let lock_window = window::Id::unique();
        let _ = app.handle_shell_event(ShellEvent::NewShell(foxycat_ui::shell::ShellInfo {
            window: lock_window,
            shell: ShellType::SessionLock,
        }));
        assert!(app.lock.windows.is_empty(), "not tracked while unlocked");

        app.lock.phase = LockPhase::Requesting;
        let _ = app.update(Message::SessionLockSurface(lock_window));
        assert!(app.lock.windows.contains_key(&lock_window));
        let _ = app.update(Message::WindowClosed(lock_window));
        assert!(!app.lock.windows.contains_key(&lock_window));
    }

    /// REQ: FR-SHELL-018/019 — Settings opens one xdg-shell toplevel with the
    /// expected app_id, closes the session menu, rejects duplicate windows,
    /// and Cancel/Escape close without writing.
    #[test]
    fn settings_window_open_single_instance_and_close_paths() {
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.update(Message::SessionMenuRequested);
        assert!(app.session_menu.open);
        let _ = app.update(Message::SessionMenuSettings);
        let settings_window = app.settings_window.expect("settings window opened");
        assert!(!app.session_menu.open);
        assert_eq!(
            app.window_title(settings_window).as_deref(),
            Some(app.strings.settings_title)
        );
        let _ = app.view(settings_window);

        let _ = app.update(Message::SessionMenuRequested);
        let _ = app.update(Message::SessionMenuSettings);
        assert_eq!(
            app.settings_window,
            Some(settings_window),
            "choosing Settings again must not duplicate the window"
        );

        let _ = app.update(Message::KeyPressed {
            window: settings_window,
            key: ShellKey::Escape,
        });
        assert!(app.settings_window.is_none());

        let _ = app.update(Message::SessionMenuSettings);
        assert!(app.settings_window.is_some());
        let _ = app.update(Message::SettingsCancel);
        assert!(app.settings_window.is_none());
        assert!(
            !app.settings_paths.user_dir.exists(),
            "cancel must not write user config"
        );

        let _ = app.update(Message::SessionMenuSettings);
        let closed_window = app.settings_window.expect("reopened settings window");
        app.settings.form.panel_position = "bottom".to_owned();
        let _ = app.update(Message::WindowClosed(closed_window));
        assert!(app.settings_window.is_none());
    }

    /// REQ: FR-SHELL-018 — the settings window exposes sidebar navigation
    /// between all three sections and keeps the selected section across renders.
    #[test]
    fn settings_window_sidebar_navigation_renders_all_sections() {
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.update(Message::SessionMenuSettings);
        let settings_window = app.settings_window.expect("settings window");
        assert_eq!(app.settings.section, SettingsSection::Shell);
        let _ = app.view(settings_window);
        for section in [
            SettingsSection::Input,
            SettingsSection::About,
            SettingsSection::Shell,
        ] {
            let _ = app.update(Message::SettingsSectionSelected(section));
            assert_eq!(app.settings.section, section);
            let _ = app.view(settings_window);
        }
        // Selecting a section with the settings window closed is a no-op.
        let _ = app.update(Message::SettingsCancel);
        let previous = app.settings.section;
        let _ = app.update(Message::SettingsSectionSelected(SettingsSection::About));
        assert_eq!(app.settings.section, previous);
    }

    /// REQ: FR-SHELL-018 — settings toplevel action carries app_id
    /// "foxycat-settings" and the settings view renders all sections.
    #[test]
    fn settings_window_uses_xdg_app_id() {
        assert_eq!(SETTINGS_APP_ID, "foxycat-settings");
        let id = window::Id::unique();
        let settings = IcedXdgWindowSettings {
            size: Some(PixelSize::px(SETTINGS_WIDTH, SETTINGS_HEIGHT)),
            app_id: Some(SETTINGS_APP_ID.to_owned()),
            ..Default::default()
        };
        let action: ExWlShellCustomActionWithId = Message::NewBaseWindow { settings, id }
            .try_into()
            .expect("action");
        match action.1 {
            ExWlShellCustomAction::NewBaseWindow {
                settings,
                id: action_id,
            } => {
                assert_eq!(action_id, id);
                assert_eq!(settings.app_id.as_deref(), Some(SETTINGS_APP_ID));
                assert_eq!(
                    settings.size,
                    Some(PixelSize::px(SETTINGS_WIDTH, SETTINGS_HEIGHT))
                );
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    /// REQ: FR-SHELL-018/019 — the form shows effective values from system
    /// then user layers over defaults.
    #[test]
    fn settings_window_loads_effective_values() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths = SettingsPaths::for_test_root(root);
        write_png(&root.join("etc/foxycat/bg.png"));
        fs::create_dir_all(&paths.system_dir).unwrap();
        fs::create_dir_all(&paths.user_dir).unwrap();
        fs::write(
            paths.shell_system(),
            format!(
                "[background]\nimage = \"{}\"\n[panel]\nposition = \"bottom\"\n",
                root.join("etc/foxycat/bg.png").display()
            ),
        )
        .unwrap();
        fs::write(paths.shell_user(), "[panel]\nposition = \"top\"\n").unwrap();
        fs::write(
            paths.wm_system(),
            "[input.keyboard]\nlayout = \"de\"\nvariant = \"nodeadkeys\"\n[keybindings]\nsnap_left = \"Super+J\"\n",
        )
        .unwrap();
        fs::write(
            paths.wm_user(),
            "[input.keyboard]\noptions = \"ctrl:nocaps\"\n[keybindings]\nlock_session = \"\"\n",
        )
        .unwrap();
        let mut app = test_app();
        app.settings_paths = paths;
        let _ = app.update(Message::SessionMenuSettings);
        let form = &app.settings.form;
        assert_eq!(form.panel_position, "top");
        assert_eq!(
            form.background_image,
            root.join("etc/foxycat/bg.png").display().to_string()
        );
        assert_eq!(form.keyboard_layout, "de");
        assert_eq!(form.keyboard_variant, "nodeadkeys");
        assert_eq!(form.keyboard_options, "ctrl:nocaps");
        assert_eq!(form.keybindings["snap_left"], "Super+J");
        assert_eq!(form.keybindings["lock_session"], "");
        assert_eq!(form.keybindings["spawn_terminal"], "Super+Return");
    }

    /// REQ: FR-SHELL-019 — invalid fields and chords show inline errors and
    /// block saving without writing any files.
    #[test]
    fn settings_validation_blocks_save() {
        let dir = tempfile::tempdir().unwrap();
        let paths = SettingsPaths::for_test_root(dir.path());
        fs::create_dir_all(&paths.system_dir).unwrap();
        fs::write(paths.shell_system(), "[panel]\nposition = \"top\"\n").unwrap();
        let mut app = test_app();
        app.settings_paths = paths.clone();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.update(Message::SessionMenuSettings);
        let settings_window = app.settings_window.expect("settings window");
        let _ = app.update(Message::SettingsPanelPosition("left".to_owned()));
        let _ = app.update(Message::SettingsBackgroundChanged(
            "relative.png".to_owned(),
        ));
        let _ = app.update(Message::SettingsKeyboardLayoutChanged(" ".to_owned()));
        let _ = app.update(Message::SettingsKeybindingChanged {
            action: "spawn_terminal".to_owned(),
            chord: "Super+".to_owned(),
        });
        let _ = app.update(Message::SettingsKeybindingChanged {
            action: "spawn_files".to_owned(),
            chord: "super+shift+e".to_owned(),
        });
        let _ = app.update(Message::SettingsKeybindingChanged {
            action: "snap_left".to_owned(),
            chord: "shift+super+e".to_owned(),
        });
        let _ = app.update(Message::SettingsSave);
        assert_eq!(app.settings_window, Some(settings_window));
        assert_eq!(
            app.settings.errors.panel_position,
            Some(SettingsFieldError::InvalidPanelPosition)
        );
        assert_eq!(
            app.settings.errors.background_image,
            Some(SettingsFieldError::InvalidBackgroundImage)
        );
        assert_eq!(
            app.settings.errors.keyboard_layout,
            Some(SettingsFieldError::EmptyKeyboardLayout)
        );
        assert_eq!(
            app.settings.errors.keybindings.get("spawn_terminal"),
            Some(&SettingsChordError::InvalidSyntax)
        );
        assert_eq!(
            app.settings.errors.keybindings.get("spawn_files"),
            Some(&SettingsChordError::Duplicate)
        );
        assert_eq!(
            app.settings.errors.keybindings.get("snap_left"),
            Some(&SettingsChordError::Duplicate)
        );
        assert!(
            !paths.user_dir.exists(),
            "validation failure must not write"
        );
        let _ = app.view(settings_window);
    }

    /// REQ: FR-SHELL-019/020 — Save writes user-layer files atomically while
    /// preserving unrelated keys, applies background/panel live, signals WM
    /// SIGHUP, closes the window, and queues a localized confirmation.
    #[test]
    fn settings_save_applies_shell_keys_and_signals_wm() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths = SettingsPaths::for_test_root(root);
        fs::create_dir_all(&paths.system_dir).unwrap();
        fs::write(paths.shell_system(), "[panel]\nposition = \"top\"\n").unwrap();
        fs::write(paths.wm_system(), "[input.keyboard]\nlayout = \"us\"\n").unwrap();
        fs::create_dir_all(&paths.user_dir).unwrap();
        fs::write(
            paths.shell_user(),
            "# keep this comment\n[panel]\nposition = \"top\"\nunrelated = true\n",
        )
        .unwrap();
        fs::write(
            paths.wm_user(),
            "# wm comment\nrenderer = \"pixman\"\n[input.keyboard]\nlayout = \"us\"\n[keybindings]\nunknown_action = \"Super+X\"\n",
        )
        .unwrap();
        let background = root.join("wall.png");
        write_png(&background);

        let mut app = test_app();
        app.settings_paths = paths.clone();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.reconcile_windows();
        let old_layers: Vec<window::Id> = app
            .windows
            .iter()
            .filter_map(|(window, role)| match role {
                WindowRole::Background { .. } | WindowRole::Panel { .. } => Some(*window),
                _ => None,
            })
            .collect();
        assert_eq!(old_layers.len(), 2);

        let signals = Arc::new(AtomicUsize::new(0));
        let signals_for_hook = signals.clone();
        app.reload_signal = Arc::new(move || {
            signals_for_hook.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });

        let _ = app.update(Message::SessionMenuSettings);
        assert_eq!(app.settings.form.panel_position, "top");
        let _ = app.update(Message::SettingsBackgroundChanged(
            background.display().to_string(),
        ));
        let _ = app.update(Message::SettingsPanelPosition("bottom".to_owned()));
        let _ = app.update(Message::SettingsKeyboardLayoutChanged("jp".to_owned()));
        let _ = app.update(Message::SettingsKeyboardVariantChanged("kana".to_owned()));
        let _ = app.update(Message::SettingsKeyboardOptionsChanged(
            "ctrl:nocaps".to_owned(),
        ));
        let _ = app.update(Message::SettingsKeybindingChanged {
            action: "spawn_files".to_owned(),
            chord: "Super+F".to_owned(),
        });
        let _ = app.update(Message::SettingsSave);

        assert_eq!(signals.load(Ordering::SeqCst), 1);
        assert!(app.settings_window.is_none());
        assert!(app.config.panel.is_bottom());
        assert_eq!(
            app.config.background.image.as_deref(),
            Some(background.as_path())
        );
        let new_layers: Vec<window::Id> = app
            .windows
            .iter()
            .filter_map(|(window, role)| match role {
                WindowRole::Background { .. } | WindowRole::Panel { .. } => Some(*window),
                _ => None,
            })
            .collect();
        assert_eq!(new_layers.len(), 2);
        assert!(
            new_layers.iter().all(|window| !old_layers.contains(window)),
            "background/panel surfaces rebuild on live apply"
        );

        let shell_text = fs::read_to_string(paths.shell_user()).unwrap();
        assert!(shell_text.contains("# keep this comment"));
        assert!(shell_text.contains("unrelated = true"));
        assert!(shell_text.contains("position = \"bottom\""));
        assert!(shell_text.contains(&background.display().to_string()));
        let wm_text = fs::read_to_string(paths.wm_user()).unwrap();
        assert!(wm_text.contains("# wm comment"));
        assert!(wm_text.contains("renderer = \"pixman\""));
        assert!(wm_text.contains("unknown_action = \"Super+X\""));
        assert!(wm_text.contains("layout = \"jp\""));
        assert!(wm_text.contains("variant = \"kana\""));
        assert!(wm_text.contains("options = \"ctrl:nocaps\""));
        assert!(wm_text.contains("spawn_files = \"Super+F\""));
        assert_eq!(
            fs::read_to_string(paths.shell_system()).unwrap(),
            "[panel]\nposition = \"top\"\n",
            "system layer must never be written"
        );
        assert_eq!(
            fs::read_to_string(paths.wm_system()).unwrap(),
            "[input.keyboard]\nlayout = \"us\"\n"
        );
        let strings = ShellStrings::for_locale(Locale::En);
        assert!(
            app.notification_hub
                .views()
                .iter()
                .any(|view| view.summary == strings.settings_saved),
            "localized confirmation is shown"
        );
    }

    /// REQ: FR-SHELL-020 — WM SIGHUP failure shows a clear diagnostic, keeps
    /// the saved config/live shell apply, and leaves the window usable.
    #[test]
    fn settings_wm_reload_failure_shows_diagnostic() {
        let dir = tempfile::tempdir().unwrap();
        let paths = SettingsPaths::for_test_root(dir.path());
        fs::create_dir_all(&paths.system_dir).unwrap();
        fs::write(paths.shell_system(), "[panel]\nposition = \"top\"\n").unwrap();
        let mut app = test_app();
        app.settings_paths = paths.clone();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_hook = calls.clone();
        app.reload_signal = Arc::new(move || {
            calls_for_hook.fetch_add(1, Ordering::SeqCst);
            Err("simulated signal failure".to_owned())
        });
        let _ = app.update(Message::SessionMenuSettings);
        let settings_window = app.settings_window.expect("settings window");
        let _ = app.update(Message::SettingsPanelPosition("bottom".to_owned()));
        let _ = app.update(Message::SettingsSave);

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(app.settings_window, Some(settings_window));
        assert!(app.config.panel.is_bottom());
        let shell_text = fs::read_to_string(paths.shell_user()).unwrap();
        assert!(shell_text.contains("position = \"bottom\""));
        let error = app
            .settings
            .wm_reload_error
            .as_deref()
            .expect("reload diagnostic");
        assert!(
            error.contains(app.strings.settings_wm_reload_failed),
            "{error}"
        );
        assert!(error.contains("simulated signal failure"), "{error}");
        assert!(app.settings.save_error.is_none());
        let _ = app.view(settings_window);

        let _ = app.update(Message::SettingsCancel);
        assert!(app.settings_window.is_none());
    }

    /// REQ: FR-SHELL-019 — disk errors keep the window open with an error
    /// banner, leave existing files unchanged, and do not apply or signal.
    #[test]
    fn settings_write_failure_shows_error_and_keeps_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = SettingsPaths::for_test_root(dir.path());
        fs::create_dir_all(&paths.system_dir).unwrap();
        fs::write(paths.shell_system(), "[panel]\nposition = \"top\"\n").unwrap();
        fs::create_dir_all(&paths.user_dir).unwrap();
        fs::write(paths.shell_user(), "[panel]\nposition = \"top\"\n").unwrap();
        fs::create_dir(paths.wm_user()).unwrap();
        let mut app = test_app();
        app.settings_paths = paths.clone();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_hook = calls.clone();
        app.reload_signal = Arc::new(move || {
            calls_for_hook.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        let _ = app.update(Message::SessionMenuSettings);
        let settings_window = app.settings_window.expect("settings window");
        let _ = app.update(Message::SettingsPanelPosition("bottom".to_owned()));
        let _ = app.update(Message::SettingsSave);

        assert_eq!(app.settings_window, Some(settings_window));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(!app.config.panel.is_bottom());
        let error = app.settings.save_error.as_deref().expect("save error");
        assert!(error.contains(app.strings.settings_save_failed), "{error}");
        assert_eq!(
            fs::read_to_string(paths.shell_user()).unwrap(),
            "[panel]\nposition = \"top\"\n"
        );
        let _ = app.view(settings_window);
    }

    /// REQ: FR-SHELL-011/018 — locking closes the settings window and Settings
    /// cannot be reopened while locked.
    #[test]
    fn settings_window_closed_on_lock() {
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.update(Message::SessionMenuSettings);
        assert!(app.settings_window.is_some());
        let _ = app.update(Message::Control(ControlCommand::Lock));
        assert_eq!(app.lock.phase, LockPhase::Requesting);
        assert!(app.settings_window.is_none());
        let _ = app.update(Message::SessionMenuSettings);
        assert!(app.settings_window.is_none());
    }

    fn primary_snapshot_with_toplevels(toplevels: Vec<ToplevelInfo>) -> ShellState {
        ShellState::from_snapshot(Snapshot {
            workspaces: vec![],
            outputs: vec![OutputInfo {
                id: 1,
                name: "DP-1".to_owned(),
                primary: true,
                logical_width: 1280,
                logical_height: 720,
                scale: 1.0,
            }],
            toplevels,
            focused_toplevel: None,
        })
    }

    /// REQ: FR-SHELL-015/022 — dock resolves built-ins plus pinned desktop
    /// IDs, creates a bottom-left top-layer hidden surface with no exclusive
    /// zone, slides up on pointer entry and down after leave, ignores stale
    /// ticks, and activates/focuses entries.
    #[test]
    fn dock_entries_reveal_slide_and_activation() {
        let mut app = test_app();
        app.config.dock.pinned = vec![
            "app-b".to_owned(),
            "app-a".to_owned(),
            "app-b".to_owned(),
            "missing.desktop".to_owned(),
        ];
        app.dock_entries = resolve_dock_entries(&app.config, &app.applications);
        assert_eq!(
            app.dock_entries,
            vec![
                DockEntryKind::Terminal,
                DockEntryKind::Files,
                DockEntryKind::Settings,
                DockEntryKind::Application(1),
                DockEntryKind::Application(0),
            ]
        );
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.reconcile_windows();
        let dock_window = app
            .windows
            .iter()
            .find_map(|(window, role)| {
                matches!(role, WindowRole::Dock { output_id: 1 }).then_some(*window)
            })
            .expect("dock window");
        let settings = app.dock_layer_settings(1, 1280);
        assert_eq!(settings.layer, Layer::Top);
        assert_eq!(settings.keyboard_interactivity, KeyboardInteractivity::None);
        assert_eq!(settings.exclusive_zone, None);
        assert!(settings.anchor.contains(Anchor::Bottom));
        assert!(settings.anchor.contains(Anchor::Left));
        assert_eq!(
            settings.size,
            LayerSize::px(app.dock_width(1280), DOCK_HEIGHT as u32)
        );
        let hidden = app.dock_margin.expect("hidden margin");
        assert_eq!(
            hidden.bottom,
            -(DOCK_HEIGHT as i32 - DOCK_REVEAL_STRIP as i32)
        );
        assert!(hidden.left > 0);
        let _ = app.view(dock_window);

        let _ = app.update(Message::DockPointerEntered);
        assert!(app.dock.hovered);
        let slide_generation = app.dock.slide_generation;
        for _ in 0..DOCK_SLIDE_FRAMES {
            let _ = app.update(Message::DockTick(DockTick {
                generation: slide_generation,
                kind: DockTickKind::SlideUp,
            }));
        }
        assert_eq!(app.dock.progress, 1.0);
        assert_eq!(app.dock_margin.expect("shown margin").bottom, 8);
        let _ = app.view(dock_window);

        let _ = app.update(Message::DockPointerLeft);
        assert!(!app.dock.hovered);
        let hide_generation = app.dock.hide_generation;
        let old_slide_generation = app.dock.slide_generation;
        let _ = app.update(Message::DockTick(DockTick {
            generation: old_slide_generation,
            kind: DockTickKind::SlideUp,
        }));
        assert_eq!(app.dock.progress, 1.0, "stale slide tick ignored");
        let _ = app.update(Message::DockTick(DockTick {
            generation: hide_generation,
            kind: DockTickKind::Hide,
        }));
        assert!(app.dock.slide_generation > old_slide_generation);
        let slide_down = app.dock.slide_generation;
        for _ in 0..DOCK_SLIDE_FRAMES {
            let _ = app.update(Message::DockTick(DockTick {
                generation: slide_down,
                kind: DockTickKind::SlideDown,
            }));
        }
        assert_eq!(app.dock.progress, 0.0);
        assert_eq!(
            app.dock_margin.expect("hidden again").bottom,
            -(DOCK_HEIGHT as i32 - DOCK_REVEAL_STRIP as i32)
        );
        // Entering again cancels a pending hide tick.
        let _ = app.update(Message::DockPointerEntered);
        let active_hover_generation = app.dock.hide_generation;
        let _ = app.update(Message::DockPointerLeft);
        let _ = app.update(Message::DockPointerEntered);
        let _ = app.update(Message::DockTick(DockTick {
            generation: active_hover_generation,
            kind: DockTickKind::Hide,
        }));
        assert!(app.dock.hovered);
        assert_eq!(app.dock.progress, 0.0, "hide cancelled while hovered");

        // Existing matching toplevel is focused instead of launching another.
        app.wm_state = primary_snapshot_with_toplevels(vec![ToplevelInfo {
            id: 11,
            app_id: "foxycat-terminal".to_owned(),
            title: "Terminal".to_owned(),
            workspace_id: None,
        }]);
        let (wm_commands, mut wm_rx) = iced::futures::channel::mpsc::unbounded();
        app.wm_commands = wm_commands;
        let _ = app.update(Message::DockEntryActivated(0));
        assert_eq!(wm_rx.try_recv(), Ok(WmIpcCommand::FocusToplevel(11)));
        // Pinned application with matching app_id focuses via IPC.
        app.wm_state = primary_snapshot_with_toplevels(vec![ToplevelInfo {
            id: 12,
            app_id: "app-b".to_owned(),
            title: "Beta".to_owned(),
            workspace_id: None,
        }]);
        let _ = app.update(Message::DockEntryActivated(3));
        assert_eq!(wm_rx.try_recv(), Ok(WmIpcCommand::FocusToplevel(12)));
        // Settings entry opens the single settings window (or focuses it).
        let _ = app.update(Message::DockEntryActivated(2));
        assert!(app.settings_window.is_some());

        // Locking closes/hides the dock and resets its progress.
        let _ = app.update(Message::Control(ControlCommand::Lock));
        assert_eq!(app.lock.phase, LockPhase::Requesting);
        assert!(
            app.windows
                .values()
                .all(|role| !matches!(role, WindowRole::Dock { .. }))
        );
        assert_eq!(app.dock.progress, 0.0);
        assert!(!app.dock.hovered);

        // Dock disabled in config removes the surface.
        let mut app = test_app();
        app.config.dock.enabled = false;
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.reconcile_windows();
        assert!(
            app.windows
                .values()
                .all(|role| !matches!(role, WindowRole::Dock { .. }))
        );
    }

    /// REQ: FR-SHELL-023 — desktop icons render on the primary background,
    /// single click selects, double click opens (failure reports via toast),
    /// refresh preserves selection by path and clears missing items.
    #[test]
    fn desktop_icons_select_double_click_and_refresh() {
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.reconcile_windows();
        let background = app
            .windows
            .iter()
            .find_map(|(window, role)| {
                matches!(role, WindowRole::Background { output_id: 1 }).then_some(*window)
            })
            .unwrap();
        let icons = vec![
            DesktopIcon {
                label: "Missing".to_owned(),
                path: std::path::PathBuf::from("/tmp/missing.desktop"),
                kind: DesktopIconKind::Application(Application {
                    desktop_id: "missing.desktop".to_owned(),
                    name: "Missing".to_owned(),
                    comment: None,
                    keywords: vec![],
                    exec: vec!["/no/such/foxycat-app-binary".to_owned()],
                    icon: None,
                    terminal: false,
                    path: None,
                    startup_wm_class: None,
                }),
            },
            DesktopIcon {
                label: "Folder".to_owned(),
                path: std::path::PathBuf::from("/tmp/Folder"),
                kind: DesktopIconKind::Directory,
            },
        ];
        let _ = app.update(Message::DesktopIcons(icons.clone()));
        assert_eq!(app.desktop_icons, icons);
        let _ = app.view(background);
        let _ = app.update(Message::DesktopIconClicked(1));
        assert_eq!(app.desktop_selected, Some(1));
        // Double click on the missing application reports an error via the
        // notification hub without launching a real program or panicking.
        let _ = app.update(Message::DesktopIconClicked(0));
        let _ = app.update(Message::DesktopIconClicked(0));
        assert!(
            app.notification_hub
                .views()
                .iter()
                .any(|view| view.summary == app.strings.desktop_open_failed),
            "failed desktop open shows localized toast"
        );
        // Selection is tracked by path across refreshes.
        app.desktop_selected = Some(1);
        let _ = app.update(Message::DesktopIcons(vec![
            icons[1].clone(),
            DesktopIcon {
                label: "Notes".to_owned(),
                path: std::path::PathBuf::from("/tmp/notes.txt"),
                kind: DesktopIconKind::File,
            },
        ]));
        assert_eq!(app.desktop_selected, Some(0));
        let _ = app.update(Message::DesktopIcons(Vec::new()));
        assert_eq!(app.desktop_selected, None);
        assert_eq!(app.desktop_last_click, None);
        let _ = app.view(background);
    }

    /// REQ: FR-SHELL-024..027 — quick panels open one at a time, send Wi-Fi/
    /// Bluetooth/audio commands with redacted/cleared passwords, render all
    /// available/unavailable states, close on Escape/lock, and stop Bluetooth
    /// discovery on close.
    #[test]
    fn quick_panels_wifi_bluetooth_volume_and_commands() {
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let (network_tx, network_rx) = mpsc::channel();
        app.network_tx = network_tx;
        let (bluetooth_tx, bluetooth_rx) = mpsc::channel();
        app.bluetooth_tx = bluetooth_tx;
        let (audio_tx, audio_rx) = mpsc::channel();
        app.audio_tx = audio_tx;
        app.network_snapshot = NetworkSnapshot {
            available: true,
            enabled: true,
            connected_ssid: Some("Home".to_owned()),
            networks: vec![
                crate::network::WifiNetwork {
                    ssid: "Cafe".to_owned(),
                    strength: 80,
                    secured: false,
                    active: false,
                },
                crate::network::WifiNetwork {
                    ssid: "Home".to_owned(),
                    strength: 60,
                    secured: true,
                    active: true,
                },
                crate::network::WifiNetwork {
                    ssid: "Office".to_owned(),
                    strength: 50,
                    secured: true,
                    active: false,
                },
            ],
            error: None,
        };
        let _ = app.reconcile_windows();
        let panel_window = app
            .windows
            .iter()
            .find_map(|(window, role)| {
                matches!(role, WindowRole::Panel { output_id: 1 }).then_some(*window)
            })
            .unwrap();
        let _ = app.view(panel_window);

        let _ = app.update(Message::QuickPanelRequested(QuickPanelKind::Wifi));
        assert_eq!(app.quick_panel, Some(QuickPanelKind::Wifi));
        let wifi_window = app.quick_panel_window.expect("wifi panel window");
        assert!(matches!(
            app.windows.get(&wifi_window),
            Some(WindowRole::QuickPanel {
                output_id: 1,
                kind: QuickPanelKind::Wifi
            })
        ));
        assert_eq!(network_rx.try_recv(), Ok(NetworkCommand::Refresh));
        let _ = app.view(wifi_window);
        let _ = app.view(panel_window);

        // Secured network prompts for password and clears it on submit.
        let _ = app.update(Message::WifiNetworkClicked(2));
        assert_eq!(
            app.wifi_join.as_ref().map(|join| join.ssid.as_str()),
            Some("Office")
        );
        let _ = app.update(Message::WifiPasswordChanged("s3cret".to_owned()));
        let debug = format!("{:?}", app.wifi_join.as_ref().unwrap());
        assert!(!debug.contains("s3cret"), "{debug}");
        let _ = app.view(wifi_window);
        let _ = app.update(Message::WifiJoinSubmit);
        assert!(app.wifi_join.is_none(), "password state cleared on submit");
        assert_eq!(
            network_rx.try_recv(),
            Ok(NetworkCommand::Connect {
                ssid: "Office".to_owned(),
                password: "s3cret".to_owned(),
                secured: true,
            })
        );

        // Open network connects immediately.
        let _ = app.update(Message::WifiNetworkClicked(0));
        assert_eq!(
            network_rx.try_recv(),
            Ok(NetworkCommand::Connect {
                ssid: "Cafe".to_owned(),
                password: String::new(),
                secured: false,
            })
        );
        let _ = app.update(Message::WifiToggle);
        assert_eq!(network_rx.try_recv(), Ok(NetworkCommand::SetEnabled(false)));
        let _ = app.update(Message::WifiScan);
        assert_eq!(network_rx.try_recv(), Ok(NetworkCommand::Scan));
        let _ = app.update(Message::WifiDisconnect);
        assert_eq!(network_rx.try_recv(), Ok(NetworkCommand::Disconnect));

        // Password is cleared on panel close/switch.
        let _ = app.update(Message::WifiNetworkClicked(2));
        let _ = app.update(Message::WifiPasswordChanged("secret".to_owned()));
        app.bluetooth_snapshot = BluetoothSnapshot {
            available: true,
            adapter_path: Some("/org/bluez/hci0".to_owned()),
            adapter_name: "miku".to_owned(),
            address: "AA:BB:CC:DD:EE:FF".to_owned(),
            powered: true,
            discovering: false,
            devices: vec![
                crate::bluetooth::BluetoothDevice {
                    path: "/dev/1".to_owned(),
                    name: "Keyboard".to_owned(),
                    address: "11".to_owned(),
                    paired: true,
                    connected: true,
                },
                crate::bluetooth::BluetoothDevice {
                    path: "/dev/2".to_owned(),
                    name: "Headset".to_owned(),
                    address: "22".to_owned(),
                    paired: true,
                    connected: false,
                },
                crate::bluetooth::BluetoothDevice {
                    path: "/dev/3".to_owned(),
                    name: "Speaker".to_owned(),
                    address: "33".to_owned(),
                    paired: false,
                    connected: false,
                },
            ],
            error: None,
        };
        let _ = app.update(Message::QuickPanelRequested(QuickPanelKind::Bluetooth));
        assert!(app.wifi_join.is_none(), "switching panel drops password");
        assert_eq!(app.quick_panel, Some(QuickPanelKind::Bluetooth));
        let bluetooth_window = app.quick_panel_window.expect("bluetooth window");
        assert!(matches!(
            app.windows.get(&bluetooth_window),
            Some(WindowRole::QuickPanel {
                output_id: 1,
                kind: QuickPanelKind::Bluetooth
            })
        ));
        assert_eq!(bluetooth_rx.try_recv(), Ok(BluetoothCommand::Refresh));
        let _ = app.view(bluetooth_window);

        let _ = app.update(Message::BluetoothTogglePower);
        assert_eq!(
            bluetooth_rx.try_recv(),
            Ok(BluetoothCommand::SetPowered(false))
        );
        let _ = app.update(Message::BluetoothToggleScan);
        assert_eq!(
            bluetooth_rx.try_recv(),
            Ok(BluetoothCommand::SetDiscovering(true))
        );
        let _ = app.update(Message::BluetoothDeviceClicked(0));
        assert_eq!(
            bluetooth_rx.try_recv(),
            Ok(BluetoothCommand::Disconnect("/dev/1".to_owned()))
        );
        let _ = app.update(Message::BluetoothDeviceClicked(1));
        assert_eq!(
            bluetooth_rx.try_recv(),
            Ok(BluetoothCommand::Connect("/dev/2".to_owned()))
        );
        let _ = app.update(Message::BluetoothDeviceClicked(2));
        assert_eq!(
            bluetooth_rx.try_recv(),
            Ok(BluetoothCommand::Pair("/dev/3".to_owned()))
        );

        // Prompt events: confirm/passkey/notice/cancel render and clear.
        let _ = app.update(Message::Bluetooth(BluetoothEvent::Prompt(
            BluetoothPrompt {
                id: 1,
                device: "Keyboard".to_owned(),
                kind: AgentPromptKind::Confirm {
                    passkey: Some(123456),
                    service: false,
                },
            },
        )));
        assert!(app.bluetooth_prompt.is_some());
        let _ = app.view(bluetooth_window);
        let _ = app.update(Message::BluetoothAgentConfirm);
        assert!(app.bluetooth_prompt.is_none());

        let _ = app.update(Message::Bluetooth(BluetoothEvent::Prompt(
            BluetoothPrompt {
                id: 2,
                device: "Keyboard".to_owned(),
                kind: AgentPromptKind::Passkey,
            },
        )));
        let _ = app.view(bluetooth_window);
        let _ = app.update(Message::BluetoothPromptInputChanged("abc".to_owned()));
        let _ = app.update(Message::BluetoothAgentSubmit);
        assert!(app.bluetooth_prompt_error.is_some());
        let _ = app.update(Message::BluetoothPromptInputChanged("123456".to_owned()));
        let _ = app.update(Message::BluetoothAgentSubmit);
        assert!(app.bluetooth_prompt.is_none());
        assert!(app.bluetooth_prompt_error.is_none());

        let _ = app.update(Message::Bluetooth(BluetoothEvent::Notice(
            BluetoothNoticeKind::Passkey(999),
        )));
        assert!(app.bluetooth_notice.is_some());
        let _ = app.update(Message::Bluetooth(BluetoothEvent::PromptCancelled));
        assert!(app.bluetooth_prompt.is_none());

        // Panel close stops discovery and removes the overlay.
        app.bluetooth_snapshot.discovering = true;
        let _ = app.update(Message::KeyPressed {
            window: bluetooth_window,
            key: ShellKey::Escape,
        });
        assert_eq!(
            bluetooth_rx.try_recv(),
            Ok(BluetoothCommand::SetDiscovering(false))
        );
        assert!(app.quick_panel.is_none());
        assert!(app.quick_panel_window.is_none());
        assert!(
            app.windows
                .values()
                .all(|role| !matches!(role, WindowRole::QuickPanel { .. }))
        );

        // Volume panel: slider/mute commands and snapshots.
        app.audio_snapshot = AudioSnapshot {
            available: true,
            volume_percent: 40,
            muted: false,
            error: None,
        };
        let _ = app.update(Message::Audio(app.audio_snapshot.clone()));
        assert_eq!(app.volume_slider, 40.0);
        let _ = app.update(Message::QuickPanelRequested(QuickPanelKind::Volume));
        assert_eq!(app.quick_panel, Some(QuickPanelKind::Volume));
        let volume_window = app.quick_panel_window.expect("volume window");
        assert_eq!(audio_rx.try_recv(), Ok(AudioCommand::Refresh));
        let _ = app.view(volume_window);
        let _ = app.update(Message::VolumeSliderChanged(65.0));
        let _ = app.update(Message::VolumeSliderReleased);
        assert_eq!(audio_rx.try_recv(), Ok(AudioCommand::SetVolume(65)));
        let _ = app.update(Message::VolumeMuteToggle);
        assert_eq!(audio_rx.try_recv(), Ok(AudioCommand::ToggleMute));

        // Unavailable states render safely for each panel.
        app.network_snapshot.available = false;
        app.bluetooth_snapshot.available = false;
        app.audio_snapshot.available = false;
        for kind in [
            QuickPanelKind::Wifi,
            QuickPanelKind::Bluetooth,
            QuickPanelKind::Volume,
        ] {
            let _ = app.update(Message::QuickPanelRequested(kind));
            let window = app.quick_panel_window.expect("panel window");
            let _ = app.view(window);
        }

        // Escape closes; lock also closes and docks are hidden.
        let open_window = app.quick_panel_window.unwrap();
        let _ = app.update(Message::KeyPressed {
            window: open_window,
            key: ShellKey::Escape,
        });
        assert!(app.quick_panel.is_none());
        let _ = app.update(Message::QuickPanelRequested(QuickPanelKind::Wifi));
        let _ = app.update(Message::Control(ControlCommand::Lock));
        assert!(app.quick_panel.is_none());
        assert!(app.quick_panel_window.is_none());
        assert!(
            app.windows
                .values()
                .all(|role| !matches!(role, WindowRole::Dock { .. }))
        );

        // Launcher/session menu opening closes an existing quick panel.
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.update(Message::QuickPanelRequested(QuickPanelKind::Volume));
        assert!(app.quick_panel.is_some());
        let _ = app.update(Message::ToggleLauncher);
        assert!(app.quick_panel.is_none());
        assert!(app.launcher.open);
        let _ = app.update(Message::ToggleLauncher);
        let _ = app.update(Message::QuickPanelRequested(QuickPanelKind::Volume));
        let _ = app.update(Message::SessionMenuRequested);
        assert!(app.quick_panel.is_none());
        assert!(app.session_menu.open);
    }

    /// REQ: FR-SHELL-014/027/028 — control actions dispatch audio commands and
    /// brightness steps asynchronously via the injected hook even while locked.
    #[test]
    fn control_media_actions_dispatch() {
        let mut app = test_app();
        let (audio_tx, audio_rx) = mpsc::channel();
        app.audio_tx = audio_tx;
        let brightness_calls = Arc::new(Mutex::new(Vec::new()));
        let calls = brightness_calls.clone();
        app.brightness_step = Arc::new(move |delta| {
            calls.lock().unwrap().push(delta);
        });
        let _ = app.update(Message::Control(ControlCommand::VolumeUp));
        assert_eq!(audio_rx.try_recv(), Ok(AudioCommand::Adjust(1)));
        let _ = app.update(Message::Control(ControlCommand::VolumeDown));
        assert_eq!(audio_rx.try_recv(), Ok(AudioCommand::Adjust(-1)));
        let _ = app.update(Message::Control(ControlCommand::VolumeMute));
        assert_eq!(audio_rx.try_recv(), Ok(AudioCommand::ToggleMute));
        let _ = app.update(Message::Control(ControlCommand::BrightnessUp));
        let _ = app.update(Message::Control(ControlCommand::BrightnessDown));
        assert_eq!(*brightness_calls.lock().unwrap(), vec![1, -1]);
        // Media controls still dispatch while locked.
        app.lock.phase = LockPhase::Locked;
        let _ = app.update(Message::Control(ControlCommand::VolumeMute));
        assert_eq!(audio_rx.try_recv(), Ok(AudioCommand::ToggleMute));
    }

    /// REQ: FR-SHELL-029, FR-SHELL-031 — running toplevels are grouped,
    /// deduplicated against built-ins/pins, focus the focused or lowest
    /// toplevel, follow WM removal, and dock resizing uses LayoutChange.
    #[test]
    fn dock_running_apps_group_focus_and_layout_action() {
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.reconcile_windows();
        let mut snapshot = primary_snapshot_with_toplevels(vec![
            ToplevelInfo {
                id: 20,
                app_id: "foxycat-terminal".to_owned(),
                title: "Terminal".to_owned(),
                workspace_id: None,
            },
            ToplevelInfo {
                id: 21,
                app_id: "app-a".to_owned(),
                title: "Alpha".to_owned(),
                workspace_id: None,
            },
            ToplevelInfo {
                id: 22,
                app_id: "discord-phoenix".to_owned(),
                title: "Discord".to_owned(),
                workspace_id: None,
            },
            ToplevelInfo {
                id: 23,
                app_id: "Discord-Phoenix".to_owned(),
                title: "Discord 2".to_owned(),
                workspace_id: None,
            },
        ]);
        snapshot.focused_toplevel = Some(23);
        app.wm_state = snapshot;
        let entries = app.dock_display_entries();
        assert_eq!(entries.len(), 5);
        assert!(matches!(entries[0].kind, DockDisplayKind::Terminal));
        assert_eq!(entries[0].open_windows, 1);
        assert_eq!(dock_running_indicator_dots(&entries[0]), 1);
        assert_eq!(entries[1].open_windows, 0);
        assert_eq!(entries[2].open_windows, 0);
        assert_eq!(dock_running_indicator_dots(&entries[1]), 0);
        assert_eq!(entries[3].open_windows, 1);
        assert_eq!(entries[4].open_windows, 2);
        assert_eq!(dock_running_indicator_dots(&entries[4]), 2);
        assert!(matches!(
            entries[3].kind,
            DockDisplayKind::Running {
                app_index: Some(0),
                ..
            }
        ));
        let (discord_toplevel, discord_focused) = match &entries[4].kind {
            DockDisplayKind::Running {
                toplevel,
                app_index: None,
                ..
            } => (*toplevel, entries[4].focused),
            other => panic!("unexpected running entry: {other:?}"),
        };
        assert_eq!(discord_toplevel, 23);
        assert!(discord_focused);

        let (wm_commands, mut wm_rx) = iced::futures::channel::mpsc::unbounded();
        app.wm_commands = wm_commands;
        let _ = app.update(Message::DockEntryActivated(4));
        assert_eq!(wm_rx.try_recv(), Ok(WmIpcCommand::FocusToplevel(23)));
        let _ = app.update(Message::DockEntryActivated(0));
        assert_eq!(wm_rx.try_recv(), Ok(WmIpcCommand::FocusToplevel(20)));

        app.wm_state.focused_toplevel = Some(21);
        let entries = app.dock_display_entries();
        assert!(!entries[4].focused);
        let _ = app.update(Message::DockEntryActivated(4));
        assert_eq!(wm_rx.try_recv(), Ok(WmIpcCommand::FocusToplevel(22)));

        app.wm_state.toplevels.remove(&22);
        app.wm_state.toplevels.remove(&23);
        app.wm_state.focused_toplevel = Some(20);
        let entries = app.dock_display_entries();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].open_windows, 1);
        assert_eq!(entries[1].open_windows, 0);
        assert_eq!(entries[2].open_windows, 0);
        assert_eq!(entries[3].open_windows, 1);
        assert_eq!(dock_running_indicator_dots(&entries[3]), 1);

        let action: ExWlShellCustomActionWithId = Message::DockLayout {
            window: window::Id::unique(),
            width: 420,
        }
        .try_into()
        .unwrap();
        assert!(matches!(
            action.1,
            ExWlShellCustomAction::LayoutChange { size, .. }
                if size == LayerSize::px(420, DOCK_HEIGHT as u32)
        ));
    }

    /// REQ: FR-SHELL-030 — tray items render in the panel, tray snapshots
    /// redraw only the panel, and click commands do not cause global repaints.
    #[test]
    fn tray_items_render_and_scope_panel_redraw() {
        use crate::tray::TrayPixmap;

        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.reconcile_windows();
        let panel_window = app
            .windows
            .iter()
            .find_map(|(window, role)| {
                matches!(role, WindowRole::Panel { output_id: 1 }).then_some(*window)
            })
            .expect("panel window");
        app.sync_redraw_ids();
        let ids = app
            .redraw_ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(
            redraw_scope_for(&Message::Tray(Vec::new()), &ids),
            RedrawScope::Window(panel_window)
        );
        assert_eq!(
            redraw_scope_for(&Message::TrayActivated("svc".to_owned()), &ids),
            RedrawScope::None
        );

        let item = TrayItem {
            key: "svc".to_owned(),
            id: "discord".to_owned(),
            title: "Discord".to_owned(),
            status: "NeedsAttention".to_owned(),
            icon_name: Some("missing-icon".to_owned()),
            icon_theme_path: None,
            icon_pixmap: Some(TrayPixmap {
                width: 1,
                height: 1,
                rgba: vec![255, 128, 0, 128],
            }),
            attention_icon_name: None,
            attention_icon_pixmap: None,
            item_is_menu: false,
            menu: None,
        };
        assert!(item.needs_attention());
        let _ = tray_icon_handle(&item, &app.tokens, 18);
        app.tray_items = vec![item];
        let _ = app.view(panel_window);
        let _ = app.update(Message::Tray(Vec::new()));
        assert!(app.tray_items.is_empty());
    }

    /// REQ: FR-SHELL-015/032 — `[dock] order` sorts built-ins and pinned
    /// entries, ignoring duplicates/unknowns, while omitted entries keep
    /// canonical relative order.
    #[test]
    fn dock_order_resolution_is_stable() {
        let mut app = test_app();
        app.config.dock.pinned = vec!["app-a".to_owned(), "app-b".to_owned()];
        app.config.dock.order = vec![
            "foxycat-settings".to_owned(),
            "app-b".to_owned(),
            "foxycat-settings".to_owned(),
            "missing.desktop".to_owned(),
            "foxycat-terminal".to_owned(),
        ];
        let resolved = resolve_dock_entries(&app.config, &app.applications);
        assert_eq!(
            resolved,
            vec![
                DockEntryKind::Settings,
                DockEntryKind::Application(1),
                DockEntryKind::Terminal,
                DockEntryKind::Files,
                DockEntryKind::Application(0),
            ]
        );

        app.config.dock.order.clear();
        assert_eq!(
            resolve_dock_entries(&app.config, &app.applications),
            vec![
                DockEntryKind::Terminal,
                DockEntryKind::Files,
                DockEntryKind::Settings,
                DockEntryKind::Application(0),
                DockEntryKind::Application(1),
            ]
        );
    }

    /// REQ: FR-SHELL-032 — launcher pin toggle keeps the launcher open, drag
    /// reorder persists built-in/pinned order while running entries are not
    /// draggable, and write failures roll back live state with a localized
    /// error.
    #[test]
    fn dock_pin_launcher_drag_reorder_and_failure_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let paths = SettingsPaths::for_test_root(dir.path());
        fs::create_dir_all(&paths.user_dir).unwrap();
        fs::write(
            paths.shell_user(),
            "# dock comment\n[panel]\nposition = \"top\"\n\n[dock]\ncustom = \"keep\"\n",
        )
        .unwrap();
        let mut app = test_app();
        app.settings_paths = paths.clone();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.reconcile_windows();
        let _ = app.update(Message::ToggleLauncher);
        assert!(app.launcher.open);

        let _ = app.update(Message::LauncherPinToggled(1));
        assert!(
            app.launcher.open,
            "pinning from the app list keeps launcher open"
        );
        assert_eq!(app.config.dock.pinned, vec!["app-b".to_owned()]);
        assert!(app.is_app_pinned(1));
        assert_eq!(
            app.dock_entries,
            vec![
                DockEntryKind::Terminal,
                DockEntryKind::Files,
                DockEntryKind::Settings,
                DockEntryKind::Application(1),
            ]
        );
        let saved = fs::read_to_string(paths.shell_user()).unwrap();
        assert!(saved.contains("# dock comment"), "{saved}");
        assert!(saved.contains("custom = \"keep\""), "{saved}");
        assert!(saved.contains("pinned = [\"app-b\"]"), "{saved}");
        assert!(
            saved.contains(
                "order = [\"foxycat-terminal\", \"foxycat-files\", \"foxycat-settings\", \"app-b\"]"
            ),
            "{saved}"
        );
        assert!(app.launcher.error.is_none());

        // Drag app-b pinned slot (index 3) to index 0 and drop.
        let output_width = app.primary_output_width();
        let source_x = app.dock_slot_center_x(output_width, 3).unwrap();
        let target_x = app.dock_slot_center_x(output_width, 0).unwrap();
        let _ = app.update(Message::DockPointerMoved(Point::new(source_x, 40.0)));
        let _ = app.update(Message::DockEntryPressed(3));
        let _ = app.update(Message::DockPointerMoved(Point::new(target_x, 40.0)));
        let drag = app.dock.drag.expect("drag state");
        assert!(drag.dragging);
        assert_eq!(drag.target, 0);
        let dock_window = app
            .windows
            .iter()
            .find_map(|(window, role)| matches!(role, WindowRole::Dock { .. }).then_some(*window))
            .expect("dock window");
        let _ = app.view(dock_window);
        app.sync_redraw_ids();
        let ids = app
            .redraw_ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(
            redraw_scope_for(&Message::DockPointerMoved(Point::new(1.0, 2.0)), &ids),
            RedrawScope::Window(dock_window)
        );

        let _ = app.update(Message::DockPointerReleased);
        assert!(app.dock.drag.is_none());
        assert_eq!(
            app.dock_entries,
            vec![
                DockEntryKind::Application(1),
                DockEntryKind::Terminal,
                DockEntryKind::Files,
                DockEntryKind::Settings,
            ]
        );
        let saved = fs::read_to_string(paths.shell_user()).unwrap();
        assert!(
            saved.contains(
                "order = [\"app-b\", \"foxycat-terminal\", \"foxycat-files\", \"foxycat-settings\"]"
            ),
            "{saved}"
        );

        // Running entries (including the rightmost entry) are draggable
        // session-wide; moving one does not change persisted static order.
        app.wm_state = primary_snapshot_with_toplevels(vec![ToplevelInfo {
            id: 30,
            app_id: "app-a".to_owned(),
            title: "Alpha".to_owned(),
            workspace_id: None,
        }]);
        let saved_before_running_drag = fs::read_to_string(paths.shell_user()).unwrap();
        let entries = app.dock_display_entries();
        let running_index = entries.len() - 1;
        assert!(matches!(
            entries[running_index].kind,
            DockDisplayKind::Running { .. }
        ));
        let running_x = app.dock_slot_center_x(output_width, running_index).unwrap();
        let output_target_x = app.dock_slot_center_x(output_width, 0).unwrap();
        let _ = app.update(Message::DockPointerMoved(Point::new(running_x, 40.0)));
        let _ = app.update(Message::DockEntryPressed(running_index));
        let _ = app.update(Message::DockPointerMoved(Point::new(output_target_x, 40.0)));
        let drag = app.dock.drag.expect("drag state");
        assert!(drag.dragging);
        assert_eq!(drag.target, 0);
        let _ = app.update(Message::DockPointerReleased);
        let entries = app.dock_display_entries();
        assert!(matches!(entries[0].kind, DockDisplayKind::Running { .. }));
        assert!(matches!(entries[1].kind, DockDisplayKind::Application(1)));
        assert_eq!(
            fs::read_to_string(paths.shell_user()).unwrap(),
            saved_before_running_drag,
            "running-only drag does not rewrite static order"
        );
        app.wm_state = ShellState::default();
        app.dock_runtime_order.clear();

        // Unpin removes membership and order entry.
        let _ = app.update(Message::LauncherPinToggled(1));
        assert!(!app.is_app_pinned(1));
        assert!(app.config.dock.pinned.is_empty());
        let saved = fs::read_to_string(paths.shell_user()).unwrap();
        assert!(!saved.contains("\"app-b\""), "{saved}");

        // A write failure must keep the live dock and file unchanged.
        let before_entries = app.dock_entries.clone();
        let before_saved = fs::read_to_string(paths.shell_user()).unwrap();
        let blocker = dir.path().join("not-a-directory");
        fs::write(&blocker, "x").unwrap();
        app.settings_paths.user_dir = blocker;
        let _ = app.update(Message::LauncherPinToggled(0));
        assert_eq!(app.dock_entries, before_entries);
        assert!(!app.is_app_pinned(0));
        assert!(
            app.launcher
                .error
                .as_deref()
                .is_some_and(|error| error.contains(app.strings.dock_update_failed)),
            "write failure shows localized launcher error"
        );
        assert_eq!(
            fs::read_to_string(paths.shell_user()).unwrap(),
            before_saved
        );
    }

    /// REQ: FR-SHELL-033 — right-click dock menu resolves windows with
    /// focused-first ordering and workspace info, focuses/closes via WM IPC,
    /// toggles pins, closes on Escape/scrim/target disappearance, and keeps the
    /// dock visible while open.
    #[test]
    fn dock_context_menu_window_list_and_actions() {
        let dir = tempfile::tempdir().unwrap();
        let paths = SettingsPaths::for_test_root(dir.path());
        fs::create_dir_all(&paths.user_dir).unwrap();
        let mut app = test_app();
        app.settings_paths = paths.clone();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.reconcile_windows();
        let mut snapshot = primary_snapshot_with_toplevels(vec![
            ToplevelInfo {
                id: 20,
                app_id: "foxycat-terminal".to_owned(),
                title: "   ".to_owned(),
                workspace_id: Some(1),
            },
            ToplevelInfo {
                id: 24,
                app_id: "app-a".to_owned(),
                title: "Alpha notes".to_owned(),
                workspace_id: Some(1),
            },
            ToplevelInfo {
                id: 21,
                app_id: "app-a".to_owned(),
                title: "Alpha focused".to_owned(),
                workspace_id: Some(2),
            },
            ToplevelInfo {
                id: 22,
                app_id: "unknown-app".to_owned(),
                title: "Unknown".to_owned(),
                workspace_id: None,
            },
        ]);
        snapshot.workspaces.insert(
            1,
            WorkspaceInfo {
                id: 1,
                name: "1".to_owned(),
                active: false,
            },
        );
        snapshot.workspaces.insert(
            2,
            WorkspaceInfo {
                id: 2,
                name: "2".to_owned(),
                active: true,
            },
        );
        snapshot.focused_toplevel = Some(21);
        app.wm_state = snapshot;
        let (wm_commands, mut wm_rx) = iced::futures::channel::mpsc::unbounded();
        app.wm_commands = wm_commands;

        // Built-in entry menu shows untitled fallback and no pin action.
        let _ = app.update(Message::DockEntryContextMenu(0));
        assert_eq!(app.dock_menu.target, Some(DockMenuTarget::Terminal));
        let expected_anchor =
            app.dock_left_offset(1280) + app.dock_slot_center_x(1280, 0).expect("slot center");
        assert!((app.dock_menu.anchor_x - expected_anchor).abs() < 0.01);
        assert!(app.dock_menu.anchor_x > app.dock_left_offset(1280));
        let menu_window = app.dock_menu_window.expect("dock menu window");
        assert!(
            app.windows
                .values()
                .any(|role| matches!(role, WindowRole::DockMenu { output_id: 1 }))
        );
        let terminal_windows = app.dock_menu_windows(&DockMenuTarget::Terminal);
        assert_eq!(terminal_windows.len(), 1);
        assert_eq!(terminal_windows[0].1, app.strings.dock_untitled_window);
        assert_eq!(terminal_windows[0].2.as_deref(), Some("1"));
        let _ = app.view(menu_window);
        let _ = app.update(Message::KeyPressed {
            window: menu_window,
            key: ShellKey::Escape,
        });
        assert!(app.dock_menu.target.is_none());
        assert!(app.dock_menu_window.is_none());

        // Running app-a entry (index 3) lists both windows focused-first.
        let entries = app.dock_display_entries();
        let alpha_index = entries
            .iter()
            .position(|entry| {
                matches!(
                    &entry.kind,
                    DockDisplayKind::Running { key, app_index: Some(0), .. } if key == "app-a"
                )
            })
            .expect("running app-a entry");
        app.dock.progress = 1.0;
        app.dock.hovered = false;
        let _ = app.update(Message::DockEntryContextMenu(alpha_index));
        assert_eq!(
            app.dock_menu.target,
            Some(DockMenuTarget::Running {
                key: "app-a".to_owned(),
                app_index: Some(0),
            })
        );
        assert!(app.dock_menu_window.is_some());
        let windows = app.dock_menu_windows(app.dock_menu.target.as_ref().unwrap());
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].0, 21, "focused window first");
        assert!(windows[0].3);
        assert_eq!(windows[0].2.as_deref(), Some("2"));
        assert_eq!(windows[1].0, 24);
        assert_eq!(windows[1].2.as_deref(), Some("1"));
        let menu_window = app.dock_menu_window.expect("menu window");
        let _ = app.view(menu_window);
        // The dock must stay slid up while the context menu is open.
        let hide_generation = app.dock.hide_generation;
        let _ = app.update(Message::DockTick(DockTick {
            generation: hide_generation,
            kind: DockTickKind::Hide,
        }));
        assert_eq!(app.dock.progress, 1.0);

        let _ = app.update(Message::DockWindowFocus(21));
        assert_eq!(wm_rx.try_recv(), Ok(WmIpcCommand::FocusToplevel(21)));
        assert!(app.dock_menu.target.is_none());

        // Close action sends close_toplevel and closes the menu.
        let entries = app.dock_display_entries();
        let alpha_index = entries
            .iter()
            .position(|entry| {
                matches!(
                    &entry.kind,
                    DockDisplayKind::Running { key, .. } if key == "app-a"
                )
            })
            .unwrap();
        let _ = app.update(Message::DockEntryContextMenu(alpha_index));
        let _ = app.update(Message::DockWindowClose(24));
        assert_eq!(wm_rx.try_recv(), Ok(WmIpcCommand::CloseToplevel(24)));
        assert!(app.dock_menu.target.is_none());

        // Pin toggle from the running entry menu persists and turns the entry
        // into a static pinned entry; menu target disappears/closes.
        let entries = app.dock_display_entries();
        let alpha_index = entries
            .iter()
            .position(|entry| {
                matches!(
                    &entry.kind,
                    DockDisplayKind::Running { key, .. } if key == "app-a"
                )
            })
            .unwrap();
        let _ = app.update(Message::DockEntryContextMenu(alpha_index));
        let _ = app.update(Message::DockMenuTogglePin);
        assert!(app.is_app_pinned(0));
        assert!(app.config.dock.pinned.contains(&"app-a".to_owned()));
        assert!(app.dock_menu.target.is_none());
        let pinned_index = app
            .dock_display_entries()
            .iter()
            .position(|entry| matches!(entry.kind, DockDisplayKind::Application(0)))
            .expect("pinned entry");
        let _ = app.update(Message::DockEntryContextMenu(pinned_index));
        assert_eq!(app.dock_menu.target, Some(DockMenuTarget::Application(0)));
        let pinned_windows = app.dock_menu_windows(app.dock_menu.target.as_ref().unwrap());
        assert_eq!(pinned_windows.len(), 2);
        let _ = app.update(Message::DockMenuTogglePin);
        assert!(!app.is_app_pinned(0));
        assert!(app.dock_menu.target.is_none());
        assert!(
            !fs::read_to_string(paths.shell_user())
                .unwrap()
                .contains("pinned = [\"app-a\"]")
        );

        // Target disappearance closes the menu automatically on WM events.
        app.wm_state = primary_snapshot_with_toplevels(vec![
            ToplevelInfo {
                id: 24,
                app_id: "app-a".to_owned(),
                title: "Alpha notes".to_owned(),
                workspace_id: Some(1),
            },
            ToplevelInfo {
                id: 21,
                app_id: "app-a".to_owned(),
                title: "Alpha focused".to_owned(),
                workspace_id: Some(2),
            },
        ]);
        app.wm_state.focused_toplevel = Some(21);
        let alpha_index = app
            .dock_display_entries()
            .iter()
            .position(|entry| matches!(entry.kind, DockDisplayKind::Running { .. }))
            .unwrap();
        let _ = app.update(Message::DockEntryContextMenu(alpha_index));
        assert!(app.dock_menu.target.is_some());
        let _ = app.update(Message::Wm(WmIpcEvent::ToplevelRemoved { id: 24 }));
        assert!(app.dock_menu.target.is_some(), "still one window remains");
        let _ = app.update(Message::Wm(WmIpcEvent::ToplevelRemoved { id: 21 }));
        assert!(app.dock_menu.target.is_none());
        assert!(app.dock_menu_window.is_none());

        // Reopen and close via the transparent scrim action.
        let _ = app.update(Message::DockEntryContextMenu(0));
        assert!(app.dock_menu.target.is_some());
        let _ = app.update(Message::CloseDockMenu);
        assert!(app.dock_menu.target.is_none());
    }

    /// REQ: FR-SHELL-029 — hidden `NoDisplay` installed entries resolve
    /// running-window dock icons/names via StartupWMClass without entering the
    /// launcher list, and their running entry is shown in the dock.
    #[test]
    fn hidden_installed_app_resolves_running_dock_entry_not_launcher() {
        let mut app = test_app();
        app.applications.push(Application {
            desktop_id: "com.discord.libdiscord.desktop".to_owned(),
            name: "Discord".to_owned(),
            comment: None,
            keywords: vec![],
            exec: vec!["/bin/true".to_owned()],
            icon: None,
            terminal: false,
            path: None,
            startup_wm_class: Some("DiscordWMClass".to_owned()),
        });
        app.wm_state = primary_snapshot_with_toplevels(vec![ToplevelInfo {
            id: 40,
            app_id: "DiscordWMClass".to_owned(),
            title: "Discord".to_owned(),
            workspace_id: None,
        }]);
        let entries = app.dock_display_entries();
        let entry = entries
            .iter()
            .find(|entry| matches!(entry.kind, DockDisplayKind::Running { .. }))
            .expect("running Discord entry");
        let DockDisplayKind::Running { app_index, .. } = entry.kind else {
            unreachable!()
        };
        assert_eq!(app_index, Some(2), "resolved hidden installed entry");
        assert_eq!(app.applications[2].name, "Discord");
        app.refresh_launcher_results();
        assert!(
            !app.launcher.results.contains(&2),
            "NoDisplay entry stays out of launcher results"
        );
        // Pinning the running hidden app persists its desktop ID and resolves
        // to a static dock icon.
        let dir = tempfile::tempdir().unwrap();
        app.settings_paths = SettingsPaths::for_test_root(dir.path());
        fs::create_dir_all(&app.settings_paths.user_dir).unwrap();
        let _ = app.update(Message::LauncherPinToggled(2));
        assert!(app.is_app_pinned(2));
        assert!(
            app.dock_entries
                .iter()
                .any(|kind| matches!(kind, DockEntryKind::Application(2)))
        );
        let entries = app.dock_display_entries();
        assert_eq!(
            entries
                .iter()
                .filter(|entry| matches!(entry.kind, DockDisplayKind::Running { .. }))
                .count(),
            0,
            "pinned entry replaces the separate running entry"
        );
        let pinned = entries
            .iter()
            .find(|entry| matches!(entry.kind, DockDisplayKind::Application(2)))
            .expect("pinned Discord entry");
        assert_eq!(pinned.open_windows, 1);
        assert_eq!(dock_running_indicator_dots(pinned), 1);
    }

    /// REQ: FR-SHELL-029 — running-window dot counts cover built-in, pinned,
    /// and running entries, cap at four dots, update live as windows open and
    /// close, and do not alter dock width or fixed icon geometry.
    #[test]
    fn dock_running_indicators_count_windows_and_clear_when_closed() {
        let mut app = test_app();
        app.config.dock.pinned = vec!["app-a".to_owned()];
        app.dock_entries = resolve_dock_entries(&app.config, &app.applications);
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.reconcile_windows();
        app.wm_state = primary_snapshot_with_toplevels(vec![ToplevelInfo {
            id: 20,
            app_id: "app-b".to_owned(),
            title: "Beta".to_owned(),
            workspace_id: None,
        }]);
        let width_with_one_window = app.dock_width(1280);
        let entries = app.dock_display_entries();
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].open_windows, 0);
        assert_eq!(entries[1].open_windows, 0);
        assert_eq!(entries[2].open_windows, 0);
        assert_eq!(entries[3].open_windows, 0);
        assert_eq!(entries[4].open_windows, 1);
        assert_eq!(dock_running_indicator_dots(&entries[4]), 1);

        app.wm_state = primary_snapshot_with_toplevels(vec![
            ToplevelInfo {
                id: 1,
                app_id: "foxycat-terminal".to_owned(),
                title: "Terminal 1".to_owned(),
                workspace_id: None,
            },
            ToplevelInfo {
                id: 2,
                app_id: "FoxyCat-Terminal".to_owned(),
                title: "Terminal 2".to_owned(),
                workspace_id: None,
            },
            ToplevelInfo {
                id: 10,
                app_id: "app-a".to_owned(),
                title: "Alpha 1".to_owned(),
                workspace_id: None,
            },
            ToplevelInfo {
                id: 11,
                app_id: "app-a".to_owned(),
                title: "Alpha 2".to_owned(),
                workspace_id: None,
            },
            ToplevelInfo {
                id: 12,
                app_id: "app-a".to_owned(),
                title: "Alpha 3".to_owned(),
                workspace_id: None,
            },
            ToplevelInfo {
                id: 20,
                app_id: "app-b".to_owned(),
                title: "Beta 1".to_owned(),
                workspace_id: None,
            },
            ToplevelInfo {
                id: 21,
                app_id: "app-b".to_owned(),
                title: "Beta 2".to_owned(),
                workspace_id: None,
            },
            ToplevelInfo {
                id: 22,
                app_id: "app-b".to_owned(),
                title: "Beta 3".to_owned(),
                workspace_id: None,
            },
            ToplevelInfo {
                id: 23,
                app_id: "app-b".to_owned(),
                title: "Beta 4".to_owned(),
                workspace_id: None,
            },
            ToplevelInfo {
                id: 24,
                app_id: "app-b".to_owned(),
                title: "Beta 5".to_owned(),
                workspace_id: None,
            },
        ]);
        let entries = app.dock_display_entries();
        assert_eq!(entries.len(), 5, "entry count and width stay unchanged");
        assert_eq!(
            app.dock_width(1280),
            width_with_one_window,
            "dot counts must not resize the dock or icons"
        );
        assert!(matches!(entries[0].kind, DockDisplayKind::Terminal));
        assert_eq!(entries[0].open_windows, 2);
        assert_eq!(dock_running_indicator_dots(&entries[0]), 2);
        assert!(matches!(entries[3].kind, DockDisplayKind::Application(0)));
        assert_eq!(entries[3].open_windows, 3);
        assert_eq!(dock_running_indicator_dots(&entries[3]), 3);
        assert!(matches!(
            entries[4].kind,
            DockDisplayKind::Running { ref key, .. } if key == "app-b"
        ));
        assert_eq!(entries[4].open_windows, 5);
        assert_eq!(dock_running_indicator_dots(&entries[4]), 4);
        assert_eq!(app.dock_item_extent(), 52.0);

        let dock_window = app
            .windows
            .iter()
            .find_map(|(window, role)| {
                matches!(role, WindowRole::Dock { output_id: 1 }).then_some(*window)
            })
            .expect("dock window");
        let _ = app.view(dock_window);

        app.wm_state = primary_snapshot_with_toplevels(Vec::new());
        let entries = app.dock_display_entries();
        assert_eq!(entries.len(), 4, "running-only entry disappears");
        assert!(
            entries.iter().all(|entry| entry.open_windows == 0),
            "closed entries render no running dots"
        );
        assert!(
            entries
                .iter()
                .all(|entry| dock_running_indicator_dots(entry) == 0)
        );
    }

    /// REQ: FR-SHELL-034 — window switcher event creates a keyboard-none
    /// overlay with candidate icons/titles, hides on inactive event/lock, and
    /// tolerates unknown candidates.
    #[test]
    fn window_switcher_overlay_reconciles_and_hides() {
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.reconcile_windows();
        let toplevels = vec![
            ToplevelInfo {
                id: 11,
                app_id: "app-a".to_owned(),
                title: "Alpha".to_owned(),
                workspace_id: Some(1),
            },
            ToplevelInfo {
                id: 12,
                app_id: "unknown".to_owned(),
                title: "".to_owned(),
                workspace_id: None,
            },
        ];
        app.wm_state
            .apply_event(&WmIpcEvent::WindowSwitcherUpdated {
                active: true,
                selected_toplevel: Some(11),
                toplevels: toplevels.clone(),
            });
        let _ = app.reconcile_windows();
        let switcher_window = app
            .windows
            .iter()
            .find_map(|(window, role)| {
                matches!(role, WindowRole::Switcher { output_id: 1 }).then_some(*window)
            })
            .expect("switcher overlay window");
        let _ = app.view(switcher_window);
        assert!(app.wm_state.window_switcher.active);
        // Lock hides the switcher overlay.
        let _ = app.update(Message::Control(ControlCommand::Lock));
        assert!(
            !app.windows
                .values()
                .any(|role| matches!(role, WindowRole::Switcher { .. }))
        );
        app.reset_lock();
        app.wm_state = ShellState::default();
        let _ = app.reconcile_windows();
        app.wm_state
            .apply_event(&WmIpcEvent::WindowSwitcherUpdated {
                active: true,
                selected_toplevel: Some(11),
                toplevels,
            });
        let _ = app.reconcile_windows();
        assert!(
            app.windows
                .values()
                .any(|role| matches!(role, WindowRole::Switcher { .. }))
        );
        app.wm_state
            .apply_event(&WmIpcEvent::WindowSwitcherUpdated {
                active: false,
                selected_toplevel: None,
                toplevels: Vec::new(),
            });
        let _ = app.reconcile_windows();
        assert!(
            !app.windows
                .values()
                .any(|role| matches!(role, WindowRole::Switcher { .. }))
        );
    }

    /// REQ: FR-SHELL-030 — DBusMenu tray context menu overlay opens near the
    /// panel, renders separators/toggled/nested/disabled items, closes via
    /// Escape/scrim, and dispatches selection commands.
    #[test]
    fn tray_context_menu_overlay_and_close_paths() {
        use crate::tray::{TrayContextMenu, TrayMenuEvent, TrayMenuItem};
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        let _ = app.reconcile_windows();
        let menu = TrayContextMenu {
            key: "svc".to_owned(),
            service: "svc".to_owned(),
            object_path: "/MenuBar".to_owned(),
            items: vec![
                TrayMenuItem {
                    id: 1,
                    label: "Open Discord".to_owned(),
                    item_type: "standard".to_owned(),
                    enabled: true,
                    visible: true,
                    toggle_type: None,
                    toggle_state: None,
                    children: vec![],
                },
                TrayMenuItem {
                    id: 2,
                    label: String::new(),
                    item_type: "separator".to_owned(),
                    enabled: true,
                    visible: true,
                    toggle_type: None,
                    toggle_state: None,
                    children: vec![],
                },
                TrayMenuItem {
                    id: 3,
                    label: "More".to_owned(),
                    item_type: "standard".to_owned(),
                    enabled: true,
                    visible: true,
                    toggle_type: None,
                    toggle_state: None,
                    children: vec![TrayMenuItem {
                        id: 4,
                        label: "Disabled".to_owned(),
                        item_type: "standard".to_owned(),
                        enabled: false,
                        visible: true,
                        toggle_type: None,
                        toggle_state: None,
                        children: vec![],
                    }],
                },
            ],
        };
        let _ = app.update(Message::TrayMenu(TrayMenuEvent::Open(menu.clone())));
        let window = app.tray_menu_window.expect("tray menu window");
        assert!(
            app.windows
                .values()
                .any(|role| matches!(role, WindowRole::TrayMenu { output_id: 1 }))
        );
        let _ = app.view(window);
        let _ = app.update(Message::KeyPressed {
            window,
            key: ShellKey::Escape,
        });
        assert!(app.tray_menu.is_none());
        assert!(app.tray_menu_window.is_none());

        let _ = app.update(Message::TrayMenu(TrayMenuEvent::Open(menu)));
        let _ = app.update(Message::TrayMenuSelect(1));
        assert!(app.tray_menu.is_none());
        assert!(app.tray_menu_window.is_none());

        let _ = app.update(Message::TrayMenu(TrayMenuEvent::Open(TrayContextMenu {
            key: "svc".to_owned(),
            service: "svc".to_owned(),
            object_path: "/MenuBar".to_owned(),
            items: vec![],
        })));
        let _ = app.view(app.tray_menu_window.expect("empty tray menu window"));
        let _ = app.update(Message::CloseTrayMenu);
        assert!(app.tray_menu.is_none());

        let _ = app.update(Message::TrayMenu(TrayMenuEvent::Error("boom".to_owned())));
        assert!(
            app.notification_hub
                .views()
                .iter()
                .any(|view| view.summary == app.strings.tray_menu_failed)
        );
    }
}
