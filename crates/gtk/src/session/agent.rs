//! LLM agents (`/agent`) beside a world: a terminal (VTE) in the side dock running the agent,
//! and the host that answers its requests of the world through `familiar_agent`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use familiar_agent::{AgentRequest, Agents, Launch};
use familiar_engine::{AgentTool, Engine};
use gtk::{gdk, gio, glib};
use vte4::prelude::*;

use super::SessionView;
use crate::output::OutputView;

/// The app's agents: one MCP server for every world, and the worlds it answers for.
pub struct AgentHost {
    agents: RefCell<Agents>,
    worlds: RefCell<HashMap<u64, Weak<SessionView>>>,
    next_id: Cell<u64>,
}

impl AgentHost {
    /// Must be called on the GTK main thread: agents' requests are answered there.
    pub fn new() -> Rc<Self> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<AgentRequest>();
        let host = Rc::new(Self {
            agents: RefCell::new(Agents::new(tx, Some(crate::runtime().handle().clone()))),
            worlds: RefCell::default(),
            next_id: Cell::new(1),
        });
        let weak = Rc::downgrade(&host);
        glib::MainContext::default().spawn_local(async move {
            while let Some(request) = rx.recv().await {
                let Some(host) = weak.upgrade() else { break };
                host.answer(request);
            }
        });
        host
    }

    /// A number for a new world, which its agent's requests come with.
    pub fn new_id(&self) -> u64 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        id
    }

    /// Answers requests for world `id` from `session`.
    pub fn register(&self, id: u64, session: &Rc<SessionView>) {
        self.worlds.borrow_mut().insert(id, Rc::downgrade(session));
    }

    fn answer(&self, request: AgentRequest) {
        let session = self.worlds.borrow().get(&request.session).and_then(Weak::upgrade);
        let mut agents = self.agents.borrow_mut();
        let Some(session) = session else { return agents.answer::<World>(request, None) };
        {
            let mut world = World { engine: session.engine.borrow_mut(), output: &session.output };
            agents.answer(request, Some(&mut world));
        }
        drop(agents);
        // A call has a deadline now.
        session.schedule_timer();
    }
}

/// A world as `familiar_agent` sees it.
struct World<'a> {
    engine: std::cell::RefMut<'a, Engine>,
    output: &'a OutputView,
}

impl familiar_agent::World for World<'_> {
    fn agent_tools(&self) -> Option<&[AgentTool]> {
        self.engine.agent_tools()
    }

    fn agent_call(&mut self, tool: &str, args: &serde_json::Value) -> Result<u64, String> {
        self.engine.agent_call(tool, args)
    }

    fn last_lines(&self, n: usize, include_notices: bool) -> Vec<String> {
        self.output.last_lines(n, include_notices)
    }

    fn agent_send(&mut self, lines: &[String]) -> Result<u64, String> {
        self.engine.agent_send(lines)
    }

    fn agent_heard(&self, mark: u64) -> familiar_engine::AgentHeard {
        self.engine.agent_heard(mark)
    }

    fn world_name(&self) -> String {
        self.engine.world().name.clone()
    }

    fn agent_policy(&self) -> familiar_agent::AgentPolicy {
        familiar_agent::AgentPolicy::from_settings(self.engine.settings(), Some(self.engine.agent_read_only()))
    }

    fn session_info(&self) -> serde_json::Value {
        self.engine.agent_session_info()
    }

    fn map_info(&self, query: Option<&str>, destination: Option<&str>) -> serde_json::Value {
        self.engine.agent_map_info(query, destination)
    }

    fn stats_info(&self) -> serde_json::Value {
        self.engine.agent_stats_info()
    }

    fn propose(&mut self, args: &serde_json::Value) -> Result<String, String> {
        self.engine.propose(args)
    }

    fn variables_info(&self) -> serde_json::Value {
        self.engine.agent_variables_info()
    }
}

/// A running (or exited, kept open to inspect) agent: its terminal, in the side dock.
pub struct AgentPane {
    root: gtk::Box,
    terminal: vte4::Terminal,
    banner: gtk::Box,
    banner_label: gtk::Label,
    token: String,
    name: String,
    cancellable: gio::Cancellable,
    exited: bool,
}

