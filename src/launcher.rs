//! XDG application discovery, search ranking, icon lookup, and launching
//! (`SPEC-SHELL-001` FR-SHELL-007..009).
//!
//! Applications are discovered from `$XDG_DATA_HOME/applications` followed by
//! `$XDG_DATA_DIRS` entries (default `~/.local/share:/usr/local/share:/usr/share`),
//! deduplicated by desktop file ID (subdirectory path segments joined by `-`;
//! earlier directories win). Entries are filtered per the Desktop Entry spec
//! and launched without a shell (or through `foxycat-terminal -e` when
//! `Terminal=true`).

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::locale::Locale;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    pub desktop_id: String,
    pub name: String,
    pub comment: Option<String>,
    pub keywords: Vec<String>,
    pub exec: Vec<String>,
    pub icon: Option<String>,
    pub terminal: bool,
    pub path: Option<PathBuf>,
    pub startup_wm_class: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
}

impl Application {
    /// Matches this desktop entry against a WM `app_id`/X11 `WM_CLASS` using
    /// the desktop file ID, its stem, or `StartupWMClass` (case-insensitive).
    pub fn matches_window_app_id(&self, app_id: &str) -> bool {
        let app_id = app_id.trim();
        if app_id.is_empty() {
            return false;
        }
        let stem = self
            .desktop_id
            .strip_suffix(".desktop")
            .unwrap_or(&self.desktop_id);
        self.desktop_id.eq_ignore_ascii_case(app_id)
            || stem.eq_ignore_ascii_case(app_id)
            || self
                .startup_wm_class
                .as_deref()
                .is_some_and(|class| class.trim().eq_ignore_ascii_case(app_id))
    }

    /// Builds the command used to launch this application. `Terminal=true`
    /// entries run through `foxycat-terminal -e <command...>`.
    pub fn launch_spec(&self, terminal_program: &str) -> Option<LaunchSpec> {
        let first = self.exec.first()?;
        if self.terminal {
            let mut args = vec!["-e".to_owned()];
            args.extend(self.exec.iter().cloned());
            Some(LaunchSpec {
                program: terminal_program.to_owned(),
                args,
                cwd: self.path.clone(),
            })
        } else {
            Some(LaunchSpec {
                program: first.clone(),
                args: self.exec.iter().skip(1).cloned().collect(),
                cwd: self.path.clone(),
            })
        }
    }
}

/// Launches `app` as a detached child without shell interpolation. Returns
/// once the process has spawned; wait/reaping happens on a helper thread.
pub fn spawn_application(app: &Application) -> Result<(), String> {
    let spec = app
        .launch_spec("foxycat-terminal")
        .ok_or_else(|| "application has no executable command".to_owned())?;
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(cwd) = &spec.cwd {
        command.current_dir(cwd);
    }
    spawn_reaped(command, &spec.program)
}

/// Launches an arbitrary first-party program with direct argv (no shell) and
/// reaps it on a helper thread.
pub fn spawn_program(program: &str, args: &[&str]) -> Result<(), String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    spawn_reaped(command, program)
}

