//! Localizable shell string catalog and locale-aware clock/date text
//! (`SPEC-SHELL-001` FR-SHELL-016).
//!
//! Locale resolution follows `LC_ALL`, then `LC_MESSAGES`, then `LANG`;
//! values such as `ja_JP.UTF-8` normalize to `ja`, and `C`/`POSIX`/unsupported
//! values fall back to English. Notification/PAM/client text is displayed
//! verbatim and is not part of this catalog.

/// Supported shell locales.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locale {
    En,
    Ja,
}

/// User-visible shell strings for the foundation milestone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShellStrings {
    pub launcher_placeholder: &'static str,
    pub no_applications: &'static str,
    pub launch_failed: &'static str,
    pub applications: &'static str,
    pub workspaces: &'static str,
    pub session_lock: &'static str,
    pub session_logout: &'static str,
    pub session_restart: &'static str,
    pub session_shutdown: &'static str,
    pub session_suspend: &'static str,
    pub session_settings: &'static str,
    pub session_cancel: &'static str,
    pub session_confirm: &'static str,
    pub session_working: &'static str,
    pub session_error: &'static str,
    pub lock_pending: &'static str,
    pub settings_pending: &'static str,
    pub logout_confirm: &'static str,
    pub restart_confirm: &'static str,
    pub shutdown_confirm: &'static str,
    pub suspend_confirm: &'static str,
    pub lock_title: &'static str,
    pub lock_authenticating: &'static str,
    pub lock_unlock: &'static str,
    pub lock_continue: &'static str,
    pub lock_failed: &'static str,
    pub lock_retry_prefix: &'static str,
    pub lock_retry_suffix: &'static str,
    pub lock_denied: &'static str,
    pub lock_password_placeholder: &'static str,
    pub settings_title: &'static str,
    pub settings_app_name: &'static str,
    pub settings_section_shell: &'static str,
    pub settings_section_input: &'static str,
    pub settings_section_about: &'static str,
    pub settings_background_label: &'static str,
    pub settings_panel_position_label: &'static str,
    pub settings_panel_top: &'static str,
    pub settings_panel_bottom: &'static str,
    pub settings_keyboard_layout_label: &'static str,
    pub settings_keyboard_variant_label: &'static str,
    pub settings_keyboard_options_label: &'static str,
    pub settings_keybindings_heading: &'static str,
    pub settings_chord_hint: &'static str,
    pub settings_version_label: &'static str,
    pub settings_save: &'static str,
    pub settings_cancel: &'static str,
    pub settings_saved: &'static str,
    pub settings_save_failed: &'static str,
    pub settings_wm_reload_failed: &'static str,
    pub settings_error_panel_position: &'static str,
    pub settings_error_background_image: &'static str,
    pub settings_error_keyboard_layout: &'static str,
    pub settings_error_control_characters: &'static str,
    pub settings_error_chord_syntax: &'static str,
    pub settings_error_chord_duplicate: &'static str,
    pub keybinding_spawn_terminal: &'static str,
    pub keybinding_spawn_files: &'static str,
    pub keybinding_toggle_launcher: &'static str,
    pub keybinding_lock_session: &'static str,
    pub keybinding_cycle_next_window: &'static str,
    pub keybinding_cycle_prev_window: &'static str,
    pub keybinding_close_window: &'static str,
    pub keybinding_workspace_next: &'static str,
    pub keybinding_workspace_prev: &'static str,
    pub keybinding_move_window_to_next_workspace: &'static str,
    pub keybinding_move_window_to_prev_workspace: &'static str,
    pub keybinding_snap_left: &'static str,
    pub keybinding_snap_right: &'static str,
    pub keybinding_toggle_maximize: &'static str,
    pub keybinding_restore_or_minimize: &'static str,
    pub keybinding_volume_down: &'static str,
    pub keybinding_volume_up: &'static str,
    pub keybinding_volume_mute: &'static str,
    pub keybinding_brightness_down: &'static str,
    pub keybinding_brightness_up: &'static str,
    pub desktop_open_failed: &'static str,
    pub quick_wifi_title: &'static str,
    pub quick_bluetooth_title: &'static str,
    pub quick_volume_title: &'static str,
    pub status_wifi_unavailable: &'static str,
    pub status_bluetooth_unavailable: &'static str,
    pub status_audio_unavailable: &'static str,
    pub status_error: &'static str,
    pub wifi_on: &'static str,
    pub wifi_off: &'static str,
    pub wifi_turn_on: &'static str,
    pub wifi_turn_off: &'static str,
    pub wifi_connected: &'static str,
    pub wifi_disconnected: &'static str,
    pub wifi_scan: &'static str,
    pub wifi_networks: &'static str,
    pub wifi_no_networks: &'static str,
    pub wifi_secured: &'static str,
    pub wifi_open: &'static str,
    pub wifi_connected_badge: &'static str,
    pub wifi_disconnect: &'static str,
    pub wifi_connect: &'static str,
    pub wifi_cancel: &'static str,
    pub wifi_password_for: &'static str,
    pub wifi_password_placeholder: &'static str,
    pub wifi_unsupported: &'static str,
    pub bluetooth_on: &'static str,
    pub bluetooth_off: &'static str,
    pub bluetooth_turn_on: &'static str,
    pub bluetooth_turn_off: &'static str,
    pub bluetooth_scan: &'static str,
    pub bluetooth_stop_scan: &'static str,
    pub bluetooth_devices: &'static str,
    pub bluetooth_no_devices: &'static str,
    pub bluetooth_connected: &'static str,
    pub bluetooth_paired: &'static str,
    pub bluetooth_available: &'static str,
    pub bluetooth_disconnect: &'static str,
    pub bluetooth_connect: &'static str,
    pub bluetooth_pair: &'static str,
    pub bluetooth_pair_with: &'static str,
    pub bluetooth_confirm: &'static str,
    pub bluetooth_cancel: &'static str,
    pub bluetooth_passkey_prompt: &'static str,
    pub bluetooth_passkey_placeholder: &'static str,
    pub bluetooth_pin_prompt: &'static str,
    pub bluetooth_pin_placeholder: &'static str,
    pub bluetooth_passkey_label: &'static str,
    pub bluetooth_pin_label: &'static str,
    pub bluetooth_service_prompt: &'static str,
    pub volume_muted: &'static str,
    pub settings_background_placeholder: &'static str,
    pub settings_keyboard_layout_placeholder: &'static str,
    pub settings_keyboard_variant_placeholder: &'static str,
    pub settings_keyboard_options_placeholder: &'static str,
    pub settings_keybinding_placeholder: &'static str,
    pub dock_pin: &'static str,
    pub dock_unpin: &'static str,
    pub dock_open: &'static str,
    pub dock_windows: &'static str,
    pub dock_no_windows: &'static str,
    pub dock_untitled_window: &'static str,
    pub dock_update_failed: &'static str,
    pub dock_terminal_title: &'static str,
    pub dock_files_title: &'static str,
    pub dock_settings_title: &'static str,
    pub tray_menu_failed: &'static str,
    pub tray_menu_empty: &'static str,
}