impl SessionView {
    /// `/agent [name]`, `/agent stop`, `/agent list`, `/agent readonly [on|off]`.
    pub(super) fn agent_command(self: &Rc<Self>, args: &str) {
        let settings = self.state.config.borrow().settings.clone();
        let trimmed = args.trim();
        let (sub, rest) = trimmed.split_once(char::is_whitespace).unwrap_or((trimmed, ""));
        match sub.to_ascii_lowercase().as_str() {
            "list" => {
                let names = familiar_agent::names(&settings);
                self.output.notice(&format!("Agents: {names} ([[settings.agent]] in the config adds more)"));
            }
            "stop" => {
                if !self.stop_agent() {
                    self.output.notice("There's no agent working on this world");
                }
            }
            "readonly" | "ro" => {
                let mut engine = self.engine.borrow_mut();
                match rest.trim().to_ascii_lowercase().as_str() {
                    "" => {
                        let on = engine.agent_read_only();
                        self.output.notice(&format!("Agent read-only mode is {} (/agent readonly on|off)", if on { "on" } else { "off" }));
                    }
                    "on" | "true" | "1" => {
                        engine.set_agent_read_only(true);
                        self.output.notice("Agent read-only mode is on (commands and world tools are blocked)");
                    }
                    "off" | "false" | "0" => {
                        engine.set_agent_read_only(false);
                        self.output.notice("Agent read-only mode is off");
                    }
                    _ => self.output.notice("Usage: /agent readonly [on|off]"),
                }
            }
            _ => {
                let existing_exited = self.agent.borrow().as_ref().is_some_and(|p| p.exited);
                if existing_exited {
                    if let Some(pane) = self.agent.borrow_mut().take() {
                        self.close_agent_pane(pane);
                    }
                } else if let Some(pane) = self.agent.borrow().as_ref() {
                    self.select_side_tab(&pane.root);
                    pane.terminal.grab_focus();
                    return self.output.notice("This world has an agent already (/agent stop stops it)");
                }
                match familiar_agent::choose(&settings, trimmed) {
                    Ok(mut agent) => {
                        if self.state.config.borrow_mut().settings.seed_agent_defaults(&agent.name) {
                            let _ = self.state.save();
                            if let Ok(updated) = familiar_agent::choose(&self.state.config.borrow().settings, &agent.name) {
                                agent = updated;
                            }
                        }
                        self.start_agent(&agent);
                    }
                    Err(e) => self.output.notice(&e),
                }
            }
        }
    }

    fn start_agent(self: &Rc<Self>, agent: &familiar_config::Agent) {
        let (world, title) = {
            let engine = self.engine.borrow();
            (engine.world().name.clone(), engine.title())
        };
        let world = if world.is_empty() { title } else { world };
        let launch = match self.state.agents.agents.borrow_mut().launch(agent, self.id, &world) {
            Ok(launch) => launch,
            Err(e) => return self.output.notice(&e),
        };
        for warning in &launch.warnings {
            self.output.notice(warning);
        }
        let pane = self.agent_pane(&launch);
        self.add_side_tab(&pane.root, &format!("✦ {}", launch.name));
        self.select_side_tab(&pane.root);
        pane.terminal.grab_focus();
        *self.agent.borrow_mut() = Some(pane);
        if self.engine.borrow().agent_tools().is_none() {
            self.output.notice("This world offers no tools (its MOO needs the dns-com-familiar-agent package), so the agent can only read its output and send commands");
        }
    }

