//! Linux input capture (evdev) and injection (uinput) for Phantom.
//!
//! Capture produces the [`InputEvent`] timeline from `phantom-common` with
//! microsecond timestamps relative to capture start. Replay injects that
//! timeline through a virtual device named [`VIRTUAL_DEVICE_NAME`]; capture
//! always skips that device so replayed input cannot retrigger itself.

use phantom_common::{InputEvent, KeyChord, MouseButton};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

pub const VIRTUAL_DEVICE_NAME: &str = "Phantom Virtual Input";
pub const UINPUT_PATH: &str = "/dev/uinput";
pub const INPUT_DIR: &str = "/dev/input";

#[derive(Debug, thiserror::Error)]
pub enum InputError {
    #[error("permission denied accessing {path}; input capture/replay needs read access to /dev/input/event* and write access to /dev/uinput (usually membership in the `input` group)")]
    PermissionDenied { path: PathBuf },
    #[error("no readable input devices found under /dev/input")]
    NoDevices,
    #[error("invalid playback speed {0}; must be finite and greater than zero")]
    InvalidSpeed(f64),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("input device error: {0}")]
    Io(String),
}

pub type Result<T> = std::result::Result<T, InputError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureConfig {
    pub keyboard: bool,
    pub mouse: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            keyboard: true,
            mouse: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PermissionReport {
    /// All `/dev/input/event*` nodes found.
    pub devices: Vec<PathBuf>,
    /// At least one device could be opened for reading.
    pub input_readable: bool,
    /// `/dev/uinput` could be opened for writing.
    pub uinput_writable: bool,
    /// Human-actionable fixes for whatever is missing (empty when all good).
    pub guidance: Vec<String>,
}

impl PermissionReport {
    pub fn can_capture(&self) -> bool {
        self.input_readable
    }

    pub fn can_replay(&self) -> bool {
        self.uinput_writable
    }

    pub fn all_ok(&self) -> bool {
        self.input_readable && self.uinput_writable
    }
}

/// Backend abstraction so the engine/UI can be tested with a mock.
pub trait InputBackend: Send + Sync {
    /// Block until `cancel` is set, collecting events. Cancellation is not
    /// an error: the events captured so far are returned.
    fn capture(&self, config: &CaptureConfig, cancel: &AtomicBool) -> Result<Vec<InputEvent>>;

    /// Stream events to `tx` as they are captured, blocking until `cancel`
    /// is set. Unlike `capture`, events are delivered live (hotkey watching).
    fn capture_streaming(
        &self,
        config: &CaptureConfig,
        cancel: &AtomicBool,
        tx: std::sync::mpsc::Sender<InputEvent>,
    ) -> Result<()>;

    /// Replay events with their recorded timing scaled by `speed`
    /// (1.0 = original timing). `progress(done, total)` is called per event.
    fn replay(
        &self,
        events: &[InputEvent],
        tail_delay_us: u64,
        speed: f64,
        cancel: &AtomicBool,
        progress: Option<&(dyn Fn(usize, usize) + Send + Sync)>,
    ) -> Result<()>;

    fn permissions(&self) -> PermissionReport;
}

/// The real evdev/uinput backend (Linux). On other platforms every
/// operation reports `Unsupported`.
pub struct LinuxBackend;

impl InputBackend for LinuxBackend {
    fn capture(&self, config: &CaptureConfig, cancel: &AtomicBool) -> Result<Vec<InputEvent>> {
        platform::capture(config, cancel)
    }

    fn capture_streaming(
        &self,
        config: &CaptureConfig,
        cancel: &AtomicBool,
        tx: std::sync::mpsc::Sender<InputEvent>,
    ) -> Result<()> {
        platform::capture_streaming(config, cancel, tx)
    }

    fn replay(
        &self,
        events: &[InputEvent],
        tail_delay_us: u64,
        speed: f64,
        cancel: &AtomicBool,
        progress: Option<&(dyn Fn(usize, usize) + Send + Sync)>,
    ) -> Result<()> {
        platform::replay(events, tail_delay_us, speed, cancel, progress)
    }

    fn permissions(&self) -> PermissionReport {
        platform::permissions()
    }
}

pub fn backend() -> Box<dyn InputBackend> {
    Box::new(LinuxBackend)
}

pub fn list_input_devices() -> Vec<PathBuf> {
    let mut devices = Vec::new();
    if let Ok(entries) = std::fs::read_dir(INPUT_DIR) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_event = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("event"))
                .unwrap_or(false);
            if is_event {
                devices.push(path);
            }
        }
    }
    devices.sort();
    devices
}