const EN: ShellStrings = ShellStrings {
    launcher_placeholder: "Search applications\u{2026}",
    no_applications: "No matching applications",
    launch_failed: "Could not launch application",
    applications: "Applications",
    workspaces: "Workspaces",
    session_lock: "Lock",
    session_logout: "Log Out\u{2026}",
    session_restart: "Restart\u{2026}",
    session_shutdown: "Shut Down\u{2026}",
    session_suspend: "Suspend",
    session_settings: "Settings\u{2026}",
    session_cancel: "Cancel",
    session_confirm: "Confirm",
    session_working: "Requesting logind action\u{2026}",
    session_error: "Session action failed",
    lock_pending: "Lock screen is coming in a later milestone",
    settings_pending: "Settings window is coming in a later milestone",
    logout_confirm: "Log out of this session?",
    restart_confirm: "Restart this computer?",
    shutdown_confirm: "Shut down this computer?",
    suspend_confirm: "Suspend this computer?",
    lock_title: "Locked",
    lock_authenticating: "Authenticating\u{2026}",
    lock_unlock: "Unlock",
    lock_continue: "Continue",
    lock_failed: "Authentication failed",
    lock_retry_prefix: "Try again in ",
    lock_retry_suffix: "s",
    lock_denied: "Lock request was denied",
    lock_password_placeholder: "Enter password",
    settings_title: "Settings",
    settings_app_name: "FoxyCat",
    settings_section_shell: "Shell",
    settings_section_input: "Input & Keybindings",
    settings_section_about: "About",
    settings_background_label: "Background image path (empty for default)",
    settings_panel_position_label: "Panel position",
    settings_panel_top: "Top",
    settings_panel_bottom: "Bottom",
    settings_keyboard_layout_label: "Keyboard layout",
    settings_keyboard_variant_label: "Keyboard variant",
    settings_keyboard_options_label: "Keyboard options",
    settings_keybindings_heading: "Keybindings",
    settings_chord_hint: "Chord format: Super+Return, Ctrl+Alt+Key",
    settings_version_label: "FoxyCat version",
    settings_save: "Save",
    settings_cancel: "Cancel",
    settings_saved: "Settings saved",
    settings_save_failed: "Could not save settings",
    settings_wm_reload_failed: "Settings were saved, but reloading the window manager failed",
    settings_error_panel_position: "Panel position must be top or bottom",
    settings_error_background_image: "Background image must be an absolute, existing, readable file",
    settings_error_keyboard_layout: "Keyboard layout must not be empty",
    settings_error_control_characters: "Value contains unsupported control characters",
    settings_error_chord_syntax: "Invalid key chord syntax",
    settings_error_chord_duplicate: "Duplicate key chord",
    keybinding_spawn_terminal: "Open terminal",
    keybinding_spawn_files: "Open files",
    keybinding_toggle_launcher: "Toggle launcher",
    keybinding_lock_session: "Lock session",
    keybinding_cycle_next_window: "Next window",
    keybinding_cycle_prev_window: "Previous window",
    keybinding_close_window: "Close window",
    keybinding_workspace_next: "Next workspace",
    keybinding_workspace_prev: "Previous workspace",
    keybinding_move_window_to_next_workspace: "Move window to next workspace",
    keybinding_move_window_to_prev_workspace: "Move window to previous workspace",
    keybinding_snap_left: "Snap window left",
    keybinding_snap_right: "Snap window right",
    keybinding_toggle_maximize: "Toggle maximize",
    keybinding_restore_or_minimize: "Restore or minimize",
    keybinding_volume_down: "Volume down",
    keybinding_volume_up: "Volume up",
    keybinding_volume_mute: "Mute audio",
    keybinding_brightness_down: "Brightness down",
    keybinding_brightness_up: "Brightness up",
    desktop_open_failed: "Could not open desktop item",
    quick_wifi_title: "Wi-Fi",
    quick_bluetooth_title: "Bluetooth",
    quick_volume_title: "Volume",
    status_wifi_unavailable: "Wi-Fi is unavailable",
    status_bluetooth_unavailable: "Bluetooth is unavailable",
    status_audio_unavailable: "Audio is unavailable",
    status_error: "Operation failed",
    wifi_on: "Wi-Fi is on",
    wifi_off: "Wi-Fi is off",
    wifi_turn_on: "Turn on",
    wifi_turn_off: "Turn off",
    wifi_connected: "Connected",
    wifi_disconnected: "Not connected",
    wifi_scan: "Scan",
    wifi_networks: "Available networks",
    wifi_no_networks: "No networks found",
    wifi_secured: "Secured",
    wifi_open: "Open",
    wifi_connected_badge: "Connected",
    wifi_disconnect: "Disconnect",
    wifi_connect: "Connect",
    wifi_cancel: "Cancel",
    wifi_password_for: "Password for",
    wifi_password_placeholder: "Enter password",
    wifi_unsupported: "This network type is not supported",
    bluetooth_on: "Bluetooth is on",
    bluetooth_off: "Bluetooth is off",
    bluetooth_turn_on: "Turn on",
    bluetooth_turn_off: "Turn off",
    bluetooth_scan: "Scan",
    bluetooth_stop_scan: "Stop scan",
    bluetooth_devices: "Devices",
    bluetooth_no_devices: "No Bluetooth devices",
    bluetooth_connected: "Connected",
    bluetooth_paired: "Paired",
    bluetooth_available: "Available",
    bluetooth_disconnect: "Disconnect",
    bluetooth_connect: "Connect",
    bluetooth_pair: "Pair",
    bluetooth_pair_with: "Pair with",
    bluetooth_confirm: "Confirm",
    bluetooth_cancel: "Cancel",
    bluetooth_passkey_prompt: "Enter the passkey for",
    bluetooth_passkey_placeholder: "Passkey",
    bluetooth_pin_prompt: "Enter the PIN for",
    bluetooth_pin_placeholder: "PIN",
    bluetooth_passkey_label: "Passkey",
    bluetooth_pin_label: "PIN",
    bluetooth_service_prompt: "Authorize service for",
    volume_muted: "Muted",
    settings_background_placeholder: "Using default background",
    settings_keyboard_layout_placeholder: "us",
    settings_keyboard_variant_placeholder: "e.g. nodeadkeys",
    settings_keyboard_options_placeholder: "e.g. ctrl:nocaps",
    settings_keybinding_placeholder: "Disabled",
    dock_pin: "Pin to Dock",
    dock_unpin: "Remove from Dock",
    dock_open: "Open",
    dock_windows: "Windows",
    dock_no_windows: "No open windows",
    dock_untitled_window: "Untitled window",
    dock_update_failed: "Could not update Dock",
    dock_terminal_title: "Terminal",
    dock_files_title: "Files",
    dock_settings_title: "Settings",
    tray_menu_failed: "Could not open tray menu",
    tray_menu_empty: "No menu items",
};

