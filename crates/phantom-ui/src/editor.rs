use crate::engine::is_reserved_chord;
use gtk4::prelude::*;
use libadwaita::prelude::*;
use phantom_common::{CronExpr, KeyChord, Macro, Trigger, MAX_NAME_CHARS};
use phantom_input::{chord_codes, PermissionReport};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub type ChangeFn = Rc<dyn Fn(&mut Macro) -> Result<(), String>>;
type CallbackCell = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

pub struct Editor {
    pub page: libadwaita::NavigationPage,
    title: libadwaita::WindowTitle,
    name_row: libadwaita::EntryRow,
    trigger_combo: libadwaita::ComboRow,
    trigger_value: libadwaita::EntryRow,
    cron_preview: gtk4::Label,
    record_button: gtk4::Button,
    test_button: gtk4::Button,
    delete_button: gtk4::Button,
    input_group: libadwaita::PreferencesGroup,
    input_rows: RefCell<Vec<gtk4::Widget>>,
    updating: Cell<bool>,
    current: Rc<RefCell<Option<Macro>>>,
    can_replay: Cell<bool>,
    busy: Cell<bool>,
    test_wanted: Cell<bool>,
    toast: libadwaita::ToastOverlay,
    on_change: Rc<RefCell<Option<ChangeFn>>>,
    on_record: CallbackCell,
    on_test: CallbackCell,
    on_delete: CallbackCell,
}