fn spawn_reaped(mut command: Command, program: &str) -> Result<(), String> {
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to launch {program}: {error}"))?;
    let _ = std::thread::Builder::new()
        .name("foxycat-shell-child-wait".to_owned())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

struct ParsedEntry {
    name: Option<String>,
    comment: Option<String>,
    keywords: Option<Vec<String>>,
    exec: Option<String>,
    try_exec: Option<String>,
    icon: Option<String>,
    terminal: bool,
    path: Option<PathBuf>,
    hidden: bool,
    no_display: bool,
    only_show_in: Vec<String>,
    not_show_in: Vec<String>,
    startup_wm_class: Option<String>,
}

/// Discovers valid `Type=Application` entries using the supplied environment
/// lookup and effective locale.
pub fn discover_applications(
    env: impl Fn(&str) -> Option<OsString>,
    locale: Locale,
) -> Vec<Application> {
    discover_applications_filtered(env, locale, false)
}

/// Discovers installed `Type=Application` entries including `NoDisplay=true`
/// entries that are hidden from the launcher but needed to resolve icons/names
/// for running windows and dock pins (still excluding `Hidden=true`).
pub fn discover_installed_applications(
    env: impl Fn(&str) -> Option<OsString>,
    locale: Locale,
) -> Vec<Application> {
    discover_applications_filtered(env, locale, true)
}

/// Discovers installed entries (including `NoDisplay=true`) using the process
/// environment.
pub fn discover_installed_applications_from_env(locale: Locale) -> Vec<Application> {
    discover_installed_applications(|key| std::env::var_os(key), locale)
}

fn discover_applications_filtered(
    env: impl Fn(&str) -> Option<OsString>,
    locale: Locale,
    include_no_display: bool,
) -> Vec<Application> {
    let mut app_dirs: Vec<OsString> = Vec::new();
    match env("XDG_DATA_HOME") {
        Some(value) if !value.is_empty() && Path::new(&value).is_absolute() => {
            app_dirs.push(Path::new(&value).join("applications").into_os_string());
        }
        _ => {
            if let Some(home) = env("HOME")
                && Path::new(&home).is_absolute()
                && !home.is_empty()
            {
                app_dirs.push(
                    Path::new(&home)
                        .join(".local/share/applications")
                        .into_os_string(),
                );
            }
        }
    }
    let data_dirs = env("XDG_DATA_DIRS")
        .map(|value| value.to_string_lossy().into_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    for entry in data_dirs.split(':') {
        if entry.is_empty() {
            continue;
        }
        let path = Path::new(entry);
        if path.is_absolute() {
            app_dirs.push(path.join("applications").into_os_string());
        }
    }

    let path_var = env("PATH")
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let current_desktops = current_desktops(env("XDG_CURRENT_DESKTOP"));

    let mut seen: HashSet<String> = HashSet::new();
    let mut applications: Vec<Application> = Vec::new();
    for app_dir in app_dirs {
        let root = Path::new(&app_dir);
        let mut files = Vec::new();
        collect_desktop_files(root, root, &mut files);
        files.sort_by(|a, b| a.0.cmp(&b.0));
        for (relative, path) in files {
            let Some(id) = desktop_id(&relative) else {
                continue;
            };
            if !seen.insert(id.clone()) {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                tracing::warn!(desktop_id = %id, "could not read application desktop file");
                continue;
            };
            let parsed = parse_entry(&text, locale);
            if parsed.hidden || (parsed.no_display && !include_no_display) {
                continue;
            }
            if parsed.only_show_in.iter().any(|name| !name.is_empty())
                && !parsed.only_show_in.iter().any(|name| {
                    current_desktops
                        .iter()
                        .any(|desk| desk.eq_ignore_ascii_case(name))
                })
            {
                continue;
            }
            if parsed.not_show_in.iter().any(|name| {
                current_desktops
                    .iter()
                    .any(|desk| desk.eq_ignore_ascii_case(name))
            }) {
                continue;
            }
            let Some(name) = parsed.name.filter(|name| !name.trim().is_empty()) else {
                continue;
            };
            let Some(exec_raw) = parsed.exec else {
                continue;
            };
            let exec = parse_exec(&exec_raw);
            if exec.is_empty() {
                continue;
            }
            if let Some(try_exec) = parsed.try_exec
                && !try_exec.is_empty()
                && !resolve_try_exec(&try_exec, &path_var)
            {
                continue;
            }
            applications.push(Application {
                desktop_id: id,
                name: name.trim().to_owned(),
                comment: parsed
                    .comment
                    .filter(|comment| !comment.trim().is_empty())
                    .map(|comment| comment.trim().to_owned()),
                keywords: parsed.keywords.unwrap_or_default(),
                exec,
                icon: parsed.icon.filter(|icon| !icon.trim().is_empty()),
                terminal: parsed.terminal,
                path: parsed.path,
                startup_wm_class: parsed.startup_wm_class,
            });
        }
    }
    sort_applications(&mut applications);
    applications
}

/// Parses one `.desktop` file as a desktop shortcut (used by desktop icons).
/// Hidden/non-Application entries and entries without a usable `Name`/`Exec`
/// are rejected; `NoDisplay` and `OnlyShowIn` restrictions are intentionally
/// ignored because the user explicitly placed the shortcut on the desktop.
pub fn load_desktop_application(
    path: &Path,
    desktop_id: String,
    locale: Locale,
) -> Option<Application> {
    let text = fs::read_to_string(path).ok()?;
    let parsed = parse_entry(&text, locale);
    if parsed.hidden {
        return None;
    }
    let name = parsed.name.filter(|name| !name.trim().is_empty())?;
    let exec_raw = parsed.exec?;
    let exec = parse_exec(&exec_raw);
    if exec.is_empty() {
        return None;
    }
    let path_var = std::env::var("PATH").unwrap_or_default();
    if let Some(try_exec) = parsed.try_exec
        && !try_exec.is_empty()
        && !resolve_try_exec(&try_exec, &path_var)
    {
        return None;
    }
    Some(Application {
        desktop_id,
        name: name.trim().to_owned(),
        comment: parsed
            .comment
            .filter(|comment| !comment.trim().is_empty())
            .map(|comment| comment.trim().to_owned()),
        keywords: parsed.keywords.unwrap_or_default(),
        exec,
        icon: parsed.icon.filter(|icon| !icon.trim().is_empty()),
        terminal: parsed.terminal,
        path: parsed.path,
        startup_wm_class: parsed.startup_wm_class,
    })
}

/// Discovers applications using the process environment.
pub fn discover_applications_from_env(locale: Locale) -> Vec<Application> {
    discover_applications(|key| std::env::var_os(key), locale)
}

fn sort_applications(applications: &mut [Application]) {
    applications.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.desktop_id.cmp(&b.desktop_id))
    });
}