const JA: ShellStrings = ShellStrings {
    launcher_placeholder: "アプリケーションを検索\u{2026}",
    no_applications: "一致するアプリケーションがありません",
    launch_failed: "アプリケーションを起動できませんでした",
    applications: "アプリケーション",
    workspaces: "ワークスペース",
    session_lock: "ロック",
    session_logout: "ログアウト\u{2026}",
    session_restart: "再起動\u{2026}",
    session_shutdown: "シャットダウン\u{2026}",
    session_suspend: "サスペンド",
    session_settings: "設定\u{2026}",
    session_cancel: "キャンセル",
    session_confirm: "確認",
    session_working: "logind に要求しています\u{2026}",
    session_error: "セッション操作に失敗しました",
    lock_pending: "ロック画面は今後のマイルストーンで追加予定です",
    settings_pending: "設定ウィンドウは今後のマイルストーンで追加予定です",
    logout_confirm: "このセッションからログアウトしますか？",
    restart_confirm: "このコンピューターを再起動しますか？",
    shutdown_confirm: "このコンピューターをシャットダウンしますか？",
    suspend_confirm: "このコンピューターをサスペンドしますか？",
    lock_title: "ロック中",
    lock_authenticating: "認証しています\u{2026}",
    lock_unlock: "ロック解除",
    lock_continue: "続ける",
    lock_failed: "認証に失敗しました",
    lock_retry_prefix: "あと ",
    lock_retry_suffix: " 秒",
    lock_denied: "ロック要求が拒否されました",
    lock_password_placeholder: "パスワードを入力",
    settings_title: "設定",
    settings_app_name: "FoxyCat",
    settings_section_shell: "シェル",
    settings_section_input: "入力とキーバインド",
    settings_section_about: "このアプリについて",
    settings_background_label: "背景画像のパス（空で既定の背景）",
    settings_panel_position_label: "パネルの位置",
    settings_panel_top: "上",
    settings_panel_bottom: "下",
    settings_keyboard_layout_label: "キーボードレイアウト",
    settings_keyboard_variant_label: "キーボードバリアント",
    settings_keyboard_options_label: "キーボードオプション",
    settings_keybindings_heading: "キーバインド",
    settings_chord_hint: "割り当て形式: Super+Return、Ctrl+Alt+Key",
    settings_version_label: "FoxyCat バージョン",
    settings_save: "保存",
    settings_cancel: "キャンセル",
    settings_saved: "設定を保存しました",
    settings_save_failed: "設定を保存できませんでした",
    settings_wm_reload_failed: "設定は保存されましたが、ウィンドウマネージャーの再読み込みに失敗しました",
    settings_error_panel_position: "パネルの位置は上または下で指定してください",
    settings_error_background_image: "背景画像は存在して読み取り可能な絶対パスを指定してください",
    settings_error_keyboard_layout: "キーボードレイアウトは空にできません",
    settings_error_control_characters: "使用できない制御文字が含まれています",
    settings_error_chord_syntax: "キー割り当ての構文が正しくありません",
    settings_error_chord_duplicate: "同じキー割り当てが重複しています",
    keybinding_spawn_terminal: "ターミナルを開く",
    keybinding_spawn_files: "ファイルを開く",
    keybinding_toggle_launcher: "ランチャーを切り替え",
    keybinding_lock_session: "セッションをロック",
    keybinding_cycle_next_window: "次のウィンドウ",
    keybinding_cycle_prev_window: "前のウィンドウ",
    keybinding_close_window: "ウィンドウを閉じる",
    keybinding_workspace_next: "次のワークスペース",
    keybinding_workspace_prev: "前のワークスペース",
    keybinding_move_window_to_next_workspace: "ウィンドウを次のワークスペースへ移動",
    keybinding_move_window_to_prev_workspace: "ウィンドウを前のワークスペースへ移動",
    keybinding_snap_left: "ウィンドウを左にスナップ",
    keybinding_snap_right: "ウィンドウを右にスナップ",
    keybinding_toggle_maximize: "最大化を切り替え",
    keybinding_restore_or_minimize: "元に戻す／最小化",
    keybinding_volume_down: "音量を下げる",
    keybinding_volume_up: "音量を上げる",
    keybinding_volume_mute: "ミュートを切り替え",
    keybinding_brightness_down: "画面の明るさを下げる",
    keybinding_brightness_up: "画面の明るさを上げる",
    desktop_open_failed: "デスクトップの項目を開けませんでした",
    quick_wifi_title: "Wi-Fi",
    quick_bluetooth_title: "Bluetooth",
    quick_volume_title: "音量",
    status_wifi_unavailable: "Wi-Fi を利用できません",
    status_bluetooth_unavailable: "Bluetooth を利用できません",
    status_audio_unavailable: "オーディオを利用できません",
    status_error: "操作に失敗しました",
    wifi_on: "Wi-Fi はオンです",
    wifi_off: "Wi-Fi はオフです",
    wifi_turn_on: "オンにする",
    wifi_turn_off: "オフにする",
    wifi_connected: "接続中",
    wifi_disconnected: "未接続",
    wifi_scan: "スキャン",
    wifi_networks: "利用可能なネットワーク",
    wifi_no_networks: "ネットワークが見つかりません",
    wifi_secured: "保護あり",
    wifi_open: "オープン",
    wifi_connected_badge: "接続済み",
    wifi_disconnect: "切断",
    wifi_connect: "接続",
    wifi_cancel: "キャンセル",
    wifi_password_for: "パスワード:",
    wifi_password_placeholder: "パスワードを入力",
    wifi_unsupported: "この種類のネットワークには対応していません",
    bluetooth_on: "Bluetooth はオンです",
    bluetooth_off: "Bluetooth はオフです",
    bluetooth_turn_on: "オンにする",
    bluetooth_turn_off: "オフにする",
    bluetooth_scan: "スキャン",
    bluetooth_stop_scan: "スキャン停止",
    bluetooth_devices: "デバイス",
    bluetooth_no_devices: "Bluetooth デバイスがありません",
    bluetooth_connected: "接続済み",
    bluetooth_paired: "ペアリング済み",
    bluetooth_available: "利用可能",
    bluetooth_disconnect: "切断",
    bluetooth_connect: "接続",
    bluetooth_pair: "ペアリング",
    bluetooth_pair_with: "ペアリング確認",
    bluetooth_confirm: "確認",
    bluetooth_cancel: "キャンセル",
    bluetooth_passkey_prompt: "パスキーを入力:",
    bluetooth_passkey_placeholder: "パスキー",
    bluetooth_pin_prompt: "PIN を入力:",
    bluetooth_pin_placeholder: "PIN",
    bluetooth_passkey_label: "パスキー",
    bluetooth_pin_label: "PIN",
    bluetooth_service_prompt: "サービスを許可:",
    volume_muted: "ミュート",
    settings_background_placeholder: "既定の背景を使用",
    settings_keyboard_layout_placeholder: "us",
    settings_keyboard_variant_placeholder: "例: nodeadkeys",
    settings_keyboard_options_placeholder: "例: ctrl:nocaps",
    settings_keybinding_placeholder: "無効",
    dock_pin: "Dock にピン留め",
    dock_unpin: "Dock から外す",
    dock_open: "開く",
    dock_windows: "ウィンドウ",
    dock_no_windows: "開いているウィンドウはありません",
    dock_untitled_window: "無題のウィンドウ",
    dock_update_failed: "Dock を更新できませんでした",
    dock_terminal_title: "ターミナル",
    dock_files_title: "ファイル",
    dock_settings_title: "設定",
    tray_menu_failed: "トレイメニューを開けませんでした",
    tray_menu_empty: "メニュー項目がありません",
};

