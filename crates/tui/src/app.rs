//! Application state and behaviour: tabs, overlays, keys, mouse, commands and side effects.
//! Drawing is in `ui.rs`; this module never touches the terminal directly.

use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use familiar_config::{Config, World};
use familiar_engine::keymap::{Platform, Scope};
use familiar_engine::{EditRequest, KeyChord, Keymap, Output, Status};
#[cfg(test)]
use familiar_net::SessionEvent;
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use tokio::sync::mpsc::UnboundedSender;

use familiar_agent::{AgentRequest, Agents};
use crate::buffer::{Buffer, Cell, Selection};
use crate::editor::Document;
use crate::syntax::{Editor, Installed};
use crate::rules::RulesView;
use crate::term::{PtyEvent, PtySender, Term, TermPos, TermSelection};
use crate::form::{FieldKind, WorldForm};
use familiar_engine::fuzzy;
use crate::keyboard::KeysView;
use crate::input::{Input, clean_paste};
use crate::session::{Effect, Panel, Session};

/// An event from a connection: (session id, connection generation, event).
pub type NetEvent = (u64, u64, familiar_net::Delivery);

/// Commands only the terminal client has.
pub const TUI_COMMANDS: &[(&str, &str)] = &[
    ("/connect [<world> [<character>]]", "connect to a saved world, or pick one"),
    ("/world", "save or edit this tab's world (address, character, login)"),
    ("/close", "close this tab"),
    ("/sidebar", "show or hide the sidebar (map, stats, spawn windows)"),
    ("/colors [standard|terminal]", "draw the 16 basic colours exactly, or with the terminal's theme"),
    ("/config", "edit the config file in $EDITOR"),
    ("/editor [tab|sidebar|fullscreen]", "open $EDITOR in a tab, beside the world, or with the whole terminal"),
    ("/editor syntax [force]", "install MOO highlighting for $EDITOR (micro, Vim, Neovim, Emacs)"),
    ("/agent [<name>|stop|list]", "run an LLM agent (claude, codex, agy, grok) beside the world, with the world's tools"),
    ("/rules", "edit triggers, aliases, keyboard macros and variables"),
    ("/keys", "change the keyboard shortcuts"),
    ("/import <path>", "import worlds, characters and rules from a BeipMU Config.txt"),
    ("/quit", "disconnect everything and quit"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tab {
    Main(u64),
    Puppet(u64, String),
    /// An `$EDITOR` running in the tab (an `EditorTab::id`).
    Editor(u64),
}

/// How long a toast stays, and how long a first Ctrl+C waits for the second.
const TOAST_TIME: Duration = Duration::from_secs(4);
const QUIT_TIME: Duration = Duration::from_secs(2);

/// How often the output scrolls while a selection is held at its top or bottom edge.
const AUTOSCROLL: Duration = Duration::from_millis(40);

pub enum Action {
    Connect { world: Box<World>, character: Option<String> },
    /// A keyboard shortcut's action, by id (`familiar_engine::keymap`).
    Run(&'static str),
    Insert(String),
}

pub struct Item {
    pub group: &'static str,
    pub label: String,
    pub detail: String,
    pub action: Action,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKind {
    Connect,
    Palette,
    History,
}

pub struct Picker {
    pub kind: PickerKind,
    pub title: &'static str,
    pub query: Input,
    pub items: Vec<Item>,
    /// Indexes into `items` that match, best first, with the matched label positions.
    pub matches: Vec<(usize, Vec<usize>)>,
    pub selected: usize,
}

impl Picker {
    fn new(kind: PickerKind, title: &'static str, items: Vec<Item>) -> Self {
        let mut p = Self { kind, title, query: Input::new(1), items, matches: Vec::new(), selected: 0 };
        p.refilter();
        p
    }

    pub fn refilter(&mut self) {
        let query = self.query.text.trim().to_string();
        let mut scored: Vec<(i64, usize, Vec<usize>)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                if item.group.is_empty() {
                    // Always offered (e.g. "Connect to host:port").
                    return Some((i64::MAX, i, Vec::new()));
                }
                fuzzy::score(&query, &item.label)
                    .or_else(|| fuzzy::score(&query, &item.detail).map(|(s, _)| (s - 40, Vec::new())))
                    .map(|(s, pos)| (s, i, pos))
            })
            .collect();
        if !query.is_empty() {
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        }
        self.matches = scored.into_iter().map(|(_, i, pos)| (i, pos)).collect();
        self.selected = 0;
    }

}

pub enum Overlay {
    Picker(Box<Picker>),
    World(Box<WorldForm>),
    Rules(Box<RulesView>),
    /// The keyboard shortcuts, to change.
    Keys(Box<KeysView>),
    /// The search bar over the output.
    Find(Box<Find>),
    Help,
}

/// Searching the output: what's typed, and the match being shown.
pub struct Find {
    pub query: Input,
    /// The `Buffer::id` searched.
    pub buffer: u64,
    /// The match shown: its entry and bytes.
    pub current: Option<(u64, Range<usize>)>,
    /// Which match that is, counting from the newest, and how many there are.
    pub position: (usize, usize),
}

/// A suggestion under a `/` command being typed.
pub struct Suggestion {
    /// The input text if it's accepted.
    pub insert: String,
    pub label: String,
    pub detail: String,
}

/// Something to open in `$EDITOR`.
#[derive(Clone)]
pub enum External {
    /// Open an editor on `request`, at `line` if given.
    Edit { session: u64, request: EditRequest, line: Option<u32> },
    /// The input box of a session's tab, or of one of its puppets.
    EditInput { session: u64, puppet: Option<String> },
    EditConfig,
    /// An LLM agent working on a session's world. It isn't an edit: nothing comes back.
    Agent { session: u64 },
}

/// An editor running in a tab, or beside the world it was opened from.
pub struct EditorTab {
    pub id: u64,
    pub title: String,
    pub term: Term,
    job: External,
    /// The file being edited; an agent has none.
    document: Option<Document>,
    /// An agent's MCP endpoint token.
    agent: Option<String>,
    /// The session whose main tab it sits beside, taking the sidebar's place. It has no tab
    /// of its own then.
    pub docked: Option<u64>,
    /// For a docked editor: keys go to it rather than to the world's input.
    pub focused: bool,
    /// True after an agent process exits while the pane stays open for inspection.
    pub exited: bool,
}

impl EditorTab {
    pub fn is_agent(&self) -> bool {
        matches!(self.job, External::Agent { .. })
    }

    /// Throws away the edit, if it is one. Returns what to tell the user.
    fn discard(self) -> String {
        match self.document {
            Some(document) => {
                document.discard();
                format!("Closed the editor on {} without saving", self.title)
            }
            None => format!("Stopped {}", self.title),
        }
    }
}

/// The map's screen area, the map-unit rectangle it shows (x0, y0, x1, y1), and its area name.
pub type MapHit = (Rect, (f64, f64, f64, f64), String);

/// A row of a buffer on screen.
pub struct RowHit {
    pub y: u16,
    pub x: u16,
    pub width: u16,
    /// The `Buffer::id`, the entry and which of its wrapped rows this is.
    pub buffer: u64,
    pub seq: u64,
    pub row: usize,
    /// In the live tail shown under a scrolled-back view, which stays where it is.
    pub live: bool,
}

/// Where the left button went down on a buffer's text.
#[derive(Clone, Copy)]
pub struct Press {
    /// The `Buffer::id`.
    pub buffer: u64,
    pub cell: Cell,
    /// It went down in the live tail (see [`RowHit::live`]).
    pub live: bool,
}

/// Where things were drawn, for the mouse.
#[derive(Default)]
pub struct Hits {
    pub tabs: Vec<(Rect, usize)>,
    pub panels: Vec<(Rect, usize)>,
    /// (row, first column, last column + 1, uri)
    pub links: Vec<(u16, u16, u16, String)>,
    pub rows: Vec<RowHit>,
    pub output: Rect,
    /// The part of the output that scrolls (all of it, or the history above the live tail),
    /// and the `Buffer::id` shown there.
    pub scrolling: Option<(u64, Rect)>,
    pub sidebar: Rect,
    pub picker_items: Vec<(Rect, usize)>,
    /// The map's area and the map-unit rectangle it shows: (x0, y0, x1, y1).
    pub map: Option<MapHit>,
    /// Where an editor tab's screen is.
    pub editor: Rect,
    /// Where the sidebar's panel is drawn, under its tabs.
    pub panel_body: Rect,
}

pub struct App {
    pub config: Config,
    config_path: PathBuf,
    /// The config file couldn't be read, so it mustn't be overwritten.
    config_error: Option<String>,
    pub sessions: Vec<Session>,
    next_id: u64,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub overlay: Option<Overlay>,
    pub sidebar: bool,
    pub toasts: Vec<(String, Instant)>,
    speaker: familiar_speech::Speaker,
    pub focused: bool,
    pub quit_armed: Option<Instant>,
    pub quit: bool,
    net_tx: UnboundedSender<NetEvent>,
    pub hits: Hits,
    pub images: crate::images::Images,
    /// An edit that needs the terminal to itself; the main loop runs it.
    pub external: Option<External>,
    pub editors: Vec<EditorTab>,
    pty_tx: PtySender,
    /// LLM agents: the MCP server that serves them the worlds' tools, and their calls.
    agents: Agents,
    /// The size of the whole terminal at the last draw.
    pub screen: (u16, u16),
    /// Text being selected (or last selected) with the mouse.
    pub selection: Option<Selection>,
    press: Option<Press>,
    /// Text selected with the mouse in an editor or agent terminal pane (`(editor_id, selection)`).
    pub term_selection: Option<(u64, TermSelection)>,
    pub(crate) term_press: Option<(u64, TermPos)>,
    /// Where the mouse is while it's dragging a selection, and when the view last scrolled to
    /// keep up with it.
    drag: Option<(Position, Instant)>,
    /// Text for the main loop to put on the clipboard.
    pub clipboard: Option<String>,
    pub suggestion: usize,
    pub suggestions_hidden: bool,
    pub started: Instant,
    /// The output pane's size at the last draw.
    pub view: (u16, u16),
    /// The size sent to servers (NAWS).
    naws: (u16, u16),
    esc_at: Option<Instant>,
    /// A saved world Ctrl+D was pressed on once (in the picker).
    delete_armed: Option<String>,
    sounds: familiar_platform::SoundPlayer,
    /// The keyboard shortcuts, from `[settings.terminal_keys]` and the defaults.
    pub keymap: Keymap,
    /// What was last searched for in the output, for Find Next with the search bar closed.
    last_find: Option<Box<Find>>,
    /// The last event changed nothing on screen, so the next frame needn't be drawn.
    pub unchanged: bool,
    /// User asked for a full screen redraw (Ctrl+L).
    pub redraw: bool,
    /// How far the keys window is scrolled.
    pub help_scroll: u16,
    /// The editor or agent whose program was sent a mouse press, and so gets what follows it
    /// (the drag and the release) wherever the mouse goes.
    pub(crate) term_mouse: Option<u64>,
    /// The height of the output pane with a one-row input: what servers are told (NAWS), so
    /// that typing a long line doesn't resize the world.
    pub naws_height: u16,
}

impl App {
    pub fn new(net_tx: UnboundedSender<NetEvent>, pty_tx: PtySender, agent_tx: UnboundedSender<AgentRequest>) -> Self {
        let config_path = familiar_config::default_config_path();
        let (config, config_error) = match Config::load(&config_path) {
            Ok(c) => (c, None),
            Err(e) => (Config::default(), Some(e.to_string())),
        };
        crate::theme::set_terminal_colors(config.settings.terminal_colors);
        let keymap = Keymap::new(&config.settings, Platform::Terminal);
        let mut app = Self {
            config,
            config_path,
            config_error: config_error.clone(),
            sessions: Vec::new(),
            next_id: 1,
            tabs: Vec::new(),
            active: 0,
            overlay: None,
            sidebar: true,
            toasts: Vec::new(),
            speaker: familiar_speech::Speaker::new(familiar_config::APP_NAME),
            focused: true,
            quit_armed: None,
            quit: false,
            net_tx,
            hits: Hits::default(),
            images: Default::default(),
            external: None,
            editors: Vec::new(),
            pty_tx,
            agents: Agents::new(agent_tx, None),
                    screen: (80, 24),
            selection: None,
            press: None,
            term_selection: None,
            term_press: None,
            drag: None,
            clipboard: None,
            suggestion: 0,
            suggestions_hidden: false,
            started: Instant::now(),
            view: (80, 24),
            naws: (0, 0),
            esc_at: None,
            delete_armed: None,
            sounds: familiar_platform::SoundPlayer::new(),
            keymap,
            last_find: None,
            unchanged: false,
            redraw: false,
            help_scroll: 0,
            term_mouse: None,
            naws_height: 0,
        };
        if let Some(e) = config_error {
            app.toast(&format!("Couldn't read the config ({e}); changes won't be saved"));
        }
        app.open_connect_picker();
        app
    }

    pub fn toast(&mut self, text: &str) {
        self.toasts.push((text.to_string(), Instant::now()));
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    fn save_config(&mut self) {
        if self.config_error.is_some() {
            return;
        }
        if let Err(e) = self.config.save(&self.config_path) {
            self.toast(&format!("Couldn't save the config: {e}"));
        }
    }

    /// An action's first key as people read it ("Alt+→"), for hints. None if it has no key.
    pub fn key_for(&self, id: &str) -> Option<String> {
        self.keymap.keys(id).first().map(crate::keys::pretty)
    }

    /// A message in the current tab's output, or a toast where there's no output.
    pub(super) fn notice(&mut self, text: &str) {
        match self.current_buffer() {
            Some(buffer) => {
                buffer.notice(text);
                buffer.scroll_to_bottom();
            }
            None => self.toast(text),
        }
    }

    // ----- Tabs and sessions -----

    pub fn session_index(&self, id: u64) -> Option<usize> {
        self.sessions.iter().position(|s| s.id == id)
    }

    /// The active tab's session index and puppet name.
    pub fn current(&self) -> Option<(usize, Option<String>)> {
        match self.tabs.get(self.active)? {
            Tab::Main(id) => Some((self.session_index(*id)?, None)),
            Tab::Puppet(id, name) => Some((self.session_index(*id)?, Some(name.clone()))),
            Tab::Editor(_) => None,
        }
    }

    pub fn current_input(&mut self) -> Option<&mut Input> {
        let (i, puppet) = self.current()?;
        let s = &mut self.sessions[i];
        Some(match puppet {
            Some(name) => &mut s.puppet_mut(&name).input,
            None => &mut s.input,
        })
    }

    pub fn current_buffer(&mut self) -> Option<&mut Buffer> {
        let (i, puppet) = self.current()?;
        let s = &mut self.sessions[i];
        Some(match puppet {
            Some(name) => &mut s.puppet_mut(&name).buffer,
            None => &mut s.output,
        })
    }

    pub fn tab_title(&self, tab: &Tab) -> String {
        match tab {
            Tab::Main(id) => self.session_index(*id).map(|i| self.sessions[i].title()).unwrap_or_default(),
            Tab::Puppet(_, name) => format!("↳ {name}"),
            Tab::Editor(id) => match self.editors.iter().find(|e| e.id == *id) {
                Some(e) if e.is_agent() => format!("✦ {}", e.title),
                Some(e) => format!("✎ {}", e.title),
                None => String::new(),
            },
        }
    }

    pub fn switch_to(&mut self, tab: usize) {
        if tab < self.tabs.len() {
            self.active = tab;
            self.suggestions_hidden = false;
            self.mark_seen();
        }
    }

    /// Clears unread markers for what's on screen.
    pub fn mark_seen(&mut self) {
        let Some((i, puppet)) = self.current() else { return };
        let s = &mut self.sessions[i];
        match puppet {
            Some(name) => s.puppet_mut(&name).unread = 0,
            None => {
                s.unread = 0;
                s.important = false;
            }
        }
    }

    pub fn open_session(&mut self, world: World, character: Option<String>) {
        let character = character.and_then(|name| world.characters.iter().find(|c| c.name.eq_ignore_ascii_case(&name)).cloned()).or_else(|| world.characters.first().cloned());
        let id = self.next_id;
        self.next_id += 1;
        let (session, out) = Session::new(id, &self.config, world, character);
        self.sessions.push(session);
        self.tabs.push(Tab::Main(id));
        self.active = self.tabs.len() - 1;
        let idx = self.sessions.len() - 1;
        self.apply(idx, out);
        self.start_scripting(idx);
        if !self.sessions[idx].engine.map().is_empty() && self.view.0 >= 100 {
            self.sidebar = true;
        }
        self.connect(idx);
    }

    /// Opens a saved world by name (ignoring case), as a named character or the first.
    pub fn open_saved(&mut self, world: &str, character: Option<&str>) -> bool {
        let Some(w) = self.config.worlds.iter().find(|w| w.name.eq_ignore_ascii_case(world)).cloned() else {
            self.toast(&format!("No saved world called {world}"));
            return false;
        };
        self.open_session(w, character.map(str::to_string));
        true
    }

    fn start_scripting(&mut self, idx: usize) {
        let host = match familiar_script::JsHost::new() {
            Ok(h) => h,
            Err(e) => {
                self.sessions[idx].output.notice(&format!("Scripting is unavailable: {e}"));
                return;
            }
        };
        let mut out = self.sessions[idx].engine.set_script_host(Box::new(host));
        for path in self.sessions[idx].engine.startup_scripts() {
            out.push(Output::Notice(format!("Running {}", familiar_config::paths::display(&path))));
            out.extend(self.sessions[idx].engine.load_script(&path));
        }
        self.apply(idx, out);
    }

    fn connect(&mut self, idx: usize) {
        let s = &mut self.sessions[idx];
        if s.engine.is_connected() {
            return;
        }
        if self.naws.0 > 0 {
            s.engine.set_window_size(self.naws.0, self.naws.1);
        }
        s.generation += 1;
        let (id, generation) = (s.id, s.generation);
        let (mut events, out) = s.engine.connect();
        let tx = self.net_tx.clone();
        tokio::spawn(async move {
            while let Some(event) = events.delivery().await {
                if tx.send((id, generation, event)).is_err() {
                    break;
                }
            }
        });
        self.apply(idx, out);
    }

    pub fn close_tab(&mut self) {
        let Some(tab) = self.tabs.get(self.active).cloned() else { return };
        match tab {
            Tab::Main(id) => {
                if let Some(i) = self.session_index(id) {
                    let engine = &mut self.sessions[i].engine;
                    if let Err(e) = engine.save_map().and_then(|_| engine.retry_store()) {
                        self.toast(&format!("Tab kept open: {e}. Use /retry."));
                        return;
                    }
                }
                // An editor beside the world goes with it.
                let docked: Vec<u64> = self.editors.iter().filter(|e| e.docked == Some(id)).map(|e| e.id).collect();
                for editor in docked {
                    if let Some(editor) = self.remove_editor(editor) {
                        let message = editor.discard();
                        self.toast(&message);
                    }
                }
                // Calls still waiting fail: their results can't arrive now.
                self.agents.forget(id);
                if let Some(i) = self.session_index(id) {
                    let mut s = self.sessions.remove(i);
                    s.engine.disconnect();
                    if s.logging {
                        s.engine.toggle_log();
                    }
                }
                self.tabs.retain(|t| !matches!(t, Tab::Main(i) | Tab::Puppet(i, _) if *i == id));
            }
            Tab::Puppet(id, name) => {
                if let Some(i) = self.session_index(id) {
                    self.sessions[i].engine.set_puppet_open(&name, false);
                }
                self.tabs.remove(self.active);
            }
            Tab::Editor(id) => {
                // Dropping it stops the editor.
                if let Some(editor) = self.remove_editor(id) {
                    let message = editor.discard();
                    self.toast(&message);
                }
            }
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        if self.tabs.is_empty() {
            self.open_connect_picker();
        }
        self.mark_seen();
    }

    pub fn shutdown(&mut self) {
        for editor in self.editors.drain(..) {
            let _ = editor.discard();
        }
        for s in &mut self.sessions {
            if let Err(e) = s.engine.save_map().and_then(|_| s.engine.retry_store()) {
                eprintln!("{e}");
            }
            s.engine.disconnect();
            if s.logging {
                s.engine.toggle_log();
            }
        }
        self.sounds.stop(None);
    }

    // ----- Engine output -----

    pub fn on_net(&mut self, (id, generation, event): NetEvent) {
        let Some(idx) = self.session_index(id) else { return };
        if self.sessions[idx].generation != generation {
            return;
        }
        let out = self.sessions[idx].engine.handle_event(event.event);
        self.apply(idx, out);
    }

    pub fn apply(&mut self, idx: usize, outputs: Vec<Output>) {
        let id = self.sessions[idx].id;
        let visible = self.tabs.get(self.active) == Some(&Tab::Main(id)) && self.overlay_allows_view();
        let effects = self.sessions[idx].apply(outputs, visible);
        for effect in effects {
            self.effect(idx, effect);
        }
    }

    fn overlay_allows_view(&self) -> bool {
        !matches!(&self.overlay, Some(Overlay::Picker(p)) if p.kind == PickerKind::Connect)
    }

    // ----- Time -----

    /// When the app next needs to wake up without input.
    pub fn next_wake(&mut self) -> Instant {
        let now = Instant::now();
        let mut wake = now + Duration::from_secs(1);
        for s in &mut self.sessions {
            if let Some(d) = s.engine.next_deadline() {
                wake = wake.min(d);
            }
        }
        if self.animating() {
            wake = wake.min(now + Duration::from_millis(120));
        }
        // A selection held at the edge of the output keeps scrolling without the mouse moving.
        if (self.press.is_some() || self.term_press.is_some()) && self.drag.is_some() {
            wake = wake.min(now + AUTOSCROLL);
        }
        wake
    }

    /// Something on screen changes with time alone.
    pub fn animating(&self) -> bool {
        self.sessions.iter().any(|s| s.status == Status::Connecting) || !self.toasts.is_empty() || self.quit_armed.is_some()
    }

    pub fn on_tick(&mut self) {
        let now = Instant::now();
        if let Some((at, _)) = self.drag {
            self.drag_to(at);
        }
        for idx in 0..self.sessions.len() {
            if self.sessions[idx].engine.next_deadline().is_some_and(|d| d <= now) {
                let out = self.sessions[idx].engine.tick(now);
                self.apply(idx, out);
            }
        }
        self.housekeeping();
    }

    /// What runs out with time. Before every frame, not only when nothing else is happening:
    /// with output streaming in (or the mouse moving), the timer may never get its turn.
    pub fn housekeeping(&mut self) {
        let toasts = self.toasts.len();
        self.toasts.retain(|(_, at)| at.elapsed() < TOAST_TIME);
        if self.quit_armed.is_some_and(|at| at.elapsed() > QUIT_TIME) {
            self.quit_armed = None;
            self.unchanged = false;
        }
        if self.toasts.len() != toasts {
            self.unchanged = false;
        }
        self.sounds.tidy();
    }

    /// The output pane was drawn at this size. Tells servers (NAWS) when it changes.
    pub fn set_view(&mut self, width: u16, height: u16) {
        self.view = (width, height);
        if width == 0 {
            return;
        }
        // The height with a one-row input, so the size doesn't change with every long line
        // typed; and only for the world on screen, whose pane this is (another tab's may have
        // a sidebar this one doesn't).
        self.naws = (width, if self.naws_height > 0 { self.naws_height } else { height });
        if let Some((i, _)) = self.current() {
            self.sessions[i].engine.set_window_size(self.naws.0, self.naws.1);
        }
    }

    // ----- Input -----

    /// If a world's name changed from `before` to the config as it is now, has the tabs open on
    /// it follow it. Before they're reloaded: they'd no longer find their world otherwise.
    pub(crate) fn world_renamed(&mut self, before: &Config) {
        if let Some((from, to)) = before.renamed_world(&self.config) {
            familiar_engine::Engine::world_renamed(self.sessions.iter_mut().map(|s| &mut s.engine), &from, &to);
            for s in &mut self.sessions {
                if s.engine.world().name == to {
                    s.input.set_history_path(familiar_config::history_path(&to));
                }
            }
        }
    }

    /// Terminal window title (OSC 0): active world name + total unread count.
    pub fn terminal_title(&self) -> String {
        let unread: usize = self.sessions.iter().map(|s| s.unread).sum();
        let active = self.current().map(|(i, _)| self.sessions[i].title());
        match (active, unread) {
            (Some(title), 0) => format!("{title} — Familiar"),
            (Some(title), n) => format!("({n}) {title} — Familiar"),
            (None, 0) => "Familiar".into(),
            (None, n) => format!("({n}) Familiar"),
        }
    }

    fn clear_images(&mut self) {
        self.images.clear();
        for session in &mut self.sessions {
            session.output.clear_pictures();
        }
    }

    /// Rereads the config file (after editing it) and gives sessions the new rules.
    pub fn reload_config(&mut self) {
        match Config::load(&self.config_path) {
            Ok(config) => {
                let before = std::mem::replace(&mut self.config, config);
                self.world_renamed(&before);
                if before.settings.inline_images && !self.config.settings.inline_images {
                    self.clear_images();
                }
                self.config_error = None;
                crate::theme::set_terminal_colors(self.config.settings.terminal_colors);
                self.keymap = Keymap::new(&self.config.settings, Platform::Terminal);
                for idx in 0..self.sessions.len() {
                    self.sessions[idx].apply_settings(
                        self.config.settings.scrollback_lines,
                        self.config.settings.show_timestamps,
                        self.config.settings.terminal_history_completion,
                    );
                    let out = self.sessions[idx].engine.reload(&self.config);
                    self.apply(idx, out);
                }
                self.toast("Config reloaded");
            }
            Err(e) => {
                // The file holds edits the app doesn't have, so it mustn't be written over.
                self.config_error = Some(e.to_string());
                self.toast(&format!("The config has an error, so it wasn't reloaded and changes won't be saved until it's fixed: {e}"));
            }
        }
    }

}

mod actions;
mod agents;
mod editing;
pub use editing::{DOCK_MIN_WIDTH, dock_width};
mod effects;
mod events;
mod keyboard;
mod overlays;
mod rules;

use events::parse_address;

#[cfg(test)]
mod tests {
    use super::events::{chord, is_readline_key, reaches_past_editor};
    use super::overlays::insert_for;
    use super::*;

    #[test]
    fn command_inserts_stop_at_placeholders() {
        assert_eq!(insert_for("/script load <path>"), "/script load ");
        assert_eq!(insert_for("/script reload"), "/script reload");
        assert_eq!(insert_for("/set [<name> [<value>]]"), "/set ");
        assert_eq!(insert_for("/@<code>"), "/@");
        assert_eq!(insert_for("/images on|off"), "/images ");
        assert_eq!(insert_for("/map [go|here|addroom|import|track|clear] ..."), "/map ");
    }

    #[test]
    fn an_editor_beside_a_world_leaves_the_world_room() {
        // 80 columns for the editor (and its border) once the world can keep 40.
        assert_eq!(dock_width(120), 80);
        assert_eq!(dock_width(160), 80);
        // Wider than that, half each.
        assert_eq!(dock_width(200), 100);
        // Narrower, the world keeps its 40 and the editor has the rest.
        assert_eq!(dock_width(110), 70);
        assert_eq!(dock_width(DOCK_MIN_WIDTH), 50);
        assert!((DOCK_MIN_WIDTH..300).all(|w| w - dock_width(w) >= 40));
    }

    #[test]
    fn rule_arguments_settings_and_bells_reach_the_right_handlers() {
        use tokio::sync::mpsc::unbounded_channel;
        let mut app = App::new(unbounded_channel().0, unbounded_channel().0, unbounded_channel().0);
        app.config_error = Some("test session, no writes".into());
        app.config = Config::default();
        for id in 1..=2 {
            let (s, _) = Session::new(id, &app.config, World::default(), None);
            app.sessions.push(s);
            app.tabs.push(Tab::Main(id));
        }
        for cmd in ["/triggers off", "/triggers groups", "/aliases off", "/inbox", "/trace on", "/proposal", "/draft", "/retry", "/map preview Gate", "//quit"] {
            assert!(!app.client_command(cmd));
        }
        for (idx, cmd) in [(0, "/timestamps on"), (1, "/speech on")] {
            let out = app.sessions[idx].engine.submit(cmd, false);
            app.apply(idx, out);
        }
        for s in &mut app.sessions {
            assert!(s.engine.settings().show_timestamps && s.engine.settings().speak_output);
            for replay in [false, true] {
                s.engine.handle_event(SessionEvent::Backlog(replay));
                let out = s.engine.handle_event(SessionEvent::Line("ring\x07".into()));
                let bells = s.apply(out, true).iter().filter(|e| matches!(e, Effect::Bell)).count();
                assert_eq!(bells, usize::from(!replay));
            }
        }
    }

    #[test]
    fn disabling_images_clears_all_worlds() {
        use tokio::sync::mpsc::unbounded_channel;
        let mut app = App::new(unbounded_channel().0, unbounded_channel().0, unbounded_channel().0);
        app.config_error = Some("test session, no writes".into());
        app.config = Config::default();
        app.config.settings.inline_images = true;
        for id in 1..=2 {
            let (mut session, _) = Session::new(id, &app.config, World::default(), None);
            let out = session.engine.handle_event(SessionEvent::Line("https://example.org/p.png".into()));
            session.apply(out, true);
            assert!(session.output.entry(0).unwrap().pictures.is_some());
            app.sessions.push(session);
            app.tabs.push(Tab::Main(id));
        }
        let out = app.sessions[0].engine.submit("/images off", false);
        app.apply(0, out);
        assert!(!app.config.settings.inline_images);
        for session in &app.sessions {
            assert!(!session.engine.settings().inline_images);
            assert!(session.output.entry(0).unwrap().pictures.is_none());
        }
    }

    #[test]
    fn addresses() {
        let w = parse_address("lambda.moo.mud.org:8888").unwrap();
        assert_eq!((w.host.as_str(), w.port, w.tls), ("lambda.moo.mud.org", 8888, false));
        assert!(parse_address("aardmud.org 4010 tls").unwrap().tls);
        assert!(parse_address("Aardwolf").is_none());
        assert!(parse_address("localhost 4000").is_some());
    }

    #[test]
    fn macro_chords_use_gdk_names() {
        let key = |code, m| KeyEvent::new(code, m);
        assert_eq!(chord(&key(KeyCode::F(5), KeyModifiers::NONE)).unwrap().to_string(), "F5");
        assert_eq!(chord(&key(KeyCode::Char('K'), KeyModifiers::SHIFT)).unwrap().to_string(), "K");
        assert_eq!(chord(&key(KeyCode::Char('k'), KeyModifiers::CONTROL | KeyModifiers::SHIFT)).unwrap().to_string(), "Ctrl+Shift+K");
        let mut kp = key(KeyCode::Char('8'), KeyModifiers::NONE);
        kp.state = KeyEventState::KEYPAD;
        assert_eq!(chord(&kp).unwrap().to_string(), "KP_8");
        assert_eq!(chord(&key(KeyCode::Char(']'), KeyModifiers::ALT)).unwrap().to_string(), "Alt+bracketright");
        assert_eq!(chord(&key(KeyCode::Char('.'), KeyModifiers::CONTROL)).unwrap().to_string(), "Ctrl+period");
    }

    #[test]
    fn key_presses_find_their_shortcuts() {
        let keymap = Keymap::new(&familiar_config::Settings::default(), Platform::Terminal);
        let action = |code, m| keymap.lookup(Scope::Window, &chord(&KeyEvent::new(code, m)).unwrap());
        assert_eq!(action(KeyCode::Char('k'), KeyModifiers::CONTROL), Some("palette"));
        assert_eq!(action(KeyCode::Char(']'), KeyModifiers::ALT), Some("next-panel"));
        assert_eq!(action(KeyCode::Char('3'), KeyModifiers::ALT), Some("tab-3"));
        assert_eq!(action(KeyCode::PageDown, KeyModifiers::CONTROL), Some("next-tab"));
        assert_eq!(action(KeyCode::F(1), KeyModifiers::NONE), Some("keyboard"));
        assert_eq!(action(KeyCode::F(3), KeyModifiers::SHIFT), Some("find-previous"));
        assert_eq!(action(KeyCode::Char('b'), KeyModifiers::ALT), cfg!(target_os = "macos").then_some("prev-tab"));
        assert_eq!(action(KeyCode::Char('a'), KeyModifiers::NONE), None);
    }

    #[test]
    fn an_editor_keeps_most_keys() {
        let key = |text: &str| KeyChord::parse(text).unwrap();
        assert!(reaches_past_editor("next-tab", &key("Alt+Right"), false));
        assert!(reaches_past_editor("tab-2", &key("Alt+2"), false));
        assert!(reaches_past_editor("move-editor", &key("F7"), false));
        assert!(!reaches_past_editor("editor-focus", &key("F6"), false), "only beside a world");
        assert!(reaches_past_editor("editor-focus", &key("F6"), true));
        assert!(!reaches_past_editor("palette", &key("Ctrl+K"), true));
        // Esc then b, quickly, in Vim.
        assert!(!reaches_past_editor("prev-tab", &key("Alt+B"), false));
        assert!(!reaches_past_editor("next-tab", &key("Alt+F"), true));
    }

    #[test]
    fn readline_keys_are_shortcuts_only_on_an_empty_line() {
        assert!(is_readline_key(&KeyChord::parse("Ctrl+K").unwrap()));
        assert!(is_readline_key(&KeyChord::parse("Ctrl+W").unwrap()));
        assert!(!is_readline_key(&KeyChord::parse("Ctrl+P").unwrap()));
        assert!(!is_readline_key(&KeyChord::parse("Ctrl+Shift+K").unwrap()));
    }
}