fn collect_desktop_files(root: &Path, directory: &Path, out: &mut Vec<(PathBuf, PathBuf)>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name_text = name.to_string_lossy();
        if name_text.starts_with('.') {
            continue;
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        let path = entry.path();
        if file_type.is_dir() {
            collect_desktop_files(root, &path, out);
        } else if file_type.is_file() || file_type.is_symlink() {
            if !name_text.ends_with(".desktop") {
                continue;
            }
            if let Ok(relative) = path.strip_prefix(root) {
                let relative = relative
                    .components()
                    .map(|component| component.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                if path.is_file() {
                    out.push((PathBuf::from(relative), path));
                }
            }
        }
    }
}

fn desktop_id(relative_path: &Path) -> Option<String> {
    let text = relative_path.to_string_lossy();
    let stem = text.strip_suffix(".desktop")?;
    if stem.is_empty() {
        return None;
    }
    Some(stem.replace('/', "-"))
}

fn current_desktops(value: Option<OsString>) -> Vec<String> {
    let raw = value
        .map(|value| value.to_string_lossy().into_owned())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "FoxyCat".to_owned());
    raw.split(':')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_entry(text: &str, locale: Locale) -> ParsedEntry {
    let locale_key = match locale {
        Locale::En => "en",
        Locale::Ja => "ja",
    };
    let mut in_desktop = false;
    let mut entry = ParsedEntry {
        name: None,
        comment: None,
        keywords: None,
        exec: None,
        try_exec: None,
        icon: None,
        terminal: false,
        path: None,
        hidden: false,
        no_display: false,
        only_show_in: Vec::new(),
        not_show_in: Vec::new(),
        startup_wm_class: None,
    };
    let mut entry_type: Option<String> = None;
    let mut name_localized: Option<String> = None;
    let mut comment_localized: Option<String> = None;
    let mut keywords_localized: Option<Vec<String>> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "Type" => entry_type = Some(value.to_owned()),
            "Name" => entry.name = Some(unescape_desktop_string(value)),
            "Comment" => entry.comment = Some(unescape_desktop_string(value)),
            "Keywords" => entry.keywords = Some(parse_keywords(value)),
            "Exec" => entry.exec = Some(value.to_owned()),
            "TryExec" => entry.try_exec = Some(value.to_owned()),
            "Icon" => entry.icon = Some(unescape_desktop_string(value)),
            "Terminal" => entry.terminal = value.eq_ignore_ascii_case("true"),
            "Path" => {
                let path = unescape_desktop_string(value);
                if !path.is_empty() {
                    entry.path = Some(PathBuf::from(path));
                }
            }
            "Hidden" => entry.hidden = value.eq_ignore_ascii_case("true"),
            "NoDisplay" => entry.no_display = value.eq_ignore_ascii_case("true"),
            "OnlyShowIn" => entry.only_show_in = parse_list(value),
            "NotShowIn" => entry.not_show_in = parse_list(value),
            "StartupWMClass" => {
                let class = unescape_desktop_string(value);
                if !class.trim().is_empty() {
                    entry.startup_wm_class = Some(class.trim().to_owned());
                }
            }
            _ => {
                if let Some(localized_key) = key
                    .strip_prefix("Name[")
                    .and_then(|rest| rest.strip_suffix(']'))
                    && localized_key.eq_ignore_ascii_case(locale_key)
                {
                    name_localized = Some(unescape_desktop_string(value));
                }
                if let Some(localized_key) = key
                    .strip_prefix("Comment[")
                    .and_then(|rest| rest.strip_suffix(']'))
                    && localized_key.eq_ignore_ascii_case(locale_key)
                {
                    comment_localized = Some(unescape_desktop_string(value));
                }
                if let Some(localized_key) = key
                    .strip_prefix("Keywords[")
                    .and_then(|rest| rest.strip_suffix(']'))
                    && localized_key.eq_ignore_ascii_case(locale_key)
                {
                    keywords_localized = Some(parse_keywords(value));
                }
            }
        }
    }
    if entry_type.as_deref() != Some("Application") {
        entry.hidden = true;
    }
    if name_localized.is_some() {
        entry.name = name_localized;
    }
    if comment_localized.is_some() {
        entry.comment = comment_localized;
    }
    if keywords_localized.is_some() {
        entry.keywords = keywords_localized;
    }
    entry
}

