# foxycat-shell

FoxyCat desktop shell implementing `SPEC-SHELL-001`, built with iced via `foxycat-ui`, FoxyCat theme tokens/icons, and permissive dependencies (no Qt/GTK).

## Current status

Current milestone: **shell foundation, background, panel, launcher, notifications, session/power menu, lock screen/PAM, simple settings window, single-instance control, and default GTK CSD button layout packaging** (`FR-SHELL-001..021`).

Implemented:

- **Configuration and localization (`FR-SHELL-015/016`):** `shell.toml` loads through `foxycat-config` (`/etc/foxycat/shell.toml` then `$XDG_CONFIG_HOME/foxycat/shell.toml`) with `[background] image` (absolute path, default background fallback on missing/invalid files) and `[panel] position` (`top`/`bottom`). English/Japanese catalogs and locale resolution (`LC_ALL` > `LC_MESSAGES` > `LANG`) with locale-formatted clock/date text. Clock updates only emit when the displayed text changes.
- **Compositor IPC (`FR-SHELL-002/004`):** background worker performs the `foxycat-ipc` handshake as client `foxycat-shell`, loads the initial snapshot, applies workspace/output/toplevel/focus events to `ShellState`, sends `activate_workspace`/`focus_toplevel`/`close_toplevel` commands, reports connection loss, and reconnects with exponential backoff while the UI stays responsive. Workspaces are sorted numerically by name.
- **Background and panel UI (`FR-SHELL-003/004/005/017`):** iced + `foxycat-ui` layer-shell daemon renders the configured/default wallpaper cover-cropped on a background layer surface per output and a flush full-width KDE Plasma/BreezeDark-inspired panel layer surface (top or bottom edge, exclusive zone equal to the 40px panel height, keyboard interactivity none) on every output. The panel uses a slightly translucent square-edged borderless surface, borderless flat controls (launcher icon, sorted workspace chips with a restrained secondary-blue active tint, focused toplevel title, locale-formatted time/date, session/power icon) instead of outlined buttons, and follows output hotplug. Launcher, session menu, settings, notifications, and lock overlays use flat borderless BreezeDark-style surfaces/actions (with secondary-blue selection tint and orange only for primary confirmations).
- **Application discovery and launching (`FR-SHELL-007/008/009`):** discovers `Type=Application` `.desktop` files from `$XDG_DATA_HOME/applications` then `$XDG_DATA_DIRS` entries, deduplicates by desktop file ID (`sub/foo.desktop` → `sub-foo`), applies `Hidden`, `NoDisplay`, `TryExec`, `OnlyShowIn`/`NotShowIn` (`XDG_CURRENT_DESKTOP`), localized `Name`/`Comment`/`Keywords`, deterministic search ranking (prefix, word-prefix, substring, keyword), and Freedesktop hicolor icon lookup with bundled icon fallback. Launches direct argv (no shell) honoring `Path=`; `Terminal=true` uses `foxycat-terminal -e <command...>`; spawn failures stay visible in the launcher and resolve child reaping on a helper thread.
- **Launcher UI (`FR-SHELL-006/008/017`):** centered search overlay on the primary output (overlay layer, exclusive keyboard focus) opened/closed by the panel button or `foxycat-shell --toggle-launcher`; filtered list with keyboard Up/Down/Enter/Escape, click-to-launch, outside click close, loading of session/user-independent app catalog, localized placeholder/error/empty states, and icon rows. When open, the overlay draws a dimmed copy of the current wallpaper under the card (approximating Plasma's translucent scrim on the opaque tiny-skia/XRGB path). Launching closes the launcher on success.
- **Desktop notifications (`FR-SHELL-010`):** owns `org.freedesktop.Notifications` at `/org/freedesktop/Notifications` with `GetCapabilities` (`body`, `icon-static`, `persistence`), `GetServerInformation` (`FoxyCat`, `FoxyCat`, version, `1.2`), `Notify`, and `CloseNotification`; malformed/oversized fields return D-Bus errors. Supports same-ID replacement, monotonic IDs, at most five active notifications (oldest dismissed first), `-1` five-second default timeout, `0` never-expire, positive millisecond expiry, and `NotificationClosed` signals with reasons 1 expired / 2 dismissed / 3 closed / 4 overflow. Each active notification renders as its own full-bleed opaque card surface on the primary output near the panel corner (overlay layer, keyboard interactivity none), stacked with real layer-shell gaps between surfaces; the tiny-skia/softbuffer Wayland path uses opaque XRGB8888 buffers (no alpha compositing), so full-bleed card surfaces avoid an opaque rectangle/halo around rounded transparent margins. Cards display app name/app icon/summary/body verbatim, dismiss on click, and clear on expiry. If another process owns the name, the shell logs a diagnostic and continues.
- **Lock screen and PAM (`FR-SHELL-011/012`):** Lock from the session menu or `foxycat-shell --lock` sends the `ext-session-lock-v1` lock request, dismisses/hides the launcher, notification toasts, session menu, settings window, and other overlays, and renders a background-only lock surface on every non-primary output plus an interactive lock surface on the primary output (theme background, localized clock/date, current user display name, masked input, prompt/error/backoff UI). Output hotplug while locked tracks new lock surfaces; unlocks only after successful PAM authentication via the dedicated `foxycat-lock` service. A PAM worker thread forwards secret, visible, info, and error conversation prompts to the UI and blocks for replies, keeps passwords redacted in `Debug` output and out of logs/state, applies 1s → 2s → 4s → capped 5s failure backoff with remaining-time feedback, and resets failure count on success. Packaging installs `packaging/foxycat-lock.pam` to `/etc/pam.d/foxycat-lock`; compositor denial/finish resets lock state and restores normal shell surfaces.
- **Shared UI components (`FR-COMMON-024/025`):** launcher card/rows, settings cards/fields/keybinding inputs/actions/toggles, lock card/input/actions, session-menu rows/focus-aware confirmation actions, and banners use `foxycat-ui::components` (shared content/focus-aware action buttons, primary/secondary/toggle buttons, icon menu rows, themed inputs, form fields, cards, banners, section headings); specialized panel chrome, launcher wallpaper scrim, notification full-bleed toasts, and session-lock composition stay component-local on shared style primitives.
- **Settings window (`FR-SHELL-018..020`):** the session menu entry opens at most one normal xdg-shell toplevel with `app_id = "foxycat-settings"` (iced/`foxycat-ui`, theme tokens, English/Japanese catalog labels) with **Shell** (background image path, panel position top/bottom), **Input & Keybindings** (WM keyboard layout/variant/options and all 15 `FR-WM-020` keybinding actions), and **About** (FoxyCat version) sections; Tab/Shift+Tab move focus, Enter saves, and Escape/Cancel close without writing. The form shows effective values (user over system over defaults/env), validates before saving (panel enum, absolute existing readable background path or empty for default, non-empty/control-free keyboard fields, FR-WM-020 chord syntax and duplicate detection) with inline errors blocking Save, and edits only the user layer (`$XDG_CONFIG_HOME/foxycat/shell.toml` and `wm.toml`, default `~/.config/foxycat`), never `/etc/foxycat`. Saving uses format-preserving `toml_edit` documents, atomically writes temp files + fsync + rename (with shell rollback if the WM file publish fails), and preserves unrelated keys/tables/comments. Successful saves re-load `shell.toml` through `foxycat-config` diagnostics, rebuild background/panel layer surfaces immediately (including bottom/top panel move), signal the parent WM with `SIGHUP`, close the window, and show a localized confirmation toast; write or signal failures show a clear diagnostic banner, keep the saved files/config, and leave the shell usable.
- **Session/power menu (`FR-SHELL-013/017`):** panel session button opens a keyboard-focused overlay menu near the panel corner offering Lock, Log Out…, Restart…, Shut Down…, Suspend…, and Settings…; Up/Down (and Tab/Shift+Tab) move the selected row with secondary-blue focus tint, Enter/Space activates it, and Escape closes. Log Out, Restart, and Shut Down require a confirmation dialog naming the action with keyboard-toggleable Cancel/Confirm buttons (focus ring on the selected action) and Enter/Space to activate; Suspend and Lock execute immediately; Settings closes the menu and opens the settings window. Confirmed actions call `org.freedesktop.login1.Manager` (`TerminateSession` resolving `XDG_SESSION_ID` or `GetSessionByPID`, `Reboot(false)`, `PowerOff(false)`, `Suspend(false)`) on a worker thread, keep the menu in a pending state, close on success, and show a clear error banner while remaining usable on failure. Escape cancels confirmation or closes the menu.
- **Single-instance control (`FR-SHELL-014`):** the primary shell exclusively owns `org.foxycat.Shell1` at `/org/foxycat/Shell1` with `ToggleLauncher()` and `Lock()`. `foxycat-shell --toggle-launcher` accurately targets the running instance; `--lock` delivers the Lock method to engage the lock screen. A second primary instance fails with a diagnostic instead of duplicating panels; helper invocations exit non-zero with a diagnostic when no instance is reachable.
- **Packaging/tests (`NFR-SHELL-001`, `FR-SHELL-021`):** pinned `foxycat-common` git revision dependencies, permissive `toml_edit` format-preserving config editing, `Makefile` (`build`/`test`/`install`/`uninstall` to `/usr/bin/foxycat-shell`, PAM service file, GSettings schema override), CI, unit tests, private-bus notifications/control/CLI integration tests, private mock-logind tests, and private compositor IPC client tests. Packaging installs `packaging/90_foxycat.gschema.override` to `/usr/share/glib-2.0/schemas/90_foxycat.gschema.override`, defaulting `org.gnome.desktop.wm.preferences button-layout` to `icon:minimize,maximize,close` so Chrome/GTK client-side decorations show minimize/maximize/close in fresh FoxyCat environments while explicit user GSettings/dconf values keep precedence; packages or install hooks recompile schemas with `glib-compile-schemas`.

Not yet in this milestone:

- Reference Hardware B PSS measurement, real-seat PAM success/prompt manual verification, and physical-seat UI checks. The nested runtime test covered lock engagement, clock/user/error/backoff rendering, and backoff progression with a missing PAM service.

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

Requires Rust (edition 2024), Wayland and xkbcommon development libraries, PAM development headers (`libpam`, e.g. Debian/Ubuntu `libpam0g-dev`), and D-Bus (`dbus-daemon` for tests), e.g. on Arch:

```sh
sudo pacman --needed -S pkgconf wayland libxkbcommon pam dbus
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
make install-files DESTDIR=... # install /etc/pam.d/foxycat-lock and GSettings schema override (PAM_DIR/GSETTINGS_SCHEMA_DIR overridable)
make install DESTDIR=...       # release binary to /usr/bin/foxycat-shell + PAM service + schema override
make uninstall DESTDIR=...
```

Packaging supplies the PAM service `/etc/pam.d/foxycat-lock` (`packaging/foxycat-lock.pam`) using `system-auth`; distro packages may adjust the include target to match their PAM stack. It also installs `/usr/share/glib-2.0/schemas/90_foxycat.gschema.override` (`FR-SHELL-021`) setting the default `org.gnome.desktop.wm.preferences button-layout` to `icon:minimize,maximize,close` for fresh sessions without overriding explicit user values. Package managers/install hooks must run `glib-compile-schemas "$(GSETTINGS_SCHEMA_DIR)"` (or the distro's schema trigger) after installation; manual tarball installs should run `glib-compile-schemas /usr/share/glib-2.0/schemas`.

## Verification

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Tests cover config layers/defaults/validation and background warnings, locale precedence/catalogs/clock formatting, desktop-entry discovery/localization/shadowing/filtering, Exec parsing/launch specs, direct spawn success/failure, icon lookup, search ranking, WM IPC state transitions, mock-IPC handshake/events/commands/reconnect, single-instance private-bus control + helper CLI delivery/failure, notification registry replacement/max-5/timeout/dismiss/validation, private-bus notifications D-Bus methods/signals/name-conflict, logind session/power actions against a mock system bus, PAM conversation secret/info forwarding/response allocation/error paths, backoff progression and redacted secret debug output, lock request/action dismissal/PAM prompt/reply/backoff/error/unlock state transitions and lock-surface tracking, settings effective-value loading, field/chord validation with duplicate detection, format-preserving atomic user-layer saves/rollback/unrelated-key preservation, SIGHUP delivery/failure diagnostics, settings window single-instance/app_id/effective values/inline validation/live shell apply/confirmation/cancel/Escape/disk-error/lock-close transitions, layer-shell background/panel/launcher/notification/session-menu reconciliation and settings, session-menu confirmation/pending/error transitions, title truncation, clock dedupe, dependency/packaging audit including PAM and GSettings override installation, and isolated schema compilation/query tests for the default CSD button layout and explicit user-value precedence.

Nested compositor verification (private runtime/bus, no system changes):

- Started `foxycat-wm --winit` with the release `foxycat-shell` child in a private runtime and private session bus: the shell claimed `org.foxycat.Shell1`, connected to the compositor IPC snapshot, and rendered the cover-cropped background plus the flush full-width borderless top panel (launcher icon, active workspace chip with blue tint, localized clock/date, session/power icon) attached to the screen edge on the nested output. `foxycat-shell --toggle-launcher` over the private bus opened and closed the centered primary-output launcher overlay with focused Japanese search field and ranked application rows. A `gdbus` call to `org.freedesktop.Notifications.Notify` produced a primary-output full-bleed toast card near the panel corner (app name, icon, Japanese summary/body) captured through nested screencopy, and `CloseNotification` removed it. `foxycat-shell --lock` engaged the compositor's `ext-session-lock-v1` lock (`session locked`), replaced all shell overlays with the full-output lock surface, rendered the primary lock UI (clock/date, current user, localized lock/error/backoff text), and showed backoff progression 1s → 2s → 4s (the uninstalled `foxycat-lock` PAM service failed as expected in the isolated demo). Opening Settings created one WM-managed normal xdg-shell toplevel (`app_id = "foxycat-settings"`, server-side decorations) rendering the localized Shell/Input & Keybindings/About editor with theme tokens and effective values; no host session or system config was touched.

## License

MIT — see [LICENSE](LICENSE).
