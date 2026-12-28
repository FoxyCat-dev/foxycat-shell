//! FoxyCat desktop shell (`SPEC-SHELL-001`).
//!
//! Current milestone: shell foundation with system/user `shell.toml`,
//! localization, compositor IPC client, XDG application discovery/launching,
//! single-instance D-Bus control, and iced/`foxycat-ui` layer-shell background,
//! panel, and launcher UI. Notifications, lock screen, session/power actions,
//! and the settings window follow in later milestones.

pub mod config;
pub mod control;
pub mod launcher;
pub mod locale;
pub mod ui;
pub mod wm_ipc;