impl Editor {
    pub fn build(toast: &libadwaita::ToastOverlay, permissions: &PermissionReport) -> Rc<Self> {
        let title = libadwaita::WindowTitle::new("Macro", "");
        let header = libadwaita::HeaderBar::new();
        header.set_title_widget(Some(&title));

        let delete_button = gtk4::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Delete macro")
            .build();
        delete_button.add_css_class("flat");
        header.pack_end(&delete_button);

        let banner = libadwaita::Banner::new("Input access is needed for recording and testing.");
        banner.set_revealed(!permissions.all_ok());
        banner.set_button_label(Some("Details"));
        {
            let toast = toast.clone();
            let guidance = permissions.guidance.join(" ");
            banner.connect_button_clicked(move |_| {
                let text = if guidance.is_empty() {
                    "Recording needs read access to /dev/input/event* and replay needs \
                     write access to /dev/uinput (usually the `input` group)."
                        .to_string()
                } else {
                    guidance.clone()
                };
                toast.add_toast(libadwaita::Toast::new(&text));
            });
        }

        let page_view = libadwaita::PreferencesPage::new();

        let general = libadwaita::PreferencesGroup::builder()
            .title("General")
            .build();
        let name_row = libadwaita::EntryRow::builder()
            .title("Name")
            .text("Macro")
            .build();
        general.add(&name_row);

        let trigger_group = libadwaita::PreferencesGroup::builder()
            .title("Trigger")
            .build();
        let trigger_model = gtk4::StringList::new(&["None", "Hotkey", "Schedule"]);
        let trigger_combo = libadwaita::ComboRow::builder()
            .title("Type")
            .model(&trigger_model)
            .selected(0)
            .build();
        let trigger_value = libadwaita::EntryRow::builder().title("Trigger").build();
        let cron_preview = gtk4::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .margin_start(12)
            .margin_end(12)
            .margin_top(6)
            .margin_bottom(6)
            .visible(false)
            .build();
        cron_preview.add_css_class("dim-label");
        cron_preview.add_css_class("caption");
        trigger_group.add(&trigger_combo);
        trigger_group.add(&trigger_value);
        trigger_group.add(&cron_preview);

        let input_group = libadwaita::PreferencesGroup::builder()
            .title("Input")
            .build();
        let group_actions = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .build();

        let record_button = gtk4::Button::builder()
            .icon_name("media-record-symbolic")
            .tooltip_text("Record input…")
            .build();
        record_button.add_css_class("flat");

        let test_button = gtk4::Button::builder()
            .icon_name("view-reveal-symbolic")
            .build();
        test_button.add_css_class("flat");
        test_button.set_sensitive(false);

        group_actions.append(&record_button);
        group_actions.append(&test_button);
        input_group.set_header_suffix(Some(&group_actions));

        page_view.add(&general);
        page_view.add(&trigger_group);
        page_view.add(&input_group);

        let current_cell: Rc<RefCell<Option<Macro>>> = Rc::new(RefCell::new(None));
        let on_change_cb: Rc<RefCell<Option<ChangeFn>>> = Rc::new(RefCell::new(None));
        let on_record_cb: CallbackCell = Rc::new(RefCell::new(None));
        let on_test_cb: CallbackCell = Rc::new(RefCell::new(None));
        let on_delete_cb: CallbackCell = Rc::new(RefCell::new(None));

        let editor = Rc::new(Self {
            page: libadwaita::NavigationPage::builder().title("Macro").build(),
            title,
            name_row,
            trigger_combo,
            trigger_value,
            cron_preview,
            record_button,
            test_button,
            delete_button,
            input_group,
            input_rows: RefCell::new(Vec::new()),
            updating: Cell::new(false),
            current: current_cell,
            can_replay: Cell::new(permissions.can_replay()),
            busy: Cell::new(false),
            test_wanted: Cell::new(false),
            toast: toast.clone(),
            on_change: on_change_cb,
            on_record: on_record_cb,
            on_test: on_test_cb,
            on_delete: on_delete_cb,
        });

        // Field changes auto-save. The trigger value commits on Enter or
        // focus loss so a partial chord never becomes a live global hotkey.
        {
            let weak = Rc::downgrade(&editor);
            editor.name_row.connect_changed(move |_| {
                if let Some(ed) = weak.upgrade() {
                    ed.name_changed();
                }
            });
        }
        {
            let weak = Rc::downgrade(&editor);
            editor.name_row.connect_entry_activated(move |_| {
                if let Some(ed) = weak.upgrade() {
                    ed.name_activated();
                }
            });
        }
        {
            let weak = Rc::downgrade(&editor);
            let controller = gtk4::EventControllerFocus::new();
            controller.connect_leave(move |_| {
                if let Some(ed) = weak.upgrade() {
                    ed.name_activated();
                }
            });
            editor.name_row.add_controller(controller);
        }
        {
            let weak = Rc::downgrade(&editor);
            editor.trigger_combo.connect_selected_notify(move |_| {
                if let Some(ed) = weak.upgrade() {
                    ed.trigger_kind_changed();
                }
            });
        }
        {
            let weak = Rc::downgrade(&editor);
            editor.trigger_value.connect_changed(move |_| {
                if let Some(ed) = weak.upgrade() {
                    ed.trigger_text_changed();
                }
            });
        }
        {
            let weak = Rc::downgrade(&editor);
            editor.trigger_value.connect_entry_activated(move |_| {
                if let Some(ed) = weak.upgrade() {
                    ed.trigger_committed();
                }
            });
        }
        {
            let weak = Rc::downgrade(&editor);
            let controller = gtk4::EventControllerFocus::new();
            controller.connect_leave(move |_| {
                if let Some(ed) = weak.upgrade() {
                    ed.trigger_committed();
                }
            });
            editor.trigger_value.add_controller(controller);
        }
        {
            let weak = Rc::downgrade(&editor);
            editor.record_button.connect_clicked(move |_| {
                if let Some(ed) = weak.upgrade() {
                    if let Some(cb) = ed.on_record.borrow().clone() {
                        cb();
                    }
                }
            });
        }
        {
            let weak = Rc::downgrade(&editor);
            editor.test_button.connect_clicked(move |_| {
                if let Some(ed) = weak.upgrade() {
                    if let Some(cb) = ed.on_test.borrow().clone() {
                        cb();
                    }
                }
            });
        }
        {
            let weak = Rc::downgrade(&editor);
            editor.delete_button.connect_clicked(move |_| {
                if let Some(ed) = weak.upgrade() {
                    if let Some(cb) = ed.on_delete.borrow().clone() {
                        cb();
                    }
                }
            });
        }

        let toolbar = libadwaita::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.add_top_bar(&banner);
        toolbar.set_content(Some(&page_view));
        editor.page.set_child(Some(&toolbar));
        editor
    }