fn parse_list(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_keywords(value: &str) -> Vec<String> {
    parse_list(value)
        .into_iter()
        .map(|keyword| unescape_desktop_string(&keyword))
        .filter(|keyword| !keyword.is_empty())
        .collect()
}

fn unescape_desktop_string(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            result.push(ch);
            continue;
        }
        match chars.next() {
            Some('s') => result.push(' '),
            Some('n') => result.push('\n'),
            Some('t') => result.push('\t'),
            Some('r') => result.push('\r'),
            Some('\\') => result.push('\\'),
            Some(other) => {
                result.push('\\');
                result.push(other);
            }
            None => result.push('\\'),
        }
    }
    result
}

fn resolve_try_exec(command: &str, path_var: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains('/') {
        return is_executable_file(Path::new(trimmed));
    }
    path_var.split(':').any(|dir| {
        if dir.is_empty() {
            return false;
        }
        is_executable_file(&Path::new(dir).join(trimmed))
    })
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Splits a desktop-entry `Exec` command respecting double-quote/backslash
/// rules and removes desktop field codes (`%%` expands to `%`).
pub fn parse_exec(exec: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut token_started = false;
    let mut in_quote = false;
    let mut chars = exec.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quote {
            match ch {
                '"' => in_quote = false,
                '\\' => {
                    if let Some(next) = chars.next() {
                        if matches!(next, '"' | '`' | '$' | '\\') {
                            current.push(next);
                        } else {
                            current.push('\\');
                            current.push(next);
                        }
                    }
                }
                _ => current.push(ch),
            }
        } else {
            match ch {
                c if c.is_whitespace() => {
                    if token_started {
                        push_exec_token(&mut tokens, &mut current);
                        token_started = false;
                    }
                }
                '"' => {
                    in_quote = true;
                    token_started = true;
                }
                '\\' => {
                    token_started = true;
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                _ => {
                    token_started = true;
                    current.push(ch);
                }
            }
        }
    }
    if token_started {
        push_exec_token(&mut tokens, &mut current);
    }
    tokens
}

fn push_exec_token(tokens: &mut Vec<String>, raw: &mut String) {
    let mut expanded = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            expanded.push(ch);
            continue;
        }
        match chars.next() {
            Some('%') => expanded.push('%'),
            Some(code) if is_desktop_field_code(code) => {}
            Some(other) => {
                expanded.push('%');
                expanded.push(other);
            }
            None => expanded.push('%'),
        }
    }
    raw.clear();
    if !expanded.is_empty() {
        tokens.push(expanded);
    }
}

fn is_desktop_field_code(code: char) -> bool {
    matches!(
        code,
        'f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm' | 'i' | 'c' | 'k'
    )
}

