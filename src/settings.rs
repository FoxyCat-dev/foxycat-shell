//! Settings form model, validation, and atomic user-layer TOML editing
//! (`SPEC-SHELL-001` FR-SHELL-018..020).
//!
//! The settings window edits only `$XDG_CONFIG_HOME/foxycat/shell.toml` and
//! `wm.toml` (never `/etc/foxycat`), preserving unrelated tables/keys and
//! comments through `toml_edit`. Validation checks panel position enum,
//! background path absolute/existing/readable, keyboard fields, and
//! FR-WM-020 keybinding chord syntax/duplicate chords before writing.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use toml::Value;
use toml_edit::{DocumentMut, Item, Table, value};

pub const KNOWN_ACTIONS: [&str; 20] = [
    "spawn_terminal",
    "spawn_files",
    "toggle_launcher",
    "lock_session",
    "cycle_next_window",
    "cycle_prev_window",
    "close_window",
    "workspace_next",
    "workspace_prev",
    "move_window_to_next_workspace",
    "move_window_to_prev_workspace",
    "snap_left",
    "snap_right",
    "toggle_maximize",
    "restore_or_minimize",
    "volume_down",
    "volume_up",
    "volume_mute",
    "brightness_down",
    "brightness_up",
];

pub const DEFAULT_KEYBINDINGS: [(&str, &str); 20] = [
    ("spawn_terminal", "Super+Return"),
    ("spawn_files", "Super+E"),
    ("toggle_launcher", "Super+Space"),
    ("lock_session", "Super+L"),
    ("cycle_next_window", "Alt+Tab"),
    ("cycle_prev_window", "Alt+Shift+Tab"),
    ("close_window", "Alt+F4"),
    ("workspace_next", "Super+Page_Down"),
    ("workspace_prev", "Super+Page_Up"),
    ("move_window_to_next_workspace", "Super+Shift+Page_Down"),
    ("move_window_to_prev_workspace", "Super+Shift+Page_Up"),
    ("snap_left", "Super+Left"),
    ("snap_right", "Super+Right"),
    ("toggle_maximize", "Super+Up"),
    ("restore_or_minimize", "Super+Down"),
    ("volume_down", "XF86AudioLowerVolume"),
    ("volume_up", "XF86AudioRaiseVolume"),
    ("volume_mute", "XF86AudioMute"),
    ("brightness_down", "XF86MonBrightnessDown"),
    ("brightness_up", "XF86MonBrightnessUp"),
];

static SETTINGS_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsPaths {
    pub system_dir: PathBuf,
    pub user_dir: PathBuf,
}

impl SettingsPaths {
    pub fn from_env(env: impl Fn(&str) -> Option<OsString>) -> Self {
        let user_dir = match env("XDG_CONFIG_HOME") {
            Some(value) if !value.is_empty() => Path::new(&value).join("foxycat"),
            _ => env("HOME")
                .filter(|home| !home.is_empty())
                .map(|home| Path::new(&home).join(".config/foxycat"))
                .unwrap_or_else(|| PathBuf::from(".config/foxycat")),
        };
        Self {
            system_dir: PathBuf::from("/etc/foxycat"),
            user_dir,
        }
    }

    pub fn for_test_root(root: &Path) -> Self {
        Self {
            system_dir: root.join("etc/foxycat"),
            user_dir: root.join("config/foxycat"),
        }
    }

    pub fn shell_system(&self) -> PathBuf {
        self.system_dir.join("shell.toml")
    }

    pub fn shell_user(&self) -> PathBuf {
        self.user_dir.join("shell.toml")
    }

    pub fn wm_system(&self) -> PathBuf {
        self.system_dir.join("wm.toml")
    }

