//! One connection tab. The [`Engine`] does the work; this renders its [`Output`]s and forwards
//! input to it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Instant;

use adw::prelude::*;
use gtk::{gio, glib};
use familiar_ansi::Palette;
use familiar_config::{Character, World};
use familiar_engine::{EditRequest, Engine, KeyChord, Output, Status, Target, WebViewCommand};

use crate::app::AppState;
use crate::find_bar::FindBar;
use crate::input::InputView;
use crate::media_player::MediaPlayer;
use crate::output::OutputView;
use crate::stats_pane::StatsPane;
#[cfg(feature = "webview")]
use crate::webview::PageEvent;

#[cfg(feature = "agents")]
mod agent;
#[cfg(feature = "agents")]
pub use agent::AgentHost;

/// Without web views there are no pages to send events to.
#[cfg(not(feature = "webview"))]
#[allow(dead_code)]
enum PageEvent<'a> {
    Gmcp { package: &'a str, data: &'a str },
    Receive(&'a str),
    Send(&'a str),
    Display(&'a str),
}

/// Where clicking an avatar goes; shared with its click handler so beip.ids can change it.
type AvatarLink = Rc<RefCell<Option<String>>>;

/// The most events handled in one go before letting GTK redraw.
const BATCH_LIMIT: usize = 500;

pub struct SessionView {
    pub root: gtk::Paned,
    pub output: Rc<OutputView>,
    pub input: Rc<InputView>,
    /// Finding text in the output (Ctrl+F).
    find_bar: Rc<FindBar>,
    state: Rc<AppState>,
    engine: Rc<RefCell<Engine>>,
    page: RefCell<Option<adw::TabPage>>,
    /// Incremented on each connect, so events from an old connection are dropped.
    generation: Cell<u64>,
    /// Why the connection closed, for the tab icon. None while connected.
    disconnected: RefCell<Option<String>>,
    /// An important trigger fired while the tab wasn't selected.
    important: Cell<bool>,
    /// The side dock: spawn windows, stat panes and web views, as tabs.
    side: gtk::Notebook,
    spawns: RefCell<HashMap<String, Rc<OutputView>>>,
    stats: RefCell<HashMap<String, StatsPane>>,
    /// Status bar under the output (MCP Connected badge, logging badge, server status text, input char/byte counter).
    status_bar: gtk::Box,
    mcp_badge: gtk::Label,
    log_badge: gtk::Label,
    status: gtk::Label,
    input_counter: gtk::Label,
    sounds: RefCell<Vec<crate::media_player::Clip>>,
    media: Rc<MediaPlayer>,
    map: RefCell<Option<Rc<crate::map_view::MapView>>>,
    /// Open puppet tabs, by puppet name.
    puppets: RefCell<HashMap<String, (Rc<crate::puppet_view::PuppetView>, adw::TabPage)>>,
    /// Adds a tab to the window (set by the window): (content, title) -> page.
    on_open_tab: RefCell<Option<Box<dyn Fn(&gtk::Widget, &str) -> adw::TabPage>>>,
    tilemaps: RefCell<HashMap<String, Rc<crate::tilemap_view::TilemapView>>>,
    images: Rc<crate::images::ImageCache>,
    /// Avatar pictures shown for each beip.line.id, with their click URLs, to update when
    /// beip.ids changes them.
    avatars: RefCell<HashMap<String, Vec<(glib::WeakRef<gtk::Picture>, AvatarLink)>>>,
    /// Open code editors by reference ("" for the latest scratch editor), for compile errors.
    editors: RefCell<HashMap<String, Weak<crate::code_editor::CodeEditor>>>,
    /// Every open code editor (`editors` only knows the latest for each reference).
    all_editors: RefCell<Vec<Weak<crate::code_editor::CodeEditor>>>,
    /// The last program sent from an editor, and its first compile error (line, message), to
    /// reopen it at (Alt+E).
    last_edit: RefCell<Option<(EditRequest, Option<(u32, String)>)>>,
    /// The pending script timer and when it fires.
    timer: RefCell<Option<(glib::SourceId, Instant)>>,
    #[cfg(feature = "webview")]
    webviews: RefCell<Vec<crate::webview::WebPane>>,
    /// While the user is being asked about a web view the server wants: the requests that came
    /// meanwhile, to ask about one at a time afterwards.
    #[cfg(feature = "webview")]
    webview_asking: RefCell<Option<Vec<familiar_engine::WebViewOpen>>>,
    /// When the user last said no to one, so the server can't ask again and again.
    #[cfg(feature = "webview")]
    webview_blocked: Cell<Option<Instant>>,
    /// The CSS class for this world's font (see `app::world_class`), for every view it opens.
    font_class: String,
    on_open_uri: RefCell<Option<Box<dyn Fn(&str)>>>,
    on_logging_changed: RefCell<Option<Box<dyn Fn()>>>,
    /// This world's number for agents' requests (see `AgentHost`).
    #[cfg(feature = "agents")]
    id: u64,
    /// The LLM agent working on this world, in the side dock.
    #[cfg(feature = "agents")]
    agent: RefCell<Option<agent::AgentPane>>,
}

impl SessionView {
    pub fn new(state: Rc<AppState>, world: World, character: Option<Character>) -> Rc<Self> {
        let font_class = crate::app::world_class(&world.name);
        let history_key = if world.name.is_empty() { format!("{}:{}", world.host, world.port) } else { world.name.clone() };
        let (mut engine, mut notices) = Engine::new(&state.config.borrow(), world, character);
        if let Err(e) = engine.enable_workspace() {
            notices.push(familiar_engine::Output::Notice(format!("Draft recovery unavailable: {e}")));
        }
        engine.set_webviews_supported(cfg!(feature = "webview"));
        engine.set_agents_supported(cfg!(feature = "agents"));
        #[cfg(feature = "agents")]
        let id = state.agents.new_id();
        let settings = state.config.borrow().settings.clone();
        let output = OutputView::new(Palette::default(), settings.scrollback_lines);
        output.set_show_timestamps(settings.show_timestamps);
        let input = InputView::new(
            settings.input_history_size,
            settings.spellcheck,
            settings.history_completion,
            Some(familiar_config::history_path(&history_key)),
        );
        output.view.add_css_class(&font_class);
        input.view.add_css_class(&font_class);

        let mcp_badge = gtk::Label::builder()
            .label("● MCP Connected")
            .tooltip_text("MCP 2.1 handshake completed")
            .css_classes(["caption", "mu-mcp-connected"])
            .visible(false)
            .build();
        let log_badge = gtk::Label::builder()
            .label("⏺ Logging")
            .css_classes(["caption", "mu-logging-badge"])
            .visible(false)
            .build();
        let status = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption", "dim-label"])
            .visible(false)
            .build();
        let input_counter = gtk::Label::builder()
            .xalign(1.0)
            .css_classes(["caption", "dim-label"])
            .visible(false)
            .build();
        let status_bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(10)
            .margin_start(10)
            .margin_end(10)
            .margin_top(3)
            .margin_bottom(3)
            .visible(false)
            .build();
        status_bar.append(&mcp_badge);
        status_bar.append(&log_badge);
        status_bar.append(&status);
        status_bar.append(&input_counter);

        let find_bar = FindBar::new(output.clone());
        let main = gtk::Box::new(gtk::Orientation::Vertical, 0);
        main.append(&find_bar.bar);
        main.append(&output.root);
        main.append(&status_bar);
        main.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        main.append(&input.root);

        let side = gtk::Notebook::builder().scrollable(true).visible(false).build();
        let root = gtk::Paned::builder()
            .orientation(gtk::Orientation::Horizontal)
            .start_child(&main)
            .end_child(&side)
            .resize_start_child(true)
            .resize_end_child(false)
            .shrink_end_child(false)
            .build();

        let this = Rc::new(Self {
            root,
            output,
            input,
            find_bar,
            state,
            engine: Rc::new(RefCell::new(engine)),
            page: RefCell::default(),
            generation: Cell::new(0),
            disconnected: RefCell::default(),
            important: Cell::new(false),
            side,
            spawns: RefCell::default(),
            stats: RefCell::default(),
            status_bar,
            mcp_badge,
            log_badge,
            status,
            input_counter,
            sounds: RefCell::default(),
            media: Rc::default(),
            timer: RefCell::default(),
            editors: RefCell::default(),
            all_editors: RefCell::default(),
            last_edit: RefCell::default(),
            map: RefCell::default(),
            puppets: RefCell::default(),
            on_open_tab: RefCell::default(),
            tilemaps: RefCell::default(),
            images: Rc::default(),
            avatars: RefCell::default(),
            #[cfg(feature = "webview")]
            webviews: RefCell::default(),
            #[cfg(feature = "webview")]
            webview_asking: RefCell::default(),
            #[cfg(feature = "webview")]
            webview_blocked: Cell::new(None),
            font_class,
            on_open_uri: RefCell::default(),
            on_logging_changed: RefCell::default(),
            #[cfg(feature = "agents")]
            id,
            #[cfg(feature = "agents")]
            agent: RefCell::default(),
        });
        #[cfg(feature = "agents")]
        this.state.agents.register(id, &this);
        this.setup();
        this.apply(notices);
        this.start_scripting();
        if !this.engine.borrow().map().is_empty() {
            this.show_map(false);
        }
        // Save the map now and then; it's also saved on disconnect and when the tab closes.
        let weak = Rc::downgrade(&this);
        glib::timeout_add_seconds_local(30, move || {
            let Some(this) = weak.upgrade() else { return glib::ControlFlow::Break };
            this.save_map();
            glib::ControlFlow::Continue
        });
        this
    }

    pub fn save_map(&self) {
        if let Err(e) = self.engine.borrow_mut().save_map() {
            self.output.notice(&format!("Couldn't save the map: {e}"));
        }
    }

    /// Adds the map tab if needed, and switches to it if `select`.
    pub fn show_map(self: &Rc<Self>, select: bool) {
        let existing = self.map.borrow().clone();
        let view = match existing {
            Some(view) => view,
            None => {
                let weak = Rc::downgrade(self);
                let view = crate::map_view::MapView::new(self.engine.clone(), move |out| {
                    if let Some(this) = weak.upgrade() {
                        this.apply(out);
                    }
                });
                self.add_side_tab(&view.root, "Map");
                *self.map.borrow_mut() = Some(view.clone());
                view
            }
        };
        if select && let Some(n) = self.side.page_num(&view.root) {
            self.side.set_current_page(Some(n));
        }
        view.refresh();
    }

    /// Starts a fresh JavaScript runtime and runs the startup scripts.
    fn start_scripting(self: &Rc<Self>) {
        let host = match familiar_script::JsHost::new() {
            Ok(host) => host,
            Err(e) => return self.output.notice(&format!("Scripting is unavailable: {e}")),
        };
        let mut out = self.engine.borrow_mut().set_script_host(Box::new(host));
        let paths = self.engine.borrow().startup_scripts();
        for path in paths {
            out.push(Output::Notice(format!("Running {}", familiar_config::paths::display(&path))));
            out.extend(self.engine.borrow_mut().load_script(&path));
        }
        self.apply(out);
    }

    /// Makes sure a GLib timer fires when the next script timer is due.
    fn schedule_timer(self: &Rc<Self>) {
        let deadline = self.engine.borrow_mut().next_deadline();
        let mut timer = self.timer.borrow_mut();
        if timer.as_ref().map(|(_, at)| *at) == deadline {
            return;
        }
        if let Some((source, _)) = timer.take() {
            source.remove();
        }
        let Some(deadline) = deadline else { return };
        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local_once(deadline.saturating_duration_since(Instant::now()), move || {
            let Some(this) = weak.upgrade() else { return };
            // This source has fired, so it mustn't be removed again.
            this.timer.borrow_mut().take();
            let out = this.engine.borrow_mut().tick(Instant::now());
            this.apply(out);
        });
        *timer = Some((source, deadline));
    }

    /// Imports a BeipMU .atlas map into this world's map.
    pub fn import_map(self: &Rc<Self>, path: &std::path::Path) {
        let out = self.engine.borrow_mut().map_import(path);
        self.apply(out);
    }

    /// Restarts scripting, as /script reload does.
    pub fn restart_scripts(self: &Rc<Self>) {
        self.apply(vec![Output::ReloadScripts]);
    }

    pub fn title(&self) -> String {
        self.engine.borrow().title()
    }

    pub fn set_page(&self, page: &adw::TabPage) {
        let world = self.engine.borrow().world().clone();
        page.set_title(&self.title());
        page.set_tooltip(&format!("{}:{}{}", world.host, world.port, if world.tls { " (TLS)" } else { "" }));
        *self.page.borrow_mut() = Some(page.clone());
    }

    /// Called for links the engine doesn't handle itself (http and so on).
    pub fn connect_open_uri<F: Fn(&str) + 'static>(&self, f: F) {
        *self.on_open_uri.borrow_mut() = Some(Box::new(f));
    }

    pub fn connect_logging_changed<F: Fn() + 'static>(&self, f: F) {
        *self.on_logging_changed.borrow_mut() = Some(Box::new(f));
    }

    pub fn is_logging(&self) -> bool {
        self.engine.borrow().is_logging()
    }

    /// The world this tab is connected to, as it was when the tab opened.
    pub fn world(&self) -> World {
        self.engine.borrow().world().clone()
    }

    /// Opens the find bar over the output.
    pub fn find(&self) {
        self.find_bar.open();
    }

    /// The previous (`backward`) or next match in the output.
    pub fn find_again(&self, backward: bool) {
        self.find_bar.find(backward);
    }

    pub fn scopes(&self) -> Vec<familiar_config::Scope> {
        self.engine.borrow().scopes().to_vec()
    }

    /// Re-reads rules and settings after the config changed.
    /// Brings forward the code editors whose text hasn't been sent, which would be lost if the
    /// tab closed now. Returns whether there were any.
    pub fn present_unsent_editors(&self) -> bool {
        let unsent: Vec<_> = self.all_editors.borrow().iter().filter_map(Weak::upgrade).filter(|e| e.is_modified()).collect();
        for editor in &unsent {
            editor.present();
        }
        !unsent.is_empty()
    }

    /// This tab's world has a new name in the config.
    pub fn rename_world(&self, name: &str) {
        self.engine.borrow_mut().rename_world(name);
        self.input.set_history_path(familiar_config::history_path(name));
    }

    pub fn reload(self: &Rc<Self>) {
        let config = self.state.config.borrow();
        let history_completion = config.settings.history_completion;
        let scrollback = config.settings.scrollback_lines;
        let show_timestamps = config.settings.show_timestamps;
        let spellcheck = config.settings.spellcheck;
        let out = self.engine.borrow_mut().reload(&config);
        drop(config);
        self.output.set_max_lines(scrollback);
        self.output.set_show_timestamps(show_timestamps);
        self.input.set_history_completion(history_completion);
        self.input.set_spellcheck(spellcheck);
        for spawn in self.spawns.borrow().values() {
            spawn.set_max_lines(scrollback);
            spawn.set_show_timestamps(show_timestamps);
        }
        for (puppet, _) in self.puppets.borrow().values() {
            puppet.output.set_max_lines(scrollback);
            puppet.output.set_show_timestamps(show_timestamps);
            puppet.input.set_history_completion(history_completion);
            puppet.input.set_spellcheck(spellcheck);
        }
        self.apply(out);
    }

    fn refresh_status_bar(&self) {
        let visible = self.mcp_badge.is_visible()
            || self.log_badge.is_visible()
            || self.status.is_visible()
            || self.input_counter.is_visible();
        self.status_bar.set_visible(visible);
    }

    fn setup(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.input.connect_submit(move |text, secret| {
            if let Some(this) = weak.upgrade() {
                this.output.scroll_to_end();
                let out = this.engine.borrow_mut().submit(&text, secret);
                this.apply(out);
            }
        });

        let weak = Rc::downgrade(self);
        self.input.connect_changed(move |text| {
            if let Some(this) = weak.upgrade() {
                if text.is_empty() {
                    this.input_counter.set_visible(false);
                } else {
                    let chars = text.chars().count();
                    let bytes = text.len();
                    let label = if bytes == chars {
                        format!("{chars} chars")
                    } else {
                        format!("{chars} chars · {bytes} B")
                    };
                    this.input_counter.set_label(&label);
                    this.input_counter.set_visible(true);
                }
                this.refresh_status_bar();
            }
        });

        let output_for_complete = Rc::downgrade(&self.output);
        self.input.connect_complete(move |prefix| {
            output_for_complete.upgrade().map(|o| o.words_matching(prefix)).unwrap_or_default()
        });

        let output = Rc::downgrade(&self.output);
        self.input.connect_page(move |up| {
            if let Some(output) = output.upgrade() {
                output.scroll_page(up);
            }
        });

        let weak = Rc::downgrade(self);
        self.input.connect_key(move |chord| weak.upgrade().is_some_and(|this| this.run_macro(chord)));

        // Closing the find bar goes back to the live output.
        let weak = Rc::downgrade(self);
        self.find_bar.connect_close(move || {
            if let Some(this) = weak.upgrade() {
                this.output.scroll_to_end();
                this.input.grab_focus();
            }
        });

        let weak = Rc::downgrade(self);
        self.output.connect_link(move |uri| {
            if let Some(this) = weak.upgrade() {
                this.follow_link(uri);
            }
        });

        // Typing while the output has focus goes to the input. Macros work there too.
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |controller, key, keycode, state| {
            let Some(this) = weak.upgrade() else { return glib::Propagation::Proceed };
            if crate::keys::chord(controller, key, keycode, state).is_some_and(|chord| this.run_macro(&chord)) {
                return glib::Propagation::Stop;
            }
            if state.intersects(gtk::gdk::ModifierType::CONTROL_MASK | gtk::gdk::ModifierType::ALT_MASK) {
                return glib::Propagation::Proceed;
            }
            if let Some(c) = key.to_unicode().filter(|c| !c.is_control()) {
                this.input.insert(&c.to_string());
                glib::Propagation::Stop
            } else if matches!(key, gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter) {
                this.input.grab_focus();
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        self.output.view.add_controller(keys);

        // Send NAWS when the output area changes size. A GTK4 widget has no signal for that,
        // but the scrolled window's adjustments are given the new size as their page size.
        // (Not a tick callback: that would keep the frame clock running while nothing moves.)
        for adjustment in [self.output.scrolled.hadjustment(), self.output.scrolled.vadjustment()] {
            let weak: Weak<Self> = Rc::downgrade(self);
            adjustment.connect_page_size_notify(move |_| {
                // Later: the engine may be in the middle of something that changed the size.
                let weak = weak.clone();
                glib::idle_add_local_once(move || {
                    if let Some(this) = weak.upgrade() {
                        this.update_window_size();
                    }
                });
            });
        }
        // A change of font changes the size in characters too, with no signal of its own.
        let weak: Weak<Self> = Rc::downgrade(self);
        glib::timeout_add_seconds_local(2, move || {
            let Some(this) = weak.upgrade() else { return glib::ControlFlow::Break };
            this.update_window_size();
            glib::ControlFlow::Continue
        });
    }

    fn update_window_size(&self) {
        if let Some((w, h)) = self.output.grid_size()
            && let Ok(mut engine) = self.engine.try_borrow_mut()
        {
            engine.set_window_size(w, h);
        }
    }

    fn run_macro(self: &Rc<Self>, chord: &KeyChord) -> bool {
        let Some(out) = self.engine.borrow_mut().run_macro(chord) else { return false };
        self.output.scroll_to_end();
        self.apply(out);
        true
    }

    fn follow_link(self: &Rc<Self>, uri: &str) {
        let out = self.engine.borrow_mut().follow_link(uri);
        self.apply(out);
    }

    pub fn connect(self: &Rc<Self>) {
        if self.engine.borrow().is_connected() {
            return;
        }
        let (mut events, out) = {
            let _guard = crate::runtime().enter();
            self.engine.borrow_mut().connect()
        };
        self.apply(out);
        let generation = self.generation.get() + 1;
        self.generation.set(generation);

        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Some(event) = events.recv().await {
                let Some(this) = weak.upgrade() else { return };
                if this.generation.get() != generation {
                    return;
                }
                let mut done = matches!(event, familiar_net::SessionEvent::Disconnected { .. });
                let out = this.engine.borrow_mut().handle_event(event);
                this.apply(out);
                // Handle whatever else has already arrived before letting GTK redraw.
                let mut hit_limit = false;
                for n in 0..BATCH_LIMIT {
                    if done || this.generation.get() != generation {
                        break;
                    }
                    let Ok(event) = events.try_recv() else { break };
                    done = matches!(event, familiar_net::SessionEvent::Disconnected { .. });
                    let out = this.engine.borrow_mut().handle_event(event);
                    this.apply(out);
                    if n + 1 == BATCH_LIMIT {
                        hit_limit = true;
                    }
                }
                if done || this.generation.get() != generation {
                    return;
                }
                if hit_limit {
                    // Yield back to the GLib main loop so a network flood can't freeze painting/input.
                    glib::timeout_future(std::time::Duration::ZERO).await;
                }
            }
        });
    }

    pub fn disconnect(&self) {
        self.engine.borrow_mut().disconnect();
    }

    /// Stops any server media and trigger sounds currently playing in this session.
    pub fn stop_sounds(&self) {
        self.media.run(familiar_engine::media::MediaCommand::Stop { name: None }, Rc::new(|_| {}));
        for clip in self.sounds.borrow_mut().drain(..) {
            clip.stop();
        }
    }

    pub fn is_connected(&self) -> bool {
        self.engine.borrow().is_connected()
    }

    /// Cleans up everything owned by this session tab (called on tab close and window close).
    pub fn close(self: &Rc<Self>) {
        self.save_map();
        #[cfg(feature = "agents")]
        self.close_agent();
        if let Some((id, _)) = self.timer.borrow_mut().take() {
            id.remove();
        }
        self.stop_sounds();
        #[cfg(feature = "webview")]
        // Collected first: closing a window runs its close handler, which borrows the list again.
        let panes: Vec<_> = self.webviews.borrow_mut().drain(..).collect();
        #[cfg(feature = "webview")]
        for pane in panes {
            if let Some(win) = pane.window {
                win.close();
            }
        }
        self.disconnect();
        if self.is_logging() {
            self.toggle_log();
        }
    }

    pub fn toggle_log(self: &Rc<Self>) {
        let out = self.engine.borrow_mut().toggle_log();
        self.apply(out);
    }

    pub fn clear(&self) {
        self.output.clear();
    }

    fn apply(self: &Rc<Self>, outputs: Vec<Output>) {
        self.apply_outputs(outputs);
        self.schedule_timer();
    }

    fn apply_outputs(self: &Rc<Self>, outputs: Vec<Output>) {
        for output in outputs {
            match output {
                Output::Line { line, target: Target::Main } => {
                    self.output.append_line(&line);
                    self.to_pages(|| PageEvent::Display(&line.text));
                }
                Output::ShowReport(name) => {
                    let view = self.spawn(&name);
                    view.clear();
                    self.side.set_visible(true);
                    self.select_side_tab(&view.scrolled);
                }
                Output::Line { line, target: Target::Spawn(name) } => self.spawn(&name).append_line(&line),
                Output::Prompt { line, terminated } => self.output.set_prompt(&line, terminated),
                Output::Notice(text) => self.output.notice(&text),
                Output::Echo(text) => self.output.echo(&text),
                Output::Bell => self.output.view.error_bell(),
                Output::PasswordMode(on) => self.input.set_password_mode(on),
                Output::Status(status) => self.set_status(&status),
                Output::Activity { important } => self.mark_activity(important),
                Output::Notify { title, body } => {
                    let notification = gio::Notification::new(&title);
                    notification.set_body(Some(&body));
                    if let Some(app) = gio::Application::default() {
                        app.send_notification(None, &notification);
                    }
                }
                Output::PlaySound(path) => self.play_sound(&path),
                Output::OpenUri(uri) => {
                    if let Some(f) = self.on_open_uri.borrow().as_ref() {
                        f(&uri);
                    }
                }
                Output::SetInput(text) => {
                    self.input.set_text(&text);
                    self.input.grab_focus();
                }
                Output::ClearOutput => self.output.clear(),
                Output::Reconnect => self.connect(),
                Output::ReloadScripts => {
                    if let Some((source, _)) = self.timer.borrow_mut().take() {
                        source.remove();
                    }
                    self.output.notice("Restarting scripting");
                    self.start_scripting();
                }
                Output::RetryConfig => {
                    if let Err(e) = self.state.save() { self.output.notice(&e); }
                }
                Output::AddTrigger { scope, rule } => {
                    if let Some(rules) = self.state.config.borrow_mut().rules_mut(&scope) { rules.triggers.push(*rule); }
                    if let Err(e) = self.state.worlds_edited(None) { self.output.notice(&e); }
                }
                Output::VariablesChanged { scope, variables } => {
                    if let Some(rules) = self.state.config.borrow_mut().rules_mut(&scope) {
                        rules.variables = variables;
                    }
                    let weak = Rc::downgrade(self);
                    if let Err(e) = self.state.save_soon(move |message| {
                        if let Some(this) = weak.upgrade() { this.output.notice(message); }
                    }) {
                        self.output.notice(&e);
                    }
                }
                Output::LoggingChanged(path) => {
                    self.log_badge.set_visible(path.is_some());
                    self.refresh_status_bar();
                    if let Some(f) = self.on_logging_changed.borrow().as_ref() {
                        f();
                    }
                }
                Output::McpActive(active) => {
                    self.mcp_badge.set_visible(active);
                    self.refresh_status_bar();
                }
                Output::MapChanged => {
                    let view = self.map.borrow().clone();
                    match view {
                        Some(view) => view.refresh(),
                        None if !self.engine.borrow().map().is_empty() => self.show_map(false),
                        None => {}
                    }
                }
                Output::ShowMap => self.show_map(true),
                Output::OpenPuppet { name, focus } => self.open_puppet(&name, focus),
                Output::PuppetLine { name, line } => {
                    let open = self.puppets.borrow().get(&name).cloned();
                    if let Some((view, page)) = open {
                        view.output.append_line(&line);
                        if !page.is_selected() {
                            page.set_needs_attention(true);
                        }
                    }
                }
                Output::PuppetEcho { name, text } => {
                    if let Some((view, _)) = self.puppets.borrow().get(&name) {
                        view.output.echo(&text);
                    }
                }
                Output::Speak(text) => {
                    self.output.view.announce(&text, gtk::AccessibleAnnouncementPriority::Medium);
                    self.state.speaker.say(&text);
                    self.report_speech_error();
                }
                Output::SpeechStop => self.state.speaker.stop(),
                // Avatars are pictures from addresses the world (or another player) chooses,
                // so they're fetched only if pictures are (the "inline images" setting).
                Output::LineAvatar(avatar) => {
                    if self.state.config.borrow().settings.inline_images {
                        let picture = self.avatar_picture(&avatar);
                        self.output.set_next_prefix(&picture);
                    }
                }
                Output::AvatarUpdated(avatar) => {
                    let id = avatar.id.clone().unwrap_or_default();
                    let shown: Vec<(gtk::Picture, AvatarLink)> = self
                        .avatars
                        .borrow()
                        .get(&id)
                        .map(|list| list.iter().filter_map(|(w, link)| w.upgrade().map(|p| (p, link.clone()))).collect())
                        .unwrap_or_default();
                    for (picture, link) in shown {
                        self.show_avatar(&picture, &link, &avatar);
                    }
                }
                Output::InlineImage { url } => self.inline_image(&url),
                Output::SettingsChanged(settings) => {
                    // Only what a command in this tab can have changed (/images, /speech): the
                    // rest of this engine's copy may be older than what another tab has set.
                    {
                        let mut config = self.state.config.borrow_mut();
                        config.settings.inline_images = settings.inline_images;
                        config.settings.speak_output = settings.speak_output;
                        config.settings.show_timestamps = settings.show_timestamps;
                    }
                    if let Err(e) = self.state.save() {
                        self.output.notice(&e);
                    }
                    // The other tabs take it up too (and this one the rest), once this is done.
                    let state = self.state.clone();
                    glib::idle_add_local_once(move || state.settings_changed());
                }
                Output::Tilemap { name, map } => {
                    let existing = self.tilemaps.borrow().get(&name).cloned();
                    let view = existing.unwrap_or_else(|| {
                        let view = crate::tilemap_view::TilemapView::new();
                        self.add_side_tab(&view.root, &name);
                        if let Some(n) = self.side.page_num(&view.root) {
                            self.side.set_current_page(Some(n));
                        }
                        self.tilemaps.borrow_mut().insert(name.clone(), view.clone());
                        view
                    });
                    let weak = Rc::downgrade(self);
                    view.update(map, Rc::new(move |text: String| {
                        if let Some(this) = weak.upgrade() {
                            this.output.notice(&text);
                        }
                    }));
                }
                Output::Stats { pane, data } => self.update_stats(&pane, data.as_ref()),
                Output::Media(command) => {
                    let weak = Rc::downgrade(self);
                    let notice: Rc<dyn Fn(String)> = Rc::new(move |text| {
                        if let Some(this) = weak.upgrade() {
                            this.output.notice(&text);
                        }
                    });
                    self.media.run(command, notice);
                }
                Output::StatusText(text) => {
                    self.status.set_visible(!text.is_empty());
                    self.status.set_label(&text);
                    self.refresh_status_bar();
                }
                Output::Edit(request) => self.open_editor(request),
                Output::CompileError { reference, line, message } => {
                    if let Some((sent, first @ None)) = &mut *self.last_edit.borrow_mut()
                        && sent.reference == reference
                    {
                        *first = Some((line, message.clone()));
                    }
                    let editor = self.editors.borrow().get(&reference).and_then(Weak::upgrade);
                    if let Some(editor) = editor {
                        editor.add_error(line, &message);
                    }
                }
                Output::WebView(command) => self.webview(command),
                Output::Gmcp { package, data } => self.to_pages(|| PageEvent::Gmcp { package: &package, data: &data }),
                Output::Received(text) => self.to_pages(|| PageEvent::Receive(&text)),
                Output::Sent(text) => self.to_pages(|| PageEvent::Send(&text)),
                #[cfg(feature = "agents")]
                Output::Agent(args) => self.agent_command(&args),
                #[cfg(feature = "agents")]
                Output::AgentTools(_) => self.agent_tools_changed(),
                #[cfg(feature = "agents")]
                Output::AgentResult { id, ok, content } => self.agent_result(id, ok, content),
                // Without agents the engine doesn't offer them, so none of these come.
                #[cfg(not(feature = "agents"))]
                Output::Agent(_) | Output::AgentTools(_) | Output::AgentResult { .. } => {}
            }
        }
    }

    /// The spawn window with this name, created (with its tab) on first use.
    fn spawn(self: &Rc<Self>, name: &str) -> Rc<OutputView> {
        if let Some(view) = self.spawns.borrow().get(name) {
            return view.clone();
        }
        let settings = self.state.config.borrow().settings.clone();
        let view = OutputView::new(Palette::default(), settings.scrollback_lines);
        view.view.add_css_class(&self.font_class);
        let weak = Rc::downgrade(self);
        view.connect_link(move |uri| {
            if let Some(this) = weak.upgrade() {
                this.follow_link(uri);
            }
        });
        self.add_side_tab(&view.scrolled, name);
        self.spawns.borrow_mut().insert(name.to_string(), view.clone());
        view
    }

    fn open_editor(self: &Rc<Self>, request: EditRequest) {
        // The server sending the same program again reuses its editor.
        if !request.is_local() {
            let existing = self.editors.borrow().get(&request.reference).and_then(Weak::upgrade);
            if let Some(editor) = existing {
                if !editor.is_modified() {
                    editor.load(&request.content);
                }
                editor.present();
                return;
            }
        }
        self.new_editor(&request);
    }

    /// Reopens the last program sent from an editor, at its first compile error. False if
    /// nothing has been sent from one in this tab.
    pub fn reopen_editor(self: &Rc<Self>) -> bool {
        let Some((request, error)) = self.last_edit.borrow().clone() else { return false };
        let open = self.editors.borrow().get(&request.reference).and_then(Weak::upgrade);
        let editor = match open {
            Some(editor) => {
                editor.present();
                editor
            }
            None => self.new_editor(&request),
        };
        if let Some((line, message)) = error {
            editor.clear_errors();
            editor.add_error(line, &message);
        }
        true
    }

    fn new_editor(self: &Rc<Self>, request: &EditRequest) -> Rc<crate::code_editor::CodeEditor> {
        let parent = self.root.root().and_downcast::<gtk::Window>();
        let weak = Rc::downgrade(self);
        let sent = request.clone();
        let editor = crate::code_editor::CodeEditor::open(parent.as_ref(), self.state.clone(), request, move |text| {
            let Some(this) = weak.upgrade() else { return Err("its tab has closed".into()) };
            // Remembered so it can be reopened at its first compile error.
            *this.last_edit.borrow_mut() = Some((EditRequest { content: text.clone(), ..sent.clone() }, None));
            let (was_sent, out) = this.engine.borrow_mut().save_edit(&sent, &text);
            let connected = this.engine.borrow().is_connected();
            this.apply(out);
            match (was_sent, connected) {
                (true, _) => Ok(()),
                (false, false) => Err("not connected".into()),
                (false, true) => Err("see the world's window".into()),
            }
        });
        let weak = Rc::downgrade(self);
        let draft = request.clone();
        let pending = Rc::new(std::cell::Cell::new(false));
        editor.buffer.connect_changed(move |buffer| {
            if pending.replace(true) { return; }
            let (weak, draft, buffer, pending) = (weak.clone(), draft.clone(), buffer.clone(), pending.clone());
            glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
                pending.set(false);
                if let Some(this) = weak.upgrade() {
                    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
                    let result = this.engine.borrow().autosave(&draft, &text);
                    if let Err(e) = result { this.apply(vec![Output::Notice(format!("Draft save failed: {e}"))]); }
                }
            });
        });
        self.editors.borrow_mut().retain(|_, e| e.strong_count() > 0);
        self.editors.borrow_mut().insert(request.reference.clone(), Rc::downgrade(&editor));
        self.all_editors.borrow_mut().retain(|e| e.strong_count() > 0);
        self.all_editors.borrow_mut().push(Rc::downgrade(&editor));
        // Keep the editor alive until its window closes.
        let keep = RefCell::new(Some(editor.clone()));
        editor.window.connect_destroy(move |_| {
            keep.borrow_mut().take();
        });
        editor
    }

    pub fn connect_open_tab<F: Fn(&gtk::Widget, &str) -> adw::TabPage + 'static>(&self, f: F) {
        *self.on_open_tab.borrow_mut() = Some(Box::new(f));
    }

    fn report_speech_error(&self) {
        if let Some(e) = self.state.speaker.take_error() {
            self.output.notice(&e);
        }
    }

    fn open_puppet(self: &Rc<Self>, name: &str, focus: bool) {
        let existing = self.puppets.borrow().get(name).map(|(_, page)| page.clone());
        let page = match existing {
            Some(page) => page,
            None => {
                let settings = self.state.config.borrow().settings.clone();
                let submit = {
                    let weak = Rc::downgrade(self);
                    let name = name.to_string();
                    move |text: String| {
                        if let Some(this) = weak.upgrade() {
                            let out = this.engine.borrow_mut().puppet_submit(&name, &text);
                            this.apply(out);
                        }
                    }
                };
                let link = {
                    let weak = Rc::downgrade(self);
                    move |uri: &str| {
                        if let Some(this) = weak.upgrade() {
                            this.follow_link(uri);
                        }
                    }
                };
                let view = crate::puppet_view::PuppetView::new(&settings, submit, link);
                // Keyboard macros work in a puppet's tab as in the character's.
                let weak = Rc::downgrade(self);
                view.input.connect_key(move |chord| weak.upgrade().is_some_and(|this| this.run_macro(chord)));
                view.output.view.add_css_class(&self.font_class);
                view.input.view.add_css_class(&self.font_class);
                let title = format!("{name} ({})", self.title());
                let Some(page) = self.on_open_tab.borrow().as_ref().map(|f| f(view.root.upcast_ref(), &title)) else { return };
                page.set_icon(Some(&gtk::gio::ThemedIcon::new("avatar-default-symbolic")));
                self.puppets.borrow_mut().insert(name.to_string(), (view, page.clone()));
                page
            }
        };
        if focus && let Some(tabs) = page.child().ancestor(adw::TabView::static_type()).and_downcast::<adw::TabView>() {
            tabs.set_selected_page(&page);
            if let Some((view, _)) = self.puppets.borrow().get(name) {
                view.input.grab_focus();
            }
        }
    }

    /// The window closed one of this session's puppet tabs. Returns true if it was ours.
    pub fn puppet_tab_closed(&self, page: &adw::TabPage) -> bool {
        let name = self.puppets.borrow().iter().find(|(_, (_, p))| p == page).map(|(n, _)| n.clone());
        let Some(name) = name else { return false };
        self.puppets.borrow_mut().remove(&name);
        self.engine.borrow_mut().set_puppet_open(&name, false);
        true
    }

    /// The puppet whose tab `page` is, if it's one of this session's.
    pub fn puppet_for_page(&self, page: &adw::TabPage) -> Option<Rc<crate::puppet_view::PuppetView>> {
        self.puppets.borrow().values().find(|(_, p)| p == page).map(|(view, _)| view.clone())
    }

    /// Pages of open puppet tabs, so the window can close them with the session.
    pub fn puppet_pages(&self) -> Vec<adw::TabPage> {
        self.puppets.borrow().values().map(|(_, page)| page.clone()).collect()
    }

    /// A small picture for the start of a line. Clicking it opens the avatar's link.
    fn avatar_picture(self: &Rc<Self>, avatar: &familiar_engine::Avatar) -> gtk::Picture {
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Cover)
            .can_shrink(true)
            .width_request(22)
            .height_request(22)
            .valign(gtk::Align::Center)
            .build();
        let link: AvatarLink = Rc::default();
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        {
            let link = link.clone();
            click.connect_released(move |_, _, _, _| {
                if let (Some(this), Some(url)) = (weak.upgrade(), link.borrow().clone()) {
                    this.follow_link(&url);
                }
            });
        }
        picture.add_controller(click);
        if let Some(id) = &avatar.id {
            let mut avatars = self.avatars.borrow_mut();
            let list = avatars.entry(id.clone()).or_default();
            list.retain(|(w, _)| w.upgrade().is_some());
            list.push((picture.downgrade(), link.clone()));
        }
        self.show_avatar(&picture, &link, avatar);
        picture
    }

    fn show_avatar(&self, picture: &gtk::Picture, link: &AvatarLink, avatar: &familiar_engine::Avatar) {
        picture.set_tooltip_text(avatar.hover.as_deref());
        *link.borrow_mut() = avatar.click_url.clone().or(avatar.url.clone());
        if let Some(url) = avatar.url.as_ref().filter(|_| self.state.config.borrow().settings.inline_images) {
            let picture = picture.downgrade();
            self.images.get(url, move |texture| {
                if let Some(picture) = picture.upgrade() {
                    picture.set_paintable(Some(texture));
                }
            });
        }
    }

    /// A thumbnail under the line, at most 320 by 200, that opens the image when clicked.
    fn inline_image(self: &Rc<Self>, url: &str) {
        let picture = gtk::Picture::builder().content_fit(gtk::ContentFit::Contain).can_shrink(true).tooltip_text(url).build();
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        let target = url.to_string();
        click.connect_released(move |_, _, _, _| {
            if let Some(this) = weak.upgrade() {
                this.follow_link(&target);
            }
        });
        picture.add_controller(click);
        // Reserve its place under the line now; the download may finish after more output.
        picture.set_visible(false);
        self.output.append_widget(&picture);
        let shown = picture.downgrade();
        self.images.get(url, move |texture| {
            let Some(picture) = shown.upgrade() else { return };
            let (w, h) = (texture.width() as f64, texture.height() as f64);
            let scale = (320.0 / w).min(200.0 / h).min(1.0);
            picture.set_size_request((w * scale) as i32, (h * scale) as i32);
            picture.set_paintable(Some(texture));
            picture.set_visible(true);
        });
    }

    /// Adds a tab to the side dock, showing the dock if it was hidden.
    fn add_side_tab(&self, widget: &impl IsA<gtk::Widget>, title: &str) {
        widget.set_size_request(260, -1);
        self.side.append_page(widget, Some(&gtk::Label::new(Some(title))));
        if !self.side.is_visible() {
            self.side.set_visible(true);
            // Give the main output about two thirds of the width.
            let width = self.root.width();
            if width > 0 {
                self.root.set_position(width * 2 / 3);
            }
        }
    }

    /// Shows or hides the side dock. False if there's nothing in it to show.
    pub fn toggle_side(&self) -> bool {
        if self.side.n_pages() == 0 {
            return false;
        }
        self.side.set_visible(!self.side.is_visible());
        true
    }

    /// Switches the side dock to its next (`step` 1) or previous (-1) tab, wrapping around,
    /// and shows the dock if it was hidden. False if there's nothing in it.
    pub fn cycle_side(&self, step: i32) -> bool {
        let n = self.side.n_pages() as i32;
        if n == 0 {
            return false;
        }
        let at = self.side.current_page().map_or(0, |p| p as i32);
        self.side.set_current_page(Some(((at + step).rem_euclid(n)) as u32));
        self.side.set_visible(true);
        true
    }

    /// Shows a tab of the side dock.
    fn select_side_tab(&self, widget: &impl IsA<gtk::Widget>) {
        if let Some(n) = self.side.page_num(widget) {
            self.side.set_current_page(Some(n));
        }
    }

    fn remove_side_tab(&self, widget: &impl IsA<gtk::Widget>) {
        if let Some(n) = self.side.page_num(widget) {
            self.side.remove_page(Some(n));
        }
        if self.side.n_pages() == 0 {
            self.side.set_visible(false);
        }
    }

    fn update_stats(&self, name: &str, data: Option<&familiar_engine::stats::StatPane>) {
        let mut stats = self.stats.borrow_mut();
        match data {
            Some(data) => {
                if !stats.contains_key(name) {
                    let pane = StatsPane::new();
                    self.add_side_tab(&pane.root, name);
                    stats.insert(name.to_string(), pane);
                }
                stats[name].update(data);
            }
            None => {
                if let Some(pane) = stats.remove(name) {
                    self.remove_side_tab(&pane.root);
                }
            }
        }
    }

    #[cfg(not(feature = "webview"))]
    fn to_pages<'a>(&self, _event: impl FnOnce() -> PageEvent<'a>) {}

    #[cfg(feature = "webview")]
    fn to_pages<'a>(&self, event: impl Fn() -> PageEvent<'a>) {
        for pane in self.webviews.borrow().iter() {
            pane.deliver(event());
        }
    }

    #[cfg(feature = "webview")]
    fn webview(self: &Rc<Self>, command: WebViewCommand) {
        let open = match command {
            WebViewCommand::Close { id } => return self.close_webview(&id),
            WebViewCommand::Open(open) => open,
        };
        if !open.from_server {
            return self.open_webview(open);
        }
        let world = self.engine.borrow().world().name.clone();
        let saved = self.state.config.borrow().world(&world).map(|w| w.allow_webviews);
        match saved {
            Some(Some(true)) => self.open_webview(open),
            Some(Some(false)) => self.output.notice("Blocked a web view from the server (web views are off for this world)."),
            // Not asked yet, or a quick-connect world that can't remember the answer.
            Some(None) | None => self.ask_webview(open, &world, saved.is_some()),
        }
    }

    #[cfg(feature = "webview")]
    fn ask_webview(self: &Rc<Self>, open: familiar_engine::WebViewOpen, world: &str, can_remember: bool) {
        /// Requests kept while one is being asked about; a server can send any number.
        const MAX_WAITING: usize = 4;
        /// How long a "Block" stands for the server's further requests.
        const BLOCKED_FOR: std::time::Duration = std::time::Duration::from_secs(60);
        // One question at a time, not a dialog for each request.
        if let Some(waiting) = self.webview_asking.borrow_mut().as_mut() {
            if waiting.len() < MAX_WAITING && !waiting.iter().any(|w| w.id == open.id) {
                waiting.push(open);
            }
            return;
        }
        if self.webview_blocked.get().is_some_and(|at| at.elapsed() < BLOCKED_FOR) {
            // Said once, by the notice when it was blocked.
            return;
        }
        *self.webview_asking.borrow_mut() = Some(Vec::new());
        let target = open.url.clone().unwrap_or_else(|| "a page it sent".into());
        let dialog = adw::AlertDialog::new(
            Some("Open a Web View?"),
            Some(&format!(
                "{world} wants to open {target} inside the client. Pages it opens can send commands and read the output, like a script."
            )),
        );
        dialog.add_response("block", "Block");
        dialog.add_response("once", "Allow Once");
        if can_remember {
            dialog.add_response("always", "Always Allow");
            dialog.set_response_appearance("always", adw::ResponseAppearance::Suggested);
        }
        dialog.set_default_response(Some("once"));
        dialog.set_close_response("block");
        let weak = Rc::downgrade(self);
        let world = world.to_string();
        dialog.connect_response(None, move |_, response| {
            let Some(this) = weak.upgrade() else { return };
            let waiting = this.webview_asking.borrow_mut().take().unwrap_or_default();
            match response {
                "once" => this.open_webview(open.clone()),
                "always" => {
                    if let Some(w) = this.state.config.borrow_mut().worlds.iter_mut().find(|w| w.name == world) {
                        w.allow_webviews = Some(true);
                    }
                    if let Err(e) = this.state.save() {
                        this.output.notice(&e);
                    }
                    this.open_webview(open.clone());
                }
                _ => {
                    this.webview_blocked.set(Some(Instant::now()));
                    this.output.notice("Blocked a web view from the server. (More it asks for in the next minute are blocked too.)");
                    return;
                }
            }
            // The ones that came while this was open: asked about in turn, or opened if the
            // answer was "always".
            for open in waiting {
                this.webview(WebViewCommand::Open(open));
            }
        });
        dialog.present(Some(&self.root));
    }

    #[cfg(feature = "webview")]
    fn open_webview(self: &Rc<Self>, open: familiar_engine::WebViewOpen) {
        // Same id: reuse the existing view.
        if let Some(pane) = self.webviews.borrow().iter().find(|p| p.id == open.id) {
            pane.load(&open);
            if let Some(window) = &pane.window {
                window.present();
            } else if let Some(n) = self.side.page_num(&pane.view) {
                self.side.set_current_page(Some(n));
            }
            return;
        }
        let weak = Rc::downgrade(self);
        let id = open.id.clone();
        let mut pane = crate::webview::WebPane::new(&open, move |message| {
            if let Some(this) = weak.upgrade() {
                this.on_page_message(&id, message);
            }
        });
        if open.dock.is_some() {
            self.add_side_tab(&pane.view, &open.id);
            if let Some(n) = self.side.page_num(&pane.view) {
                self.side.set_current_page(Some(n));
            }
        } else {
            let header = adw::HeaderBar::new();
            let toolbar = adw::ToolbarView::new();
            toolbar.add_top_bar(&header);
            toolbar.set_content(Some(&pane.view));
            let window = adw::Window::builder()
                .title(&open.id)
                .default_width(open.width.unwrap_or(900))
                .default_height(open.height.unwrap_or(700))
                .content(&toolbar)
                .build();
            window.set_transient_for(self.root.root().and_downcast::<gtk::Window>().as_ref());
            let weak = Rc::downgrade(self);
            let id = open.id.clone();
            window.connect_close_request(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.webviews.borrow_mut().retain(|p| p.id != id);
                }
                glib::Propagation::Proceed
            });
            window.present();
            pane.window = Some(window);
        }
        self.webviews.borrow_mut().push(pane);
    }

    #[cfg(feature = "webview")]
    fn close_webview(&self, id: &str) {
        let pane = {
            let mut panes = self.webviews.borrow_mut();
            let Some(i) = panes.iter().position(|p| p.id == id) else { return };
            panes.remove(i)
        };
        match &pane.window {
            Some(window) => window.close(),
            None => self.remove_side_tab(&pane.view),
        }
    }

    #[cfg(feature = "webview")]
    fn on_page_message(self: &Rc<Self>, id: &str, message: crate::webview::BridgeMessage) {
        use crate::webview::BridgeMessage;
        let out = match message {
            BridgeMessage::Send { text, aliases } => self.engine.borrow_mut().send_text(&text, aliases),
            BridgeMessage::Gmcp { package, data } => self.engine.borrow_mut().send_gmcp(&package, data.as_deref()),
            BridgeMessage::Receive(text) => self.engine.borrow_mut().inject_line(&text),
            BridgeMessage::Display(text) => {
                self.output.append_line(&familiar_ansi::AnsiParser::new().parse_line(&text));
                Vec::new()
            }
            BridgeMessage::Close => {
                self.close_webview(id);
                Vec::new()
            }
        };
        self.apply(out);
    }

    #[cfg(not(feature = "webview"))]
    fn webview(&self, command: WebViewCommand) {
        let WebViewCommand::Open(open) = command else { return };
        let who = if open.from_server { "The server wants" } else { "You asked" };
        self.output.notice(&format!(
            "{who} to open a web view, but this build doesn't include them. Install webkitgtk-6.0 and build with --features webview."
        ));
        if let Some(url) = open.url {
            let mut line = familiar_ansi::StyledLine::plain(format!("Open {url} in your browser instead"));
            line.linkify();
            self.output.append_line(&line);
        }
    }

    fn play_sound(&self, path: &str) {
        let path = familiar_config::paths::expand(path);
        if !path.is_file() {
            self.output.notice(&format!("Sound file not found: {}", path.display()));
            return;
        }
        let mut sounds = self.sounds.borrow_mut();
        sounds.retain(|clip| !clip.is_finished());
        let output = Rc::downgrade(&self.output);
        let notice: Rc<dyn Fn(String)> = Rc::new(move |text| {
            if let Some(output) = output.upgrade() {
                output.notice(&text);
            }
        });
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(clip) = crate::media_player::Clip::play(&name, &path, 1.0, 1, notice) {
            sounds.push(clip);
        }
    }

    /// Shows connection state on the tab: a spinner while connecting, an icon once disconnected.
    fn set_status(&self, status: &Status) {
        if let Some(page) = self.page.borrow().as_ref() {
            page.set_loading(*status == Status::Connecting);
        }
        if matches!(status, Status::Disconnected(_)) {
            self.mcp_badge.set_visible(false);
            self.refresh_status_bar();
        }
        *self.disconnected.borrow_mut() = match status {
            Status::Disconnected(reason) => Some(reason.clone().unwrap_or_else(|| "Disconnected".into())),
            _ => None,
        };
        self.update_indicator();
    }

    fn update_indicator(&self) {
        let Some(page) = self.page.borrow().clone() else { return };
        if let Some(reason) = self.disconnected.borrow().as_deref() {
            page.set_indicator_icon(Some(&gio::ThemedIcon::new("network-offline-symbolic")));
            page.set_indicator_tooltip(reason);
        } else if self.important.get() {
            page.set_indicator_icon(Some(&gio::ThemedIcon::new("starred-symbolic")));
            page.set_indicator_tooltip("An important trigger fired");
        } else {
            page.set_indicator_icon(None::<&gio::Icon>);
        }
    }

    fn mark_activity(&self, important: bool) {
        let Some(page) = self.page.borrow().clone() else { return };
        if page.is_selected() {
            return;
        }
        page.set_needs_attention(true);
        if important && !self.important.get() {
            self.important.set(true);
            self.update_indicator();
        }
    }

    /// The user switched to this tab.
    pub fn seen(&self) {
        if let Some(page) = self.page.borrow().as_ref() {
            page.set_needs_attention(false);
        }
        if self.important.replace(false) {
            self.update_indicator();
        }
    }
}
