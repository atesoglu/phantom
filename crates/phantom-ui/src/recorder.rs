use crate::engine::is_reserved_key_code;
use gtk4::prelude::*;
use libadwaita::prelude::*;
use phantom_common::{format_duration_us, InputEvent, Recording};
use phantom_input::{CaptureConfig, InputBackend, LinuxBackend};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// Keep only events that belong in a recorded timeline: F8/F9 (both press
/// and release) are reserved controls and must never be recorded.
pub fn keep_recorded_event(event: &InputEvent) -> bool {
    !matches!(event, InputEvent::Key { code, .. } if is_reserved_key_code(*code))
}

/// Controller for the recorder dialog. The same session can be started and
/// stopped from dialog buttons or from the global F8 control.
pub struct Recorder {
    dialog: libadwaita::Dialog,
    parent: libadwaita::ApplicationWindow,
    stack: gtk4::Stack,
    start_button: gtk4::Button,
    recording_meta: gtk4::Label,
    preview_title: gtk4::Label,
    preview_list: gtk4::ListBox,
    toast: libadwaita::ToastOverlay,
    events: RefCell<Vec<InputEvent>>,
    cancel_flag: RefCell<Option<Arc<AtomicBool>>>,
    started_at: RefCell<Option<Instant>>,
    capturing: Cell<bool>,
    closed: Cell<bool>,
    on_use: Rc<dyn Fn(Recording) -> Result<(), String>>,
    /// Called when capture starts (returns false if playback is active) and
    /// when capture ends. Keeps engine recording/playback mutually exclusive.
    on_recording: Rc<dyn Fn(bool) -> bool>,
}

