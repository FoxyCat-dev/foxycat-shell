# foxycat-shell

FoxyCat desktop shell implementing `SPEC-SHELL-001`, built with iced via `foxycat-ui`, FoxyCat theme tokens/icons, and permissive dependencies (no Qt/GTK).

## Current status

Current milestone: **shell foundation, background, panel, launcher, and single-instance control** (`FR-SHELL-001..009`, partial `FR-SHELL-014/015/016`).

Implemented:

- **Configuration and localization (`FR-SHELL-015/016`):** `shell.toml` loads through `foxycat-config` (`/etc/foxycat/shell.toml` then `$XDG_CONFIG_HOME/foxycat/shell.toml`) with `[background] image` (absolute path, default background fallback on missing/invalid files) and `[panel] position` (`top`/`bottom`). English/Japanese catalogs and locale resolution (`LC_ALL` > `LC_MESSAGES` > `LANG`) with locale-formatted clock/date text. Clock updates only emit when the displayed text changes.
- **Compositor IPC (`FR-SHELL-002/004`):** background worker performs the `foxycat-ipc` handshake as client `foxycat-shell`, loads the initial snapshot, applies workspace/output/toplevel/focus events to `ShellState`, sends `activate_workspace`/`focus_toplevel`/`close_toplevel` commands, reports connection loss, and reconnects with exponential backoff while the UI stays responsive. Workspaces are sorted numerically by name.
- **Background and panel UI (`FR-SHELL-003/004/005/017`):** iced + `foxycat-ui` layer-shell daemon renders the configured/default wallpaper cover-cropped on a background layer surface per output and a panel layer surface (top or bottom edge, exclusive zone equal to panel height, keyboard interactivity none) on every output. Panels show the launcher button, clickable sorted workspace chips (active highlighted), focused toplevel title (truncated), and locale-formatted clock/date; panel layout follows output hotplug. A session/power button is present; the menu itself is deferred to the next milestone.
- **Application discovery and launching (`FR-SHELL-007/008/009`):** discovers `Type=Application` `.desktop` files from `$XDG_DATA_HOME/applications` then `$XDG_DATA_DIRS` entries, deduplicates by desktop file ID (`sub/foo.desktop` → `sub-foo`), applies `Hidden`, `NoDisplay`, `TryExec`, `OnlyShowIn`/`NotShowIn` (`XDG_CURRENT_DESKTOP`), localized `Name`/`Comment`/`Keywords`, deterministic search ranking (prefix, word-prefix, substring, keyword), and Freedesktop hicolor icon lookup with bundled icon fallback. Launches direct argv (no shell) honoring `Path=`; `Terminal=true` uses `foxycat-terminal -e <command...>`; spawn failures stay visible in the launcher and resolve child reaping on a helper thread.
- **Launcher UI (`FR-SHELL-006/008/017`):** centered search overlay on the primary output (overlay layer, exclusive keyboard focus) opened/closed by the panel button or `foxycat-shell --toggle-launcher`; filtered list with keyboard Up/Down/Enter/Escape, click-to-launch, outside click close, loading of session/user-independent app catalog, localized placeholder/error/empty states, and icon rows. Launching closes the launcher on success.
- **Single-instance control (`FR-SHELL-014`, partial `FR-SHELL-011`):** the primary shell exclusively owns `org.foxycat.Shell1` at `/org/foxycat/Shell1` with `ToggleLauncher()` and `Lock()`. `foxycat-shell --toggle-launcher` accurately targets the running instance; `--lock` delivers the Lock method (actual lock UI follows in a later milestone). A second primary instance fails with a diagnostic instead of duplicating panels; helper invocations exit non-zero with a diagnostic when no instance is reachable.
- **Packaging/tests (`NFR-SHELL-001`):** pinned `foxycat-common` git revision dependencies, `Makefile` (`build`/`test`/`install`/`uninstall` to `/usr/bin/foxycat-shell`), CI, unit tests, private-bus control/CLI integration tests, and private compositor IPC client tests.

Not yet in this milestone:

- `org.freedesktop.Notifications` daemon and transient toasts (`FR-SHELL-010`).
- `ext-session-lock-v1` lock UI and PAM authentication (`FR-SHELL-011/012`), session/power menu actions and logind calls (`FR-SHELL-013`), and the settings window (`FR-SHELL-018..020`).
- Reference Hardware B PSS measurement and physical-seat manual UI checks.

## Configuration

```toml
# /etc/foxycat/shell.toml or ~/.config/foxycat/shell.toml
[background]
image = "/usr/share/wallpapers/foxycat-default.png"  # optional; absolute path

[panel]
position = "top"  # "top" or "bottom"
```

Invalid configuration falls back to built-in defaults with diagnostics; a missing/invalid background emits a warning and uses the generated default FoxyCat background.

## Build and run

Requires Rust (edition 2024), Wayland and xkbcommon development libraries, and D-Bus (`dbus-daemon` for tests), e.g. on Arch:

```sh
sudo pacman --needed -S pkgconf wayland libxkbcommon dbus
cargo build
cargo test
```

`foxycat-wm` normal session mode launches `foxycat-shell` from `PATH`. Helper flags talk to the running instance on the session bus:

```sh
foxycat-shell --toggle-launcher
foxycat-shell --lock
```

### Renderer selection

Default builds use the tiny-skia CPU renderer (`--features gpu` enables the wgpu renderer alongside tiny-skia; `--no-default-features --features gpu` builds wgpu-only).

## Packaging

```sh
make test                      # fmt check, clippy, tests
make build                     # release binary
make install DESTDIR=...       # install /usr/bin/foxycat-shell
make uninstall DESTDIR=...
```

## Verification

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Tests cover config layers/defaults/validation and background warnings, locale precedence/catalogs/clock formatting, desktop-entry discovery/localization/shadowing/filtering, Exec parsing/launch specs, direct spawn success/failure, icon lookup, search ranking, WM IPC state transitions, mock-IPC handshake/events/commands/reconnect, single-instance private-bus control + helper CLI delivery/failure, layer-shell background/panel/launcher reconciliation and settings, title truncation, clock dedupe, and dependency/packaging audit.

Nested compositor verification (private runtime/bus, no system changes):

- Started `foxycat-wm --winit` with the release `foxycat-shell` child in a private runtime and private session bus: the shell claimed `org.foxycat.Shell1`, connected to the compositor IPC snapshot, and rendered the cover-cropped background plus the top panel (launcher button, active workspace chip, localized clock/date, session/power button) on the nested output. `foxycat-shell --toggle-launcher` over the private bus opened the centered primary-output launcher overlay with focused Japanese search field, ranked application rows with icons/comments, and a second invocation closed it; no host session or system config was touched.

## License

MIT — see [LICENSE](LICENSE).
