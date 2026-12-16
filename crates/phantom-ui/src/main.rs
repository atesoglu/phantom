mod app;
mod editor;
mod engine;
mod recorder;
mod sidebar;

use gtk4::prelude::*;

fn main() {
    let app = libadwaita::Application::builder()
        .application_id("dev.atesoglu.phantom")
        .build();

    app.connect_activate(|app| {
        app::build_window(app).present();
    });

    app.run();
}