impl ShellStrings {
    pub fn for_locale(locale: Locale) -> Self {
        match locale {
            Locale::En => EN,
            Locale::Ja => JA,
        }
    }
}

/// Normalizes a raw locale environment value to a supported catalog locale.
pub fn locale_from_env_value(value: &str) -> Locale {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Locale::En;
    }
    let language = trimmed
        .split(['.', '@'])
        .next()
        .unwrap_or("")
        .split(['_', '-'])
        .next()
        .unwrap_or("");
    if language.eq_ignore_ascii_case("ja") {
        Locale::Ja
    } else {
        Locale::En
    }
}

/// Resolves the effective locale from environment variables using the
/// FR-DM-018/FR-SHELL-016 precedence (`LC_ALL` > `LC_MESSAGES` > `LANG`).
pub fn resolve_locale(env: impl Fn(&str) -> Option<String>) -> Locale {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Some(value) = env(key)
            && !value.is_empty()
        {
            return locale_from_env_value(&value);
        }
    }
    Locale::En
}

/// Resolves the effective locale from the current process environment.
pub fn current_locale() -> Locale {
    resolve_locale(|key| std::env::var(key).ok())
}

/// Localized clock and date strings shown in the panel.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DateSnapshot {
    pub time: String,
    pub date: String,
}

