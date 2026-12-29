//! Packaging and dependency contract tests (`SPEC-SHELL-001` FR-SHELL-012,
//! NFR-SHELL-001).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MANIFEST_DIR: &str = env!("CARGO_MANIFEST_DIR");

fn repo_path(relative: &str) -> PathBuf {
    Path::new(MANIFEST_DIR).join(relative)
}

/// REQ: NFR-SHELL-001 — no Qt/GTK dependency, shared crates pinned to exact
/// `foxycat-common` revisions, and the Makefile installs `foxycat-shell`.
#[test]
fn dependency_audit_and_install_target() {
    let manifest = fs::read_to_string(repo_path("Cargo.toml")).unwrap();
    let mut pinned = 0;
    let mut in_dependencies = false;
    for raw in manifest.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_dependencies = line == "[dependencies]";
            continue;
        }
        if !in_dependencies || line.is_empty() || line.starts_with('#') {
            continue;
        }
        let dependency = line.split('=').next().unwrap_or("").trim();
        let lower = dependency.to_ascii_lowercase();
        assert!(
            !lower.contains("gtk") && !lower.contains("qt"),
            "forbidden GUI toolkit dependency: {dependency}"
        );
        if dependency.starts_with("foxycat-") {
            pinned += 1;
            assert!(
                line.contains("git = \"https://github.com/FoxyCat-dev/foxycat-common\"")
                    && line.contains("rev = \""),
                "shared crate must be pinned to git rev: {line}"
            );
            assert!(
                !line.contains("branch =") && !line.contains("tag ="),
                "shared crate must not float on branch/tag: {line}"
            );
            let rev = line
                .split("rev = \"")
                .nth(1)
                .and_then(|rest| rest.split('"').next())
                .unwrap_or("");
            assert_eq!(rev.len(), 40);
            assert!(rev.chars().all(|ch| ch.is_ascii_hexdigit()));
        }
    }
    assert_eq!(pinned, 4);

    let pam_file = fs::read_to_string(repo_path("packaging/foxycat-lock.pam")).unwrap();
    assert!(pam_file.contains("auth"));
    assert!(pam_file.contains("account"));
    assert!(pam_file.contains("system-auth"));

    // REQ: FR-SHELL-021 — GSettings schema override defaulting CSD buttons
    // to minimize/maximize/close.
    let schema_override =
        fs::read_to_string(repo_path("packaging/90_foxycat.gschema.override")).unwrap();
    assert!(schema_override.contains("[org.gnome.desktop.wm.preferences]"));
    assert!(schema_override.contains("button-layout='icon:minimize,maximize,close'"));

    let makefile = fs::read_to_string(repo_path("Makefile")).unwrap();
    assert!(makefile.contains("target/release/foxycat-shell"));
    assert!(makefile.contains("$(BINDIR)/foxycat-shell"));
    assert!(makefile.contains("packaging/foxycat-lock.pam"));
    assert!(makefile.contains("$(PAM_DIR)/foxycat-lock"));
    assert!(makefile.contains("packaging/90_foxycat.gschema.override"));
    assert!(makefile.contains("$(GSETTINGS_SCHEMA_DIR)/90_foxycat.gschema.override"));
    let has_make = Command::new("make")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok();
    if has_make {
        let temp = tempfile::tempdir().unwrap();
        let files_output = Command::new("make")
            .arg("install-files")
            .arg(format!("DESTDIR={}", temp.path().display()))
            .arg("PREFIX=/usr")
            .current_dir(MANIFEST_DIR)
            .output()
            .unwrap();
        assert!(
            files_output.status.success(),
            "make install-files failed: {}",
            String::from_utf8_lossy(&files_output.stderr)
        );
        let installed_pam = temp.path().join("etc/pam.d/foxycat-lock");
        assert!(installed_pam.is_file());
        assert_eq!(fs::read_to_string(&installed_pam).unwrap(), pam_file);
        let installed_schema = temp
            .path()
            .join("usr/share/glib-2.0/schemas/90_foxycat.gschema.override");
        assert!(installed_schema.is_file());
        assert_eq!(
            fs::read_to_string(&installed_schema).unwrap(),
            schema_override
        );

        let dry_run = Command::new("make")
            .arg("-n")
            .arg("install-binary")
            .arg(format!("DESTDIR={}", temp.path().display()))
            .arg("PREFIX=/usr")
            .current_dir(MANIFEST_DIR)
            .output()
            .unwrap();
        assert!(dry_run.status.success());
        let commands = String::from_utf8_lossy(&dry_run.stdout);
        assert!(
            commands.contains("target/release/foxycat-shell")
                && commands.contains(&format!("{}/usr/bin/foxycat-shell", temp.path().display())),
            "unexpected install plan:\n{commands}"
        );
    }
}