/// Ranks applications for `query`. Empty queries return all apps in
/// alphabetical discovery order; otherwise rank is prefix of name, word
/// prefix, substring of name, then keyword match, with alphabetical name and
/// desktop ID tie-breaks.
pub fn search_applications(applications: &[Application], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        let mut all: Vec<usize> = (0..applications.len()).collect();
        all.sort_by(|index_a, index_b| {
            let a = &applications[*index_a];
            let b = &applications[*index_b];
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.desktop_id.cmp(&b.desktop_id))
        });
        return all;
    }
    let mut ranked: Vec<(u8, usize)> = applications
        .iter()
        .enumerate()
        .filter_map(|(index, app)| {
            let name = app.name.to_lowercase();
            let words: Vec<&str> = name
                .split(|ch: char| !ch.is_alphanumeric())
                .filter(|word| !word.is_empty())
                .collect();
            let rank = if name.starts_with(&query) {
                0
            } else if words.iter().any(|word| word.starts_with(&query)) {
                1
            } else if name.contains(&query) {
                2
            } else if app
                .keywords
                .iter()
                .any(|keyword| keyword.to_lowercase().contains(&query))
            {
                3
            } else {
                return None;
            };
            Some((rank, index))
        })
        .collect();
    ranked.sort_by(|(rank_a, index_a), (rank_b, index_b)| {
        let a = &applications[*index_a];
        let b = &applications[*index_b];
        rank_a
            .cmp(rank_b)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.desktop_id.cmp(&b.desktop_id))
    });
    ranked.into_iter().map(|(_, index)| index).collect()
}

