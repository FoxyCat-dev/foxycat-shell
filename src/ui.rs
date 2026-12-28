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

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use foxycat_ui::iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use foxycat_ui::iced::futures::{StreamExt, stream::BoxStream};
use foxycat_ui::iced::keyboard::{Event as KeyboardEvent, Key, key::Named};
use foxycat_ui::iced::widget::operation;
use foxycat_ui::iced::widget::{
    Space, button, column, container, image as image_widget, mouse_area, row, scrollable, stack,
    text, text_input,
};
use foxycat_ui::iced::{
    self, Alignment, Background, Border, Color, ContentFit, Element, Length, Subscription, Task,
    Theme, window,
};
use foxycat_ui::outputs::logical_position;
use foxycat_ui::shell::{
    Anchor, ExWlSettings, ExWlShellCustomAction, ExWlShellCustomActionWithId,
    IcedXdgWindowSettings, KeyboardInteractivity, Layer, LayerShellSettings, LayerSize, Margin,
    NewLayerShellSettings, OutputOption, PixelSize, ShellEvent, ShellReceiver, ShellType,
    StartMode, channel, daemon,
};
use foxycat_ui::theme::{Color as TokenColor, Theme as FoxyTheme};
use foxycat_ui::{icons, style, surfaces};
use tracing::{debug, info, warn};

use crate::config::{ShellConfig, load_shell_config, load_shell_config_from_dirs};
use crate::control::{ControlCommand, spawn_control_service};
use crate::launcher::{
    Application, discover_applications_from_env, resolve_icon_path_from_env, search_applications,
    spawn_application,
};
use crate::locale::{DateSnapshot, Locale, ShellStrings, now_datetime};
use crate::logind::{SessionAction, SessionActionResult, spawn_action as spawn_session_action};
use crate::notifications::{NotificationHub, NotificationView, spawn_notification_service};
use crate::pam::{
    PamOutcome, PamPrompt, PamPromptEvent, PamReply, PamResultEvent, backoff_seconds, current_user,
    spawn_pam_auth,
};
use crate::settings::{
    KNOWN_ACTIONS, SettingsChordError, SettingsErrors, SettingsFieldError, SettingsForm,
    SettingsPaths, load_settings_form, signal_parent_sighup, validate_settings,
};
use crate::wm_ipc::{ShellState, WmIpcCommand, WmIpcEvent, spawn_wm_client_from_env};

const MAX_TITLE_CHARS: usize = 48;
const PANEL_FLOAT_MARGIN: f32 = 4.0;
const PANEL_MIN_THICKNESS: f32 = 40.0;
const TOAST_HEIGHT: f32 = 88.0;
const NOTIFICATION_WIDTH: u32 = 380;
const SESSION_MENU_WIDTH: u32 = 300;
const SESSION_MENU_HEIGHT: u32 = 360;
pub const SETTINGS_APP_ID: &str = "foxycat-settings";
const SETTINGS_WIDTH: u32 = 760;
const SETTINGS_HEIGHT: u32 = 560;
const SETTINGS_LABEL_WIDTH: f32 = 260.0;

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

#[derive(Debug, Clone)]
struct OutputSnapshot {
    id: u32,
    name: Option<String>,
    logical_position: (i32, i32),
}

