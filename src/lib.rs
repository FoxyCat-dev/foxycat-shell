//! FoxyCat desktop shell (`SPEC-SHELL-001`).
//!
//! Current milestone: shell foundation with system/user `shell.toml`,
//! localization, compositor IPC client, XDG application discovery/launching,
//! single-instance D-Bus control, notifications daemon, session/power menu
//! with logind actions, and iced/`foxycat-ui` layer-shell background, panel,
//! launcher, toast, and menu UI. Lock screen/PAM and the settings window
//! follow in later milestones.

pub mod config;
pub mod control;
pub mod launcher;
pub mod locale;
pub mod logind;
pub mod notifications;
pub mod ui;
pub mod wm_ipc;
