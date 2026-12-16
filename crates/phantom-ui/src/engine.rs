//! Trigger dispatch while the app is open: cron schedules (polled), global
//! hotkeys (streamed evdev capture), and reserved F8/F9 controls. Manual
//! Test/F9 go through the same `run_macro` path. Replay always runs on its
//! own thread.

use chrono::{DateTime, Local};
use phantom_common::{InputEvent, KeyAction, KeyChord, Macro, MacroId, Trigger};
use phantom_core::MacroStore;
use phantom_input::{chord_codes, CaptureConfig, InputBackend, LinuxBackend};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Linux evdev KEY_F8 / KEY_F9: reserved for record/playback controls.
pub const KEY_F8: u16 = 66;
pub const KEY_F9: u16 = 67;

/// A global control key routed from the watcher thread to the UI thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlAction {
    /// F8: toggle recording.
    Record,
    /// F9: play the selected macro, or stop the current playback.
    Play,
}

pub fn control_action_for_key(code: u16) -> Option<ControlAction> {
    match code {
        KEY_F8 => Some(ControlAction::Record),
        KEY_F9 => Some(ControlAction::Play),
        _ => None,
    }
}

/// F8/F9 are reserved globally: never recorded, never assigned as triggers.
pub fn is_reserved_key_code(code: u16) -> bool {
    control_action_for_key(code).is_some()
}

/// True when any key in the chord is reserved (single F8/F9 or a chord
/// containing one). Unknown chords are not considered reserved here; callers
/// validate key names separately.
pub fn is_reserved_chord(chord: &KeyChord) -> bool {
    chord_codes(chord)
        .map(|codes| codes.iter().any(|c| is_reserved_key_code(*c)))
        .unwrap_or(false)
}