    pub fn wm_user(&self) -> PathBuf {
        self.user_dir.join("wm.toml")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsForm {
    pub background_image: String,
    pub panel_position: String,
    pub keyboard_layout: String,
    pub keyboard_variant: String,
    pub keyboard_options: String,
    pub keybindings: BTreeMap<String, String>,
}

impl Default for SettingsForm {
    fn default() -> Self {
        Self {
            background_image: String::new(),
            panel_position: "top".to_owned(),
            keyboard_layout: "us".to_owned(),
            keyboard_variant: String::new(),
            keyboard_options: String::new(),
            keybindings: DEFAULT_KEYBINDINGS
                .iter()
                .map(|(action, chord)| ((*action).to_owned(), (*chord).to_owned()))
                .collect(),
        }
    }
}

impl SettingsForm {
    pub fn edits(&self) -> SettingsEdits {
        SettingsEdits {
            background_image: self.background_image.clone(),
            panel_position: self.panel_position.clone(),
            keyboard_layout: self.keyboard_layout.clone(),
            keyboard_variant: self.keyboard_variant.clone(),
            keyboard_options: self.keyboard_options.clone(),
            keybindings: self.keybindings.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsEdits {
    pub background_image: String,
    pub panel_position: String,
    pub keyboard_layout: String,
    pub keyboard_variant: String,
    pub keyboard_options: String,
    pub keybindings: BTreeMap<String, String>,
}

impl Default for SettingsEdits {
    fn default() -> Self {
        Self {
            background_image: String::new(),
            panel_position: "top".to_owned(),
            keyboard_layout: "us".to_owned(),
            keyboard_variant: String::new(),
            keyboard_options: String::new(),
            keybindings: DEFAULT_KEYBINDINGS
                .iter()
                .map(|(action, chord)| ((*action).to_owned(), (*chord).to_owned()))
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsFieldError {
    InvalidPanelPosition,
    InvalidBackgroundImage,
    EmptyKeyboardLayout,
    ControlCharacters,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsChordError {
    InvalidSyntax,
    Duplicate,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SettingsErrors {
    pub panel_position: Option<SettingsFieldError>,
    pub background_image: Option<SettingsFieldError>,
    pub keyboard_layout: Option<SettingsFieldError>,
    pub keyboard_variant: Option<SettingsFieldError>,
    pub keyboard_options: Option<SettingsFieldError>,
    pub keybindings: BTreeMap<String, SettingsChordError>,
}

impl SettingsErrors {
    pub fn is_empty(&self) -> bool {
        self.panel_position.is_none()
            && self.background_image.is_none()
            && self.keyboard_layout.is_none()
            && self.keyboard_variant.is_none()
            && self.keyboard_options.is_none()
            && self.keybindings.is_empty()
    }
}

fn read_layer(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    toml::from_str::<Value>(&text).ok()
}

fn string_field(value: &Value, section: &str, key: &str) -> Option<String> {
    value.get(section)?.get(key)?.as_str().map(str::to_owned)
}

/// Loads effective settings values from system then user layers over
/// built-in/env defaults for display in the settings window.
pub fn load_settings_form(
    paths: &SettingsPaths,
    env: impl Fn(&str) -> Option<OsString>,
) -> SettingsForm {
    let mut panel_position = "top".to_owned();
    let mut background_image = String::new();
    for layer in [paths.shell_system(), paths.shell_user()] {
        if let Some(value) = read_layer(&layer) {
            if let Some(position) = string_field(&value, "panel", "position")
                && (position == "top" || position == "bottom")
            {
                panel_position = position;
            }
            if let Some(image) = string_field(&value, "background", "image") {
                background_image = image;
            }
        }
    }

    let env_non_empty = |key: &str| {
        env(key)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_string_lossy().into_owned())
    };
    let env_layout = env_non_empty("XKB_DEFAULT_LAYOUT");
    let env_variant = env_non_empty("XKB_DEFAULT_VARIANT");
    let env_options = env_non_empty("XKB_DEFAULT_OPTIONS");

    let mut merged_layout: Option<String> = None;
    let mut merged_variant: Option<String> = None;
    let mut merged_options: Option<String> = None;
    let mut keybindings: BTreeMap<String, String> = DEFAULT_KEYBINDINGS
        .iter()
        .map(|(action, chord)| ((*action).to_owned(), (*chord).to_owned()))
        .collect();
    let known: std::collections::BTreeSet<&str> = KNOWN_ACTIONS.into_iter().collect();
    for layer in [paths.wm_system(), paths.wm_user()] {
        if let Some(value) = read_layer(&layer) {
            if let Some(keyboard) = value.get("input").and_then(|input| input.get("keyboard")) {
                if let Some(layout) = keyboard.get("layout").and_then(Value::as_str) {
                    merged_layout = Some(layout.to_owned());
                }
                if let Some(variant) = keyboard.get("variant").and_then(Value::as_str) {
                    merged_variant = Some(variant.to_owned());
                }
                if let Some(options) = keyboard.get("options").and_then(Value::as_str) {
                    merged_options = Some(options.to_owned());
                }
            }
            if let Some(table) = value.get("keybindings").and_then(Value::as_table) {
                for (action, chord) in table {
                    if known.contains(action.as_str())
                        && let Some(text) = chord.as_str()
                    {
                        keybindings.insert(action.clone(), text.to_owned());
                    }
                }
            }
        }
    }
    let keyboard_layout = merged_layout
        .filter(|value| !value.is_empty())
        .or(env_layout)
        .unwrap_or_else(|| "us".to_owned());
    let keyboard_variant = merged_variant
        .filter(|value| !value.is_empty())
        .or(env_variant)
        .unwrap_or_default();
    let keyboard_options = merged_options
        .filter(|value| !value.is_empty())
        .or(env_options)
        .unwrap_or_default();

    SettingsForm {
        background_image,
        panel_position,
        keyboard_layout,
        keyboard_variant,
        keyboard_options,
        keybindings,
    }
}

fn parse_chord_parts(chord: &str) -> Result<(Vec<&'static str>, String), ()> {
    let mut parts: Vec<&str> = chord.split('+').collect();
    let key = parts.pop().ok_or(())?;
    if key.is_empty() || key.chars().any(char::is_whitespace) {
        return Err(());
    }
    if parts.is_empty() {
        if key
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("XF86"))
        {
            return Ok((Vec::new(), key.to_owned()));
        }
        return Err(());
    }
    let mut modifiers: Vec<&'static str> = Vec::new();
    let mut has_primary = false;
    for part in parts {
        if part.is_empty() {
            return Err(());
        }
        let modifier = match part.to_ascii_lowercase().as_str() {
            "super" => "Super",
            "ctrl" => "Ctrl",
            "alt" => "Alt",
            "shift" => "Shift",
            _ => return Err(()),
        };
        if modifiers.contains(&modifier) {
            return Err(());
        }
        if matches!(modifier, "Super" | "Ctrl" | "Alt") {
            has_primary = true;
        }
        modifiers.push(modifier);
    }
    if !has_primary {
        return Err(());
    }
    Ok((modifiers, key.to_owned()))
}

/// Canonical normalized chord string for duplicate detection.
pub fn normalize_chord(chord: &str) -> Result<String, SettingsChordError> {
    let (modifiers, key) =
        parse_chord_parts(chord).map_err(|()| SettingsChordError::InvalidSyntax)?;
    let order = ["Super", "Ctrl", "Alt", "Shift"];
    let mut normalized = String::new();
    for modifier in order {
        if modifiers.contains(&modifier) {
            normalized.push_str(modifier);
            normalized.push('+');
        }
    }
    normalized.push_str(&key);
    Ok(normalized)
}

/// Validates editable settings and returns structured field/row errors.
pub fn validate_settings(paths: &SettingsPaths, edits: &SettingsEdits) -> SettingsErrors {
    let mut errors = SettingsErrors::default();
    if edits.panel_position != "top" && edits.panel_position != "bottom" {
        errors.panel_position = Some(SettingsFieldError::InvalidPanelPosition);
    }

    let image = edits.background_image.trim();
    if !image.is_empty() {
        let path = Path::new(image);
        let valid = path.is_absolute() && path.is_file() && File::open(path).is_ok();
        if !valid {
            errors.background_image = Some(SettingsFieldError::InvalidBackgroundImage);
        }
    }

    if edits.keyboard_layout.trim().is_empty() {
        errors.keyboard_layout = Some(SettingsFieldError::EmptyKeyboardLayout);
    } else if edits.keyboard_layout.chars().any(char::is_control) {
        errors.keyboard_layout = Some(SettingsFieldError::ControlCharacters);
    }
    if edits.keyboard_variant.chars().any(char::is_control) {
        errors.keyboard_variant = Some(SettingsFieldError::ControlCharacters);
    }
    if edits.keyboard_options.chars().any(char::is_control) {
        errors.keyboard_options = Some(SettingsFieldError::ControlCharacters);
    }

    let mut normalized_chords: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for action in KNOWN_ACTIONS {
        let chord = edits
            .keybindings
            .get(action)
            .map(String::as_str)
            .unwrap_or("");
        if chord.is_empty() {
            continue;
        }
        match normalize_chord(chord) {
            Ok(normalized) => normalized_chords
                // D-Bus/WM keysym matching is ASCII case-insensitive, so
                // duplicate detection uses a case-folded canonical chord.
                .entry(normalized.to_ascii_lowercase())
                .or_default()
                .push(action.to_owned()),
            Err(error) => {
                errors.keybindings.insert(action.to_owned(), error);
            }
        }
    }
    for actions in normalized_chords.into_values() {
        if actions.len() > 1 {
            for action in actions {
                errors
                    .keybindings
                    .insert(action, SettingsChordError::Duplicate);
            }
        }
    }
    let _ = paths;
    errors
}

fn table_entry<'a>(table: &'a mut Table, key: &str) -> Result<&'a mut Table, String> {
    let item = table.entry(key).or_insert(Item::Table(Table::new()));
    match item {
        Item::Table(existing) => Ok(existing),
        _ => Err(format!("existing key {key:?} is not a TOML table")),
    }
}

fn render_shell_document(existing: Option<&str>, edits: &SettingsEdits) -> Result<String, String> {
    let mut document = match existing {
        Some(text) => text
            .parse::<DocumentMut>()
            .map_err(|error| format!("existing shell.toml is invalid TOML: {error}"))?,
        None => "".parse::<DocumentMut>().expect("empty TOML document"),
    };
    let root = document.as_table_mut();
    let image = edits.background_image.trim();
    if image.is_empty() {
        if let Some(Item::Table(background)) = root.get_mut("background") {
            background.remove("image");
        } else if root.contains_key("background") {
            return Err("existing background entry is not a TOML table".to_owned());
        }
    } else {
        let background = table_entry(root, "background")?;
        background["image"] = value(image);
    }
    let panel = table_entry(root, "panel")?;
    panel["position"] = value(edits.panel_position.as_str());
    Ok(document.to_string())
}

fn render_wm_document(existing: Option<&str>, edits: &SettingsEdits) -> Result<String, String> {
    let mut document = match existing {
        Some(text) => text
            .parse::<DocumentMut>()
            .map_err(|error| format!("existing wm.toml is invalid TOML: {error}"))?,
        None => "".parse::<DocumentMut>().expect("empty TOML document"),
    };
    let root = document.as_table_mut();
    let input = table_entry(root, "input")?;
    let keyboard = table_entry(input, "keyboard")?;
    keyboard["layout"] = value(edits.keyboard_layout.trim());
    keyboard["variant"] = value(edits.keyboard_variant.as_str());
    keyboard["options"] = value(edits.keyboard_options.as_str());
    let keybindings = table_entry(root, "keybindings")?;
    for action in KNOWN_ACTIONS {
        let chord = edits
            .keybindings
            .get(action)
            .map(String::as_str)
            .unwrap_or("");
        keybindings[action] = value(chord);
    }
    Ok(document.to_string())
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("failed to read {}: {error}", path.display())),
    }
}

fn create_temp(parent: &Path, label: &str) -> Result<(PathBuf, File), String> {
    fs::create_dir_all(parent)
        .map_err(|error| format!("failed to create config directory: {error}"))?;
    for _ in 0..64 {
        let counter = SETTINGS_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!(".{label}-{}-{counter}.tmp", std::process::id());
        let path = parent.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("failed to create temporary config file: {error}")),
        }
    }
    Err("could not allocate temporary config file".to_owned())
}

fn restore_file(path: &Path, bytes: Option<&[u8]>) -> Result<(), String> {
    match bytes {
        Some(bytes) => fs::write(path, bytes)
            .map_err(|error| format!("failed to restore {}: {error}", path.display())),
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("failed to remove {}: {error}", path.display())),
        },
    }
}