    pub fn set_on_change(&self, f: ChangeFn) {
        *self.on_change.borrow_mut() = Some(f);
    }

    pub fn set_on_record(&self, f: impl Fn() + 'static) {
        *self.on_record.borrow_mut() = Some(Rc::new(f));
    }

    pub fn set_on_test(&self, f: impl Fn() + 'static) {
        *self.on_test.borrow_mut() = Some(Rc::new(f));
    }

    pub fn set_on_delete(&self, f: impl Fn() + 'static) {
        *self.on_delete.borrow_mut() = Some(Rc::new(f));
    }

    fn commit(&self, mut updated: Macro) -> bool {
        let Some(cb) = self.on_change.borrow().clone() else {
            return false;
        };
        if let Err(e) = cb(&mut updated) {
            self.toast.add_toast(libadwaita::Toast::new(&e));
            return false;
        }
        *self.current.borrow_mut() = Some(updated.clone());
        self.update_header(&updated);
        true
    }

    fn update_header(&self, macro_: &Macro) {
        self.title.set_title(&macro_.name);
        let subtitle = match &macro_.trigger {
            Some(t) => t.summary(),
            None => "Manual only".to_string(),
        };
        self.title.set_subtitle(&subtitle);
    }

    fn name_changed(&self) {
        if self.updating.get() {
            return;
        }
        let name = self.name_row.text().to_string();
        let trimmed = name.trim();
        if let Some(err) = name_error(trimmed) {
            self.name_row.add_css_class("error");
            self.name_row.set_tooltip_text(Some(&err));
            return;
        }
        self.name_row.remove_css_class("error");
        self.name_row.set_tooltip_text(None);
        let Some(current) = self.current.borrow().clone() else {
            return;
        };
        if current.name == trimmed {
            return;
        }
        let mut updated = current;
        updated.name = trimmed.to_string();
        let _ = self.commit(updated);
    }

    fn name_activated(&self) {
        if self.updating.get() {
            return;
        }
        if let Some(err) = name_error(self.name_row.text().trim()) {
            self.name_row.add_css_class("error");
            self.toast.add_toast(libadwaita::Toast::new(&err));
        }
    }

    fn trigger_kind_changed(&self) {
        if self.updating.get() {
            return;
        }
        let kind = TriggerKind::from_index(self.trigger_combo.selected());
        let Some(current) = self.current.borrow().clone() else {
            self.sync_trigger_display(kind, false);
            return;
        };
        if current.trigger.is_some() {
            let previous_kind = TriggerKind::from_trigger(current.trigger.as_ref());
            let previous_text = trigger_text(current.trigger.as_ref());
            let mut updated = current;
            updated.trigger = None;
            if !self.commit(updated) {
                // Persisting None failed: restore the previous trigger's
                // combo/text/display so the UI still matches disk and engine.
                self.updating.set(true);
                self.trigger_combo.set_selected(previous_kind.index());
                self.trigger_value.set_text(&previous_text);
                self.updating.set(false);
                self.sync_trigger_display(previous_kind, true);
                return;
            }
        }
        self.updating.set(true);
        self.trigger_value.set_text("");
        self.updating.set(false);
        self.sync_trigger_display(kind, false);
    }

    fn trigger_text_changed(&self) {
        if self.updating.get() {
            return;
        }
        self.trigger_value.remove_css_class("error");
        let kind = TriggerKind::from_index(self.trigger_combo.selected());
        self.sync_trigger_display(kind, false);
    }