impl OutputSnapshot {
    fn from_info(info: &foxycat_ui::outputs::ExWlOutputInfo) -> Self {
        Self {
            id: info.id,
            name: info.name.clone(),
            logical_position: logical_position(info).unwrap_or((0, 0)),
        }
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
enum WindowRole {
    Background {
        output_id: u32,
    },
    Panel {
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellKey {
    Escape,
    Previous,
    Next,
    FocusNext,
    FocusPrevious,
}

#[derive(Debug, Clone, Default)]
struct SettingsWindowState {
    form: SettingsForm,
    errors: SettingsErrors,
    save_error: Option<String>,
    wm_reload_error: Option<String>,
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

fn load_background(config: &ShellConfig, tokens: &FoxyTheme) -> image_widget::Handle {
    if let Some(path) = &config.background.image {
        if path.is_absolute() && image::image_dimensions(path).is_ok() {
            return image_widget::Handle::from_path(path);
        }
        warn!(
            path = %path.display(),
            "configured background image is unusable; using the default FoxyCat background"
        );
    }
    let width = 1280;
    let height = 720;
    image_widget::Handle::from_rgba(
        width,
        height,
        default_background_rgba(width, height, tokens),
    )
}

/// Occupied panel extent in logical pixels: a floating BreezeDark-style panel
/// thickness plus the wallpaper gap around it. Layer surfaces and overlays use
/// this value as the reserved/exclusive area from the configured screen edge.
pub fn panel_height(tokens: &FoxyTheme) -> u32 {
    let thickness = (tokens.typography.font_size_body
        + tokens.typography.font_size_small
        + tokens.spacing.small * 2.0)
        .ceil()
        .max(PANEL_MIN_THICKNESS);
    (thickness + PANEL_FLOAT_MARGIN).ceil() as u32
}

/// Floating panel layer surface: anchored to the configured edge with a small
/// gap from the screen edges and rounded corners drawn by the panel view. The
/// exclusive zone equals the total occupied panel height.
fn panel_layer_settings(
    edge: surfaces::VerticalEdge,
    height: u32,
    output: OutputOption,
) -> NewLayerShellSettings {
    let margin = PANEL_FLOAT_MARGIN.ceil() as i32;
    let thickness = height.saturating_sub(margin as u32).max(1);
    let edge_margin = match edge {
        surfaces::VerticalEdge::Top => Margin {
            top: margin,
            right: margin,
            bottom: 0,
            left: margin,
        },
        surfaces::VerticalEdge::Bottom => Margin {
            top: 0,
            right: margin,
            bottom: margin,
            left: margin,
        },
    };
    NewLayerShellSettings {
        size: LayerSize::fill_width(thickness),
        layer: Layer::Top,
        anchor: Anchor::Left | Anchor::Right | edge.anchor(),
        exclusive_zone: Some(height as i32),
        margin: Some(edge_margin),
        keyboard_interactivity: KeyboardInteractivity::None,
        output_option: output,
        ..Default::default()
    }
}

/// Floating panel surface: rounded, borderless, slightly translucent dark
/// surface like Plasma's BreezeDark panel.
fn panel_background(tokens: &FoxyTheme) -> iced::widget::container::Style {
    let surface = tokens.colors.surface;
    let background = TokenColor::new(surface.r, surface.g, surface.b, 0xF0);
    iced::widget::container::Style {
        text_color: Some(style::to_iced_color(tokens.colors.text)),
        background: Some(Background::Color(style::to_iced_color(background))),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: tokens.radii.medium.into(),
        },
        ..Default::default()
    }
}

/// Flat Breeze-style panel control: transparent at rest, subtle hover/pressed
/// fill, and a restrained secondary-blue tint for active workspace/launcher
/// states. No outlines.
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
            radius: tokens.radii.small.into(),
        },
        ..Default::default()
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

fn application_icon(app: &Application, tokens: &FoxyTheme) -> image_widget::Handle {
    if let Some(path) = resolve_icon_path_from_env(app.icon.as_deref())
        && image::image_dimensions(&path).is_ok()
    {
        return image_widget::Handle::from_path(path);
    }
    icons::icon_handle(&tokens.icons.launcher)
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
    let stack_offset = (index as f32 * (TOAST_HEIGHT + tokens.spacing.small)).ceil() as i32;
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
    panel_height: u32,
    primary_output: u32,
    width: u32,
    height: u32,
    keyboard_interactivity: KeyboardInteractivity,
) -> NewLayerShellSettings {
    let offset = panel_height as i32 + tokens.spacing.small.ceil() as i32;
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

fn session_menu_button(
    tokens: &FoxyTheme,
    icon_handle: image_widget::Handle,
    label: String,
    message: Message,
) -> Element<'static, Message> {
    let style_tokens = tokens.clone();
    let spacing = &tokens.spacing;
    let size = tokens.typography.font_size_body;
    let content = row![
        image_widget(icon_handle).width(18).height(18),
        text(label).size(size),
    ]
    .spacing(spacing.small)
    .align_y(Alignment::Center)
    .width(Length::Fill);
    button(content)
        .on_press(message)
        .padding([spacing.xs, spacing.small])
        .width(Length::Fill)
        .style(move |_, status| style::secondary_button(&style_tokens, status))
        .into()
}

fn info_banner<'a>(
    tokens: &FoxyTheme,
    message: String,
    color: foxycat_ui::theme::Color,
) -> Element<'a, Message> {
    let style_tokens = tokens.clone();
    let text_size = tokens.typography.font_size_small;
    container(
        text(message)
            .size(text_size)
            .style(move |_| style::colored_text_style(color)),
    )
    .padding(style_tokens.spacing.xs)
    .width(Length::Fill)
    .style(move |_| iced::widget::container::Style {
        background: Some(Background::Color(style::to_iced_color(style::mix(
            style_tokens.colors.surface,
            color,
            0.18,
        )))),
        border: Border {
            color: style::to_iced_color(style::mix(style_tokens.colors.border, color, 0.4)),
            width: 1.0,
            radius: style_tokens.radii.small.into(),
        },
        ..Default::default()
    })
    .into()
}

fn settings_section_heading<'a>(tokens: &FoxyTheme, label: &'static str) -> Element<'a, Message> {
    let color = tokens.colors.primary;
    let size = tokens.typography.font_size_body;
    text(label)
        .size(size)
        .style(move |_| style::colored_text_style(color))
        .into()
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
    tokens: &FoxyTheme,
    placeholder: &'a str,
    value: &'a str,
    on_input: fn(String) -> Message,
) -> Element<'a, Message> {
    let input_tokens = tokens.clone();
    let padding = tokens.spacing.small;
    let size = tokens.typography.font_size_body;
    text_input(placeholder, value)
        .on_input(on_input)
        .on_submit(Message::SettingsSave)
        .padding(padding)
        .size(size)
        .width(Length::Fill)
        .style(move |_, status| style::text_input(&input_tokens, status))
        .into()
}