    fn agent_pane(self: &Rc<Self>, launch: &Launch) -> AgentPane {
        let terminal = vte4::Terminal::builder().hexpand(true).vexpand(true).build();
        let font = self.state.config.borrow().settings.font.clone();
        terminal.set_font(Some(&monospace_font(&terminal, &font)));
        terminal.set_scrollback_lines(10_000);
        copy_and_paste_keys(&terminal);
        let scroller = gtk::ScrolledWindow::builder().child(&terminal).hscrollbar_policy(gtk::PolicyType::Never).hexpand(true).vexpand(true).build();

        let banner_label = gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::End).build();
        let close_btn = gtk::Button::builder().label("Close").css_classes(["flat"]).build();
        let weak_close = Rc::downgrade(self);
        close_btn.connect_clicked(move |_| {
            if let Some(this) = weak_close.upgrade() {
                this.stop_agent();
            }
        });
        let banner = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .margin_start(8)
            .margin_end(8)
            .margin_top(4)
            .margin_bottom(4)
            .visible(false)
            .build();
        banner.append(&banner_label);
        banner.append(&close_btn);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&banner);
        root.append(&scroller);

        let weak = Rc::downgrade(self);
        let token = launch.token.clone();
        terminal.connect_child_exited(move |_, status| {
            if let Some(this) = weak.upgrade() {
                this.agent_ended(&token, Some(status));
            }
        });

        let argv: Vec<&str> = std::iter::once(launch.program.as_str()).chain(launch.args.iter().map(String::as_str)).collect();
        let env: Vec<String> = launch.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let env: Vec<&str> = env.iter().map(String::as_str).collect();
        let weak = Rc::downgrade(self);
        let (token, program) = (launch.token.clone(), launch.program.clone());
        let initial_input = launch.initial_input.clone();
        let initial_delay = launch.initial_input_delay_ms;
        let cancellable = gio::Cancellable::new();
        let cancel_for_input = cancellable.clone();
        let term_for_input = terminal.downgrade();
        terminal.spawn_async(
            vte4::PtyFlags::DEFAULT,
            launch.dir.to_str(),
            &argv,
            &env,
            glib::SpawnFlags::SEARCH_PATH,
            || {},
            -1,
            Some(&cancellable),
            move |result| match result {
                Ok(_) => {
                    if let Some(text) = initial_input.clone() {
                        let bytes = format!("{text}\r").into_bytes();
                        let cancel = cancel_for_input.clone();
                        let term = term_for_input.clone();
                        glib::timeout_add_local_once(std::time::Duration::from_millis(initial_delay), move || {
                            if !cancel.is_cancelled()
                                && let Some(term) = term.upgrade()
                            {
                                term.feed_child(&bytes);
                            }
                        });
                    }
                }
                Err(e) => {
                    if let Some(this) = weak.upgrade() {
                        this.output.notice(&format!("Couldn't run {program}: {e}"));
                        this.agent_ended(&token, None);
                    }
                }
            },
        );
        AgentPane { root, terminal, banner, banner_label, token: launch.token.clone(), name: launch.name.clone(), cancellable, exited: false }
    }

    /// The agent's program ended: revoke its MCP endpoint immediately, but keep the pane open so
    /// startup or crash output can be read. If it failed to spawn at all, close the pane.
    fn agent_ended(&self, token: &str, status: Option<i32>) {
        self.state.agents.agents.borrow().close(token);
        if status.is_none() {
            if let Some(pane) = self.agent.borrow_mut().take_if(|pane| pane.token == token) {
                self.close_agent_pane(pane);
            }
            return;
        }
        let mut slot = self.agent.borrow_mut();
        let Some(pane) = slot.as_mut().filter(|p| p.token == token) else { return };
        if pane.exited {
            return;
        }
        pane.exited = true;
        self.engine.borrow_mut().agent_finished();
        pane.cancellable.cancel();
        let code = status.unwrap_or(0);
        let msg = if code == 0 { format!("{} exited", pane.name) } else { format!("{} exited (status {code})", pane.name) };
        pane.banner_label.set_text(&msg);
        pane.banner.set_visible(true);
        pane.terminal.feed(format!("\r\n\x1b[2m[{msg} — click Close or run /agent stop to dismiss]\x1b[0m\r\n").as_bytes());
        let name = pane.name.clone();
        drop(slot);
        self.output.notice(&format!("{name} stopped (pane kept open; /agent stop closes it)"));
    }

    /// Stops (or dismisses an exited) agent, if there is one.
    pub fn stop_agent(&self) -> bool {
        let Some(pane) = self.agent.borrow_mut().take() else { return false };
        let name = pane.name.clone();
        let was_exited = pane.exited;
        self.close_agent_pane(pane);
        if !was_exited {
            self.output.notice(&format!("Stopped {name}"));
        }
        true
    }

    fn close_agent_pane(&self, pane: AgentPane) {
        pane.cancellable.cancel();
        self.state.agents.agents.borrow().close(&pane.token);
        self.remove_side_tab(&pane.root);
        // Taking the terminal away hangs up on the program (VTE sends it SIGHUP).
        drop(pane);
    }

    /// The tools the world offers changed: tell its agent.
    pub(super) fn agent_tools_changed(&self) {
        self.state.agents.agents.borrow().tools_changed(self.id);
    }

    /// A tool call finished.
    pub(super) fn agent_result(&self, call: u64, ok: bool, content: String) {
        self.state.agents.agents.borrow_mut().result(self.id, call, ok, content);
    }

    /// The world's tab is closing: its agent stops, and calls still waiting fail.
    pub fn close_agent(&self) {
        if let Some(pane) = self.agent.borrow_mut().take() {
            self.close_agent_pane(pane);
        }
        self.state.agents.agents.borrow_mut().forget(self.id);
        self.state.agents.worlds.borrow_mut().remove(&self.id);
    }
}