/// Formats clock/date text for the effective locale from broken-down local
/// time components.
pub fn format_datetime_parts(
    year: i32,
    month: u32,
    day: u32,
    weekday: u32,
    hour: u32,
    minute: u32,
    locale: Locale,
) -> DateSnapshot {
    const EN_MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const EN_WEEKDAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const JA_WEEKDAYS: [&str; 7] = [
        "日曜日",
        "月曜日",
        "火曜日",
        "水曜日",
        "木曜日",
        "金曜日",
        "土曜日",
    ];
    let month_index = (month.saturating_sub(1) as usize).min(11);
    let weekday_index = (weekday as usize).min(6);
    let time = format!("{hour:02}:{minute:02}");
    let date = match locale {
        Locale::En => format!(
            "{}, {} {}, {}",
            EN_WEEKDAYS[weekday_index], EN_MONTHS[month_index], day, year
        ),
        Locale::Ja => format!(
            "{}年{}月{}日 {}",
            year, month, day, JA_WEEKDAYS[weekday_index]
        ),
    };
    DateSnapshot { time, date }
}

/// Reads the local wall clock and formats it for `locale`.
pub fn now_datetime(locale: Locale) -> DateSnapshot {
    let mut time = libc::time_t::default();
    // SAFETY: `time` is a valid out-pointer for libc::time.
    unsafe {
        libc::time(&mut time);
    }
    let mut tm = std::mem::MaybeUninit::<libc::tm>::zeroed();
    // SAFETY: `time` and `tm` are valid pointers; localtime_r is reentrant.
    let result = unsafe { libc::localtime_r(&time, tm.as_mut_ptr()) };
    if result.is_null() {
        return DateSnapshot::default();
    }
    // SAFETY: localtime_r returned a non-null pointer to initialized `tm`.
    let tm = unsafe { tm.assume_init() };
    format_datetime_parts(
        tm.tm_year + 1900,
        (tm.tm_mon + 1) as u32,
        tm.tm_mday as u32,
        tm.tm_wday as u32,
        tm.tm_hour as u32,
        tm.tm_min as u32,
        locale,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// REQ: FR-SHELL-016 — locale environment precedence and fallback.
    #[test]
    fn locale_environment_precedence() {
        let resolve = |pairs: &[(&str, &str)]| {
            let owned: Vec<(String, String)> = pairs
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect();
            resolve_locale(|key| {
                owned
                    .iter()
                    .find(|(name, _)| name == key)
                    .map(|(_, value)| value.clone())
            })
        };
        assert_eq!(
            resolve(&[
                ("LC_ALL", "ja_JP.UTF-8"),
                ("LC_MESSAGES", "en_US.UTF-8"),
                ("LANG", "C"),
            ]),
            Locale::Ja
        );
        assert_eq!(
            resolve(&[("LC_MESSAGES", "ja_JP.UTF-8"), ("LANG", "C")]),
            Locale::Ja
        );
        assert_eq!(resolve(&[("LANG", "ja_JP.UTF-8")]), Locale::Ja);
        assert_eq!(resolve(&[("LANG", "C")]), Locale::En);
        assert_eq!(resolve(&[("LANG", "POSIX")]), Locale::En);
        assert_eq!(resolve(&[("LANG", "fr_FR.UTF-8")]), Locale::En);
        assert_eq!(resolve(&[]), Locale::En);
        assert_eq!(locale_from_env_value("JA_jp.UTF-8@euro"), Locale::Ja);
    }

    /// REQ: FR-SHELL-016 — English and Japanese catalogs are complete and
    /// distinct.
    #[test]
    fn catalogs_cover_required_strings() {
        let en = ShellStrings::for_locale(Locale::En);
        let ja = ShellStrings::for_locale(Locale::Ja);
        for strings in [en, ja] {
            for value in [
                strings.launcher_placeholder,
                strings.no_applications,
                strings.launch_failed,
                strings.applications,
                strings.workspaces,
                strings.session_lock,
                strings.session_logout,
                strings.session_restart,
                strings.session_shutdown,
                strings.session_suspend,
                strings.session_settings,
                strings.session_cancel,
                strings.session_confirm,
                strings.session_working,
                strings.session_error,
                strings.lock_pending,
                strings.settings_pending,
                strings.logout_confirm,
                strings.restart_confirm,
                strings.shutdown_confirm,
                strings.suspend_confirm,
                strings.lock_title,
                strings.lock_authenticating,
                strings.lock_unlock,
                strings.lock_continue,
                strings.lock_failed,
                strings.lock_retry_prefix,
                strings.lock_retry_suffix,
                strings.lock_denied,
                strings.lock_password_placeholder,
                strings.settings_title,
                strings.settings_app_name,
                strings.settings_section_shell,
                strings.settings_section_input,
                strings.settings_section_about,
                strings.settings_background_label,
                strings.settings_panel_position_label,
                strings.settings_panel_top,
                strings.settings_panel_bottom,
                strings.settings_keyboard_layout_label,
                strings.settings_keyboard_variant_label,
                strings.settings_keyboard_options_label,
                strings.settings_keybindings_heading,
                strings.settings_chord_hint,
                strings.settings_version_label,
                strings.settings_save,
                strings.settings_cancel,
                strings.settings_saved,
                strings.settings_save_failed,
                strings.settings_wm_reload_failed,
                strings.settings_error_panel_position,
                strings.settings_error_background_image,
                strings.settings_error_keyboard_layout,
                strings.settings_error_control_characters,
                strings.settings_error_chord_syntax,
                strings.settings_error_chord_duplicate,
                strings.keybinding_spawn_terminal,
                strings.keybinding_spawn_files,
                strings.keybinding_toggle_launcher,
                strings.keybinding_lock_session,
                strings.keybinding_cycle_next_window,
                strings.keybinding_cycle_prev_window,
                strings.keybinding_close_window,
                strings.keybinding_workspace_next,
                strings.keybinding_workspace_prev,
                strings.keybinding_move_window_to_next_workspace,
                strings.keybinding_move_window_to_prev_workspace,
                strings.keybinding_snap_left,
                strings.keybinding_snap_right,
                strings.keybinding_toggle_maximize,
                strings.keybinding_restore_or_minimize,
                strings.keybinding_volume_down,
                strings.keybinding_volume_up,
                strings.keybinding_volume_mute,
                strings.keybinding_brightness_down,
                strings.keybinding_brightness_up,
                strings.desktop_open_failed,
                strings.quick_wifi_title,
                strings.quick_bluetooth_title,
                strings.quick_volume_title,
                strings.status_wifi_unavailable,
                strings.status_bluetooth_unavailable,
                strings.status_audio_unavailable,
                strings.status_error,
                strings.wifi_on,
                strings.wifi_off,
                strings.wifi_turn_on,
                strings.wifi_turn_off,
                strings.wifi_connected,
                strings.wifi_disconnected,
                strings.wifi_scan,
                strings.wifi_networks,
                strings.wifi_no_networks,
                strings.wifi_secured,
                strings.wifi_open,
                strings.wifi_connected_badge,
                strings.wifi_disconnect,
                strings.wifi_connect,
                strings.wifi_cancel,
                strings.wifi_password_for,
                strings.wifi_password_placeholder,
                strings.wifi_unsupported,
                strings.bluetooth_on,
                strings.bluetooth_off,
                strings.bluetooth_turn_on,
                strings.bluetooth_turn_off,
                strings.bluetooth_scan,
                strings.bluetooth_stop_scan,
                strings.bluetooth_devices,
                strings.bluetooth_no_devices,
                strings.bluetooth_connected,
                strings.bluetooth_paired,
                strings.bluetooth_available,
                strings.bluetooth_disconnect,
                strings.bluetooth_connect,
                strings.bluetooth_pair,
                strings.bluetooth_pair_with,
                strings.bluetooth_confirm,
                strings.bluetooth_cancel,
                strings.bluetooth_passkey_prompt,
                strings.bluetooth_passkey_placeholder,
                strings.bluetooth_pin_prompt,
                strings.bluetooth_pin_placeholder,
                strings.bluetooth_passkey_label,
                strings.bluetooth_pin_label,
                strings.bluetooth_service_prompt,
                strings.volume_muted,
                strings.settings_background_placeholder,
                strings.settings_keyboard_layout_placeholder,
                strings.settings_keyboard_variant_placeholder,
                strings.settings_keyboard_options_placeholder,
                strings.settings_keybinding_placeholder,
            ] {
                assert!(!value.is_empty());
            }
        }
        assert_ne!(en.launcher_placeholder, ja.launcher_placeholder);
        assert_ne!(en.no_applications, ja.no_applications);
        assert_ne!(en.launch_failed, ja.launch_failed);
        assert_ne!(en.session_logout, ja.session_logout);
        assert_ne!(en.shutdown_confirm, ja.shutdown_confirm);
        assert_ne!(en.lock_unlock, ja.lock_unlock);
        assert_ne!(en.lock_failed, ja.lock_failed);
        assert_ne!(en.settings_title, ja.settings_title);
        assert_ne!(en.settings_save, ja.settings_save);
        assert_ne!(en.settings_section_input, ja.settings_section_input);
    }

    /// REQ: FR-SHELL-016 — localized clock/date formatting.
    #[test]
    fn date_time_is_formatted_per_locale() {
        let en = format_datetime_parts(2026, 12, 28, 1, 9, 5, Locale::En);
        assert_eq!(en.time, "09:05");
        assert_eq!(en.date, "Monday, December 28, 2026");
        let ja = format_datetime_parts(2026, 12, 28, 1, 21, 30, Locale::Ja);
        assert_eq!(ja.time, "21:30");
        assert_eq!(ja.date, "2026年12月28日 月曜日");
        assert!(!now_datetime(Locale::En).time.is_empty());
    }
}