/// Macros whose cron schedule fires in `(from, now]`.
pub fn due_schedule_macros(
    macros: &[Macro],
    from: &DateTime<Local>,
    now: &DateTime<Local>,
) -> Vec<MacroId> {
    macros
        .iter()
        .filter(|m| m.enabled)
        .filter_map(|m| match &m.trigger {
            Some(Trigger::Schedule { cron }) => match cron.next_after(from) {
                Some(t) if &t <= now => Some(m.id),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// True when every key of the chord is currently pressed. Reserved chords
/// never match, even if a hand-edited macro file assigns one.
pub fn chord_matches(pressed: &HashSet<u16>, chord: &KeyChord) -> bool {
    match chord_codes(chord) {
        Some(codes) => {
            !codes.is_empty()
                && !codes.iter().any(|c| is_reserved_key_code(*c))
                && codes.iter().all(|c| pressed.contains(c))
        }
        None => false,
    }
}

pub fn apply_key_event(pressed: &mut HashSet<u16>, code: u16, action: KeyAction) {
    match action {
        KeyAction::Press => {
            pressed.insert(code);
        }
        KeyAction::Release => {
            pressed.remove(&code);
        }
    }
}

/// Update the pressed-key set for a watcher event. Reserved control keys are
/// edge-triggered on press and never tracked as held keys; their releases are
/// ignored.
pub fn watcher_key_action(
    pressed: &mut HashSet<u16>,
    code: u16,
    action: KeyAction,
) -> Option<ControlAction> {
    if let Some(control) = control_action_for_key(code) {
        return if action == KeyAction::Press {
            Some(control)
        } else {
            None
        };
    }
    apply_key_event(pressed, code, action);
    None
}

/// Per-macro hotkey dispatch is suspended while recording and only fires on
/// key presses.
pub fn should_dispatch_macro(recording: bool, action: KeyAction) -> bool {
    !recording && action == KeyAction::Press
}

/// F9 precedence: ignored during recording; cancels playback when running;
/// otherwise plays the selected macro when there is one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayDecision {
    Stop,
    Play(MacroId),
    Ignore,
}

pub fn decide_play(recording: bool, running: bool, selected: Option<MacroId>) -> PlayDecision {
    if recording {
        return PlayDecision::Ignore;
    }
    if running {
        return PlayDecision::Stop;
    }
    match selected {
        Some(id) => PlayDecision::Play(id),
        None => PlayDecision::Ignore,
    }
}

pub struct Engine {
    macros: Arc<Mutex<Vec<Macro>>>,
    store: Arc<MacroStore>,
    cancel: Arc<AtomicBool>,
    watcher_cancel: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    recording: Arc<AtomicBool>,
    session: Arc<Mutex<()>>,
    current_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    controls: Arc<Mutex<VecDeque<ControlAction>>>,
    handles: Mutex<Option<(JoinHandle<()>, JoinHandle<()>)>>,
}

impl Engine {
    pub fn start(store: Arc<MacroStore>) -> Self {
        let engine = Self {
            macros: Arc::new(Mutex::new(Vec::new())),
            store,
            cancel: Arc::new(AtomicBool::new(false)),
            watcher_cancel: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(false)),
            recording: Arc::new(AtomicBool::new(false)),
            session: Arc::new(Mutex::new(())),
            current_cancel: Arc::new(Mutex::new(None)),
            controls: Arc::new(Mutex::new(VecDeque::new())),
            handles: Mutex::new(None),
        };

        // Scheduler thread.
        let sched_macros = engine.macros.clone();
        let sched_cancel = engine.cancel.clone();
        let scheduler = std::thread::spawn({
            let run = RunHandle {
                macros: engine.macros.clone(),
                store: engine.store.clone(),
                running: engine.running.clone(),
                recording: engine.recording.clone(),
                session: engine.session.clone(),
                current_cancel: engine.current_cancel.clone(),
            };
            move || {
                let mut last_tick = Local::now();
                // Macros due in the same tick (or while another macro is
                // playing) queue here and run one after another instead of
                // being dropped when the tick window advances.
                let mut pending: VecDeque<MacroId> = VecDeque::new();
                while !sched_cancel.load(Ordering::Relaxed) {
                    for _ in 0..5 {
                        if sched_cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    let now = Local::now();
                    let due = {
                        let macros = sched_macros.lock().unwrap();
                        due_schedule_macros(&macros, &last_tick, &now)
                    };
                    last_tick = now;
                    for id in due {
                        if !pending.contains(&id) {
                            pending.push_back(id);
                        }
                    }
                    if let Some(id) = pending.front().copied() {
                        // Hold due work while recording; replaying during
                        // capture would pollute the recording.
                        if !run.recording.load(Ordering::Relaxed) {
                            match run.try_run(&id) {
                                RunOutcome::Started | RunOutcome::Failed(_) => {
                                    pending.pop_front();
                                }
                                RunOutcome::AlreadyRunning => {}
                            }
                        }
                    }
                }
            }
        });

        // Hotkey watcher thread: streams keyboard events, tracks the
        // pressed set, routes F8/F9 controls, and runs a macro when its
        // chord completes.
        let watcher = std::thread::spawn({
            let run = RunHandle {
                macros: engine.macros.clone(),
                store: engine.store.clone(),
                running: engine.running.clone(),
                recording: engine.recording.clone(),
                session: engine.session.clone(),
                current_cancel: engine.current_cancel.clone(),
            };
            let watcher_cancel = engine.watcher_cancel.clone();
            let watch_cancel2 = engine.cancel.clone();
            let recording = engine.recording.clone();
            let controls = engine.controls.clone();
            move || {
                let (tx, rx) = mpsc::channel();
                let capture_cancel = watcher_cancel.clone();
                let capture_thread = std::thread::spawn(move || {
                    let backend = LinuxBackend;
                    let _ = backend.capture_streaming(
                        &CaptureConfig {
                            keyboard: true,
                            mouse: false,
                        },
                        &capture_cancel,
                        tx,
                    );
                });
                let mut pressed: HashSet<u16> = HashSet::new();
                while !watch_cancel2.load(Ordering::Relaxed) {
                    match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(InputEvent::Key { action, code, .. }) => {
                            if let Some(control) = watcher_key_action(&mut pressed, code, action) {
                                controls.lock().unwrap().push_back(control);
                            } else if should_dispatch_macro(
                                recording.load(Ordering::Relaxed),
                                action,
                            ) {
                                let matched = {
                                    let macros = run.macros.lock().unwrap();
                                    macros
                                        .iter()
                                        .find(|m| {
                                            m.enabled
                                                && matches!(&m.trigger, Some(Trigger::Hotkey { keys }) if chord_matches(&pressed, keys))
                                        })
                                        .map(|m| m.id)
                                };
                                if let Some(id) = matched {
                                    run.run(&id);
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                let _ = capture_thread.join();
            }
        });

        *engine.handles.lock().unwrap() = Some((scheduler, watcher));
        engine
    }

    pub fn set_macros(&self, macros: Vec<Macro>) {
        *self.macros.lock().unwrap() = macros;
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn is_recording(&self) -> bool {
        self.recording.load(Ordering::Relaxed)
    }

    /// Atomically claim or release the recording state. Claiming fails while
    /// a macro is replaying, keeping record and playback mutually exclusive.
    pub fn try_set_recording(&self, active: bool) -> bool {
        let _guard = self.session.lock().unwrap();
        if active {
            if self.running.load(Ordering::Relaxed) {
                return false;
            }
            self.recording.store(true, Ordering::Relaxed);
        } else {
            self.recording.store(false, Ordering::Relaxed);
        }
        true
    }

    /// Drain reserved control key presses routed from the watcher thread.
    pub fn take_controls(&self) -> Vec<ControlAction> {
        let mut queue = self.controls.lock().unwrap();
        queue.drain(..).collect()
    }

    /// Start replaying a macro's recording on a worker thread.
    /// Errors are returned immediately (no recording / already running /
    /// recording in progress); playback errors happen on the worker and are
    /// only logged.
    pub fn run_macro(&self, id: &MacroId) -> Result<(), String> {
        let run = RunHandle {
            macros: self.macros.clone(),
            store: self.store.clone(),
            running: self.running.clone(),
            recording: self.recording.clone(),
            session: self.session.clone(),
            current_cancel: self.current_cancel.clone(),
        };
        match run.try_run(id) {
            RunOutcome::Started => Ok(()),
            RunOutcome::AlreadyRunning => Err("A macro is already running".to_string()),
            RunOutcome::Failed(e) => Err(e),
        }
    }

    pub fn stop_current(&self) {
        if let Some(flag) = self.current_cancel.lock().unwrap().clone() {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.watcher_cancel.store(true, Ordering::Relaxed);
        self.stop_current();
        if let Some((scheduler, watcher)) = self.handles.lock().unwrap().take() {
            let _ = scheduler.join();
            let _ = watcher.join();
        }
    }
}

/// Shared "run this macro" logic used by scheduler, watcher, Test, and F9.
#[derive(Clone)]
struct RunHandle {
    macros: Arc<Mutex<Vec<Macro>>>,
    store: Arc<MacroStore>,
    running: Arc<AtomicBool>,
    recording: Arc<AtomicBool>,
    session: Arc<Mutex<()>>,
    current_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
}

enum RunOutcome {
    Started,
    AlreadyRunning,
    Failed(String),
}

impl RunHandle {
    fn try_run(&self, id: &MacroId) -> RunOutcome {
        // Serialize start/claim decisions: recording cannot start while
        // `running` is set, and playback cannot start while `recording` is.
        let _guard = self.session.lock().unwrap();
        if self.recording.load(Ordering::Relaxed) {
            return RunOutcome::Failed("Cannot play while recording".to_string());
        }
        if self.running.load(Ordering::Relaxed) {
            return RunOutcome::AlreadyRunning;
        }
        let macro_snapshot = {
            let macros = self.macros.lock().unwrap();
            macros.iter().find(|m| &m.id == id).cloned()
        };
        let Some(macro_) = macro_snapshot else {
            return RunOutcome::Failed("Macro not found".to_string());
        };
        let Some(recording_ref) = macro_.recording else {
            return RunOutcome::Failed("No input recorded for this macro".to_string());
        };

        let run_cancel = Arc::new(AtomicBool::new(false));
        *self.current_cancel.lock().unwrap() = Some(run_cancel.clone());
        self.running.store(true, Ordering::Relaxed);
        let store = self.store.clone();
        let running = self.running.clone();
        let current_cancel = self.current_cancel.clone();
        std::thread::spawn(move || {
            let result = (|store: &MacroStore| -> Result<(), String> {
                let recording = store
                    .load_recording(&recording_ref.id)
                    .map_err(|e| format!("{e:#}"))?;
                let backend = LinuxBackend;
                backend
                    .replay(
                        &recording.events,
                        recording.tail_delay_us,
                        1.0,
                        &run_cancel,
                        None,
                    )
                    .map_err(|e| e.to_string())
            })(&store);
            if let Err(e) = result {
                eprintln!("phantom: macro playback failed: {e}");
            }
            *current_cancel.lock().unwrap() = None;
            running.store(false, Ordering::Relaxed);
        });
        RunOutcome::Started
    }

    fn run(&self, id: &MacroId) {
        let _ = self.try_run(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use phantom_common::{CronExpr, Trigger};

    fn at(hour: u32, min: u32) -> DateTime<Local> {
        // Monday 2026-12-14.
        Local.with_ymd_and_hms(2026, 12, 14, hour, min, 0).unwrap()
    }

    fn scheduled(name: &str, cron: &str, enabled: bool) -> Macro {
        let mut m = Macro::new(name);
        m.enabled = enabled;
        m.trigger = Some(Trigger::Schedule {
            cron: CronExpr::parse(cron).unwrap(),
        });
        m
    }

    #[test]
    fn due_window_monday_9am() {
        let macros = vec![
            scheduled("weekday", "0 9 * * 1-5", true),
            scheduled("disabled", "0 9 * * 1-5", false),
            scheduled("weekend-only", "0 9 * * 0,6", true),
            scheduled("also-weekday", "0 9 * * 1-5", true),
        ];
        let due = due_schedule_macros(&macros, &at(8, 59), &at(9, 0));
        // Both enabled macros due in the same window are reported (the
        // scheduler queues them and runs them one after another).
        assert_eq!(due, vec![macros[0].id, macros[3].id]);
        // No fire when the window does not include 09:00.
        assert!(due_schedule_macros(&macros, &at(9, 0), &at(9, 1)).is_empty());
        assert!(due_schedule_macros(&macros, &at(10, 0), &at(11, 0)).is_empty());
    }

    #[test]
    fn chord_matching() {
        let chord = KeyChord::parse("ctrl+shift+h").unwrap();
        let mut pressed = HashSet::new();
        assert!(!chord_matches(&pressed, &chord));
        apply_key_event(&mut pressed, 29, KeyAction::Press); // ctrl
        apply_key_event(&mut pressed, 42, KeyAction::Press); // shift
        assert!(!chord_matches(&pressed, &chord));
        apply_key_event(&mut pressed, 35, KeyAction::Press); // h
        assert!(chord_matches(&pressed, &chord));
        apply_key_event(&mut pressed, 35, KeyAction::Release);
        assert!(!chord_matches(&pressed, &chord));
    }

    #[test]
    fn unknown_chord_never_matches() {
        let chord = KeyChord::parse("ctrl+nosuchkey").unwrap();
        let pressed: HashSet<u16> = [29].into_iter().collect();
        assert!(!chord_matches(&pressed, &chord));
    }

    #[test]
    fn reserved_keys_and_chords() {
        assert_eq!(control_action_for_key(KEY_F8), Some(ControlAction::Record));
        assert_eq!(control_action_for_key(KEY_F9), Some(ControlAction::Play));
        assert!(is_reserved_key_code(KEY_F8));
        assert!(is_reserved_key_code(KEY_F9));
        assert!(!is_reserved_key_code(30));
        for chord in ["f8", "f9", "ctrl+f8", "alt+shift+f9"] {
            assert!(
                is_reserved_chord(&KeyChord::parse(chord).unwrap()),
                "{chord}"
            );
        }
        assert!(!is_reserved_chord(
            &KeyChord::parse("ctrl+shift+h").unwrap()
        ));
        assert!(!is_reserved_chord(
            &KeyChord::parse("ctrl+nosuchkey").unwrap()
        ));
    }

    #[test]
    fn reserved_chord_never_matches_even_if_pressed() {
        let chord = KeyChord::parse("ctrl+f8").unwrap();
        let pressed: HashSet<u16> = [29, KEY_F8].into_iter().collect();
        assert!(!chord_matches(&pressed, &chord));
    }

    #[test]
    fn watcher_control_keys_edge_triggered_and_untracked() {
        let mut pressed = HashSet::new();
        assert_eq!(
            watcher_key_action(&mut pressed, KEY_F8, KeyAction::Press),
            Some(ControlAction::Record)
        );
        assert!(pressed.is_empty());
        assert_eq!(
            watcher_key_action(&mut pressed, KEY_F8, KeyAction::Release),
            None
        );
        assert_eq!(
            watcher_key_action(&mut pressed, KEY_F9, KeyAction::Press),
            Some(ControlAction::Play)
        );
        assert!(pressed.is_empty());
        assert_eq!(
            watcher_key_action(&mut pressed, KEY_F9, KeyAction::Release),
            None
        );
        assert_eq!(watcher_key_action(&mut pressed, 30, KeyAction::Press), None);
        assert!(pressed.contains(&30));
        assert_eq!(
            watcher_key_action(&mut pressed, 30, KeyAction::Release),
            None
        );
        assert!(!pressed.contains(&30));
    }

    #[test]
    fn dispatch_paused_while_recording() {
        assert!(should_dispatch_macro(false, KeyAction::Press));
        assert!(!should_dispatch_macro(false, KeyAction::Release));
        assert!(!should_dispatch_macro(true, KeyAction::Press));
        assert!(!should_dispatch_macro(true, KeyAction::Release));
    }

    #[test]
    fn play_decision_precedence() {
        let id = MacroId::new();
        assert_eq!(decide_play(true, false, Some(id)), PlayDecision::Ignore);
        assert_eq!(decide_play(true, true, Some(id)), PlayDecision::Ignore);
        assert_eq!(decide_play(false, true, None), PlayDecision::Stop);
        assert_eq!(decide_play(false, true, Some(id)), PlayDecision::Stop);
        assert_eq!(decide_play(false, false, Some(id)), PlayDecision::Play(id));
        assert_eq!(decide_play(false, false, None), PlayDecision::Ignore);
    }
}