fn render_dock_document(
    existing: Option<&str>,
    pinned: &[String],
    order: &[String],
) -> Result<String, String> {
    let mut document = match existing {
        Some(text) => text
            .parse::<DocumentMut>()
            .map_err(|error| format!("existing shell.toml is invalid TOML: {error}"))?,
        None => "".parse::<DocumentMut>().expect("empty TOML document"),
    };
    let root = document.as_table_mut();
    let dock = table_entry(root, "dock")?;
    let mut pinned_array = toml_edit::Array::new();
    for desktop_id in pinned {
        pinned_array.push(desktop_id.as_str());
    }
    dock["pinned"] = value(pinned_array);
    if order.is_empty() {
        dock.remove("order");
    } else {
        let mut order_array = toml_edit::Array::new();
        for entry_id in order {
            order_array.push(entry_id.as_str());
        }
        dock["order"] = value(order_array);
    }
    Ok(document.to_string())
}

fn validate_dock_entries(field: &str, entries: &[String]) -> Result<(), String> {
    for (index, entry) in entries.iter().enumerate() {
        if entry.trim().is_empty() || entry != entry.trim() || entry.chars().any(char::is_control) {
            return Err(format!(
                "{field}[{index}] must be a non-empty entry ID without control characters"
            ));
        }
    }
    Ok(())
}