/// Map a logical key name (as used in [`KeyChord`]s) to a Linux evdev code.
pub fn key_name_to_code(name: &str) -> Option<u16> {
    let lowered = name.trim().to_lowercase();
    let code = match lowered.as_str() {
        "esc" | "escape" => 1,
        "1" => 2,
        "2" => 3,
        "3" => 4,
        "4" => 5,
        "5" => 6,
        "6" => 7,
        "7" => 8,
        "8" => 9,
        "9" => 10,
        "0" => 11,
        "minus" | "-" => 12,
        "equal" | "=" => 13,
        "backspace" => 14,
        "tab" => 15,
        "q" => 16,
        "w" => 17,
        "e" => 18,
        "r" => 19,
        "t" => 20,
        "y" => 21,
        "u" => 22,
        "i" => 23,
        "o" => 24,
        "p" => 25,
        "leftbracket" | "[" => 26,
        "rightbracket" | "]" => 27,
        "enter" | "return" => 28,
        "ctrl" | "control" | "leftctrl" => 29,
        "a" => 30,
        "s" => 31,
        "d" => 32,
        "f" => 33,
        "g" => 34,
        "h" => 35,
        "j" => 36,
        "k" => 37,
        "l" => 38,
        "semicolon" | ";" => 39,
        "apostrophe" | "'" => 40,
        "grave" | "`" => 41,
        "shift" | "leftshift" => 42,
        "backslash" | "\\" => 43,
        "z" => 44,
        "x" => 45,
        "c" => 46,
        "v" => 47,
        "b" => 48,
        "n" => 49,
        "m" => 50,
        "comma" | "," => 51,
        "dot" | "." => 52,
        "slash" | "/" => 53,
        "rightshift" => 54,
        "alt" | "leftalt" => 56,
        "space" => 57,
        "capslock" => 58,
        "home" => 102,
        "up" | "arrowup" => 103,
        "pageup" => 104,
        "left" | "arrowleft" => 105,
        "right" | "arrowright" => 106,
        "end" => 107,
        "down" | "arrowdown" => 108,
        "pagedown" => 109,
        "insert" => 110,
        "delete" | "del" => 111,
        "super" | "meta" | "win" | "cmd" | "leftmeta" => 125,
        _ => {
            // f1..=f12 -> 59..=68
            let n: u16 = lowered.strip_prefix('f')?.parse().ok()?;
            if (1..=12).contains(&n) {
                58 + n
            } else {
                return None;
            }
        }
    };
    Some(code)
}