/// Present the recorder dialog. `on_use` is called with the finished
/// recording if the user chooses "Use recording"; it returns `Err` when the
/// recording could not be attached, keeping the preview open for retry.
/// `on_recording` claims or releases the engine's recording state, returning
/// false if capture cannot start (for example while a macro is replaying).
pub fn present(
    parent: &libadwaita::ApplicationWindow,
    toast: &libadwaita::ToastOverlay,
    on_use: impl Fn(Recording) -> Result<(), String> + 'static,
    on_recording: impl Fn(bool) -> bool + 'static,
) -> Rc<Recorder> {
    let dialog = libadwaita::Dialog::builder()
        .title("Record input")
        .content_width(520)
        .content_height(440)
        .build();

    let toolbar = libadwaita::ToolbarView::new();
    let header = libadwaita::HeaderBar::new();
    toolbar.add_top_bar(&header);

    let stack = gtk4::Stack::builder()
        .transition_type(gtk4::StackTransitionType::Crossfade)
        .vexpand(true)
        .build();

    // --- Ready page -------------------------------------------------------
    let permissions = LinuxBackend.permissions();
    let ready = libadwaita::StatusPage::new();
    // No StatusPage icon: the symbolic record dot renders oversized and
    // clipped at dialog height; the title alone reads better here.
    ready.set_title("Record input");
    ready.set_description(Some(
        "Capture mouse movement, clicks, and keystrokes, then review the result \
         before adding it to a macro. Press F8 to start or stop.",
    ));

    let ready_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .halign(gtk4::Align::Center)
        .build();
    let start = gtk4::Button::with_label("Start recording");
    start.add_css_class("suggested-action");
    start.set_sensitive(permissions.can_capture());
    let permission = gtk4::Label::builder()
        .label(if permissions.can_capture() {
            "Mouse and keyboard will be captured while recording.".to_string()
        } else if permissions.guidance.is_empty() {
            "Input permissions are missing.".to_string()
        } else {
            permissions.guidance.join(" ")
        })
        .wrap(true)
        .justify(gtk4::Justification::Center)
        .build();
    permission.add_css_class("dim-label");
    permission.add_css_class("caption");
    ready_box.append(&start);
    ready_box.append(&permission);
    ready.set_child(Some(&ready_box));

    // --- Recording page ----------------------------------------------------
    let recording_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(10)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .build();
    let recording_icon = gtk4::Image::from_icon_name("media-record-symbolic");
    recording_icon.set_pixel_size(48);
    recording_icon.add_css_class("error");
    let recording_title = gtk4::Label::new(Some("Recording"));
    recording_title.add_css_class("title-2");
    let recording_meta = gtk4::Label::new(Some("00:00 · 0 events"));
    recording_meta.add_css_class("dim-label");
    let stop = gtk4::Button::with_label("Stop recording");
    stop.add_css_class("suggested-action");
    let stop_hint = gtk4::Label::builder()
        .label("Tip: press F8 to stop cleanly — clicking Stop records the click.")
        .wrap(true)
        .justify(gtk4::Justification::Center)
        .max_width_chars(42)
        .build();
    stop_hint.add_css_class("dim-label");
    stop_hint.add_css_class("caption");
    recording_box.append(&recording_icon);
    recording_box.append(&recording_title);
    recording_box.append(&recording_meta);
    recording_box.append(&stop);
    recording_box.append(&stop_hint);

    // --- Preview page --------------------------------------------------------
    let preview_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();
    let preview_title = gtk4::Label::builder().xalign(0.0).build();
    preview_title.add_css_class("heading");

    let list = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .build();
    list.add_css_class("boxed-list");

    let actions = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .halign(gtk4::Align::End)
        .build();
    let discard = gtk4::Button::with_label("Discard");
    let use_action = gtk4::Button::with_label("Use recording");
    use_action.add_css_class("suggested-action");
    actions.append(&discard);
    actions.append(&use_action);

    preview_box.append(&preview_title);
    preview_box.append(&list);
    preview_box.append(&actions);

    stack.add_named(&ready, Some("ready"));
    stack.add_named(&recording_box, Some("recording"));
    stack.add_named(&preview_box, Some("preview"));
    stack.set_visible_child_name("ready");

    toolbar.set_content(Some(&stack));
    dialog.set_child(Some(&toolbar));

    let recorder = Rc::new(Recorder {
        dialog: dialog.clone(),
        parent: parent.clone(),
        stack,
        start_button: start,
        recording_meta,
        preview_title,
        preview_list: list,
        toast: toast.clone(),
        events: RefCell::new(Vec::new()),
        cancel_flag: RefCell::new(None),
        started_at: RefCell::new(None),
        capturing: Cell::new(false),
        closed: Cell::new(false),
        on_use: Rc::new(on_use),
        on_recording: Rc::new(on_recording),
    });

    {
        let weak = Rc::downgrade(&recorder);
        recorder.start_button.connect_clicked(move |_| {
            if let Some(r) = weak.upgrade() {
                r.start_capture();
            }
        });
    }
    {
        let weak = Rc::downgrade(&recorder);
        stop.connect_clicked(move |_| {
            if let Some(r) = weak.upgrade() {
                r.stop_capture();
            }
        });
    }
    {
        let weak = Rc::downgrade(&recorder);
        discard.connect_clicked(move |_| {
            if let Some(r) = weak.upgrade() {
                r.dialog.close();
            }
        });
    }
    {
        let weak = Rc::downgrade(&recorder);
        use_action.connect_clicked(move |_| {
            if let Some(r) = weak.upgrade() {
                r.use_recording();
            }
        });
    }
    {
        let weak = Rc::downgrade(&recorder);
        recorder.dialog.connect_closed(move |_| {
            if let Some(r) = weak.upgrade() {
                r.handle_closed();
            }
        });
    }

    recorder.dialog.present(Some(parent));
    recorder
}

impl Recorder {
    pub fn is_closed(&self) -> bool {
        self.closed.get()
    }

    pub fn is_recording(&self) -> bool {
        self.capturing.get() && !self.closed.get()
    }

    /// Bring the dialog to the front if it is already open.
    pub fn focus(&self) {
        if self.closed.get() {
            return;
        }
        if self.dialog.is_visible() {
            self.dialog.grab_focus();
        } else {
            self.dialog.present(Some(&self.parent));
        }
    }