/// Validates and saves the user-layer dock membership/order atomically to
/// `shell.toml` (`[dock] pinned` and `[dock] order`), preserving unrelated
/// keys/tables/comments and leaving the existing file unchanged on failure.
pub fn save_dock_config(
    paths: &SettingsPaths,
    pinned: &[String],
    order: &[String],
) -> Result<(), String> {
    validate_dock_entries("dock.pinned", pinned)?;
    validate_dock_entries("dock.order", order)?;
    let shell_path = paths.shell_user();
    let original_shell = read_optional(&shell_path)?;
    let shell_text = match original_shell.as_deref() {
        Some(bytes) => std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|error| format!("existing shell.toml is not valid UTF-8: {error}"))?,
        None => String::new(),
    };
    let shell_bytes = render_dock_document(
        original_shell.is_some().then_some(shell_text.as_str()),
        pinned,
        order,
    )?
    .into_bytes();
    let shell_parent = shell_path
        .parent()
        .ok_or_else(|| "shell config path has no parent".to_owned())?;
    let (shell_tmp, mut shell_file) = create_temp(shell_parent, "shell-toml")?;
    let write_result = (|| -> io::Result<()> {
        shell_file.write_all(&shell_bytes)?;
        shell_file.sync_all()
    })();
    drop(shell_file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&shell_tmp);
        return Err(format!("failed to write dock configuration: {error}"));
    }
    if let Err(error) = fs::rename(&shell_tmp, &shell_path) {
        let _ = fs::remove_file(&shell_tmp);
        return Err(format!("failed to publish shell.toml: {error}"));
    }
    Ok(())
}