fn settings_field<'a>(
    tokens: &FoxyTheme,
    label: &'static str,
    placeholder: &'a str,
    value: &'a str,
    on_input: fn(String) -> Message,
    error: Option<String>,
) -> Element<'a, Message> {
    let label_color = tokens.colors.text_muted;
    let label_size = tokens.typography.font_size_small;
    let gap = tokens.spacing.xs;
    let mut items: Vec<Element<'a, Message>> = Vec::new();
    items.push(
        text(label)
            .size(label_size)
            .style(move |_| style::colored_text_style(label_color))
            .into(),
    );
    items.push(settings_text_input(tokens, placeholder, value, on_input));
    if let Some(error) = error {
        items.push(settings_error_text(tokens, error));
    }
    column(items).spacing(gap).width(Length::Fill).into()
}

fn settings_keybinding_row<'a>(
    tokens: &FoxyTheme,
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
    let input_tokens = tokens.clone();
    let padding = tokens.spacing.small;
    let size = tokens.typography.font_size_body;
    let input = text_input(placeholder, chord)
        .on_input(move |value| Message::SettingsKeybindingChanged {
            action: action.to_owned(),
            chord: value,
        })
        .on_submit(Message::SettingsSave)
        .padding(padding)
        .size(size)
        .width(Length::Fill)
        .style(move |_, status| style::text_input(&input_tokens, status));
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
    confirmation: Option<SessionAction>,
    pending: Option<SessionAction>,
    notice: Option<String>,
    error: Option<String>,
}