/// The output font, for the terminal, if it names a monospace family that is installed; else
/// the system monospace font at its size. VTE sizes every cell from the font, so a proportional
/// one (which is what fontconfig substitutes for a family it doesn't have) spreads the text out.
fn monospace_font(terminal: &vte4::Terminal, font: &str) -> gtk::pango::FontDescription {
    let mut desc = gtk::pango::FontDescription::from_string(font);
    let families = terminal.pango_context().font_map().map(|map| map.list_families()).unwrap_or_default();
    let wanted = desc.family().map(|f| f.to_string()).unwrap_or_default();
    let installed = wanted.split(',').map(str::trim).find(|name| {
        families.iter().any(|f| f.is_monospace() && f.name().eq_ignore_ascii_case(name))
    });
    desc.set_family(installed.unwrap_or("Monospace"));
    desc
}

/// Ctrl+Shift+C and Ctrl+Shift+V copy and paste, as in other terminals. So do Ctrl+C when text
/// is selected and Ctrl+V when the clipboard holds text, which is also what a desktop's own copy
/// and paste keys send to a window that isn't a terminal's (Omarchy's Super+C and Super+V).
/// Otherwise those two go to the program: Ctrl+C to interrupt it, Ctrl+V for what it pastes
/// itself, such as a picture.
fn copy_and_paste_keys(terminal: &vte4::Terminal) {
    let keys = gtk::EventControllerKey::new();
    let weak = terminal.downgrade();
    keys.connect_key_pressed(move |_, key, _, state| {
        let Some(terminal) = weak.upgrade() else { return glib::Propagation::Proceed };
        let ctrl = gdk::ModifierType::CONTROL_MASK;
        let shift = gdk::ModifierType::SHIFT_MASK;
        let held = state & (ctrl | shift | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK);
        if held != ctrl && held != ctrl | shift {
            return glib::Propagation::Proceed;
        }
        let plain = held == ctrl;
        match key.to_lower() {
            gdk::Key::c if !plain || terminal.has_selection() => {
                terminal.copy_clipboard_format(vte4::Format::Text);
                // So that the next Ctrl+C is the program's again.
                if plain {
                    terminal.unselect_all();
                }
            }
            gdk::Key::v if !plain || clipboard_has_text(&terminal) => terminal.paste_clipboard(),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    });
    // Before the terminal sees the keys.
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    terminal.add_controller(keys);
}

fn clipboard_has_text(terminal: &vte4::Terminal) -> bool {
    let formats = terminal.clipboard().formats();
    formats.contains_type(glib::Type::STRING) || ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"].iter().any(|mime| formats.contain_mime_type(mime))
}