/// Validates and saves both user config files atomically, preserving unrelated
/// keys/comments and leaving existing files unchanged on failure.
pub fn save_settings(paths: &SettingsPaths, edits: &SettingsEdits) -> Result<(), String> {
    if !validate_settings(paths, edits).is_empty() {
        return Err("settings contain validation errors".to_owned());
    }
    let shell_path = paths.shell_user();
    let wm_path = paths.wm_user();
    let original_shell = read_optional(&shell_path)?;
    let original_wm = read_optional(&wm_path)?;
    let shell_text = match original_shell.as_deref() {
        Some(bytes) => std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|error| format!("existing shell.toml is not valid UTF-8: {error}"))?,
        None => String::new(),
    };
    let wm_text = match original_wm.as_deref() {
        Some(bytes) => std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|error| format!("existing wm.toml is not valid UTF-8: {error}"))?,
        None => String::new(),
    };
    let shell_bytes = render_shell_document(
        original_shell.is_some().then_some(shell_text.as_str()),
        edits,
    )?
    .into_bytes();
    let wm_bytes =
        render_wm_document(original_wm.is_some().then_some(wm_text.as_str()), edits)?.into_bytes();

    let shell_parent = shell_path
        .parent()
        .ok_or_else(|| "shell config path has no parent".to_owned())?;
    let wm_parent = wm_path
        .parent()
        .ok_or_else(|| "wm config path has no parent".to_owned())?;
    let (shell_tmp, mut shell_file) = create_temp(shell_parent, "shell-toml")?;
    let (wm_tmp, mut wm_file) = match create_temp(wm_parent, "wm-toml") {
        Ok(value) => value,
        Err(error) => {
            let _ = fs::remove_file(&shell_tmp);
            return Err(error);
        }
    };
    let write_result = (|| -> io::Result<()> {
        shell_file.write_all(&shell_bytes)?;
        shell_file.sync_all()?;
        wm_file.write_all(&wm_bytes)?;
        wm_file.sync_all()
    })();
    drop(shell_file);
    drop(wm_file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&shell_tmp);
        let _ = fs::remove_file(&wm_tmp);
        return Err(format!("failed to write settings: {error}"));
    }
    if let Err(error) = fs::rename(&shell_tmp, &shell_path) {
        let _ = fs::remove_file(&shell_tmp);
        let _ = fs::remove_file(&wm_tmp);
        return Err(format!("failed to publish shell.toml: {error}"));
    }
    if let Err(error) = fs::rename(&wm_tmp, &wm_path) {
        let _ = fs::remove_file(&wm_tmp);
        if let Err(restore_error) = restore_file(&shell_path, original_shell.as_deref()) {
            return Err(format!(
                "failed to publish wm.toml: {error}; additionally {restore_error}"
            ));
        }
        return Err(format!("failed to publish wm.toml: {error}"));
    }
    Ok(())
}