/// Evdev codes for every token of a chord, `None` if a key is unknown.
pub fn chord_codes(chord: &KeyChord) -> Option<Vec<u16>> {
    chord.as_str().split('+').map(key_name_to_code).collect()
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use evdev::uinput::VirtualDevice;
    use evdev::{AttributeSet, InputEvent as EvdevEvent, KeyCode, RelativeAxisCode};
    use phantom_common::{ButtonAction, InputEvent, KeyAction, PointerMotion};
    use std::collections::HashSet;
    use std::io;
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    // evdev codes
    const EV_SYN: u16 = 0x00;
    const EV_KEY: u16 = 0x01;
    const EV_REL: u16 = 0x02;
    const EV_ABS: u16 = 0x03;
    const SYN_REPORT: u16 = 0;
    const REL_X: u16 = 0;
    const REL_Y: u16 = 1;
    const REL_HWHEEL: u16 = 6;
    const REL_WHEEL: u16 = 8;
    const BTN_LEFT: u16 = 0x110;
    const BTN_RIGHT: u16 = 0x111;
    const BTN_MIDDLE: u16 = 0x112;
    const BTN_SIDE: u16 = 0x113;
    const BTN_EXTRA: u16 = 0x114;

    pub fn permissions() -> PermissionReport {
        let devices = list_input_devices();
        let input_readable = devices.iter().any(|p| std::fs::File::open(p).is_ok());
        let uinput_writable = std::fs::OpenOptions::new()
            .write(true)
            .open(UINPUT_PATH)
            .is_ok();

        let mut guidance = Vec::new();
        if !input_readable && !uinput_writable {
            guidance.push(
                "Input access is not configured: recording needs read access to \
                 /dev/input/event* and replay needs write access to /dev/uinput. \
                 Add your user to the `input` group (`sudo usermod -aG input $USER`), \
                 make sure a udev rule grants the group access to /dev/uinput, and \
                 log in again."
                    .to_string(),
            );
        } else if !input_readable {
            guidance.push(
                "Recording needs read access to /dev/input/event*: add your user to the \
                 `input` group (`sudo usermod -aG input $USER`) and log in again."
                    .to_string(),
            );
        } else if !uinput_writable {
            guidance.push(
                "Replay needs write access to /dev/uinput: add your user to the `input` \
                 group (`sudo usermod -aG input $USER`) and log in again, or install a \
                 udev rule granting access."
                    .to_string(),
            );
        }
        PermissionReport {
            devices,
            input_readable,
            uinput_writable,
            guidance,
        }
    }

    fn mouse_button(code: u16) -> Option<MouseButton> {
        match code {
            BTN_LEFT => Some(MouseButton::Left),
            BTN_RIGHT => Some(MouseButton::Right),
            BTN_MIDDLE => Some(MouseButton::Middle),
            BTN_SIDE => Some(MouseButton::Side1),
            BTN_EXTRA => Some(MouseButton::Side2),
            _ => None,
        }
    }

    fn button_code(button: MouseButton) -> u16 {
        match button {
            MouseButton::Left => BTN_LEFT,
            MouseButton::Right => BTN_RIGHT,
            MouseButton::Middle => BTN_MIDDLE,
            MouseButton::Side1 => BTN_SIDE,
            MouseButton::Side2 => BTN_EXTRA,
        }
    }

    /// Reader thread for one device. Translates evdev batches into
    /// timeline events; relative motion/scroll is flushed at SYN_REPORT.
    fn run_reader(
        path: PathBuf,
        config: CaptureConfig,
        start: Instant,
        cancel: std::sync::Arc<AtomicBool>,
        tx: mpsc::Sender<InputEvent>,
    ) {
        let mut device = match evdev::Device::open(&path) {
            Ok(device) => device,
            Err(_) => return,
        };
        let fd = device.as_raw_fd();

        let mut rel_dx: i32 = 0;
        let mut rel_dy: i32 = 0;
        let mut wheel_dx: i32 = 0;
        let mut wheel_dy: i32 = 0;

        let now_us = |start: Instant| start.elapsed().as_micros() as u64;

        while !cancel.load(Ordering::Relaxed) {
            // Poll with a timeout so cancellation stays responsive.
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 100) };
            if rc <= 0 {
                continue;
            }
            if pfd.revents & libc::POLLIN == 0 {
                if pfd.revents & (libc::POLLERR | libc::POLLHUP) != 0 {
                    return;
                }
                continue;
            }

            let events = match device.fetch_events() {
                Ok(events) => events,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return,
            };

            for ev in events {
                let at_us = now_us(start);
                match ev.event_type() {
                    // EventType::KEY == 1, RELATIVE == 2, SYNCHRONIZATION == 0;
                    // compare raw codes to avoid version-specific consts.
                    _ if ev.event_type().0 == EV_SYN && ev.code() == SYN_REPORT => {
                        if config.mouse {
                            if rel_dx != 0 || rel_dy != 0 {
                                let _ = tx.send(InputEvent::PointerMove {
                                    at_us,
                                    motion: PointerMotion::Relative {
                                        dx: rel_dx,
                                        dy: rel_dy,
                                    },
                                });
                                rel_dx = 0;
                                rel_dy = 0;
                            }
                            if wheel_dx != 0 || wheel_dy != 0 {
                                let _ = tx.send(InputEvent::Scroll {
                                    at_us,
                                    dx: wheel_dx,
                                    dy: wheel_dy,
                                });
                                wheel_dx = 0;
                                wheel_dy = 0;
                            }
                        }
                    }
                    _ if ev.event_type().0 == 0x01 => {
                        // KEY
                        let code = ev.code();
                        let value = ev.value();
                        if value == 2 {
                            continue; // autorepeat
                        }
                        let action_press = value == 1;
                        if config.mouse {
                            if let Some(button) = mouse_button(code) {
                                let _ = tx.send(InputEvent::Button {
                                    at_us,
                                    action: if action_press {
                                        ButtonAction::Press
                                    } else {
                                        ButtonAction::Release
                                    },
                                    button,
                                });
                                continue;
                            }
                        }
                        if config.keyboard && !(0x110..=0x11f).contains(&code) {
                            let _ = tx.send(InputEvent::Key {
                                at_us,
                                action: if action_press {
                                    KeyAction::Press
                                } else {
                                    KeyAction::Release
                                },
                                code,
                            });
                        }
                    }
                    _ if ev.event_type().0 == 0x02 => {
                        // RELATIVE
                        match ev.code() {
                            REL_X => rel_dx += ev.value(),
                            REL_Y => rel_dy += ev.value(),
                            REL_WHEEL => wheel_dy += ev.value(),
                            REL_HWHEEL => wheel_dx += ev.value(),
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    pub fn capture_streaming(
        config: &CaptureConfig,
        cancel: &AtomicBool,
        tx: mpsc::Sender<InputEvent>,
    ) -> Result<()> {
        capture_loop(config, cancel, Some(&tx))?;
        Ok(())
    }

    pub fn capture(config: &CaptureConfig, cancel: &AtomicBool) -> Result<Vec<InputEvent>> {
        capture_loop(config, cancel, None)
    }

    fn capture_loop(
        config: &CaptureConfig,
        cancel: &AtomicBool,
        forward: Option<&mpsc::Sender<InputEvent>>,
    ) -> Result<Vec<InputEvent>> {
        let config = *config; // Copy into reader threads.
        let devices = list_input_devices();
        if devices.is_empty() {
            return Err(InputError::NoDevices);
        }
        // Fail fast with a clear permission error if nothing is readable.
        if !devices.iter().any(|p| std::fs::File::open(p).is_ok()) {
            return Err(InputError::PermissionDenied {
                path: devices[0].clone(),
            });
        }

        let start = Instant::now();
        let cancel_flag = std::sync::Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<InputEvent>();
        let mut handles = Vec::new();
        let mut spawned: HashSet<PathBuf> = HashSet::new();
        let mut last_scan = Instant::now() - Duration::from_secs(5);

        let spawn_new = |handles: &mut Vec<std::thread::JoinHandle<()>>,
                         spawned: &mut HashSet<PathBuf>,
                         tx: &mpsc::Sender<InputEvent>,
                         cancel_flag: &std::sync::Arc<AtomicBool>| {
            for path in list_input_devices() {
                if spawned.contains(&path) {
                    continue;
                }
                // Skip our own virtual device so replay cannot feed capture.
                let skip = evdev::Device::open(&path)
                    .map(|d| d.name() == Some(VIRTUAL_DEVICE_NAME))
                    .unwrap_or(false);
                if skip {
                    spawned.insert(path);
                    continue;
                }
                spawned.insert(path.clone());
                let tx = tx.clone();
                let cancel_flag = cancel_flag.clone();
                handles.push(std::thread::spawn(move || {
                    run_reader(path, config, start, cancel_flag, tx);
                }));
            }
        };

        spawn_new(&mut handles, &mut spawned, &tx, &cancel_flag);
        // Keep a clone so hotplugged devices discovered later can be spawned.
        let tx_keep = tx.clone();
        drop(tx);

        let mut events = Vec::new();
        loop {
            if cancel.load(Ordering::Relaxed) {
                cancel_flag.store(true, Ordering::Relaxed);
                break;
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(event) => {
                    if let Some(tx) = forward {
                        let _ = tx.send(event);
                    }
                    events.push(event);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            // Hotplug: pick up devices that appeared after capture started.
            if last_scan.elapsed() >= Duration::from_secs(1) {
                last_scan = Instant::now();
                spawn_new(&mut handles, &mut spawned, &tx_keep, &cancel_flag);
            }
        }

        cancel_flag.store(true, Ordering::Relaxed);
        for handle in handles {
            let _ = handle.join();
        }
        events.sort_by_key(|e| e.at_us());
        Ok(events)
    }

    fn device_error(e: &io::Error) -> InputError {
        if e.kind() == io::ErrorKind::PermissionDenied {
            InputError::PermissionDenied {
                path: PathBuf::from(UINPUT_PATH),
            }
        } else {
            InputError::Io(format!("creating virtual device: {e}"))
        }
    }

    fn sleep_until(start: Instant, target_us: u64, speed: f64, cancel: &AtomicBool) -> bool {
        // Returns false when cancelled.
        let target = start + Duration::from_micros((target_us as f64 / speed) as u64);
        loop {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            let remaining = target.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return true;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(5)));
        }
    }

    pub fn replay(
        events: &[InputEvent],
        tail_delay_us: u64,
        speed: f64,
        cancel: &AtomicBool,
        progress: Option<&(dyn Fn(usize, usize) + Send + Sync)>,
    ) -> Result<()> {
        if !speed.is_finite() || speed <= 0.0 {
            return Err(InputError::InvalidSpeed(speed));
        }

        // Collect the codes/axes this recording needs.
        let mut keys: HashSet<u16> = HashSet::new();
        let mut buttons: HashSet<u16> = HashSet::new();
        let mut needs_relative = false;
        let mut needs_absolute = false;
        let mut abs_max_x: i32 = 0;
        let mut abs_max_y: i32 = 0;
        for event in events {
            match event {
                InputEvent::Key { code, .. } => {
                    keys.insert(*code);
                }
                InputEvent::Button { button, .. } => {
                    buttons.insert(button_code(*button));
                }
                InputEvent::PointerMove {
                    motion: PointerMotion::Relative { .. },
                    ..
                }
                | InputEvent::Scroll { .. } => needs_relative = true,
                InputEvent::PointerMove {
                    motion: PointerMotion::Absolute { x, y },
                    ..
                } => {
                    needs_absolute = true;
                    abs_max_x = abs_max_x.max(*x);
                    abs_max_y = abs_max_y.max(*y);
                }
            }
        }

        let mut builder = VirtualDevice::builder()
            .map_err(|e| device_error(&e))?
            .name(VIRTUAL_DEVICE_NAME.as_bytes());
        let key_codes: AttributeSet<KeyCode> = keys
            .iter()
            .chain(buttons.iter())
            .map(|c| KeyCode::new(*c))
            .collect();
        if !keys.is_empty() || !buttons.is_empty() {
            builder = builder
                .with_keys(&key_codes)
                .map_err(|e| InputError::Io(format!("configuring virtual keys: {e}")))?;
        }
        if needs_relative {
            let axes: AttributeSet<RelativeAxisCode> = [
                RelativeAxisCode::REL_X,
                RelativeAxisCode::REL_Y,
                RelativeAxisCode::REL_WHEEL,
                RelativeAxisCode::REL_HWHEEL,
            ]
            .into_iter()
            .collect();
            builder = builder
                .with_relative_axes(&axes)
                .map_err(|e| InputError::Io(format!("configuring relative axes: {e}")))?;
        }
        if needs_absolute {
            // Absolute events always emit both axes, so configure both
            // whenever any absolute move is present — even at (0, 0) only,
            // where the observed maxima stay zero.
            use evdev::{AbsInfo, AbsoluteAxisCode, UinputAbsSetup};
            builder = builder
                .with_absolute_axis(&UinputAbsSetup::new(
                    AbsoluteAxisCode::ABS_X,
                    AbsInfo::new(0, 0, abs_max_x.max(1), 0, 0, 0),
                ))
                .map_err(|e| InputError::Io(format!("configuring ABS_X: {e}")))?;
            builder = builder
                .with_absolute_axis(&UinputAbsSetup::new(
                    AbsoluteAxisCode::ABS_Y,
                    AbsInfo::new(0, 0, abs_max_y.max(1), 0, 0, 0),
                ))
                .map_err(|e| InputError::Io(format!("configuring ABS_Y: {e}")))?;
        }

        let mut device = builder.build().map_err(|e| device_error(&e))?;

        let syn = EvdevEvent::new(EV_SYN, SYN_REPORT, 0);
        let mut pressed_keys: HashSet<u16> = HashSet::new();
        let mut pressed_buttons: HashSet<u16> = HashSet::new();
        let start = Instant::now();
        let total = events.len();
        let mut outcome: Result<()> = Ok(());

        for (index, event) in events.iter().enumerate() {
            if !sleep_until(start, event.at_us(), speed, cancel) {
                outcome = Err(InputError::Io("replay cancelled".into()));
                break;
            }
            let mut batch: Vec<EvdevEvent> = Vec::new();
            match event {
                InputEvent::Key { action, code, .. } => {
                    let value = match action {
                        KeyAction::Press => {
                            pressed_keys.insert(*code);
                            1
                        }
                        KeyAction::Release => {
                            pressed_keys.remove(code);
                            0
                        }
                    };
                    batch.push(EvdevEvent::new(EV_KEY, *code, value));
                }
                InputEvent::Button { action, button, .. } => {
                    let code = button_code(*button);
                    let value = match action {
                        ButtonAction::Press => {
                            pressed_buttons.insert(code);
                            1
                        }
                        ButtonAction::Release => {
                            pressed_buttons.remove(&code);
                            0
                        }
                    };
                    batch.push(EvdevEvent::new(EV_KEY, code, value));
                }
                InputEvent::PointerMove {
                    motion: PointerMotion::Relative { dx, dy },
                    ..
                } => {
                    if *dx != 0 {
                        batch.push(EvdevEvent::new(EV_REL, REL_X, *dx));
                    }
                    if *dy != 0 {
                        batch.push(EvdevEvent::new(EV_REL, REL_Y, *dy));
                    }
                }
                InputEvent::PointerMove {
                    motion: PointerMotion::Absolute { x, y },
                    ..
                } => {
                    batch.push(EvdevEvent::new(EV_ABS, 0x00, *x)); // ABS_X
                    batch.push(EvdevEvent::new(EV_ABS, 0x01, *y)); // ABS_Y
                }
                InputEvent::Scroll { dx, dy, .. } => {
                    if *dx != 0 {
                        batch.push(EvdevEvent::new(EV_REL, REL_HWHEEL, *dx));
                    }
                    if *dy != 0 {
                        batch.push(EvdevEvent::new(EV_REL, REL_WHEEL, *dy));
                    }
                }
            }
            batch.push(syn);
            if let Err(e) = device.emit(&batch) {
                outcome = Err(InputError::Io(format!("injecting event: {e}")));
                break;
            }
            if let Some(progress) = progress {
                progress(index + 1, total);
            }
        }

        if outcome.is_ok() && tail_delay_us > 0 {
            let end_us = events.last().map(|e| e.at_us()).unwrap_or(0) + tail_delay_us;
            if !sleep_until(start, end_us, speed, cancel) {
                outcome = Err(InputError::Io("replay cancelled".into()));
            }
        }

        // Never leave keys/buttons stuck down, even on cancel/error.
        let mut release: Vec<EvdevEvent> = Vec::new();
        for code in pressed_keys.iter().chain(pressed_buttons.iter()) {
            release.push(EvdevEvent::new(EV_KEY, *code, 0));
        }
        if !release.is_empty() {
            release.push(syn);
            let _ = device.emit(&release);
        }

        outcome
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use super::*;

    pub fn permissions() -> PermissionReport {
        PermissionReport {
            devices: Vec::new(),
            input_readable: false,
            uinput_writable: false,
            guidance: vec!["Phantom input capture/replay is Linux-only.".to_string()],
        }
    }

    pub fn capture(_config: &CaptureConfig, _cancel: &AtomicBool) -> Result<Vec<InputEvent>> {
        Err(InputError::Unsupported(
            "input capture is only supported on Linux".into(),
        ))
    }

    pub fn capture_streaming(
        _config: &CaptureConfig,
        _cancel: &AtomicBool,
        _tx: std::sync::mpsc::Sender<InputEvent>,
    ) -> Result<()> {
        Err(InputError::Unsupported(
            "input capture is only supported on Linux".into(),
        ))
    }

    pub fn replay(
        _events: &[InputEvent],
        _tail_delay_us: u64,
        _speed: f64,
        _cancel: &AtomicBool,
        _progress: Option<&(dyn Fn(usize, usize) + Send + Sync)>,
    ) -> Result<()> {
        Err(InputError::Unsupported(
            "input replay is only supported on Linux".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_name_mapping() {
        assert_eq!(key_name_to_code("a"), Some(30));
        assert_eq!(key_name_to_code("ctrl"), Some(29));
        assert_eq!(key_name_to_code("shift"), Some(42));
        assert_eq!(key_name_to_code("alt"), Some(56));
        assert_eq!(key_name_to_code("super"), Some(125));
        assert_eq!(key_name_to_code("f9"), Some(67));
        assert_eq!(key_name_to_code("space"), Some(57));
        assert_eq!(key_name_to_code("enter"), Some(28));
        assert_eq!(key_name_to_code("escape"), Some(1));
        assert_eq!(key_name_to_code("nonsense-key"), None);
    }

    #[test]
    fn chord_codes_resolve() {
        let chord = KeyChord::parse("ctrl+shift+h").unwrap();
        assert_eq!(chord_codes(&chord), Some(vec![29, 42, 35]));
        let unknown = KeyChord::parse("ctrl+nosuchkey").unwrap();
        assert_eq!(chord_codes(&unknown), None);
    }

    #[test]
    fn invalid_speed_rejected_without_touching_devices() {
        use std::sync::atomic::AtomicBool;
        let backend = LinuxBackend;
        let cancel = AtomicBool::new(false);
        let err = backend.replay(&[], 0, 0.0, &cancel, None).unwrap_err();
        assert!(matches!(err, InputError::InvalidSpeed(_)), "{err}");
    }

    #[test]
    fn permissions_report_shape() {
        // Environment-dependent booleans; just assert internal consistency.
        let report = LinuxBackend.permissions();
        if !report.input_readable {
            assert!(report.guidance.iter().any(|g| g.contains("/dev/input")));
        }
        if !report.uinput_writable {
            assert!(report.guidance.iter().any(|g| g.contains("/dev/uinput")));
        }
        assert_eq!(report.can_capture(), report.input_readable);
        assert_eq!(report.can_replay(), report.uinput_writable);
    }
}