struct ShellApp {
    shell_events: ShellReceiver,
    tokens: FoxyTheme,
    iced_theme: Theme,
    strings: ShellStrings,
    config: ShellConfig,
    applications: Vec<Application>,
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
    background: image_widget::Handle,
    panel_height: u32,
    outputs: BTreeMap<u32, OutputSnapshot>,
    windows: HashMap<window::Id, WindowRole>,
    launcher_window: Option<window::Id>,
    notification_windows: Vec<(u32, window::Id)>,
    session_menu_window: Option<window::Id>,
    session_menu: SessionMenuState,
    clock: DateSnapshot,
    launcher_input_id: iced::widget::Id,
    settings_paths: SettingsPaths,
    settings_window: Option<window::Id>,
    settings: SettingsWindowState,
    reload_signal: ReloadSignal,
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
        ])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::NewLayerShell { .. } | Message::NewBaseWindow { .. } => Task::none(),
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
            Message::Control(command) => match command {
                ControlCommand::ToggleLauncher => self.toggle_launcher(),
                ControlCommand::Lock => self.request_lock(),
            },
            Message::ToggleLauncher => self.toggle_launcher(),
            Message::KeyPressed { window, key } => {
                if self.settings_window == Some(window) {
                    return match key {
                        ShellKey::Escape => self.close_settings_window(),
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
                if self.session_menu_window == Some(window)
                    && self.session_menu.open
                    && key == ShellKey::Escape
                {
                    if self.session_menu.confirmation.take().is_some() {
                        self.session_menu.notice = None;
                        self.session_menu.error = None;
                        return Task::none();
                    }
                    return self.close_session_menu();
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
        }
    }

    fn clear_settings_banners(&mut self) {
        self.settings.save_error = None;
        self.settings.wm_reload_error = None;
    }

    fn open_settings(&mut self) -> Task<Message> {
        if self.lock.phase != LockPhase::Unlocked {
            return Task::none();
        }
        let close_menu = self.close_session_menu();
        if self.settings_window.is_some() {
            return close_menu;
        }
        let form = load_settings_form(&self.settings_paths, |key| std::env::var_os(key));
        self.settings = SettingsWindowState {
            form,
            errors: SettingsErrors::default(),
            save_error: None,
            wm_reload_error: None,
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
            close_menu,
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
        self.background = load_background(&self.config, &self.tokens);
        self.panel_height = panel_height(&self.tokens);

        let mut tasks = Vec::new();
        let stale_layers: Vec<window::Id> = self
            .windows
            .iter()
            .filter_map(|(window, role)| match role {
                WindowRole::Background { .. } | WindowRole::Panel { .. } => Some(*window),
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
        let mut tasks = Vec::new();
        tasks.push(self.close_launcher());
        tasks.push(self.close_session_menu());
        tasks.push(self.close_settings_window());
        for (_, window) in self.notification_windows.drain(..) {
            self.windows.remove(&window);
            tasks.push(iced::window::close(window));
        }
        tasks.push(Task::done(Message::LockAction));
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
            self.session_menu.confirmation = None;
            self.session_menu.notice = None;
            self.session_menu.error = None;
            self.reconcile_windows()
        }
    }

    fn close_session_menu(&mut self) -> Task<Message> {
        self.session_menu.open = false;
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
        self.launcher.results = search_applications(&self.applications, &self.launcher.query);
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
            self.reconcile_windows()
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
                    let settings = panel_layer_settings(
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
        Task::batch(tasks)
    }

    fn window_title(&self, window: window::Id) -> Option<String> {
        (self.settings_window == Some(window)).then(|| self.strings.settings_title.to_owned())
    }

    fn view(&self, window: window::Id) -> Element<'_, Message> {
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
                self.background_view()
            };
        }
        match self.windows.get(&window) {
            Some(WindowRole::Background { .. }) => self.background_view(),
            Some(WindowRole::Panel { .. }) => self.panel_view(),
            Some(WindowRole::Launcher { .. }) => self.launcher_view(),
            Some(WindowRole::Notifications {
                notification_id, ..
            }) => self.notifications_view(*notification_id),
            Some(WindowRole::SessionMenu { .. }) => self.session_menu_view(),
            None => empty_view(),
        }
    }

    fn settings_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let strings = self.strings;
        let gap_xs = tokens.spacing.xs;
        let gap_small = tokens.spacing.small;
        let gap_medium = tokens.spacing.medium;
        let gap_large = tokens.spacing.large;
        let size_body = tokens.typography.font_size_body;
        let size_small = tokens.typography.font_size_small;
        let size_title = tokens.typography.font_size_title;
        let form = &self.settings.form;
        let errors = &self.settings.errors;

        let mut sections: Vec<Element<'_, Message>> = Vec::new();
        let title_color = tokens.colors.primary;
        sections.push(
            text(strings.settings_title)
                .size(size_title)
                .style(move |_| style::colored_text_style(title_color))
                .into(),
        );
        if let Some(error) = &self.settings.save_error {
            sections.push(info_banner(tokens, error.clone(), tokens.colors.error));
        }
        if let Some(error) = &self.settings.wm_reload_error {
            sections.push(info_banner(tokens, error.clone(), tokens.colors.error));
        }

        sections.push(settings_section_heading(
            tokens,
            strings.settings_section_shell,
        ));
        sections.push(settings_field(
            tokens,
            strings.settings_background_label,
            strings.settings_background_placeholder,
            &form.background_image,
            Message::SettingsBackgroundChanged,
            errors
                .background_image
                .map(|error| settings_field_error_label(strings, error).to_owned()),
        ));
        let label_tokens = tokens.clone();
        sections.push(
            text(strings.settings_panel_position_label)
                .size(size_small)
                .style(move |_| style::muted_text_style(&label_tokens))
                .into(),
        );
        let top_selected = form.panel_position == "top";
        let bottom_selected = form.panel_position == "bottom";
        let top_tokens = tokens.clone();
        let bottom_tokens = tokens.clone();
        let top_button = button(text(strings.settings_panel_top).size(size_body))
            .on_press(Message::SettingsPanelPosition("top".to_owned()))
            .padding([gap_small, gap_medium])
            .width(Length::Fill)
            .style(move |_, status| {
                if top_selected {
                    style::primary_button(&top_tokens, status)
                } else {
                    style::secondary_button(&top_tokens, status)
                }
            });
        let bottom_button = button(text(strings.settings_panel_bottom).size(size_body))
            .on_press(Message::SettingsPanelPosition("bottom".to_owned()))
            .padding([gap_small, gap_medium])
            .width(Length::Fill)
            .style(move |_, status| {
                if bottom_selected {
                    style::primary_button(&bottom_tokens, status)
                } else {
                    style::secondary_button(&bottom_tokens, status)
                }
            });
        let mut panel_items: Vec<Element<'_, Message>> = vec![
            row![top_button, bottom_button]
                .spacing(gap_small)
                .width(Length::Fill)
                .into(),
        ];
        if let Some(error) = errors.panel_position {
            panel_items.push(settings_error_text(
                tokens,
                settings_field_error_label(strings, error).to_owned(),
            ));
        }
        sections.push(
            column(panel_items)
                .spacing(gap_xs)
                .width(Length::Fill)
                .into(),
        );

        sections.push(settings_section_heading(
            tokens,
            strings.settings_section_input,
        ));
        sections.push(settings_field(
            tokens,
            strings.settings_keyboard_layout_label,
            strings.settings_keyboard_layout_placeholder,
            &form.keyboard_layout,
            Message::SettingsKeyboardLayoutChanged,
            errors
                .keyboard_layout
                .map(|error| settings_field_error_label(strings, error).to_owned()),
        ));
        sections.push(settings_field(
            tokens,
            strings.settings_keyboard_variant_label,
            strings.settings_keyboard_variant_placeholder,
            &form.keyboard_variant,
            Message::SettingsKeyboardVariantChanged,
            errors
                .keyboard_variant
                .map(|error| settings_field_error_label(strings, error).to_owned()),
        ));
        sections.push(settings_field(
            tokens,
            strings.settings_keyboard_options_label,
            strings.settings_keyboard_options_placeholder,
            &form.keyboard_options,
            Message::SettingsKeyboardOptionsChanged,
            errors
                .keyboard_options
                .map(|error| settings_field_error_label(strings, error).to_owned()),
        ));
        let hint_tokens = tokens.clone();
        sections.push(
            text(strings.settings_keybindings_heading)
                .size(size_small)
                .style(move |_| style::colored_text_style(hint_tokens.colors.text))
                .into(),
        );
        let hint_tokens = tokens.clone();
        sections.push(
            text(strings.settings_chord_hint)
                .size(size_small)
                .style(move |_| style::muted_text_style(&hint_tokens))
                .into(),
        );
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
            sections.push(settings_keybinding_row(
                tokens,
                keybinding_action_label(strings, action),
                action,
                chord,
                strings.settings_keybinding_placeholder,
                error,
            ));
        }

        sections.push(settings_section_heading(
            tokens,
            strings.settings_section_about,
        ));
        let version = format!(
            "{}: {}",
            strings.settings_version_label,
            env!("CARGO_PKG_VERSION")
        );
        let version_tokens = tokens.clone();
        sections.push(
            text(version)
                .size(size_body)
                .style(move |_| style::muted_text_style(&version_tokens))
                .into(),
        );

        let cancel_tokens = tokens.clone();
        let save_tokens = tokens.clone();
        let footer = row![
            Space::new().width(Length::Fill),
            button(text(strings.settings_cancel).size(size_body))
                .on_press(Message::SettingsCancel)
                .padding([gap_small, gap_medium])
                .style(move |_, status| style::secondary_button(&cancel_tokens, status)),
            button(text(strings.settings_save).size(size_body))
                .on_press(Message::SettingsSave)
                .padding([gap_small, gap_medium])
                .style(move |_, status| style::primary_button(&save_tokens, status)),
        ]
        .spacing(gap_small)
        .align_y(Alignment::Center)
        .width(Length::Fill);
        let content = column(sections).spacing(gap_medium).width(Length::Fill);
        let scroll = scrollable(content).height(Length::Fill).width(Length::Fill);
        let layout = column![scroll, footer]
            .spacing(gap_medium)
            .width(Length::Fill)
            .height(Length::Fill);
        let root_tokens = tokens.clone();
        container(layout)
            .padding(gap_large)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| style::background(&root_tokens))
            .into()
    }

    fn background_view(&self) -> Element<'_, Message> {
        image_widget(self.background.clone())
            .width(Length::Fill)
            .height(Length::Fill)
            .content_fit(ContentFit::Cover)
            .into()
    }

    fn lock_interactive_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let strings = &self.strings;
        let spacing = &tokens.spacing;
        let size_body = tokens.typography.font_size_body;
        let size_small = tokens.typography.font_size_small;

        let mut items: Vec<Element<'_, Message>> = Vec::new();
        let primary = tokens.colors.primary;
        items.push(
            text("FoxyCat")
                .size(tokens.typography.font_size_title)
                .style(move |_| style::colored_text_style(primary))
                .into(),
        );
        let clock_tokens = tokens.clone();
        items.push(
            column![
                text(&self.clock.time).size(tokens.typography.font_size_title),
                text(&self.clock.date)
                    .size(size_small)
                    .style(move |_| style::muted_text_style(&clock_tokens)),
            ]
            .align_x(Alignment::Center)
            .spacing(2.0)
            .into(),
        );
        items.push(text(self.lock.display_name.clone()).size(size_body).into());
        items.push(
            text(strings.lock_title)
                .size(size_small)
                .style(move |_| style::muted_text_style(tokens))
                .into(),
        );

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
                items.push(text(prompt.message().to_owned()).size(size_body).into());
                let input_tokens = tokens.clone();
                items.push(
                    text_input(strings.lock_password_placeholder, &self.lock.input)
                        .id(self.lock_input_id.clone())
                        .secure(prompt.is_secret())
                        .padding(spacing.small)
                        .width(Length::Fill)
                        .style(move |_, status| style::text_input(&input_tokens, status))
                        .on_input(|value| Message::LockInputChanged(SecretText(value)))
                        .on_submit(Message::LockSubmit)
                        .into(),
                );
                let button_tokens = tokens.clone();
                items.push(
                    button(text(strings.lock_unlock).size(size_body))
                        .on_press(Message::LockSubmit)
                        .padding([spacing.small, spacing.medium])
                        .width(Length::Fill)
                        .style(move |_, status| style::primary_button(&button_tokens, status))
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
                let button_tokens = tokens.clone();
                items.push(
                    button(text(strings.lock_continue).size(size_body))
                        .on_press(Message::LockSubmit)
                        .padding([spacing.small, spacing.medium])
                        .width(Length::Fill)
                        .style(move |_, status| style::primary_button(&button_tokens, status))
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

        let card_tokens = tokens.clone();
        let card = container(
            column(items)
                .spacing(spacing.medium)
                .width(Length::Fill)
                .align_x(Alignment::Center),
        )
        .padding(spacing.large)
        .width(Length::Fixed(420.0))
        .style(move |_| style::surface(&card_tokens));
        let card_layer = container(card)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill);
        let background = image_widget(self.background.clone())
            .width(Length::Fill)
            .height(Length::Fill)
            .content_fit(ContentFit::Cover);
        stack([background.into(), card_layer.into()])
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
                .width(20)
                .height(20),
        )
        .on_press(Message::ToggleLauncher)
        .padding([6.0, 6.0])
        .style(move |_, status| panel_button_style(&launcher_tokens, launcher_active, status));

        let mut workspace_buttons: Vec<Element<'_, Message>> = Vec::new();
        for workspace in self.wm_state.sorted_workspaces() {
            let active = workspace.active;
            let button_tokens = tokens.clone();
            let label = workspace.name.clone();
            workspace_buttons.push(
                button(text(label).size(size_small))
                    .on_press(Message::WorkspaceActivated(workspace.id))
                    .padding([5.0, 8.0])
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
        let title_text = text(title)
            .size(size_body)
            .width(Length::Fill)
            .style(move |_| style::text_style(&title_tokens));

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
        .padding([7.0, 7.0])
        .style(move |_, status| panel_button_style(&session_tokens, session_active, status));

        let surface_tokens = tokens.clone();
        container(
            row![
                launcher_button,
                workspace_row,
                container(title_text).padding([0.0, spacing.small]),
                clock_column,
                session_button,
            ]
            .spacing(spacing.small)
            .align_y(Alignment::Center)
            .width(Length::Fill),
        )
        .padding([0.0, 6.0])
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| panel_background(&surface_tokens))
        .into()
    }

    fn launcher_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let spacing = &tokens.spacing;
        let size_body = tokens.typography.font_size_body;
        let size_small = tokens.typography.font_size_small;

        let input_tokens = tokens.clone();
        let search = text_input(self.strings.launcher_placeholder, &self.launcher.query)
            .id(self.launcher_input_id.clone())
            .on_input(Message::LauncherQueryChanged)
            .on_submit(Message::LauncherSubmit)
            .padding(spacing.small)
            .width(Length::Fill)
            .style(move |_, status| style::text_input(&input_tokens, status));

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
                .style(move |_| style::muted_text_style(tokens))
                .into(),
        );
        if let Some(error) = &self.launcher.error {
            let error_color = tokens.colors.error;
            items.push(
                container(
                    text(error.clone())
                        .size(size_small)
                        .style(move |_| style::colored_text_style(error_color)),
                )
                .padding(spacing.xs)
                .width(Length::Fill)
                .style(move |_| iced::widget::container::Style {
                    background: Some(Background::Color(style::to_iced_color(style::mix(
                        tokens.colors.surface,
                        error_color,
                        0.18,
                    )))),
                    border: Border {
                        color: style::to_iced_color(style::mix(
                            tokens.colors.border,
                            error_color,
                            0.4,
                        )),
                        width: 1.0,
                        radius: tokens.radii.small.into(),
                    },
                    ..Default::default()
                })
                .into(),
            );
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
                let row_tokens = tokens.clone();
                let icon = image_widget(application_icon(app, tokens))
                    .width(24)
                    .height(24);
                let text_color = if selected {
                    tokens.colors.on_primary
                } else {
                    tokens.colors.text
                };
                let comment_color = if selected {
                    tokens.colors.on_primary
                } else {
                    tokens.colors.text_muted
                };
                let mut labels: Vec<Element<'_, Message>> = vec![
                    text(app.name.clone())
                        .size(size_body)
                        .style(move |_| style::colored_text_style(text_color))
                        .into(),
                ];
                if let Some(comment) = &app.comment {
                    labels.push(
                        text(comment.clone())
                            .size(size_small)
                            .style(move |_| style::colored_text_style(comment_color))
                            .into(),
                    );
                }
                let content = row![icon, column(labels).spacing(1.0).width(Length::Fill),]
                    .spacing(spacing.small)
                    .align_y(Alignment::Center)
                    .width(Length::Fill);
                rows.push(
                    button(content)
                        .on_press(Message::LauncherResult(position))
                        .padding(spacing.small)
                        .width(Length::Fill)
                        .style(move |_, status| {
                            if selected {
                                style::primary_button(&row_tokens, status)
                            } else {
                                style::secondary_button(&row_tokens, status)
                            }
                        })
                        .into(),
                );
            }
            scrollable(column(rows).spacing(spacing.xs).width(Length::Fill))
                .height(Length::Fixed(340.0))
                .into()
        };
        items.push(list);

        let card_tokens = tokens.clone();
        let card = container(column(items).spacing(spacing.medium).width(Length::Fill))
            .padding(spacing.large)
            .width(Length::Fixed(620.0))
            .style(move |_| style::surface(&card_tokens));

        let card_layer = container(card)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill);

        let scrim_tokens = tokens.clone();
        let scrim = mouse_area(
            container(Space::new().width(Length::Fill).height(Length::Fill))
                .width(Length::Fill)
                .height(Length::Fill)
                .style(move |_| style::background(&scrim_tokens)),
        )
        .on_press(Message::CloseLauncher);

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

        let toast_tokens = tokens.clone();
        let app_name = text(notification.app_name.clone())
            .size(size_small)
            .style(move |_| style::muted_text_style(tokens));
        let summary = text(notification.summary.clone()).size(size_body);
        let body = text(notification.body.clone())
            .size(size_small)
            .style(move |_| style::muted_text_style(tokens));
        let content = row![
            image_widget(notification_icon(&notification.app_icon, tokens))
                .width(24)
                .height(24),
            column![app_name, summary, body]
                .spacing(1.0)
                .width(Length::Fill),
        ]
        .spacing(spacing.small)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .padding(spacing.small);
        button(content)
            .on_press(Message::DismissNotification(id))
            .padding(0)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_, status| {
                let mut toast_style = style::secondary_button(&toast_tokens, status);
                toast_style.border.radius = 0.0.into();
                toast_style
            })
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
                    .into(),
            );
            let cancel_tokens = tokens.clone();
            let confirm_tokens = tokens.clone();
            let cancel = button(text(strings.session_cancel).size(size_body))
                .on_press(Message::SessionMenuCancel)
                .padding([spacing.xs, spacing.small])
                .width(Length::Fill)
                .style(move |_, status| style::secondary_button(&cancel_tokens, status));
            let confirm = button(text(strings.session_confirm).size(size_body))
                .on_press(Message::SessionMenuConfirm)
                .padding([spacing.xs, spacing.small])
                .width(Length::Fill)
                .style(move |_, status| style::primary_button(&confirm_tokens, status));
            children.push(
                row![cancel, confirm]
                    .spacing(spacing.small)
                    .width(Length::Fill)
                    .into(),
            );
        } else {
            children.push(session_menu_button(
                tokens,
                icons::icon_handle(&tokens.icons.lock),
                strings.session_lock.to_owned(),
                Message::SessionMenuLock,
            ));
            children.push(session_menu_button(
                tokens,
                icons::icon_handle(&tokens.icons.logout),
                strings.session_logout.to_owned(),
                Message::SessionMenuAction(SessionAction::Logout),
            ));
            children.push(session_menu_button(
                tokens,
                icons::icon_handle(&tokens.icons.reboot),
                strings.session_restart.to_owned(),
                Message::SessionMenuAction(SessionAction::Restart),
            ));
            children.push(session_menu_button(
                tokens,
                icons::icon_handle(&tokens.icons.power),
                strings.session_shutdown.to_owned(),
                Message::SessionMenuAction(SessionAction::Shutdown),
            ));
            children.push(session_menu_button(
                tokens,
                icons::icon_handle(&tokens.icons.suspend),
                strings.session_suspend.to_owned(),
                Message::SessionMenuAction(SessionAction::Suspend),
            ));
            children.push(session_menu_button(
                tokens,
                icons::icon_handle(&tokens.icons.settings),
                strings.session_settings.to_owned(),
                Message::SessionMenuSettings,
            ));
        }

        let root_tokens = tokens.clone();
        container(column(children).spacing(spacing.xs).width(Length::Fill))
            .padding(spacing.small)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| style::background(&root_tokens))
            .into()
    }
}