/// Resolves a Freedesktop icon name to an existing raster icon file under the
/// XDG icon directories, preferring hicolor PNG sizes. SVG icons are ignored
/// because the bundled symbolic fallback covers those cases.
pub fn resolve_icon_path(
    icon: Option<&str>,
    env: impl Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    let icon = icon?.trim();
    if icon.is_empty() || icon.contains("..") {
        return None;
    }
    let direct = Path::new(icon);
    if direct.is_absolute() {
        return direct.is_file().then(|| direct.to_path_buf());
    }
    let file_names: Vec<String> = if icon.contains('.') {
        vec![icon.to_owned()]
    } else {
        ["png", "jpg", "jpeg", "webp"]
            .iter()
            .map(|ext| format!("{icon}.{ext}"))
            .collect()
    };

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(data_home) = env("XDG_DATA_HOME") {
        let path = Path::new(&data_home);
        if path.is_absolute() && !data_home.is_empty() {
            roots.push(path.join("icons"));
        }
    } else if let Some(home) = env("HOME") {
        let path = Path::new(&home);
        if path.is_absolute() && !home.is_empty() {
            roots.push(path.join(".local/share/icons"));
        }
    }
    if let Some(home) = env("HOME") {
        let path = Path::new(&home);
        if path.is_absolute() && !home.is_empty() {
            roots.push(path.join(".icons"));
        }
    }
    let data_dirs = env("XDG_DATA_DIRS")
        .map(|value| value.to_string_lossy().into_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    for entry in data_dirs.split(':') {
        if entry.is_empty() {
            continue;
        }
        let path = Path::new(entry);
        if path.is_absolute() {
            roots.push(path.join("icons"));
        }
    }

    let sizes = ["48x48", "64x64", "32x32", "24x24", "128x128", "256x256"];
    let categories = ["apps", "applications"];
    for root in &roots {
        for size in sizes {
            for category in categories {
                let directory = root.join("hicolor").join(size).join(category);
                for file_name in &file_names {
                    let candidate = directory.join(file_name);
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
    }
    for root in &roots {
        for file_name in &file_names {
            let candidate = root.join(file_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for entry in data_dirs.split(':') {
        if entry.is_empty() {
            continue;
        }
        for file_name in &file_names {
            let candidate = Path::new(entry).join("pixmaps").join(file_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Resolves an icon using the process environment.
pub fn resolve_icon_path_from_env(icon: Option<&str>) -> Option<PathBuf> {
    resolve_icon_path(icon, |key| std::env::var_os(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn env_from<'a>(pairs: &'a [(&'a str, String)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| OsString::from(value))
        }
    }

    fn make_app(
        id: &str,
        name: &str,
        keywords: &[&str],
        exec: &[&str],
        terminal: bool,
        path: Option<&str>,
    ) -> Application {
        Application {
            desktop_id: id.to_owned(),
            name: name.to_owned(),
            comment: None,
            keywords: keywords.iter().map(|value| (*value).to_owned()).collect(),
            exec: exec.iter().map(|value| (*value).to_owned()).collect(),
            icon: None,
            terminal,
            path: path.map(PathBuf::from),
            startup_wm_class: None,
        }
    }

    /// REQ: FR-SHELL-007 — discovery follows XDG order, subdirectory desktop
    /// IDs, first-wins shadowing, filtering and localization.
    #[test]
    fn discovers_filters_localizes_and_shadows_applications() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "home/applications/org.example.Terminal.desktop",
            "[Desktop Entry]\nType=Application\nName=Terminal\nName[ja]=端末\nComment=Run commands\nKeywords=shell;console;\nKeywords[ja]=シェル;\nExec=foxycat-terminal %U --title \"My Shell\"\nIcon=org.example.Terminal\nTerminal=false\n",
        );
        write(
            root,
            "home/applications/sub/tool.desktop",
            "[Desktop Entry]\nType=Application\nName=Sub Tool\nExec=tool --go\nPath=/tmp\nTerminal=true\n",
        );
        write(
            root,
            "sys/applications/org.example.Terminal.desktop",
            "[Desktop Entry]\nType=Application\nName=Shadowed\nExec=shadow\n",
        );
        write(
            root,
            "sys/applications/hidden.desktop",
            "[Desktop Entry]\nType=Application\nName=Hidden\nExec=hidden\nHidden=true\n",
        );
        write(
            root,
            "sys/applications/nodisplay.desktop",
            "[Desktop Entry]\nType=Application\nName=NoDisplay\nExec=no\nNoDisplay=true\n",
        );
        write(
            root,
            "sys/applications/link.desktop",
            "[Desktop Entry]\nType=Link\nName=Link\nExec=link\n",
        );
        write(
            root,
            "sys/applications/onlykde.desktop",
            "[Desktop Entry]\nType=Application\nName=Only KDE\nExec=onlykde\nOnlyShowIn=KDE;\n",
        );
        write(
            root,
            "sys/applications/notfoxy.desktop",
            "[Desktop Entry]\nType=Application\nName=Not Foxy\nExec=notfoxy\nNotShowIn=FoxyCat;\n",
        );
        write(
            root,
            "sys/applications/onlyfoxy.desktop",
            "[Desktop Entry]\nType=Application\nName=Only Foxy\nExec=onlyfoxy %f\nOnlyShowIn=FoxyCat;\n",
        );
        write(
            root,
            "sys/applications/notryexec.desktop",
            "[Desktop Entry]\nType=Application\nName=No TryExec\nExec=x\nTryExec=/no/such/binary\n",
        );
        write(root, "sys/applications/notes.txt", "ignored");

        let pairs = [
            ("HOME", root.join("no-home").display().to_string()),
            ("XDG_DATA_HOME", root.join("home").display().to_string()),
            ("XDG_DATA_DIRS", root.join("sys").display().to_string()),
            ("PATH", "/usr/bin".to_owned()),
            ("XDG_CURRENT_DESKTOP", "FoxyCat".to_owned()),
        ];
        let apps = discover_applications(env_from(&pairs), Locale::En);
        let ids: Vec<&str> = apps.iter().map(|app| app.desktop_id.as_str()).collect();
        assert_eq!(ids, vec!["onlyfoxy", "sub-tool", "org.example.Terminal"]);
        let only = &apps[0];
        assert_eq!(only.exec, vec!["onlyfoxy"]);
        let sub = &apps[1];
        assert_eq!(sub.name, "Sub Tool");
        assert_eq!(sub.path.as_deref(), Some(Path::new("/tmp")));
        assert!(sub.terminal);
        assert_eq!(sub.exec, vec!["tool", "--go"]);
        let terminal = &apps[2];
        assert_eq!(terminal.name, "Terminal");
        assert_eq!(terminal.comment.as_deref(), Some("Run commands"));
        assert_eq!(terminal.keywords, vec!["shell", "console"]);
        assert_eq!(
            terminal.exec,
            vec!["foxycat-terminal", "--title", "My Shell"]
        );
        assert_eq!(terminal.icon.as_deref(), Some("org.example.Terminal"));

        let ja_pairs: Vec<(&str, String)> = pairs
            .iter()
            .map(|(key, value)| (*key, value.clone()))
            .collect();
        let ja_apps = discover_applications(env_from(&ja_pairs), Locale::Ja);
        let ja_terminal = ja_apps
            .iter()
            .find(|app| app.desktop_id == "org.example.Terminal")
            .unwrap();
        assert_eq!(ja_terminal.name, "端末");
        assert_eq!(ja_terminal.keywords, vec!["シェル"]);
    }

    /// REQ: FR-SHELL-007 — an explicit hidden user desktop file shadows a
    /// valid system file with the same ID.
    #[test]
    fn hidden_user_entry_shadows_system_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "home/applications/dup.desktop",
            "[Desktop Entry]\nType=Application\nName=Hidden User\nExec=x\nHidden=true\n",
        );
        write(
            root,
            "sys/applications/dup.desktop",
            "[Desktop Entry]\nType=Application\nName=System Copy\nExec=y\n",
        );
        let pairs = [
            ("XDG_DATA_HOME", root.join("home").display().to_string()),
            ("XDG_DATA_DIRS", root.join("sys").display().to_string()),
            ("PATH", "/usr/bin".to_owned()),
        ];
        let apps = discover_applications(env_from(&pairs), Locale::En);
        assert!(apps.is_empty());
    }

    /// REQ: FR-SHELL-008 — search ranking orders prefix, word-prefix,
    /// substring and keyword matches with alphabetical/id tie-breaks.
    #[test]
    fn search_ranking_is_deterministic() {
        let apps = vec![
            make_app("a", "Web Browser", &[], &["a"], false, None),
            make_app("b", "Terminal", &["web"], &["b"], false, None),
            make_app("c", "Notes Web", &[], &["c"], false, None),
            make_app("d", "Webcam", &[], &["d"], false, None),
            make_app("e", "Web", &[], &["e"], false, None),
            make_app("f", "Web", &[], &["f"], false, None),
        ];
        let result = search_applications(&apps, "web");
        let names: Vec<&str> = result
            .iter()
            .map(|index| apps[*index].name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "Web",
                "Web",
                "Web Browser",
                "Webcam",
                "Notes Web",
                "Terminal"
            ]
        );
        let ids: Vec<&str> = result
            .iter()
            .map(|index| apps[*index].desktop_id.as_str())
            .collect();
        assert_eq!(ids, vec!["e", "f", "a", "d", "c", "b"]);
        assert_eq!(search_applications(&apps, ""), vec![2, 1, 4, 5, 0, 3]);
        assert_eq!(search_applications(&apps, "WebCa"), vec![3]);
        assert!(search_applications(&apps, "zzz").is_empty());
        assert!(search_applications(&apps, "   ").len() == apps.len());
    }

    /// REQ: FR-SHELL-009 — Exec parsing/field codes and launch specs cover
    /// quoting, Path and Terminal=true via foxycat-terminal -e.
    #[test]
    fn exec_parsing_and_launch_specs() {
        assert_eq!(
            parse_exec(
                "app --title \"Hello World\" \"a b\" %f %F %u %U %d %D %n %N %v %m %i %c %k 100%%"
            ),
            vec!["app", "--title", "Hello World", "a b", "100%"]
        );
        assert_eq!(parse_exec("%F %U"), Vec::<String>::new());
        let mut desktop = make_app("term", "Terminal", &[], &[], true, Some("/tmp"));
        desktop.exec = parse_exec("foxycat-terminal --title \"My Shell\" %U");
        let spec = desktop.launch_spec("foxycat-terminal").unwrap();
        assert_eq!(spec.program, "foxycat-terminal");
        assert_eq!(
            spec.args,
            vec!["-e", "foxycat-terminal", "--title", "My Shell"]
        );
        assert_eq!(spec.cwd.as_deref(), Some(Path::new("/tmp")));

        let normal = make_app(
            "notes",
            "Notes",
            &[],
            &["app", "--open", "a b"],
            false,
            None,
        );
        let spec = normal.launch_spec("foxycat-terminal").unwrap();
        assert_eq!(spec.program, "app");
        assert_eq!(spec.args, vec!["--open", "a b"]);
    }

    /// REQ: FR-SHELL-009 — spawning uses direct argv/Path and reports launch
    /// failures without crashing.
    #[test]
    fn spawn_application_runs_directly_and_reports_failure() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let script = root.join("fake-app");
        let output = root.join("args.txt");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\npwd >> {}\n",
                output.display(),
                output.display()
            ),
        )
        .unwrap();
        let mut perms = fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).unwrap();
        let app = make_app(
            "fake",
            "Fake",
            &[],
            &[script.to_str().unwrap(), "--arg", "two words"],
            false,
            Some(root.to_str().unwrap()),
        );
        spawn_application(&app).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !output.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let text = fs::read_to_string(&output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "--arg");
        assert_eq!(lines[1], "two words");
        assert_eq!(lines[2], root.to_str().unwrap());

        let missing = make_app(
            "missing",
            "Missing",
            &[],
            &["/no/such/app-binary"],
            false,
            None,
        );
        assert!(spawn_application(&missing).is_err());
    }

    /// REQ: FR-SHELL-008 — icon lookup resolves hicolor PNGs, absolute paths,
    /// and returns None for unknown icons so callers use the bundled fallback.
    #[test]
    fn icon_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let icon_dir = root.join("home/icons/hicolor/48x48/apps");
        fs::create_dir_all(&icon_dir).unwrap();
        let icon = icon_dir.join("demo.png");
        fs::write(&icon, b"fake").unwrap();
        let pairs = [
            ("XDG_DATA_HOME", root.join("home").display().to_string()),
            ("XDG_DATA_DIRS", root.join("sys").display().to_string()),
        ];
        assert_eq!(
            resolve_icon_path(Some("demo"), env_from(&pairs)),
            Some(icon.clone())
        );
        assert_eq!(
            resolve_icon_path(Some(icon.to_str().unwrap()), env_from(&pairs)),
            Some(icon)
        );
        assert_eq!(resolve_icon_path(Some("missing"), env_from(&pairs)), None);
        assert_eq!(resolve_icon_path(None, env_from(&pairs)), None);
    }

    /// REQ: FR-SHELL-029 — installed-entry discovery includes `NoDisplay=true`
    /// entries for running-window/dock metadata and parses `StartupWMClass`
    /// for app-id matching (Discord/Unity Hub style).
    #[test]
    fn installed_catalog_keeps_no_display_and_reads_startup_wm_class() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "home/applications/com.discord.libdiscord.desktop",
            "[Desktop Entry]\nType=Application\nName=Discord\nExec=discord\nNoDisplay=true\nStartupWMClass=com.discord.libdiscord\n",
        );
        write(
            root,
            "home/applications/unityhub.desktop",
            "[Desktop Entry]\nType=Application\nName=Unity Hub\nExec=unityhub\nStartupWMClass=UnityHubWM\n",
        );
        let pairs = [
            ("HOME", root.join("no-home").display().to_string()),
            ("XDG_DATA_HOME", root.join("home").display().to_string()),
            ("XDG_DATA_DIRS", root.join("sys").display().to_string()),
            ("PATH", "/usr/bin".to_owned()),
            ("XDG_CURRENT_DESKTOP", "FoxyCat".to_owned()),
        ];
        let visible = discover_applications(env_from(&pairs), Locale::En);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].desktop_id, "unityhub");
        assert_eq!(visible[0].startup_wm_class.as_deref(), Some("UnityHubWM"));
        assert!(visible[0].matches_window_app_id("UnityHubWM"));
        assert!(visible[0].matches_window_app_id("unityhub"));

        let installed = discover_installed_applications(env_from(&pairs), Locale::En);
        assert_eq!(installed.len(), 2);
        let discord = installed
            .iter()
            .find(|app| app.desktop_id == "com.discord.libdiscord")
            .expect("NoDisplay entry available for running metadata");
        assert_eq!(discord.name, "Discord");
        assert!(discord.matches_window_app_id("com.discord.libdiscord"));
    }
}
