# Phantom Roadmap — Single-process, Fedora/Wayland-first

Phantom records mouse/keyboard input and replays it from a hotkey or a cron
schedule while the app is open. No background service.

## Phase 0 — Foundation

- [x] Cargo workspace + crates (`phantom-common`, `phantom-core`,
      `phantom-input`, `phantom-ui`)
- [x] Shared macro model with schema versioning and validation
- [x] TOML `MacroStore` + JSONL recording sidecars, atomic writes,
      per-file error isolation
- [x] libadwaita macro manager UI (adaptive list/detail, recorder dialog)
- [x] README/build instructions; Meson skeleton retired in favour of Cargo
- [x] Desktop entry + app icon for development installs
- [x] CI (fmt, build, test, clippy)

## Phase 1 — Core engine

- [x] Macro CRUD in the UI; `XDG_CONFIG_HOME` support
- [x] Sidebar enable/disable toggles persisted immediately
- [x] Instant-save editor (no Save button) with inline trigger validation
- [x] evdev capture (keyboard + mouse, µs timing, hotplug, cancellation)
- [x] uinput replay off the GTK main thread with cancellation
- [x] Record → preview → attach workflow
- [x] Reserved F8/F9 recording/playback controls; F8/F9 excluded from
      triggers and recorded timelines; clean F8 recording stop
- [x] Global hotkey triggers while the app is open (one per macro)
- [x] Cron schedule triggers (standard 5-field, local time, with preview)
- [x] Permission detection and in-app guidance
- [ ] Manual real-device test pass for replay, hotkey, and cron triggers
      (capture verified; `input` group / `/dev/uinput` configured)
- [ ] Editor polish: keyboard chord capture instead of text entry

## Phase 2 — Polish

- [ ] CLI helper
- [ ] Undo/redo editor
- [ ] Variables/basic logic
- [ ] Packaging (Flatpak/RPM/AppImage)
  - [ ] Ship udev rule for `/dev/uinput` (`GROUP="input", MODE="0660"`) and
        load the `uinput` module at boot (package files or post-install script)
  - [ ] Document `input` group setup, or automate it in a post-install script
  - [ ] Align in-app permission guidance with the packaged udev/module setup
- [ ] Diagnostics command

## Explicitly deferred

- Background daemon/systemd service (removed by design)
- Active-window triggers/conditions and text expansion (need a defensible
  GNOME/Wayland path first)
- Multiple triggers/bindings per macro (one optional trigger in v1)
- Profiles
- MCP server
- Advanced image/color waits
