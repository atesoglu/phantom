# Phantom

A native GNOME macro manager for Fedora and Wayland. Record mouse and keyboard
input once, then replay it manually or from a hotkey or a cron schedule.
Phantom is a single-process app: macros run while the app is open; there is
no background service.

## Status

Working today:

- Macro manager UI (libadwaita, adaptive list/detail) backed by the real
  TOML store — create, edit (auto-saved), delete, search
- Sidebar enable toggles persist immediately
- Record mouse/keyboard input via evdev; recordings are stored as event
  timelines and shown as a one-line summary (`142 events · 00:08`)
- Replay recordings via uinput on a worker thread (Test button, eye icon, F9)
- Reserved global controls: **F8** toggles recording for the selected macro,
  **F9** plays the selected macro or stops current playback (see Controls)
- Triggers while the app is open: global hotkey and 5-field cron schedule
  (with a human-readable preview, e.g. “At 09:00 on Monday through Friday”)
- Permission detection with in-app guidance (banner + recorder dialog)

## Controls

- **F8** — start/stop recording for the selected macro while Phantom is open
  (ignored during playback).
- **F9** — play the selected macro when idle; stop the current playback when
  replaying (ignored while recording).
- F8/F9 are reserved globally: they cannot be assigned as macro triggers and
  are never included in recorded timelines.
- Recording and playback are mutually exclusive, and per-macro hotkey/cron
  trigger dispatch is suspended while recording.
- The recorder dialog's Stop button remains as a fallback, but clicking it is
  itself recorded as mouse input; F8 stops cleanly.

Not included (deferred by design): active-window triggers/conditions, text
expansion, multiple triggers per macro, profiles, background daemon.

## Requirements

- Fedora 44 or newer (developed on Fedora 45), Wayland first
- Rust/Cargo (stable)
- GTK 4 and libadwaita development headers

```sh
sudo dnf install rust cargo gcc gtk4-devel libadwaita-devel
```

## Build, test, run

Cargo is the supported build path (the old Meson skeleton was retired):

```sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
cargo fmt --all -- --check
./target/debug/phantom-ui
```

GNOME Shell resolves the app icon through the app ID, so a bare `cargo run`
shows a generic icon. Install the desktop entry and icon for the current user:

```sh
./scripts/install-user.sh            # desktop entry + icon; launcher uses the built binary
./scripts/install-user.sh uninstall  # remove them again
```

CI runs the same commands on every push/PR (`.github/workflows/ci.yml`).

## Storage

```text
$XDG_CONFIG_HOME/phantom/            (default ~/.config/phantom)
├── macros/<macro-id>.toml          macro metadata + trigger + recording ref
└── recordings/<recording-id>.jsonl recorded events (timestamped timeline)
```

Directories are `0700`, files `0600` — recordings can contain passwords.
A sample macro is in [config/sample-macro.toml](config/sample-macro.toml);
copy it into `macros/` under its id to try it.

## Input permissions

Recording reads `/dev/input/event*` and replay writes `/dev/uinput`.
On a stock Fedora system this needs `input` group membership plus a udev
rule, because `/dev/uinput` defaults to `root:root 0600` and the `uinput`
module may not be loaded:

```sh
sudo usermod -aG input "$USER"
echo 'KERNEL=="uinput", GROUP="input", MODE="0660"' \
  | sudo tee /etc/udev/rules.d/99-phantom-uinput.rules
echo uinput | sudo tee /etc/modules-load.d/uinput.conf
sudo udevadm control --reload-rules
sudo modprobe uinput
sudo udevadm trigger --sysname-match=uinput
# then log out and back in
```

Verify with `id -Gn` (lists `input`) and `ls -l /dev/uinput`
(`root input`, `0660`). Packaged builds are expected to ship the udev rule
and load `uinput` themselves (via package files or a post-install script),
leaving only group membership to document.

Without access the UI still runs; recording/testing are disabled with an
explanation, and the recorder dialog shows the exact fix needed.

## Repository layout

- `crates/phantom-ui` — libadwaita app: macro list/detail, editor, recorder
  dialog, and the trigger engine (hotkey watcher + cron scheduler)
- `crates/phantom-core` — `MacroStore`: TOML macros + JSONL recordings,
  atomic writes, per-file error isolation
- `crates/phantom-common` — shared model: `Macro`, `Trigger`
  (hotkey/cron), `Recording`/`InputEvent` timeline, validation
- `crates/phantom-input` — Linux evdev capture and uinput replay behind an
  `InputBackend` trait, plus permission probing

See [ROADMAP.md](ROADMAP.md) for what’s next.

## License

MIT. See [LICENSE](LICENSE).