    /// Show the preview page (called from control/UI state transitions when
    /// the dialog is already open). Kept private to capture completion.
    fn release_capture(&self) {
        if self.capturing.replace(false) {
            let _ = (self.on_recording)(false);
        }
    }

    /// Start capture for this dialog. Single-flight; returns false when
    /// already capturing, closed, lacking permission, or playback is active.
    pub fn start_capture(self: &Rc<Self>) -> bool {
        if self.closed.get() || self.capturing.get() {
            return false;
        }
        let permissions = LinuxBackend.permissions();
        if !permissions.can_capture() {
            let text = if permissions.guidance.is_empty() {
                "Input capture permission is required".to_string()
            } else {
                permissions.guidance.join(" ")
            };
            self.toast.add_toast(libadwaita::Toast::new(&text));
            return false;
        }
        if !(self.on_recording)(true) {
            self.toast.add_toast(libadwaita::Toast::new(
                "Cannot record while a macro is playing",
            ));
            return false;
        }
        self.capturing.set(true);
        if let Some(old) = self.cancel_flag.borrow().as_ref() {
            old.store(true, Ordering::Relaxed);
        }
        self.events.borrow_mut().clear();
        *self.started_at.borrow_mut() = Some(Instant::now());
        self.stack.set_visible_child_name("recording");
        self.recording_meta.set_label("00:00 · 0 events");
        self.start_button.set_sensitive(false);

        let cancel = Arc::new(AtomicBool::new(false));
        *self.cancel_flag.borrow_mut() = Some(cancel.clone());
        let (event_tx, event_rx) = mpsc::channel::<InputEvent>();
        let (done_tx, done_rx) = mpsc::channel::<Result<(), String>>();
        std::thread::spawn(move || {
            let backend = LinuxBackend;
            let result = backend
                .capture_streaming(&CaptureConfig::default(), &cancel, event_tx)
                .map_err(|e| e.to_string());
            let _ = done_tx.send(result);
        });

        self.spawn_poller(event_rx, done_rx);
        true
    }

    /// Request capture stop; the poller drains remaining input and shows the
    /// preview once the capture thread finishes.
    pub fn stop_capture(&self) {
        if self.closed.get() {
            return;
        }
        if let Some(flag) = self.cancel_flag.borrow().as_ref() {
            flag.store(true, Ordering::Relaxed);
        }
    }

    fn handle_closed(&self) {
        self.closed.set(true);
        if let Some(flag) = self.cancel_flag.borrow().as_ref() {
            flag.store(true, Ordering::Relaxed);
        }
        self.release_capture();
    }

    fn use_recording(&self) {
        if self.capturing.get() || self.closed.get() {
            return;
        }
        let recording = Recording::new(self.events.borrow().clone());
        match (self.on_use)(recording) {
            Ok(()) => {
                self.dialog.close();
            }
            Err(e) => {
                // Keep the preview and captured events so the user can retry
                // or discard instead of losing the recording on a save error.
                self.toast.add_toast(libadwaita::Toast::new(&e));
            }
        }
    }

    fn spawn_poller(
        self: &Rc<Self>,
        event_rx: mpsc::Receiver<InputEvent>,
        done_rx: mpsc::Receiver<Result<(), String>>,
    ) {
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(50), move || {
            let Some(this) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if this.closed.get() {
                return glib::ControlFlow::Break;
            }
            // Drain captured events. Reserved F8/F9 control keys are never
            // part of the recorded timeline.
            while let Ok(event) = event_rx.try_recv() {
                if keep_recorded_event(&event) {
                    this.events.borrow_mut().push(event);
                }
            }
            if let Some(started) = *this.started_at.borrow() {
                let elapsed_us = started.elapsed().as_micros() as u64;
                this.recording_meta.set_label(&format!(
                    "{} · {} events",
                    format_duration_us(elapsed_us),
                    this.events.borrow().len()
                ));
            }
            match done_rx.try_recv() {
                Ok(Ok(())) => {
                    // Final drain: events sent just before capture returned
                    // may not have been collected yet.
                    while let Ok(event) = event_rx.try_recv() {
                        if keep_recorded_event(&event) {
                            this.events.borrow_mut().push(event);
                        }
                    }
                    this.release_capture();
                    this.start_button.set_sensitive(true);
                    show_preview(
                        &this.stack,
                        &this.preview_title,
                        &this.preview_list,
                        &this.events.borrow(),
                    );
                    glib::ControlFlow::Break
                }
                Ok(Err(e)) => {
                    this.release_capture();
                    this.start_button.set_sensitive(true);
                    this.stack.set_visible_child_name("ready");
                    this.toast
                        .add_toast(libadwaita::Toast::new(&format!("Recording failed: {e}")));
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    this.release_capture();
                    this.start_button.set_sensitive(true);
                    this.stack.set_visible_child_name("ready");
                    this.toast
                        .add_toast(libadwaita::Toast::new("Recording stopped unexpectedly"));
                    glib::ControlFlow::Break
                }
            }
        });
    }
}

