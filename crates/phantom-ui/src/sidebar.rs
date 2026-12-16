use gtk4::prelude::*;
use gtk4::{Align, SelectionMode};
use libadwaita::prelude::*;
use phantom_common::{Macro, MacroId};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct SidebarRow {
    row: libadwaita::ActionRow,
    switch: gtk4::Switch,
}

pub struct Sidebar {
    pub page: libadwaita::NavigationPage,
    pub list: gtk4::ListBox,
    /// Macro ids aligned with the rows currently in `list`.
    pub ids: Rc<RefCell<Vec<MacroId>>>,
    rows: RefCell<Vec<SidebarRow>>,
    title: libadwaita::WindowTitle,
    search: gtk4::SearchEntry,
    empty_label: gtk4::Label,
    syncing: Rc<Cell<bool>>,
}

const MACRO_ICON: &str = "view-list-ordered-symbolic";

/// Toggle callback: (id, enabled, switch) -> true on success.
pub type ToggleFn = Rc<dyn Fn(MacroId, bool, &gtk4::Switch) -> bool>;

impl Sidebar {
    pub fn build(on_new: impl Fn() + 'static) -> Self {
        let title = libadwaita::WindowTitle::new("Phantom", "0 macros");
        let header = libadwaita::HeaderBar::new();
        header.set_title_widget(Some(&title));

        let new_button = gtk4::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("New macro")
            .build();
        new_button.add_css_class("flat");
        new_button.connect_clicked(move |_| on_new());
        header.pack_end(&new_button);

        let search = gtk4::SearchEntry::builder()
            .placeholder_text("Search macros")
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(12)
            .margin_end(12)
            .build();

        let list = gtk4::ListBox::builder()
            .selection_mode(SelectionMode::Single)
            .build();
        list.add_css_class("navigation-sidebar");

        {
            let list = list.clone();
            search.connect_search_changed(move |entry| {
                apply_filter(&list, &entry.text().to_lowercase());
            });
        }

        let empty_label = gtk4::Label::builder()
            .label("No macros yet.\nUse + to create one.")
            .justify(gtk4::Justification::Center)
            .margin_top(24)
            .margin_bottom(24)
            .build();
        empty_label.add_css_class("dim-label");
        empty_label.set_visible(false);

        let scrolled = gtk4::ScrolledWindow::builder()
            .vexpand(true)
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .child(&list)
            .build();

        let content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        content.append(&search);
        content.append(&empty_label);
        content.append(&scrolled);

        let toolbar = libadwaita::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&content));

        let page = libadwaita::NavigationPage::builder()
            .title("Phantom")
            .child(&toolbar)
            .build();

        Self {
            page,
            list,
            ids: Rc::new(RefCell::new(Vec::new())),
            rows: RefCell::new(Vec::new()),
            title,
            search,
            empty_label,
            syncing: Rc::new(Cell::new(false)),
        }
    }

    /// Update rows from `macros`, preserving the search filter. When the
    /// macro list itself is unchanged, rows are updated in place so selection
    /// and keyboard focus are not disturbed by auto-save refreshes.
    pub fn refresh(&self, macros: &[Macro], on_toggle: ToggleFn) {
        let same_ids = {
            let ids = self.ids.borrow();
            ids.len() == macros.len() && ids.iter().zip(macros).all(|(id, macro_)| *id == macro_.id)
        };
        if same_ids {
            for (entry, macro_) in self.rows.borrow().iter().zip(macros) {
                entry.row.set_title(&macro_.name);
                entry.row.set_subtitle(&macro_.row_subtitle());
                if entry.switch.is_active() != macro_.enabled {
                    self.syncing.set(true);
                    entry.switch.set_active(macro_.enabled);
                    self.syncing.set(false);
                }
                entry.switch.set_tooltip_text(Some(if macro_.enabled {
                    "Enabled"
                } else {
                    "Disabled"
                }));
            }
            self.empty_label.set_visible(macros.is_empty());
            self.title.set_subtitle(&format!("{} macros", macros.len()));
            apply_filter(&self.list, &self.search.text().to_lowercase());
            return;
        }

        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }
        self.ids.borrow_mut().clear();
        self.rows.borrow_mut().clear();

        for macro_ in macros {
            let row = libadwaita::ActionRow::builder()
                .title(&macro_.name)
                .subtitle(macro_.row_subtitle())
                .subtitle_lines(1)
                .activatable(true)
                .build();

            let icon = gtk4::Image::from_icon_name(MACRO_ICON);
            icon.add_css_class("dim-label");
            row.add_prefix(&icon);

            let switch = gtk4::Switch::builder()
                .active(macro_.enabled)
                .valign(Align::Center)
                .tooltip_text(if macro_.enabled {
                    "Enabled"
                } else {
                    "Disabled"
                })
                .build();
            {
                let on_toggle = on_toggle.clone();
                let syncing = self.syncing.clone();
                let id = macro_.id;
                switch.connect_active_notify(move |sw| {
                    if syncing.get() {
                        return;
                    }
                    on_toggle(id, sw.is_active(), sw);
                });
            }
            row.add_suffix(&switch);

            self.list.append(&row);
            self.rows.borrow_mut().push(SidebarRow { row, switch });
            self.ids.borrow_mut().push(macro_.id);
        }

        self.empty_label.set_visible(macros.is_empty());
        self.title.set_subtitle(&format!("{} macros", macros.len()));
        apply_filter(&self.list, &self.search.text().to_lowercase());
    }
}

fn apply_filter(list: &gtk4::ListBox, needle: &str) {
    let mut index = 0;
    while let Some(row) = list.row_at_index(index) {
        let visible = needle.is_empty()
            || row
                .downcast_ref::<libadwaita::ActionRow>()
                .map(|row| {
                    row.title().to_lowercase().contains(needle)
                        || row
                            .subtitle()
                            .map(|s| s.to_lowercase())
                            .unwrap_or_default()
                            .contains(needle)
                })
                .unwrap_or(true);
        row.set_visible(visible);
        index += 1;
    }
}