pub fn run_shell(locale: Locale) -> Result<(), String> {
    let config = load_shell_config();
    let strings = ShellStrings::for_locale(locale);
    let applications = discover_applications_from_env(locale);
    tracing::info!(
        applications = applications.len(),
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

    let tokens = FoxyTheme::default();
    let iced_theme = style::iced_theme(&tokens);
    let background = load_background(&config, &tokens);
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

    let boot = move || {
        let mut launcher = LauncherState::new();
        launcher.results = (0..applications.len()).collect();
        let app = ShellApp {
            shell_events: shell_events.clone(),
            tokens: tokens.clone(),
            iced_theme: iced_theme.clone(),
            strings,
            config: config.clone(),
            applications: applications.clone(),
            launcher,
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
            clock: initial_clock.clone(),
            launcher_input_id: iced::widget::Id::unique(),
            settings_paths: SettingsPaths::from_env(|key| std::env::var_os(key)),
            settings_window: None,
            settings: SettingsWindowState::default(),
            reload_signal: Arc::new(signal_parent_sighup),
        };
        (app, Task::none())
    };

    daemon(boot, "foxycat-shell", ShellApp::update, ShellApp::view)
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

    use foxycat_ipc::{OutputInfo, Snapshot, ToplevelInfo, WorkspaceInfo};
    use foxycat_ui::shell::{Anchor, Layer};
    use futures::channel::mpsc::TryRecvError;

    fn output_snapshot(id: u32, name: &str, position: (i32, i32)) -> OutputSnapshot {
        OutputSnapshot {
            id,
            name: Some(name.to_owned()),
            logical_position: position,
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
            },
        ];
        ShellApp {
            shell_events,
            tokens: tokens.clone(),
            iced_theme,
            strings,
            config: ShellConfig::default(),
            launcher: LauncherState {
                open: false,
                query: String::new(),
                results: (0..applications.len()).collect(),
                selected: 0,
                error: None,
            },
            applications,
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
            background: load_background(&ShellConfig::default(), &tokens),
            panel_height: panel_height(&tokens),
            outputs: BTreeMap::new(),
            windows: HashMap::new(),
            launcher_window: None,
            notification_windows: Vec::new(),
            session_menu_window: None,
            session_menu: SessionMenuState::default(),
            clock: DateSnapshot::default(),
            launcher_input_id: iced::widget::Id::unique(),
            settings_paths: SettingsPaths::for_test_root(std::path::Path::new(
                "/nonexistent/foxycat-shell-test",
            )),
            settings_window: None,
            settings: SettingsWindowState::default(),
            reload_signal: Arc::new(|| Ok(())),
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
        assert_eq!(app.windows.len(), 4);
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
        assert_eq!(app.windows.len(), 2);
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
        assert!(height >= 44);
        let margin = PANEL_FLOAT_MARGIN as u32;
        for edge in [surfaces::VerticalEdge::Top, surfaces::VerticalEdge::Bottom] {
            let panel =
                panel_layer_settings(edge, height, OutputOption::OutputName("DP-1".to_owned()));
            assert_eq!(panel.layer, Layer::Top);
            assert_eq!(panel.exclusive_zone, Some(height as i32));
            assert_eq!(panel.keyboard_interactivity, KeyboardInteractivity::None);
            assert!(panel.anchor.contains(Anchor::Left));
            assert!(panel.anchor.contains(Anchor::Right));
            assert_eq!(panel.size, LayerSize::fill_width(height - margin));
            let panel_margin = panel.margin.expect("floating panel margin");
            assert_eq!(panel_margin.left, margin as i32);
            assert_eq!(panel_margin.right, margin as i32);
            match edge {
                surfaces::VerticalEdge::Top => {
                    assert_eq!(panel_margin.top, margin as i32);
                    assert_eq!(panel_margin.bottom, 0);
                }
                surfaces::VerticalEdge::Bottom => {
                    assert_eq!(panel_margin.top, 0);
                    assert_eq!(panel_margin.bottom, margin as i32);
                }
            }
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
        assert_eq!(app.windows.len(), 4);
        for (_, window) in &app.notification_windows {
            assert!(matches!(
                app.windows.get(window),
                Some(WindowRole::Notifications { output_id: 1, .. })
            ));
        }
        let _ = app.update(Message::DismissNotification(1));
        let _ = app.update(Message::Notifications(vec![notification(2)]));
        assert_eq!(app.notification_windows.len(), 1);
        assert_eq!(app.windows.len(), 3);
        let _ = app.update(Message::Notifications(Vec::new()));
        assert!(app.notification_windows.is_empty());
        assert_eq!(app.windows.len(), 2);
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
            3,
            "background, panel, and still-active toast are reconciled after unlock"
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
}
