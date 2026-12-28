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
