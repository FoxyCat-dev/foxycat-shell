//! FoxyCat desktop shell (`SPEC-SHELL-001`).
//!
//! Current milestone: shell foundation with system/user `shell.toml`,
//! localization, compositor IPC client, XDG application discovery/launching,
//! single-instance D-Bus control, notifications daemon, session/power menu
//! with logind actions, ext-session-lock-v1 lock UI with PAM authentication,
//! and iced/`foxycat-ui` layer-shell background, panel, launcher, toast, and
//! menu UI. The settings window follows in a later milestone.

pub mod config;
pub mod control;
pub mod launcher;
pub mod locale;
pub mod logind;
pub mod notifications;
pub mod pam;
pub mod ui;
pub mod wm_ipc;