    fn trigger_committed(&self) {
        if self.updating.get() {
            return;
        }
        let kind = TriggerKind::from_index(self.trigger_combo.selected());
        if kind == TriggerKind::None {
            self.sync_trigger_display(kind, true);
            return;
        }
        let text = self.trigger_value.text().to_string();
        match parse_trigger(kind, &text) {
            Ok(Some(trigger)) => {
                let Some(current) = self.current.borrow().clone() else {
                    return;
                };
                if current.trigger.as_ref() == Some(&trigger) {
                    self.sync_trigger_display(kind, true);
                    return;
                }
                let mut updated = current;
                updated.trigger = Some(trigger);
                if self.commit(updated) {
                    self.sync_trigger_display(kind, true);
                } else {
                    self.sync_trigger_display(kind, false);
                }
            }
            Ok(None) => self.sync_trigger_display(kind, true),
            Err(_) => self.sync_trigger_display(kind, true),
        }
    }

    fn sync_trigger_display(&self, kind: TriggerKind, committed: bool) {
        let (sensitive, title) = kind.row_state();
        self.trigger_value.set_sensitive(sensitive);
        self.trigger_value.set_title(title);
        let preview = trigger_preview(kind, &self.trigger_value.text(), committed);
        self.cron_preview.set_visible(preview.visible);
        self.cron_preview.set_label(&preview.text);
        if preview.is_error {
            self.cron_preview.add_css_class("error");
            self.trigger_value.add_css_class("error");
        } else {
            self.cron_preview.remove_css_class("error");
            self.trigger_value.remove_css_class("error");
        }
    }

    pub fn refresh_test_button(&self) {
        let sensitive = self.test_wanted.get() && self.can_replay.get() && !self.busy.get();
        self.test_button.set_sensitive(sensitive);
        self.test_button.set_tooltip_text(Some(
            match (
                self.current.borrow().as_ref().and_then(|m| m.recording),
                self.can_replay.get(),
            ) {
                (None, _) => "Record input first",
                (_, false) => "Input access is required to test",
                _ => "Test macro",
            },
        ));
        self.record_button
            .set_sensitive(self.current.borrow().is_some() && !self.busy.get());
        self.delete_button
            .set_sensitive(self.current.borrow().is_some());
    }

    pub fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.refresh_test_button();
    }

    fn set_input_rows(&self, title: &str, subtitle: &str) {
        for row in self.input_rows.borrow().iter() {
            self.input_group.remove(row);
        }
        self.input_rows.borrow_mut().clear();
        let row: gtk4::Widget = libadwaita::ActionRow::builder()
            .title(title)
            .subtitle(subtitle)
            .build()
            .upcast();
        self.input_group.add(&row);
        self.input_rows.borrow_mut().push(row);
    }

    pub fn show(&self, macro_: &Macro) {
        self.updating.set(true);
        *self.current.borrow_mut() = Some(macro_.clone());
        self.update_header(macro_);
        self.name_row.set_sensitive(true);
        self.name_row.remove_css_class("error");
        self.name_row.set_tooltip_text(None);
        self.name_row.set_text(&macro_.name);

        let kind = TriggerKind::from_trigger(macro_.trigger.as_ref());
        let text = trigger_text(macro_.trigger.as_ref());
        self.trigger_combo.set_sensitive(true);
        self.trigger_combo.set_selected(kind.index());
        self.trigger_value.set_title(kind.row_state().1);
        self.trigger_value.set_text(&text);
        self.trigger_value.set_sensitive(kind.row_state().0);
        self.trigger_value.remove_css_class("error");
        self.cron_preview.remove_css_class("error");
        self.updating.set(false);
        self.sync_trigger_display(kind, true);

        match &macro_.recording {
            Some(recording) => {
                self.set_input_rows(
                    "Recorded input",
                    &format!(
                        "{} events · {}",
                        recording.event_count,
                        recording.duration_label()
                    ),
                );
                self.test_wanted.set(true);
            }
            None => {
                self.set_input_rows(
                    "No input recorded",
                    "Record input to give this macro steps to replay",
                );
                self.test_wanted.set(false);
            }
        }
        self.refresh_test_button();
    }

    pub fn show_empty(&self) {
        self.updating.set(true);
        *self.current.borrow_mut() = None;
        self.title.set_title("No macro selected");
        self.title.set_subtitle("");
        self.name_row.set_text("");
        self.name_row.set_sensitive(false);
        self.name_row.remove_css_class("error");
        self.name_row.set_tooltip_text(None);
        self.trigger_combo.set_sensitive(false);
        self.trigger_combo.set_selected(0);
        self.trigger_value.set_title("Trigger");
        self.trigger_value.set_text("");
        self.trigger_value.set_sensitive(false);
        self.trigger_value.remove_css_class("error");
        self.cron_preview.set_visible(false);
        self.cron_preview.remove_css_class("error");
        self.updating.set(false);
        self.set_input_rows("No input recorded", "Create a macro to record input");
        self.test_wanted.set(false);
        self.refresh_test_button();
    }
}