fn signal_pid_sighup(pid: i32) -> Result<(), String> {
    if pid <= 1 {
        return Err("no parent compositor process is available".to_owned());
    }
    // SAFETY: libc::kill takes an integer pid and signal number, no pointers.
    let result = unsafe { libc::kill(pid, libc::SIGHUP) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error().to_string())
    }
}

/// Signals the parent compositor (the session-launched `foxycat-wm`) with
/// `SIGHUP` so `wm.toml` live reload happens.
pub fn signal_parent_sighup() -> Result<(), String> {
    // SAFETY: getppid is a simple libc call with no pointer arguments.
    let parent = unsafe { libc::getppid() };
    signal_pid_sighup(parent)
}

/// Unused helper path anchor for tests ensuring user paths remain under the
/// user config directory.
pub fn is_user_path(paths: &SettingsPaths, path: &Path) -> bool {
    path.starts_with(&paths.user_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_png(path: &Path) {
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

    /// REQ: FR-SHELL-018/019 — effective values merge system then user layers
    /// over defaults/env for shell and WM settings.
    #[test]
    fn loads_effective_values() {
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
        let env = |key: &str| match key {
            "XKB_DEFAULT_OPTIONS" => Some(OsString::from("env-opt")),
            _ => None,
        };
        let form = load_settings_form(&paths, env);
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

    /// REQ: FR-SHELL-019 — validation rejects invalid panel/background,
    /// keyboard fields, chord syntax, and duplicate chords (case/modifier order
    /// insensitive).
    #[test]
    fn validates_fields_and_chords() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths = SettingsPaths::for_test_root(root);
        let mut edits = SettingsEdits::default();
        assert!(validate_settings(&paths, &edits).is_empty());

        edits.panel_position = "left".to_owned();
        edits.background_image = "relative.png".to_owned();
        edits.keyboard_layout = " ".to_owned();
        edits.keyboard_variant = "bad\n".to_owned();
        edits
            .keybindings
            .insert("spawn_terminal".to_owned(), "Super+".to_owned());
        edits
            .keybindings
            .insert("spawn_files".to_owned(), "shift+super+e".to_owned());
        edits
            .keybindings
            .insert("snap_left".to_owned(), "super+shift+e".to_owned());
        let errors = validate_settings(&paths, &edits);
        assert_eq!(
            errors.panel_position,
            Some(SettingsFieldError::InvalidPanelPosition)
        );
        assert_eq!(
            errors.background_image,
            Some(SettingsFieldError::InvalidBackgroundImage)
        );
        assert_eq!(
            errors.keyboard_layout,
            Some(SettingsFieldError::EmptyKeyboardLayout)
        );
        assert_eq!(
            errors.keyboard_variant,
            Some(SettingsFieldError::ControlCharacters)
        );
        assert_eq!(
            errors.keybindings.get("spawn_terminal"),
            Some(&SettingsChordError::InvalidSyntax)
        );
        assert_eq!(
            errors.keybindings.get("spawn_files"),
            Some(&SettingsChordError::Duplicate)
        );
        assert_eq!(
            errors.keybindings.get("snap_left"),
            Some(&SettingsChordError::Duplicate)
        );

        let mut edits = SettingsEdits::default();
        edits
            .keybindings
            .insert("close_window".to_owned(), "Alt".to_owned());
        let errors = validate_settings(&paths, &edits);
        assert_eq!(
            errors.keybindings.get("close_window"),
            Some(&SettingsChordError::InvalidSyntax)
        );

        // FR-WM-020 standalone XF86 media keys are valid, while modifierless
        // normal keys remain rejected and duplicate detection is case-insensitive.
        assert_eq!(
            normalize_chord("XF86AudioRaiseVolume").unwrap(),
            "XF86AudioRaiseVolume"
        );
        assert_eq!(normalize_chord("a"), Err(SettingsChordError::InvalidSyntax));
        let mut edits = SettingsEdits::default();
        edits
            .keybindings
            .insert("volume_up".to_owned(), "xf86AudioMute".to_owned());
        let errors = validate_settings(&paths, &edits);
        assert_eq!(
            errors.keybindings.get("volume_up"),
            Some(&SettingsChordError::Duplicate)
        );
        assert_eq!(
            errors.keybindings.get("volume_mute"),
            Some(&SettingsChordError::Duplicate)
        );
        let mut edits = SettingsEdits::default();
        edits
            .keybindings
            .insert("snap_left".to_owned(), "A".to_owned());
        let errors = validate_settings(&paths, &edits);
        assert_eq!(
            errors.keybindings.get("snap_left"),
            Some(&SettingsChordError::InvalidSyntax)
        );

        write_png(&root.join("bg.png"));
        let edits = SettingsEdits {
            background_image: root.join("bg.png").display().to_string(),
            ..SettingsEdits::default()
        };
        assert!(validate_settings(&paths, &edits).is_empty());
    }

    /// REQ: FR-SHELL-019 — saving writes only user files, preserves unrelated
    /// keys/comments, handles empty background (remove image) and disables
    /// actions with empty chords, and leaves no temporary files.
    #[test]
    fn save_preserves_unrelated_config_and_is_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths = SettingsPaths::for_test_root(root);
        fs::create_dir_all(&paths.system_dir).unwrap();
        fs::write(paths.shell_system(), "[panel]\nposition = \"bottom\"\n").unwrap();
        fs::create_dir_all(&paths.user_dir).unwrap();
        fs::write(
            paths.shell_user(),
            "# keep this comment\n[background]\nimage = \"/old.png\"\nextra = 1\n[panel]\nposition = \"top\"\nunrelated = true\n",
        )
        .unwrap();
        fs::write(
            paths.wm_user(),
            "# wm comment\nrenderer = \"pixman\"\n[outputs.\"DP-1\"]\nenabled = true\n[input.keyboard]\nlayout = \"us\"\n[keybindings]\nspawn_terminal = \"Super+Return\"\nunknown_action = \"Super+X\"\n",
        )
        .unwrap();
        let mut edits = SettingsEdits {
            background_image: String::new(),
            panel_position: "bottom".to_owned(),
            keyboard_layout: "jp".to_owned(),
            keyboard_variant: "kana".to_owned(),
            keyboard_options: String::new(),
            ..SettingsEdits::default()
        };
        edits
            .keybindings
            .insert("lock_session".to_owned(), String::new());
        edits
            .keybindings
            .insert("snap_left".to_owned(), "Super+J".to_owned());

        save_settings(&paths, &edits).unwrap();
        let shell_text = fs::read_to_string(paths.shell_user()).unwrap();
        assert!(shell_text.contains("# keep this comment"));
        assert!(shell_text.contains("extra = 1"));
        assert!(shell_text.contains("unrelated = true"));
        assert!(!shell_text.contains("image ="));
        assert!(shell_text.contains("position = \"bottom\""));
        let wm_text = fs::read_to_string(paths.wm_user()).unwrap();
        assert!(wm_text.contains("# wm comment"));
        assert!(wm_text.contains("renderer = \"pixman\""));
        assert!(wm_text.contains("[outputs.\"DP-1\"]"));
        assert!(wm_text.contains("unknown_action = \"Super+X\""));
        assert!(wm_text.contains("layout = \"jp\""));
        assert!(wm_text.contains("variant = \"kana\""));
        assert!(wm_text.contains("lock_session = \"\""));
        assert!(wm_text.contains("snap_left = \"Super+J\""));
        let entries: Vec<_> = fs::read_dir(&paths.user_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 2, "no temporary files left: {entries:?}");

        // System layer remains untouched.
        assert_eq!(
            fs::read_to_string(paths.shell_system()).unwrap(),
            "[panel]\nposition = \"bottom\"\n"
        );
    }

    /// REQ: FR-SHELL-019 — invalid existing user TOML or a failed publish
    /// leaves existing files unchanged and reports an error.
    #[test]
    fn failed_save_keeps_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths = SettingsPaths::for_test_root(root);
        fs::create_dir_all(&paths.user_dir).unwrap();
        fs::write(paths.shell_user(), "[panel]\nposition = \"top\"\n").unwrap();
        fs::write(paths.wm_user(), "not = [valid toml").unwrap();
        let edits = SettingsEdits::default();
        let error = save_settings(&paths, &edits).unwrap_err();
        assert!(error.contains("invalid TOML"), "{error}");
        assert_eq!(
            fs::read_to_string(paths.shell_user()).unwrap(),
            "[panel]\nposition = \"top\"\n"
        );

        // An unreadable existing target (a directory) fails before writing;
        // shell.toml stays unchanged.
        fs::remove_file(paths.wm_user()).unwrap();
        fs::create_dir(paths.wm_user()).unwrap();
        let error = save_settings(&paths, &edits).unwrap_err();
        assert!(error.contains("wm.toml"), "{error}");
        assert_eq!(
            fs::read_to_string(paths.shell_user()).unwrap(),
            "[panel]\nposition = \"top\"\n"
        );
        assert!(is_user_path(&paths, &paths.shell_user()));
    }

    /// REQ: FR-SHELL-020 — SIGHUP delivery succeeds for a live process and
    /// reports invalid/non-parent targets with a diagnostic.
    #[test]
    fn sighup_delivery_and_failure_diagnostics() {
        assert!(signal_pid_sighup(0).is_err());
        assert!(signal_pid_sighup(1).is_err());

        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let marker = dir.path().join("hup");
        let script = format!(
            "trap 'echo got > \"{}\" ; exit 0' HUP; echo ready > \"{}\"; while :; do sleep 0.05; done",
            marker.display(),
            ready.display()
        );
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .spawn()
            .expect("spawn signal receiver");
        for _ in 0..100 {
            if ready.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(ready.exists(), "signal receiver did not become ready");
        let pid = i32::try_from(child.id()).expect("child pid fits i32");
        signal_pid_sighup(pid).expect("SIGHUP delivered");
        for _ in 0..200 {
            if marker.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let status = child.wait().expect("wait for signal receiver");
        assert!(status.success(), "signal receiver failed: {status:?}");
        assert_eq!(fs::read_to_string(&marker).unwrap(), "got\n");
    }

    /// REQ: FR-SHELL-019 — user layer resolves to $XDG_CONFIG_HOME/foxycat or
    /// ~/.config/foxycat, never /etc.
    #[test]
    fn settings_paths_from_env() {
        let xdg = SettingsPaths::from_env(|key| match key {
            "XDG_CONFIG_HOME" => Some(OsString::from("/tmp/xdg-config")),
            "HOME" => Some(OsString::from("/home/alice")),
            _ => None,
        });
        assert_eq!(xdg.system_dir, Path::new("/etc/foxycat"));
        assert_eq!(xdg.user_dir, Path::new("/tmp/xdg-config/foxycat"));

        let home = SettingsPaths::from_env(|key| match key {
            "HOME" => Some(OsString::from("/home/alice")),
            _ => None,
        });
        assert_eq!(home.user_dir, Path::new("/home/alice/.config/foxycat"));

        let relative_xdg = SettingsPaths::from_env(|key| match key {
            "XDG_CONFIG_HOME" => Some(OsString::from("relative")),
            "HOME" => Some(OsString::from("/home/alice")),
            _ => None,
        });
        assert_eq!(
            relative_xdg.user_dir,
            Path::new("relative/foxycat"),
            "matches foxycat-config user layer resolution"
        );
    }

    /// REQ: FR-SHELL-032 — dock pin/reorder persistence updates `[dock]`
    /// atomically, preserves unrelated keys/comments, and leaves the file
    /// unchanged on invalid input.
    #[test]
    fn save_dock_config_preserves_unrelated_document() {
        let dir = tempfile::tempdir().unwrap();
        let paths = SettingsPaths::for_test_root(dir.path());
        fs::create_dir_all(&paths.user_dir).unwrap();
        fs::write(
            paths.shell_user(),
            "# keep this comment\n[panel]\nposition = \"bottom\"\n\n[dock]\nenabled = false\ncustom = 1 # stay\n",
        )
        .unwrap();
        save_dock_config(
            &paths,
            &["app-b".to_owned(), "app-a".to_owned()],
            &["foxycat-files".to_owned()],
        )
        .unwrap();
        let saved = fs::read_to_string(paths.shell_user()).unwrap();
        assert!(saved.contains("# keep this comment"), "{saved}");
        assert!(saved.contains("position = \"bottom\""), "{saved}");
        assert!(saved.contains("enabled = false"), "{saved}");
        assert!(saved.contains("custom = 1 # stay"), "{saved}");

        save_dock_config(
            &paths,
            &["app-b".to_owned(), "app-a".to_owned()],
            &["foxycat-files".to_owned(), "app-b".to_owned()],
        )
        .unwrap();
        let saved = fs::read_to_string(paths.shell_user()).unwrap();
        assert!(saved.contains("pinned = [\"app-b\", \"app-a\"]"), "{saved}");
        assert!(
            saved.contains("order = [\"foxycat-files\", \"app-b\"]"),
            "{saved}"
        );

        let before = fs::read_to_string(paths.shell_user()).unwrap();
        let error = save_dock_config(
            &paths,
            &[" app-a ".to_owned()],
            &["foxycat-files".to_owned()],
        )
        .unwrap_err();
        assert!(
            error.contains("control") || error.contains("non-empty"),
            "{error}"
        );
        assert_eq!(fs::read_to_string(paths.shell_user()).unwrap(), before);
    }
}