/// REQ: FR-SHELL-021 — compile the schema override with the system desktop
/// schema in an isolated GSettings environment and verify the default button
/// layout while preserving explicit user values.
#[test]
fn gtk_button_layout_schema_default_and_user_precedence() {
    if Command::new("glib-compile-schemas")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_err()
    {
        eprintln!("skipping GSettings schema check: glib-compile-schemas unavailable");
        return;
    }
    if Command::new("gsettings")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_err()
    {
        eprintln!("skipping GSettings schema check: gsettings unavailable");
        return;
    }
    let system_schemas = std::env::var_os("GSETTINGS_SCHEMA_DIR")
        .map(PathBuf::from)
        .filter(|path| {
            path.join("org.gnome.desktop.wm.preferences.gschema.xml")
                .is_file()
        })
        .unwrap_or_else(|| Path::new("/usr/share/glib-2.0/schemas").to_path_buf());
    let base_schema = system_schemas.join("org.gnome.desktop.wm.preferences.gschema.xml");
    if !base_schema.is_file() {
        eprintln!(
            "skipping GSettings schema check: schema source not found at {}",
            base_schema.display()
        );
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let schemas = temp.path().join("schemas");
    fs::create_dir_all(&schemas).unwrap();
    for entry in fs::read_dir(&system_schemas).unwrap().flatten() {
        let path = entry.path();
        let is_schema = path
            .extension()
            .is_some_and(|ext| ext == "xml" || ext == "override");
        if is_schema && path.is_file() {
            let name = entry.file_name();
            if name != "90_foxycat.gschema.override" {
                fs::copy(&path, schemas.join(name)).unwrap();
            }
        }
    }
    let override_source =
        fs::read_to_string(repo_path("packaging/90_foxycat.gschema.override")).unwrap();
    fs::write(schemas.join("90_foxycat.gschema.override"), override_source).unwrap();

    let compile = Command::new("glib-compile-schemas")
        .arg(&schemas)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "glib-compile-schemas failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let config = temp.path().join("config");
    fs::create_dir_all(&config).unwrap();
    let get_layout = |backend: &str| {
        Command::new("gsettings")
            .args(["get", "org.gnome.desktop.wm.preferences", "button-layout"])
            .env("XDG_CONFIG_HOME", &config)
            .env("GSETTINGS_SCHEMA_DIR", &schemas)
            .env("GSETTINGS_BACKEND", backend)
            .output()
            .unwrap()
    };
    let default_output = get_layout("memory");
    assert!(
        default_output.status.success(),
        "gsettings get failed: {}",
        String::from_utf8_lossy(&default_output.stderr)
    );
    let default_text = String::from_utf8_lossy(&default_output.stdout);
    assert!(
        default_text.contains("icon:minimize,maximize,close"),
        "unexpected schema default button-layout: {default_text}"
    );

    // An explicit user value must win over the packaged schema default.
    let set_user = Command::new("gsettings")
        .args([
            "set",
            "org.gnome.desktop.wm.preferences",
            "button-layout",
            "'appmenu:close'",
        ])
        .env("XDG_CONFIG_HOME", &config)
        .env("GSETTINGS_SCHEMA_DIR", &schemas)
        .env("GSETTINGS_BACKEND", "keyfile")
        .output()
        .unwrap();
    assert!(
        set_user.status.success(),
        "gsettings set failed: {}",
        String::from_utf8_lossy(&set_user.stderr)
    );
    let user_output = get_layout("keyfile");
    assert!(
        user_output.status.success(),
        "gsettings get failed: {}",
        String::from_utf8_lossy(&user_output.stderr)
    );
    let user_text = String::from_utf8_lossy(&user_output.stdout);
    assert!(
        user_text.contains("appmenu:close"),
        "explicit user value did not take precedence: {user_text}"
    );
}
