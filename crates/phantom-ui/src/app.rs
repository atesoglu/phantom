use crate::editor::Editor;
use crate::engine::{self, ControlAction, Engine, PlayDecision};
use crate::recorder;
use crate::sidebar::{Sidebar, ToggleFn};
use gtk4::prelude::*;
use libadwaita::prelude::*;
use phantom_common::{Macro, MacroId, Recording};
use phantom_core::MacroStore;
use phantom_input::{InputBackend, LinuxBackend, PermissionReport};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

fn capture_permission_message(permissions: &PermissionReport) -> String {
    if permissions.guidance.is_empty() {
        "Input capture permission is required".to_string()
    } else {
        permissions.guidance.join(" ")
    }
}

pub fn build_window(app: &libadwaita::Application) -> libadwaita::ApplicationWindow {
    let window = libadwaita::ApplicationWindow::builder()
        .application(app)
        .title("Phantom")
        .default_width(960)
        .default_height(680)
        .build();
    // Wayland resolves the app icon from the installed desktop entry; the icon
    // name also covers X11 and other compositors.
    window.set_icon_name(Some("dev.atesoglu.phantom"));

    let toast = libadwaita::ToastOverlay::new();
    let store = Arc::new(MacroStore::new(None));
    let engine = Arc::new(Engine::start(store.clone()));
    let permissions = LinuxBackend.permissions();

    // Initial load.
    let mut macros: Vec<Macro> = Vec::new();
    let mut load_errors: Vec<String> = Vec::new();
    match store.load_all() {
        Ok(report) => {
            macros = report.macros;
            for e in &report.errors {
                load_errors.push(e.to_string());
            }
        }
        Err(e) => load_errors.push(format!("{e:#}")),
    }
    engine.set_macros(macros.clone());

    let macros_cell: Rc<RefCell<Vec<Macro>>> = Rc::new(RefCell::new(macros));
    let selected: Rc<RefCell<Option<MacroId>>> = Rc::new(RefCell::new(None));
    let sidebar_cell: Rc<RefCell<Option<Rc<Sidebar>>>> = Rc::new(RefCell::new(None));
    let editor_cell: Rc<RefCell<Option<Rc<Editor>>>> = Rc::new(RefCell::new(None));
    let recorder_cell: Rc<RefCell<Option<Rc<recorder::Recorder>>>> = Rc::new(RefCell::new(None));

    // Sidebar enable toggle: persist immediately.
    let on_toggle: ToggleFn = {
        let store = store.clone();
        let engine = engine.clone();
        let macros_cell = macros_cell.clone();
        let toast = toast.clone();
        // Guards the revert below: set_active re-enters this handler
        // synchronously, and a persistently failing store must not flip
        // the switch back and forth forever.
        let reverting = Rc::new(std::cell::Cell::new(false));
        Rc::new(move |id, enabled, switch| {
            if reverting.get() {
                reverting.set(false);
                return true;
            }
            match store.set_enabled(&id, enabled) {
                Ok(true) => {
                    if let Some(m) = macros_cell.borrow_mut().iter_mut().find(|m| m.id == id) {
                        m.enabled = enabled;
                    }
                    engine.set_macros(macros_cell.borrow().clone());
                    switch.set_tooltip_text(Some(if enabled { "Enabled" } else { "Disabled" }));
                    true
                }
                Ok(false) => {
                    toast.add_toast(libadwaita::Toast::new("Macro no longer exists"));
                    false
                }
                Err(e) => {
                    toast.add_toast(libadwaita::Toast::new(&format!("{e:#}")));
                    // Revert the switch without re-persisting: the guard
                    // makes the re-entrant call a no-op.
                    reverting.set(true);
                    switch.set_active(!enabled);
                    reverting.set(false);
                    false
                }
            }
        })
    };

    let refresh_sidebar: Rc<dyn Fn()> = {
        let sidebar_cell = sidebar_cell.clone();
        let macros_cell = macros_cell.clone();
        let on_toggle = on_toggle.clone();
        Rc::new(move || {
            if let Some(sidebar) = sidebar_cell.borrow().as_ref() {
                sidebar.refresh(&macros_cell.borrow(), on_toggle.clone());
            }
        })
    };

    let select_macro: Rc<dyn Fn(MacroId)> = {
        let editor_cell = editor_cell.clone();
        let macros_cell = macros_cell.clone();
        let selected = selected.clone();
        Rc::new(move |id| {
            *selected.borrow_mut() = Some(id);
            let macro_snapshot = macros_cell.borrow().iter().find(|m| m.id == id).cloned();
            if let (Some(editor), Some(macro_)) = (editor_cell.borrow().clone(), macro_snapshot) {
                editor.show(&macro_);
            }
        })
    };

    // New macro (sidebar + button).
    let sidebar_ui = Sidebar::build({
        let store = store.clone();
        let engine = engine.clone();
        let macros_cell = macros_cell.clone();
        let refresh_sidebar = refresh_sidebar.clone();
        let select_macro = select_macro.clone();
        let toast = toast.clone();
        let sidebar_cell = sidebar_cell.clone();
        move || {
            let mut macro_ = Macro::new("Untitled macro");
            match store.save(&mut macro_) {
                Ok(()) => {
                    let id = macro_.id;
                    macros_cell.borrow_mut().push(macro_);
                    engine.set_macros(macros_cell.borrow().clone());
                    refresh_sidebar();
                    select_macro(id);
                    if let Some(sidebar) = sidebar_cell.borrow().as_ref() {
                        let index = sidebar.ids.borrow().iter().position(|&m| m == id);
                        if let Some(row) = index.and_then(|i| sidebar.list.row_at_index(i as i32)) {
                            sidebar.list.select_row(Some(&row));
                        }
                    }
                }
                Err(e) => toast.add_toast(libadwaita::Toast::new(&format!("{e:#}"))),
            }
        }
    });
    let sidebar_ui = Rc::new(sidebar_ui);
    *sidebar_cell.borrow_mut() = Some(sidebar_ui.clone());

    let editor = Editor::build(&toast, &permissions);
    *editor_cell.borrow_mut() = Some(editor.clone());

    // Editor auto-save callback: persist immediately and refresh engine +
    // sidebar in place; never call `editor.show()` back (it would move the
    // cursor and reset the fields the user is editing).
    editor.set_on_change({
        let store = store.clone();
        let engine = engine.clone();
        let macros_cell = macros_cell.clone();
        let refresh_sidebar = refresh_sidebar.clone();
        Rc::new(move |updated: &mut Macro| -> Result<(), String> {
            let mut to_save = updated.clone();
            store.save(&mut to_save).map_err(|e| format!("{e:#}"))?;
            {
                let mut list = macros_cell.borrow_mut();
                if let Some(existing) = list.iter_mut().find(|m| m.id == to_save.id) {
                    *existing = to_save.clone();
                } else {
                    list.push(to_save.clone());
                }
            }
            *updated = to_save;
            engine.set_macros(macros_cell.borrow().clone());
            refresh_sidebar();
            Ok(())
        })
    });

    let open_recorder: Rc<dyn Fn(bool)> = {
        let window = window.clone();
        let toast = toast.clone();
        let store = store.clone();
        let engine = engine.clone();
        let macros_cell = macros_cell.clone();
        let selected = selected.clone();
        let refresh_sidebar = refresh_sidebar.clone();
        let editor_cell = editor_cell.clone();
        let recorder_cell = recorder_cell.clone();
        Rc::new(move |auto_start: bool| {
            let existing = recorder_cell
                .borrow()
                .as_ref()
                .filter(|r| !r.is_closed())
                .cloned();
            if let Some(existing) = existing {
                existing.focus();
                if auto_start {
                    existing.start_capture();
                }
                return;
            }
            let Some(target_id) = *selected.borrow() else {
                toast.add_toast(libadwaita::Toast::new("Select a macro before recording"));
                return;
            };
            let on_use = {
                let store = store.clone();
                let engine = engine.clone();
                let macros_cell = macros_cell.clone();
                let refresh_sidebar = refresh_sidebar.clone();
                let editor_cell = editor_cell.clone();
                let toast = toast.clone();
                move |recording: Recording| -> Result<(), String> {
                    let saved = match store.save_recording(&recording) {
                        Ok(saved) => saved,
                        Err(e) => return Err(format!("{e:#}")),
                    };
                    let old_recording_id = {
                        let mut list = macros_cell.borrow_mut();
                        let Some(index) = list.iter().position(|m| m.id == target_id) else {
                            drop(list);
                            let _ = store.delete_recording(&saved.id);
                            return Err("Macro no longer exists".to_string());
                        };
                        let old_id = list[index].recording.map(|r| r.id);
                        let mut candidate = list[index].clone();
                        candidate.recording = Some(saved);
                        match store.save(&mut candidate) {
                            Ok(()) => {
                                list[index] = candidate;
                                old_id
                            }
                            Err(e) => {
                                drop(list);
                                let _ = store.delete_recording(&saved.id);
                                return Err(format!("{e:#}"));
                            }
                        }
                    };
                    if let Some(old_id) = old_recording_id {
                        if old_id != saved.id {
                            let _ = store.delete_recording(&old_id);
                        }
                    }
                    engine.set_macros(macros_cell.borrow().clone());
                    refresh_sidebar();
                    if let Some(ed) = editor_cell.borrow().as_ref() {
                        let updated = macros_cell
                            .borrow()
                            .iter()
                            .find(|m| m.id == target_id)
                            .cloned();
                        if let Some(updated) = updated {
                            ed.show(&updated);
                        }
                    }
                    toast.add_toast(libadwaita::Toast::new("Recording attached"));
                    Ok(())
                }
            };
            let on_recording = {
                let engine = engine.clone();
                move |active: bool| engine.try_set_recording(active)
            };
            let recorder = recorder::present(&window, &toast, on_use, on_recording);
            if auto_start {
                recorder.start_capture();
            }
            *recorder_cell.borrow_mut() = Some(recorder);
        })
    };

    editor.set_on_record({
        let open_recorder = open_recorder.clone();
        move || {
            open_recorder(false);
        }
    });

    editor.set_on_test({
        let engine = engine.clone();
        let selected = selected.clone();
        let macros_cell = macros_cell.clone();
        let toast = toast.clone();
        move || {
            let Some(id) = *selected.borrow() else {
                return;
            };
            let name = macros_cell
                .borrow()
                .iter()
                .find(|m| m.id == id)
                .map(|m| m.name.clone())
                .unwrap_or_else(|| "Macro".to_string());
            match engine.run_macro(&id) {
                Ok(()) => toast.add_toast(libadwaita::Toast::new(&format!("Testing {name}…"))),
                Err(e) => toast.add_toast(libadwaita::Toast::new(&e)),
            }
        }
    });

    editor.set_on_delete({
        let window = window.clone();
        let toast = toast.clone();
        let store = store.clone();
        let engine = engine.clone();
        let macros_cell = macros_cell.clone();
        let selected = selected.clone();
        let refresh_sidebar = refresh_sidebar.clone();
        let editor_cell = editor_cell.clone();
        let select_macro = select_macro.clone();
        let sidebar_cell = sidebar_cell.clone();
        move || {
            let Some(id) = *selected.borrow() else {
                return;
            };
            let name = macros_cell
                .borrow()
                .iter()
                .find(|m| m.id == id)
                .map(|m| m.name.clone())
                .unwrap_or_else(|| "this macro".to_string());
            let dialog = libadwaita::AlertDialog::new(
                Some(&format!("Delete “{name}”?")),
                Some("Its recorded input will also be deleted. This cannot be undone."),
            );
            dialog.add_response("cancel", "Cancel");
            dialog.add_response("delete", "Delete");
            dialog.set_response_appearance("delete", libadwaita::ResponseAppearance::Destructive);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");
            {
                let store = store.clone();
                let engine = engine.clone();
                let macros_cell = macros_cell.clone();
                let selected = selected.clone();
                let refresh_sidebar = refresh_sidebar.clone();
                let editor_cell = editor_cell.clone();
                let select_macro = select_macro.clone();
                let sidebar_cell = sidebar_cell.clone();
                let toast = toast.clone();
                dialog.connect_response(None, move |_, response| {
                    if response != "delete" {
                        return;
                    }
                    match store.remove(&id) {
                        Ok(()) => {
                            macros_cell.borrow_mut().retain(|m| m.id != id);
                            let _ = store.cleanup_orphan_recordings();
                            engine.set_macros(macros_cell.borrow().clone());
                            refresh_sidebar();
                            toast.add_toast(libadwaita::Toast::new("Macro deleted"));
                            match macros_cell.borrow().first().map(|m| m.id) {
                                Some(next_id) => {
                                    select_macro(next_id);
                                    if let Some(sidebar) = sidebar_cell.borrow().as_ref() {
                                        if let Some(row) = sidebar.list.row_at_index(0) {
                                            sidebar.list.select_row(Some(&row));
                                        }
                                    }
                                }
                                None => {
                                    *selected.borrow_mut() = None;
                                    if let Some(ed) = editor_cell.borrow().as_ref() {
                                        ed.show_empty();
                                    }
                                }
                            }
                        }
                        Err(e) => toast.add_toast(libadwaita::Toast::new(&format!("{e:#}"))),
                    }
                });
            }
            dialog.present(Some(&window));
        }
    });

    let split = libadwaita::NavigationSplitView::new();
    split.set_sidebar(Some(&sidebar_ui.page));
    split.set_content(Some(&editor.page));
    split.set_min_sidebar_width(280.0);
    split.set_max_sidebar_width(360.0);
    split.set_sidebar_width_fraction(0.28);

    let breakpoint = libadwaita::Breakpoint::new(libadwaita::BreakpointCondition::new_length(
        libadwaita::BreakpointConditionLengthType::MaxWidth,
        520.0,
        libadwaita::LengthUnit::Sp,
    ));
    let collapsed = glib::Value::from(true);
    breakpoint.add_setter(&split, "collapsed", Some(&collapsed));
    window.add_breakpoint(breakpoint);

    {
        let sidebar_ids = sidebar_ui.ids.clone();
        let select_macro = select_macro.clone();
        let split = split.clone();
        sidebar_ui.list.connect_row_selected(move |_, row| {
            let Some(row) = row else { return };
            let index = row.index() as usize;
            let ids = sidebar_ids.borrow();
            if let Some(id) = ids.get(index).copied() {
                drop(ids);
                select_macro(id);
                if split.is_collapsed() {
                    split.set_show_content(true);
                }
            }
        });
    }

    // Poll engine running/recording state for editor sensitivity and route
    // reserved F8/F9 control actions on the GTK main thread.
    {
        let engine = engine.clone();
        let editor_cell = editor_cell.clone();
        let recorder_cell = recorder_cell.clone();
        let open_recorder = open_recorder.clone();
        let selected = selected.clone();
        let macros_cell = macros_cell.clone();
        let toast = toast.clone();
        let permissions = permissions.clone();
        glib::timeout_add_local(Duration::from_millis(40), move || {
            {
                let mut slot = recorder_cell.borrow_mut();
                if slot.as_ref().is_some_and(|r| r.is_closed()) {
                    *slot = None;
                }
            }
            if let Some(ed) = editor_cell.borrow().as_ref() {
                ed.set_busy(engine.is_running() || engine.is_recording());
            }
            for action in engine.take_controls() {
                match action {
                    ControlAction::Record => {
                        if engine.is_running() {
                            continue;
                        }
                        let existing = recorder_cell
                            .borrow()
                            .as_ref()
                            .filter(|r| !r.is_closed())
                            .cloned();
                        if let Some(rec) = existing {
                            if rec.is_recording() {
                                rec.focus();
                                rec.stop_capture();
                            } else if permissions.can_capture() {
                                rec.focus();
                                rec.start_capture();
                            } else {
                                toast.add_toast(libadwaita::Toast::new(
                                    &capture_permission_message(&permissions),
                                ));
                            }
                        } else if !permissions.can_capture() {
                            toast.add_toast(libadwaita::Toast::new(&capture_permission_message(
                                &permissions,
                            )));
                        } else {
                            open_recorder(true);
                        }
                    }
                    ControlAction::Play => {
                        let decision = engine::decide_play(
                            engine.is_recording(),
                            engine.is_running(),
                            *selected.borrow(),
                        );
                        match decision {
                            PlayDecision::Ignore => {}
                            PlayDecision::Stop => engine.stop_current(),
                            PlayDecision::Play(id) => {
                                let name = macros_cell
                                    .borrow()
                                    .iter()
                                    .find(|m| m.id == id)
                                    .map(|m| m.name.clone())
                                    .unwrap_or_else(|| "Macro".to_string());
                                match engine.run_macro(&id) {
                                    Ok(()) => toast.add_toast(libadwaita::Toast::new(&format!(
                                        "Playing {name}…"
                                    ))),
                                    Err(e) => {
                                        toast.add_toast(libadwaita::Toast::new(&e));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            glib::ControlFlow::Continue
        });
    }

    // Initial population + selection.
    refresh_sidebar();
    if let Some(first) = macros_cell.borrow().first().map(|m| m.id) {
        select_macro(first);
        if let Some(row) = sidebar_ui.list.row_at_index(0) {
            sidebar_ui.list.select_row(Some(&row));
        }
    } else {
        editor.show_empty();
    }

    if !load_errors.is_empty() {
        toast.add_toast(libadwaita::Toast::new(&format!(
            "{} macro file(s) could not be loaded: {}",
            load_errors.len(),
            load_errors[0]
        )));
    }
    if !permissions.all_ok() {
        // The editor banner already explains; keep startup toast-free.
    }

    toast.set_child(Some(&split));
    window.set_content(Some(&toast));

    // Keep the engine alive for the window's lifetime: it is stopped when
    // the window (and its contents) are dropped via the timeout closure
    // above holding a clone — for v1 the engine lives until process exit.
    let _ = &engine;

    window
}
