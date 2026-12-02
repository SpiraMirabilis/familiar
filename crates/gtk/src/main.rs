//! GTK4 MU* client.

// Optional callback slots (`RefCell<Option<Box<dyn Fn(..)>>>`) are the norm in GTK code.
#![allow(clippy::type_complexity)]

mod app;
mod code_editor;
mod connect_dialog;
mod find_bar;
mod font_row;
mod images;
mod import;
mod input;
mod keyboard_page;
mod keys;
mod map_view;
mod media_player;
mod output;
mod palette;
mod preferences_dialog;
mod puppet_view;
mod rules_dialog;
mod session;
mod stats_pane;
mod tilemap_view;
#[cfg(feature = "webview")]
mod webview;
mod window;
mod world_dialog;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

use adw::prelude::*;
use gtk::glib;

pub const APP_NAME: &str = familiar_config::APP_NAME;
pub const APP_ID: &str = "io.github.SpiraMirabilis.Familiar";

/// The tokio runtime that runs network sessions. GTK stays on the main thread.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("familiar-net")
            .enable_all()
            .build()
            .expect("failed to start the tokio runtime")
    })
}

fn main() -> glib::ExitCode {
    glib::set_application_name(APP_NAME);
    for message in familiar_config::migrate_old_dirs() {
        eprintln!("{message}");
    }
    // So that `familiar WORLD` reaches the copy that's already running, if one is.
    let mut flags = gtk::gio::ApplicationFlags::HANDLES_COMMAND_LINE;
    // Test runs must not hand off to (or take over) a copy the user has open.
    if std::env::var_os("FAMILIAR_SEPARATE_INSTANCE").is_some() {
        flags |= gtk::gio::ApplicationFlags::NON_UNIQUE;
    }
    let app = adw::Application::builder().application_id(APP_ID).flags(flags).build();
    let windows: Rc<RefCell<Vec<Rc<window::MainWindow>>>> = Rc::default();
    // The window, made the first time it's wanted.
    let window = move |app: &adw::Application| -> Rc<window::MainWindow> {
        if let Some(window) = windows.borrow().first() {
            window.window.present();
            return window.clone();
        }
        let state = Rc::new(app::AppState::load());
        let window = window::MainWindow::new(app, state);
        window.window.present();
        windows.borrow_mut().push(window.clone());
        window
    };
    {
        let window = window.clone();
        app.connect_activate(move |app| {
            window(app);
        });
    }
    // familiar [WORLD [CHARACTER]] connects to a saved world: in this copy, or (the arguments
    // are passed on) in the one that was running already.
    app.connect_command_line(move |app, command_line| {
        let args: Vec<String> = command_line.arguments().iter().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
        let window = window(app);
        if let Some(world) = args.first() {
            window.open_world(world, args.get(1).map(String::as_str));
        }
        glib::ExitCode::SUCCESS
    });

    app.run()
}
