//! `shell.toml` schema, defaults and validation (`SPEC-SHELL-001`
//! FR-SHELL-015, `SPEC-CFG-001`).
//!
//! Configuration loads through `foxycat-config`: built-in defaults, then
//! `/etc/foxycat/shell.toml`, then `$XDG_CONFIG_HOME/foxycat/shell.toml`.
//! Errors fall back to built-in defaults with diagnostics; a missing or
//! unreadable background image emits a warning and renders the default
//! FoxyCat background.

use std::path::{Path, PathBuf};

use foxycat_config::{
    Component, ConfigSchema, Constraint, LoadOptions, Loaded, load, load_and_log,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellConfig {
    pub background: BackgroundConfig,
    pub panel: PanelConfig,
    pub dock: DockConfig,
    pub desktop: DesktopConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BackgroundConfig {
    /// Optional absolute wallpaper image path.
    pub image: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelConfig {
    /// `"top"` (default) or `"bottom"`.
    pub position: String,
}

impl Default for PanelConfig {
    fn default() -> Self {
        Self {
            position: "top".to_owned(),
        }
    }
}

impl PanelConfig {
    pub fn is_bottom(&self) -> bool {
        self.position == "bottom"
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DockConfig {
    /// Auto-hiding bottom-edge dock enabled (default true).
    pub enabled: bool,
    /// Desktop file IDs appended after built-in dock entries.
    pub pinned: Vec<String>,
    /// Optional explicit dock entry order (built-in IDs and pinned desktop
    /// file IDs). Empty means built-ins in canonical order then `pinned`.
    pub order: Vec<String>,
}

impl Default for DockConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            pinned: Vec::new(),
            order: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopConfig {
    /// Show desktop directory entries on the primary output.
    pub show_icons: bool,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self { show_icons: true }
    }
}

impl ConfigSchema for ShellConfig {
    const COMPONENT: Component = Component::Shell;

    fn validate(&self) -> Vec<Constraint> {
        let mut issues = Vec::new();
        if self.panel.position != "top" && self.panel.position != "bottom" {
            issues.push(Constraint::error(
                "panel.position",
                "must be \"top\" or \"bottom\"",
            ));
        }
        for (field, entries) in [
            ("dock.pinned", &self.dock.pinned),
            ("dock.order", &self.dock.order),
        ] {
            for (index, entry_id) in entries.iter().enumerate() {
                if entry_id.trim().is_empty()
                    || entry_id != entry_id.trim()
                    || entry_id.chars().any(char::is_control)
                {
                    issues.push(Constraint::error(
                        format!("{field}[{index}]"),
                        "must be a non-empty desktop file ID without control characters",
                    ));
                }
            }
        }
        if let Some(image) = &self.background.image {
            if !image.is_absolute() {
                issues.push(Constraint::error(
                    "background.image",
                    "must be an absolute path",
                ));
            } else if image::image_dimensions(image).is_err() {
                issues.push(Constraint::warning(
                    "background.image",
                    "background image is missing, unreadable or not a supported image; using the default background",
                ));
            }
        }
        issues
    }
}

/// Loads `shell.toml` from system and user layers and logs diagnostics.
pub fn load_shell_config() -> ShellConfig {
    let options = LoadOptions::for_schema::<ShellConfig>();
    load_and_log(&options).config
}

/// Loads configuration without logging, for tests and explicit callers.
pub fn load_shell_config_from(options: &LoadOptions) -> Loaded<ShellConfig> {
    load::<ShellConfig>(options)
}

/// Loads `shell.toml` from explicit system and full user config directories
/// (e.g. `/etc/foxycat` and `~/.config/foxycat`) and logs diagnostics.
pub fn load_shell_config_from_dirs(system_dir: &Path, user_dir: &Path) -> Loaded<ShellConfig> {
    let options = LoadOptions::new(Component::Shell)
        .with_system_dir(system_dir)
        .with_user_config_dir(user_dir);
    load_and_log(&options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use foxycat_config::Severity;
    use std::fs;
    use std::path::Path;

    fn options(root: &Path) -> LoadOptions {
        LoadOptions::new(Component::Shell)
            .with_system_dir(root.join("etc"))
            .with_xdg_config_home(root.join("config"))
    }

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn write_png(path: &Path) {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[255, 138, 31, 255]).unwrap();
        }
        write(path, "");
        fs::write(path, bytes).unwrap();
    }

    /// REQ: FR-SHELL-015 — missing config yields top panel and default
    /// background with no diagnostics.
    #[test]
    fn defaults_are_stable() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = load_shell_config_from(&options(dir.path()));
        assert_eq!(loaded.config, ShellConfig::default());
        assert_eq!(loaded.config.panel.position, "top");
        assert!(!loaded.config.panel.is_bottom());
        assert_eq!(loaded.config.background.image, None);
        assert!(loaded.config.dock.enabled);
        assert!(loaded.config.dock.pinned.is_empty());
        assert!(loaded.config.dock.order.is_empty());
        assert!(loaded.config.desktop.show_icons);
        assert!(!loaded.has_errors());
        assert!(loaded.diagnostics.is_empty());
    }

    /// REQ: FR-SHELL-015 — system values merge with user overrides, bottom
    /// position and absolute background load, and unknown keys warn.
    #[test]
    fn layers_merge_and_valid_values_load() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let image = root.join("wall.png");
        write_png(&image);
        write(
            &root.join("etc/shell.toml"),
            &format!(
                "[background]\nimage = \"{}\"\n[panel]\nposition = \"bottom\"\n",
                image.display()
            ),
        );
        write(
            &root.join("config/foxycat/shell.toml"),
            "[panel]\nposition = \"top\"\nmystery = 1\n",
        );
        let loaded = load_shell_config_from(&options(root));
        assert!(!loaded.has_errors());
        assert_eq!(
            loaded.config.background.image.as_deref(),
            Some(image.as_path())
        );
        assert_eq!(loaded.config.panel.position, "top");
        assert_eq!(loaded.warnings().count(), 1);
    }

    /// REQ: FR-SHELL-015 — invalid panel positions and relative background
    /// paths are configuration errors that fall back to built-in defaults.
    #[test]
    fn rejects_invalid_values_and_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            &root.join("etc/shell.toml"),
            "[panel]\nposition = \"left\"\n",
        );
        let loaded = load_shell_config_from(&options(root));
        assert!(loaded.used_defaults);
        assert_eq!(loaded.config, ShellConfig::default());
        assert!(loaded.errors().any(|diagnostic| {
            diagnostic.severity == Severity::Error
                && diagnostic.key_path.as_deref() == Some("panel.position")
        }));

        fs::remove_file(root.join("etc/shell.toml")).unwrap();
        write(
            &root.join("etc/shell.toml"),
            "[background]\nimage = \"relative.png\"\n",
        );
        let loaded = load_shell_config_from(&options(root));
        assert!(loaded.used_defaults);
        assert_eq!(loaded.config.background.image, None);
        assert!(loaded.errors().any(|diagnostic| {
            diagnostic.severity == Severity::Error
                && diagnostic.key_path.as_deref() == Some("background.image")
        }));
    }

    /// REQ: FR-SHELL-015, FR-SHELL-022/023 — dock/desktop config keys load and
    /// invalid pinned entries fall back to defaults with a diagnostic.
    #[test]
    fn dock_and_desktop_config_validation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            &root.join("etc/shell.toml"),
            "[dock]\nenabled = false\npinned = [\"firefox.desktop\", \"foxycat-files.desktop\"]\n[desktop]\nshow_icons = false\n",
        );
        let loaded = load_shell_config_from(&options(root));
        assert!(!loaded.has_errors());
        assert!(!loaded.config.dock.enabled);
        assert_eq!(
            loaded.config.dock.pinned,
            vec![
                "firefox.desktop".to_owned(),
                "foxycat-files.desktop".to_owned()
            ]
        );
        assert!(!loaded.config.desktop.show_icons);

        fs::write(root.join("etc/shell.toml"), "[dock]\npinned = [\" \"]\n").unwrap();
        let loaded = load_shell_config_from(&options(root));
        assert!(loaded.has_errors());
        assert_eq!(loaded.config, ShellConfig::default());
        assert!(
            loaded
                .errors()
                .any(|diagnostic| { diagnostic.key_path.as_deref() == Some("dock.pinned[0]") })
        );

        fs::write(
            root.join("etc/shell.toml"),
            "[dock]\npinned = [\"firefox.desktop\"]\norder = [\"foxycat-files\", \" \"]\n",
        )
        .unwrap();
        let loaded = load_shell_config_from(&options(root));
        assert!(loaded.has_errors());
        assert!(
            loaded
                .errors()
                .any(|diagnostic| { diagnostic.key_path.as_deref() == Some("dock.order[1]") })
        );

        fs::write(
            root.join("etc/shell.toml"),
            "[dock]\npinned = [\"firefox.desktop\"]\norder = [\"foxycat-files\", \"firefox.desktop\", \"foxycat-terminal\"]\n",
        )
        .unwrap();
        let loaded = load_shell_config_from(&options(root));
        assert!(!loaded.has_errors());
        assert_eq!(
            loaded.config.dock.order,
            vec![
                "foxycat-files".to_owned(),
                "firefox.desktop".to_owned(),
                "foxycat-terminal".to_owned(),
            ]
        );
    }

    /// REQ: FR-SHELL-003, FR-SHELL-015 — a missing/invalid background file
    /// warns while keeping other valid config.
    #[test]
    fn missing_background_warns() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            &root.join("etc/shell.toml"),
            "[background]\nimage = \"/does/not/exist/wall.png\"\n[panel]\nposition = \"bottom\"\n",
        );
        let loaded = load_shell_config_from(&options(root));
        assert!(!loaded.has_errors());
        assert_eq!(loaded.config.panel.position, "bottom");
        assert_eq!(
            loaded.config.background.image.as_deref(),
            Some(Path::new("/does/not/exist/wall.png"))
        );
        assert!(loaded.warnings().any(|diagnostic| {
            diagnostic.key_path.as_deref() == Some("background.image")
                && diagnostic.severity == Severity::Warning
        }));
    }
}
