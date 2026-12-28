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
    ExWlSettings, ExWlShellCustomAction, ExWlShellCustomActionWithId, KeyboardInteractivity,
    LayerShellSettings, NewLayerShellSettings, OutputOption, ShellEvent, ShellReceiver, StartMode,
    channel, daemon,
};
use foxycat_ui::theme::Theme as FoxyTheme;
use foxycat_ui::{icons, style, surfaces};
use tracing::{debug, info, warn};

use crate::config::{ShellConfig, load_shell_config};
use crate::control::{ControlCommand, spawn_control_service};
use crate::launcher::{
    Application, discover_applications_from_env, resolve_icon_path_from_env, search_applications,
    spawn_application,
};
use crate::locale::{DateSnapshot, Locale, ShellStrings, now_datetime};
use crate::wm_ipc::{ShellState, WmIpcCommand, WmIpcEvent, spawn_wm_client_from_env};

const MAX_TITLE_CHARS: usize = 48;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowRole {
    Background { output_id: u32 },
    Panel { output_id: u32 },
    Launcher { output_id: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LauncherKey {
    Escape,
    Previous,
    Next,
}

#[derive(Debug, Clone)]
enum Message {
    NewLayerShell {
        settings: NewLayerShellSettings,
        id: window::Id,
    },
    Shell(ShellEvent),
    WindowClosed(window::Id),
    Wm(WmIpcEvent),
    Clock(DateSnapshot),
    Control(ControlCommand),
    LauncherKey {
        window: window::Id,
        key: LauncherKey,
    },
    LauncherQueryChanged(String),
    LauncherSubmit,
    LauncherResult(usize),
    CloseLauncher,
    ToggleLauncher,
    WorkspaceActivated(u64),
    SessionMenuRequested,
}

impl TryInto<ExWlShellCustomActionWithId> for Message {
    type Error = Message;

    fn try_into(self) -> Result<ExWlShellCustomActionWithId, Self::Error> {
        match self {
            Self::NewLayerShell { settings, id } => Ok(ExWlShellCustomActionWithId::new(
                None,
                ExWlShellCustomAction::NewLayerShell { settings, id },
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

fn raw_event_filter(
    event: iced::Event,
    _status: iced::event::Status,
    window: window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(KeyboardEvent::KeyPressed { key, .. }) => match key {
            Key::Named(Named::Escape) => Some(Message::LauncherKey {
                window,
                key: LauncherKey::Escape,
            }),
            Key::Named(Named::ArrowUp) => Some(Message::LauncherKey {
                window,
                key: LauncherKey::Previous,
            }),
            Key::Named(Named::ArrowDown) => Some(Message::LauncherKey {
                window,
                key: LauncherKey::Next,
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

pub fn panel_height(tokens: &FoxyTheme) -> u32 {
    let height = (tokens.typography.font_size_body
        + tokens.typography.font_size_small
        + tokens.spacing.small * 2.0)
        .ceil();
    (height as u32).max(36)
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
    background: image_widget::Handle,
    panel_height: u32,
    outputs: BTreeMap<u32, OutputSnapshot>,
    windows: HashMap<window::Id, WindowRole>,
    launcher_window: Option<window::Id>,
    clock: DateSnapshot,
    launcher_input_id: iced::widget::Id,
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
        ])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::NewLayerShell { .. } => Task::none(),
            Message::Shell(event) => self.handle_shell_event(event),
            Message::WindowClosed(window) => {
                if let Some(role) = self.windows.remove(&window)
                    && matches!(role, WindowRole::Launcher { .. })
                    && self.launcher_window == Some(window)
                {
                    self.launcher_window = None;
                    self.launcher.open = false;
                    self.launcher.error = None;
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
                ControlCommand::Lock => {
                    info!("lock requested; lock screen UI lands in a later milestone");
                    Task::none()
                }
            },
            Message::ToggleLauncher => self.toggle_launcher(),
            Message::LauncherKey { window, key } => {
                if self.launcher_window != Some(window) || !self.launcher.open {
                    return Task::none();
                }
                match key {
                    LauncherKey::Escape => self.close_launcher(),
                    LauncherKey::Previous => {
                        self.move_launcher_selection(false);
                        Task::none()
                    }
                    LauncherKey::Next => {
                        self.move_launcher_selection(true);
                        Task::none()
                    }
                }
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
            Message::SessionMenuRequested => {
                info!("session menu requested; power/session actions land in a later milestone");
                Task::none()
            }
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
                if self.launcher.open && self.launcher_window == Some(info.window) {
                    operation::focus(self.launcher_input_id.clone())
                } else {
                    Task::none()
                }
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
        let desired_primary = self.primary_output_id();
        let mut tasks = Vec::new();
        let mut remove = Vec::new();
        for (window, role) in &self.windows {
            let valid = match *role {
                WindowRole::Background { output_id } | WindowRole::Panel { output_id } => {
                    self.outputs.contains_key(&output_id)
                }
                WindowRole::Launcher { output_id } => {
                    self.launcher.open && desired_primary == Some(output_id)
                }
            };
            if !valid {
                remove.push(*window);
            }
        }
        for window in remove {
            if let Some(role) = self.windows.remove(&window) {
                if matches!(role, WindowRole::Launcher { .. })
                    && self.launcher_window == Some(window)
                {
                    self.launcher_window = None;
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

        let output_ids: Vec<u32> = self.outputs.keys().copied().collect();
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

        if self.launcher.open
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
        Task::batch(tasks)
    }

    fn view(&self, window: window::Id) -> Element<'_, Message> {
        match self.windows.get(&window) {
            Some(WindowRole::Background { .. }) => self.background_view(),
            Some(WindowRole::Panel { .. }) => self.panel_view(),
            Some(WindowRole::Launcher { .. }) => self.launcher_view(),
            None => empty_view(),
        }
    }

    fn background_view(&self) -> Element<'_, Message> {
        image_widget(self.background.clone())
            .width(Length::Fill)
            .height(Length::Fill)
            .content_fit(ContentFit::Cover)
            .into()
    }

    fn panel_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let spacing = &tokens.spacing;
        let size_small = tokens.typography.font_size_small;

        let launcher_tokens = tokens.clone();
        let launcher_button = button(
            icons::icon_from(tokens, |icons| &icons.launcher)
                .width(18)
                .height(18),
        )
        .on_press(Message::ToggleLauncher)
        .padding([spacing.xs, spacing.small])
        .style(move |_, status| style::secondary_button(&launcher_tokens, status));

        let mut workspace_buttons: Vec<Element<'_, Message>> = Vec::new();
        for workspace in self.wm_state.sorted_workspaces() {
            let active = workspace.active;
            let button_tokens = tokens.clone();
            let label = workspace.name.clone();
            workspace_buttons.push(
                button(text(label).size(size_small))
                    .on_press(Message::WorkspaceActivated(workspace.id))
                    .padding([spacing.xs, spacing.small])
                    .style(move |_, status| {
                        if active {
                            style::primary_button(&button_tokens, status)
                        } else {
                            style::secondary_button(&button_tokens, status)
                        }
                    })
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
        let title_text = text(title).size(size_small).width(Length::Fill);

        let clock_tokens = tokens.clone();
        let clock_column = column![
            text(&self.clock.time).size(size_small),
            text(&self.clock.date)
                .size(size_small)
                .style(move |_| style::muted_text_style(&clock_tokens)),
        ]
        .align_x(Alignment::End)
        .spacing(0.0);

        let session_tokens = tokens.clone();
        let session_button = button(
            icons::icon_from(tokens, |icons| &icons.power)
                .width(16)
                .height(16),
        )
        .on_press(Message::SessionMenuRequested)
        .padding([spacing.xs, spacing.small])
        .style(move |_, status| style::secondary_button(&session_tokens, status));

        let surface_tokens = tokens.clone();
        container(
            row![
                launcher_button,
                workspace_row,
                title_text,
                Space::new().width(spacing.small),
                clock_column,
                session_button,
            ]
            .spacing(spacing.small)
            .align_y(Alignment::Center)
            .width(Length::Fill),
        )
        .padding([0.0, spacing.small])
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| style::surface(&surface_tokens))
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
            background: background.clone(),
            panel_height: height,
            outputs: BTreeMap::new(),
            windows: HashMap::new(),
            launcher_window: None,
            clock: initial_clock.clone(),
            launcher_input_id: iced::widget::Id::unique(),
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
            background: load_background(&ShellConfig::default(), &tokens),
            panel_height: panel_height(&tokens),
            outputs: BTreeMap::new(),
            windows: HashMap::new(),
            launcher_window: None,
            clock: DateSnapshot::default(),
            launcher_input_id: iced::widget::Id::unique(),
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
        let _ = app.update(Message::LauncherKey {
            window: window::Id::unique(),
            key: LauncherKey::Next,
        });
        assert_eq!(app.launcher.selected, 0, "wrong window must not navigate");
        let launcher_window = app.launcher_window.expect("launcher surface");
        let _ = app.update(Message::LauncherKey {
            window: launcher_window,
            key: LauncherKey::Next,
        });
        assert_eq!(app.launcher.selected, 1);
        let _ = app.update(Message::LauncherKey {
            window: launcher_window,
            key: LauncherKey::Previous,
        });
        assert_eq!(app.launcher.selected, 0);
        let _ = app.update(Message::LauncherKey {
            window: launcher_window,
            key: LauncherKey::Escape,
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
        let _ = app.update(Message::SessionMenuRequested);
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
        assert!(height >= 36);
        for edge in [surfaces::VerticalEdge::Top, surfaces::VerticalEdge::Bottom] {
            let panel =
                surfaces::panel_layer(edge, height, OutputOption::OutputName("DP-1".to_owned()));
            assert_eq!(panel.layer, Layer::Top);
            assert_eq!(panel.exclusive_zone, Some(height as i32));
            assert_eq!(panel.keyboard_interactivity, KeyboardInteractivity::None);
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
}
