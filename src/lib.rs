//! FoxyCat desktop shell (`SPEC-SHELL-001`).
//!
//! Current milestone: shell foundation with system/user `shell.toml`,
//! localization, compositor IPC client, XDG application discovery/launching,
//! single-instance D-Bus control, notifications daemon, session/power menu
//! with logind actions, ext-session-lock-v1 lock UI with PAM authentication,
//! and iced/`foxycat-ui` background, panel, launcher, toast, menu, lock, and
//! simple settings window UI.

pub mod audio;
pub mod bluetooth;
pub mod brightness;
pub mod config;
pub mod control;
pub mod desktop_icons;
pub mod launcher;
pub mod locale;
pub mod logind;
pub mod network;
pub mod notifications;
pub mod pam;
pub mod settings;
pub mod tray;
pub mod ui;
pub mod wm_ipc;