fn show_preview(
    stack: &gtk4::Stack,
    title: &gtk4::Label,
    list: &gtk4::ListBox,
    events: &[InputEvent],
) {
    let duration_us = events.last().map(|e| e.at_us()).unwrap_or(0);
    title.set_label(&format!(
        "{} events · {}",
        events.len(),
        format_duration_us(duration_us)
    ));

    while let Some(row) = list.row_at_index(0) {
        list.remove(&row);
    }
    let mut keys = 0usize;
    let mut buttons = 0usize;
    let mut moves = 0usize;
    let mut scrolls = 0usize;
    for event in events {
        match event {
            InputEvent::Key { action, .. } => {
                if *action == phantom_common::KeyAction::Press {
                    keys += 1;
                }
            }
            InputEvent::Button { action, .. } => {
                if *action == phantom_common::ButtonAction::Press {
                    buttons += 1;
                }
            }
            InputEvent::PointerMove { .. } => moves += 1,
            InputEvent::Scroll { .. } => scrolls += 1,
        }
    }
    for (label, count) in [
        ("Keyboard", keys),
        ("Mouse buttons", buttons),
        ("Mouse movement", moves),
        ("Scroll", scrolls),
    ] {
        if count == 0 {
            continue;
        }
        let row = libadwaita::ActionRow::builder()
            .title(label)
            .subtitle(format!("{count} events"))
            .build();
        list.append(&row);
    }
    if events.is_empty() {
        let row = libadwaita::ActionRow::builder()
            .title("Nothing captured")
            .subtitle("No input events were recorded")
            .build();
        list.append(&row);
    }
    stack.set_visible_child_name("preview");
}

#[cfg(test)]
mod tests {
    use super::*;
    use phantom_common::{ButtonAction, KeyAction, MouseButton, PointerMotion};

    #[test]
    fn filters_reserved_keys_and_keeps_other_events() {
        let reserved = [
            InputEvent::Key {
                at_us: 1,
                action: KeyAction::Press,
                code: 66,
            },
            InputEvent::Key {
                at_us: 2,
                action: KeyAction::Release,
                code: 66,
            },
            InputEvent::Key {
                at_us: 3,
                action: KeyAction::Press,
                code: 67,
            },
            InputEvent::Key {
                at_us: 4,
                action: KeyAction::Release,
                code: 67,
            },
        ];
        for event in &reserved {
            assert!(!keep_recorded_event(event), "{event:?}");
        }
        let kept = [
            InputEvent::Key {
                at_us: 5,
                action: KeyAction::Press,
                code: 30,
            },
            InputEvent::PointerMove {
                at_us: 6,
                motion: PointerMotion::Relative { dx: 5, dy: -3 },
            },
            InputEvent::Button {
                at_us: 7,
                action: ButtonAction::Press,
                button: MouseButton::Left,
            },
            InputEvent::Scroll {
                at_us: 8,
                dx: 0,
                dy: 1,
            },
        ];
        for event in &kept {
            assert!(keep_recorded_event(event), "{event:?}");
        }
    }
}