fn name_error(name: &str) -> Option<String> {
    if name.is_empty() {
        Some("Name cannot be empty".to_string())
    } else if name.chars().count() > MAX_NAME_CHARS {
        Some(format!("Name cannot exceed {MAX_NAME_CHARS} characters"))
    } else {
        None
    }
}

fn trigger_text(trigger: Option<&Trigger>) -> String {
    match trigger {
        Some(Trigger::Hotkey { keys }) => keys.as_str().to_string(),
        Some(Trigger::Schedule { cron }) => cron.as_str().to_string(),
        None => String::new(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerKind {
    None,
    Hotkey,
    Schedule,
}

impl TriggerKind {
    fn from_index(index: u32) -> Self {
        match index {
            1 => Self::Hotkey,
            2 => Self::Schedule,
            _ => Self::None,
        }
    }

    fn from_trigger(trigger: Option<&Trigger>) -> Self {
        match trigger {
            Some(Trigger::Hotkey { .. }) => Self::Hotkey,
            Some(Trigger::Schedule { .. }) => Self::Schedule,
            None => Self::None,
        }
    }

    fn index(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Hotkey => 1,
            Self::Schedule => 2,
        }
    }

    fn row_state(self) -> (bool, &'static str) {
        match self {
            Self::None => (false, "Trigger"),
            Self::Hotkey => (true, "Shortcut"),
            Self::Schedule => (true, "Cron schedule"),
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Hotkey => "Shortcut — e.g. Ctrl+Shift+H",
            Self::Schedule => "Cron schedule — 5 fields, e.g. `0 9 * * 1-5`",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct TriggerPreview {
    pub visible: bool,
    pub text: String,
    pub is_error: bool,
}

pub fn parse_trigger(kind: TriggerKind, text: &str) -> Result<Option<Trigger>, String> {
    match kind {
        TriggerKind::None => Ok(None),
        TriggerKind::Hotkey => {
            let keys = KeyChord::parse(text).map_err(|e| e.to_string())?;
            if is_reserved_chord(&keys) {
                return Err("F8 and F9 are reserved for recording and playback controls".into());
            }
            if chord_codes(&keys).is_none() {
                let bad = keys.as_str().rsplit('+').next().unwrap_or("key");
                return Err(format!("Unknown key `{bad}` in shortcut"));
            }
            Ok(Some(Trigger::Hotkey { keys }))
        }
        TriggerKind::Schedule => {
            let cron = CronExpr::parse(text).map_err(|e| e.to_string())?;
            Ok(Some(Trigger::Schedule { cron }))
        }
    }
}

pub fn trigger_preview(kind: TriggerKind, text: &str, committed: bool) -> TriggerPreview {
    if kind == TriggerKind::None {
        return TriggerPreview {
            visible: false,
            text: String::new(),
            is_error: false,
        };
    }
    // An empty field is never an error: show the neutral hint so switching
    // types or focusing the field does not paint red validation text.
    if text.trim().is_empty() {
        return TriggerPreview {
            visible: true,
            text: kind.hint().to_string(),
            is_error: false,
        };
    }
    match parse_trigger(kind, text) {
        Ok(Some(Trigger::Hotkey { keys })) => TriggerPreview {
            visible: true,
            text: format!("Shortcut: {}", keys.humanize()),
            is_error: false,
        },
        Ok(Some(Trigger::Schedule { cron })) => TriggerPreview {
            visible: true,
            text: cron.describe(),
            is_error: false,
        },
        Ok(None) => TriggerPreview {
            visible: true,
            text: kind.hint().to_string(),
            is_error: false,
        },
        Err(e) if committed => TriggerPreview {
            visible: true,
            text: e,
            is_error: true,
        },
        Err(_) => TriggerPreview {
            visible: true,
            text: kind.hint().to_string(),
            is_error: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_hides_preview_and_ignores_text() {
        let p = trigger_preview(TriggerKind::None, "not a cron", true);
        assert!(!p.visible);
        assert!(!p.is_error);
        assert!(parse_trigger(TriggerKind::None, "anything")
            .unwrap()
            .is_none());
    }

    #[test]
    fn hotkey_empty_does_not_show_cron_error() {
        // Regression: switching None -> Hotkey used to validate as cron.
        let p = trigger_preview(TriggerKind::Hotkey, "", true);
        assert!(p.visible);
        assert!(!p.is_error, "{:?}", p);
        assert!(!p.text.to_lowercase().contains("cron"), "{:?}", p);
        assert!(p.text.contains("Ctrl+Shift+H"));
    }

    #[test]
    fn hotkey_validates_known_keys_and_normalizes() {
        let t = parse_trigger(TriggerKind::Hotkey, "control + shift + h")
            .unwrap()
            .unwrap();
        match t {
            Trigger::Hotkey { keys } => assert_eq!(keys.as_str(), "ctrl+shift+h"),
            _ => panic!("wrong variant"),
        }
        let p = trigger_preview(TriggerKind::Hotkey, "ctrl+shift+h", true);
        assert_eq!(p.text, "Shortcut: Ctrl+Shift+H");

        let err = parse_trigger(TriggerKind::Hotkey, "ctrl+nosuchkey").unwrap_err();
        assert!(err.contains("Unknown key"), "{err}");
        let live = trigger_preview(TriggerKind::Hotkey, "ctrl+no", false);
        assert!(!live.is_error);
        let committed = trigger_preview(TriggerKind::Hotkey, "ctrl+nosuchkey", true);
        assert!(committed.is_error);
    }

    #[test]
    fn f8_f9_are_reserved_triggers() {
        for chord in ["f8", "f9", "ctrl+f8", "alt+f9"] {
            let err = parse_trigger(TriggerKind::Hotkey, chord).unwrap_err();
            assert!(err.contains("reserved"), "{chord}: {err}");
            assert!(trigger_preview(TriggerKind::Hotkey, chord, true).is_error);
        }
        assert!(parse_trigger(TriggerKind::Hotkey, "ctrl+shift+h").is_ok());
    }

    #[test]
    fn schedule_only_uses_cron_validation() {
        let p = trigger_preview(TriggerKind::Schedule, "0 9 * * 1-5", true);
        assert!(p.visible && !p.is_error);
        assert!(p.text.to_lowercase().contains("09:00"), "{:?}", p);
        let empty = trigger_preview(TriggerKind::Schedule, "", false);
        assert!(empty.visible && !empty.is_error);
        let bad = trigger_preview(TriggerKind::Schedule, "not cron", true);
        assert!(bad.is_error);
        assert!(bad.text.to_lowercase().contains("cron"), "{:?}", bad);
    }

    #[test]
    fn trigger_text_recovers_committed_values() {
        let hotkey = Trigger::Hotkey {
            keys: KeyChord::parse("ctrl+shift+h").unwrap(),
        };
        let schedule = Trigger::Schedule {
            cron: CronExpr::parse("0 9 * * 1-5").unwrap(),
        };
        assert_eq!(trigger_text(Some(&hotkey)), "ctrl+shift+h");
        assert_eq!(trigger_text(Some(&schedule)), "0 9 * * 1-5");
        assert_eq!(trigger_text(None), "");
    }
}
