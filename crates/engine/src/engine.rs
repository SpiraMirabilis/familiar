//! The per-connection engine. It turns network events and user input into [`Output`]s for a UI to
//! render, and owns everything that doesn't depend on the UI toolkit: ANSI parsing, triggers,
//! aliases, macros, variables, client commands and logging.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use familiar_ansi::{AnsiParser, Color, StyledLine};
use familiar_config::{Bouncer, Character, Config, Highlight, Puppet, Scope, Settings, World};
use familiar_net::{BouncerOptions, ConnectOptions, Encoding, SessionEvent, SessionHandle, SessionOptions, spawn_session};

use crate::expand::{Captures, expand};
use crate::mcp::{AgentTool, Disposition, Mcp, McpEvent};
use crate::media::{Media, MediaCommand};
use crate::restore::{self, RestoreLog};
use crate::rules::CompiledRules;
use crate::script::{ScriptAction, ScriptContext, ScriptHost};
use crate::stats::{StatPane, Stats};
use crate::tilemap::{Tilemap, Tilemaps};
use familiar_map::{Atlas, RoomId, RoomInfo};
use crate::keymap::{self, Keymap};
use crate::{KeyChord, Logger};

/// A trigger that sends more often than this is suspended for the session, so a trigger that
/// matches its own output can't flood the server.
const MAX_SENDS: usize = 20;
const SEND_WINDOW: Duration = Duration::from_secs(2);
/// The same, for a loop that goes round through a slow server: each lap takes a round trip, so
/// it never sends fast enough for the limit above.
const MAX_SENDS_SLOW: usize = 150;
const SEND_WINDOW_SLOW: Duration = Duration::from_secs(60);
/// Scripts may send in bursts (a speedwalk), so only their sustained rate is limited.
const MAX_SCRIPT_SENDS: usize = 300;

/// Whether one more send at `now` stays within `max` per `window`, going by the earlier sends in
/// `recent` (oldest first).
fn within_rate(recent: &std::collections::VecDeque<Instant>, now: Instant, max: usize, window: Duration) -> bool {
    recent.iter().rev().take_while(|&&at| now.duration_since(at) <= window).count() < max
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Main,
    /// A spawn window, created by the UI the first time it's named.
    Spawn(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Connecting,
    Connected,
    Disconnected(Option<String>),
}

/// Text the server wants the user to edit (MCP simpleedit).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EditRequest {
    /// Opaque; pass it back to [`Engine::save_edit`].
    pub reference: String,
    pub name: String,
    /// "string", "string-list" or "moo-code" from MCP, or "local" for a scratch editor.
    pub kind: String,
    pub content: String,
    /// Language for highlighting and indentation ("moo", "muf", ...). None for plain text.
    pub language: Option<String>,
}

impl EditRequest {
    /// A scratch editor whose text is sent line by line, e.g. after an @program command.
    pub fn is_local(&self) -> bool {
        self.kind == "local"
    }
}

/// How long after an upload to watch the server's replies for compile errors.
const COMPILE_WATCH: Duration = Duration::from_secs(10);

/// An image shown to the left of a line (BeipMU avatars).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Avatar {
    /// The beip.line.id this came from, so later beip.ids updates can find it.
    pub id: Option<String>,
    /// None until the server says (beip.ids), for an id we've asked about.
    pub url: Option<String>,
    pub hover: Option<String>,
    pub click_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WebViewOpen {
    /// Opening another web view with the same id replaces it.
    pub id: String,
    pub url: Option<String>,
    /// HTML to show when there's no URL.
    pub source: Option<String>,
    /// "left", "right", "top" or "bottom" to dock it; None for its own window.
    pub dock: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub headers: Vec<(String, String)>,
    /// Opened by the server (GMCP) rather than the user, so the UI should ask permission.
    pub from_server: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WebViewCommand {
    Open(WebViewOpen),
    Close { id: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    Line { line: StyledLine, target: Target },
    /// Refresh a private, user-requested report and select its pane.
    ShowReport(String),
    /// A prompt. `terminated` is false for an unterminated line shown after a pause, which the
    /// next output replaces.
    Prompt { line: StyledLine, terminated: bool },
    /// A message from the client, shown dimmed.
    Notice(String),
    /// A command that was sent, shown in the output.
    Echo(String),
    Bell,
    PasswordMode(bool),
    Status(Status),
    /// New output arrived. `important` is set by triggers.
    Activity { important: bool },
    Notify { title: String, body: String },
    PlaySound(String),
    OpenUri(String),
    SetInput(String),
    ClearOutput,
    /// The UI should reconnect (the engine can't, since the UI owns the event loop).
    Reconnect,
    /// The UI should start a fresh script host and call [`Engine::set_script_host`] again.
    ReloadScripts,
    /// Variables at `scope` changed and should be saved.
    AddTrigger { scope: Scope, rule: Box<familiar_config::Trigger> },
    RetryConfig,
    VariablesChanged { scope: Scope, variables: BTreeMap<String, String> },
    LoggingChanged(Option<PathBuf>),
    /// MCP 2.1 handshake became active (true) or ended/reset (false).
    McpActive(bool),
    /// The server reported a compile error in a program that was just sent from an editor.
    /// `line` counts from 1.
    CompileError { reference: String, line: u32, message: String },
    /// Put this avatar at the start of the next main-window line.
    LineAvatar(Avatar),
    /// beip.ids changed an avatar; update images already shown with this id.
    AvatarUpdated(Avatar),
    /// Show this image under the line just added (a link to an image, with inline images on).
    InlineImage { url: String },
    /// Settings changed (e.g. /images); the UI should save them.
    SettingsChanged(Settings),
    /// Open the tab for this puppet. `focus` switches to it (when the user asked for it, not
    /// when a line arrived).
    OpenPuppet { name: String, focus: bool },
    /// A line for a puppet's tab.
    PuppetLine { name: String, line: StyledLine },
    /// A command typed in a puppet's tab, to show there.
    PuppetEcho { name: String, text: String },
    /// Speak this text aloud.
    Speak(String),
    /// Stop speaking.
    SpeechStop,
    /// A Beip.Tilemap map was created or changed.
    Tilemap { name: String, map: Tilemap },
    /// The map or the current room changed; redraw it.
    MapChanged,
    /// The user asked to see the map.
    ShowMap,
    /// A Beip.Stats pane changed. None means it was removed.
    Stats { pane: String, data: Option<StatPane> },
    Media(MediaCommand),
    /// MCP status text (dns-com-awns-status). Empty clears it.
    StatusText(String),
    /// MCP simpleedit: open an editor.
    Edit(EditRequest),
    WebView(WebViewCommand),
    /// Every GMCP message, for web views that subscribe to them.
    Gmcp { package: String, data: String },
    /// A line from the server before any processing, for web views.
    Received(String),
    /// A command sent to the server, for web views.
    Sent(String),
    /// The tools the world offers an LLM agent changed (dns-com-familiar-agent).
    AgentTools(Vec<AgentTool>),
    /// The result of [`Engine::agent_call`]: text for the agent, and whether the tool succeeded.
    AgentResult { id: u64, ok: bool, content: String },
    /// `/agent <args>`, for the frontend: run, stop or list LLM agents (only if it said it can,
    /// with [`Engine::set_agents_supported`]).
    Agent(String),
}

pub struct Engine {
    shared: Option<map::Subscription>,
    proposals: BTreeMap<u64, (proposals::Change, bool)>,
    workspace: drafts::Workspace,
    review: review::Review,
    world: World,
    character: Option<Character>,
    settings: Settings,
    bouncer: Bouncer,
    /// The current connection goes through the bouncer, which logs in by itself.
    via_bouncer: bool,
    /// The bouncer resumed an already-connected world session on this attach.
    bouncer_resumed: bool,
    /// Replaying historical bouncer backlog: suppress live side effects (trigger sends, sounds,
    /// notifications, speech, scripts, MCP/GMCP actions).
    in_backlog: bool,
    /// Most specific first. Index 0 is where `/set` stores variables.
    scopes: Vec<Scope>,
    variables: Vec<BTreeMap<String, String>>,
    rules: CompiledRules,
    ansi: AnsiParser,
    logger: Option<Logger>,
    /// Records output for the character's restore log, while it's connected.
    restore: Option<RestoreLog>,
    handle: Option<SessionHandle>,
    window_size: Option<(u16, u16)>,
    server_echo: bool,
    stats: Stats,
    tilemaps: Tilemaps,
    avatars: std::collections::HashMap<String, Avatar>,
    /// Ids we've sent beip.id.request for.
    avatars_requested: std::collections::HashSet<String>,
    /// From beip.line.*, for the next line.
    next_avatar: Option<Avatar>,
    media: Media,
    mcp: Mcp,
    mcp_was_active: bool,
    /// Show GMCP traffic as notices.
    gmcp_debug: bool,
    /// Show MCP traffic as notices.
    mcp_debug: bool,
    /// Show Telnet option negotiation and subnegotiations as notices.
    telnet_debug: bool,
    /// Latest MSSP variables reported by the server.
    mssp: Vec<(String, Vec<String>)>,
    /// True after the user asked to disconnect, so auto-reconnect won't fight them.
    user_disconnected: bool,
    /// Scheduled auto-reconnect deadline, if a drop triggered backoff.
    reconnect_at: Option<Instant>,
    /// Consecutive auto-reconnect attempts since the last successful connect.
    reconnect_attempts: u32,
    /// Last disconnect was a corrupt MCCP stream: connect once without MCCP2.
    skip_mccp_once: bool,
    /// When the current connection was established (for `/status` uptime).
    connected_at: Option<Instant>,
    /// Currently active session encoding.
    active_encoding: Encoding,
    /// Whether MCCP2 compression is currently active.
    compression_active: bool,
    /// Temporarily pause writing to the active session log (`/log pause`).
    log_paused: bool,
    /// Master switches for triggers and aliases (`/triggers on|off`, `/aliases on|off`).
    triggers_enabled: bool,
    aliases_enabled: bool,
    /// Trigger groups disabled at runtime (`/triggers disable <group>`), lowercased.
    disabled_groups: std::collections::HashSet<String>,
    /// Paced outgoing command queue (used for multi-step walks, `/sendfile`, and large pastes).
    send_queue: std::collections::VecDeque<QueuedSend>,
    /// Next time `send_queue` should pop, or the timeout while `waiting_for_room`.
    send_queue_next: Option<Instant>,
    /// Expected destination while a walk step is waiting for `Room.Info` before sending the next step.
    waiting_for_room: Option<RoomId>,
    /// Undo/redo history for manual map edits.
    map_undo: Vec<Atlas>,
    map_redo: Vec<Atlas>,
    webviews_supported: bool,
    agents_supported: bool,
    /// Whose shortcuts to mention in notices: the desktop app's, unless the terminal client
    /// says otherwise.
    keymap_platform: keymap::Platform,
    script: Option<Box<dyn ScriptHost>>,
    /// Persisted per-world JSON store for scripts (`mu.store`), saved to `<data_dir>/store/<world>.json`.
    pending_store: BTreeMap<String, Option<serde_json::Value>>,
    script_store: BTreeMap<String, serde_json::Value>,
    /// Script files loaded in this session (for `/script status`).
    loaded_scripts: Vec<PathBuf>,
    puppets: Vec<(Puppet, Option<fancy_regex::Regex>)>,
    /// Puppets whose tabs are open.
    open_puppets: std::collections::HashSet<String>,
    map: Atlas,
    map_path: Option<PathBuf>,
    current_room: Option<RoomId>,
    /// The last movement command sent, for placing new rooms and live tracking.
    last_move: Option<(String, Instant)>,
    /// Follow room names in the output to track position (when there's no Room.Info).
    map_tracking: bool,
    travel: travel::Travel,
    /// The server sends Room.Info, so tracking by name isn't needed.
    room_info_seen: bool,
    /// After an upload: which editor it came from, and until when to look for errors.
    compile_watch: Option<(String, Instant)>,
    /// Tools the server offers an LLM agent.
    agent_tools: Vec<AgentTool>,
    /// Runtime read-only override for agents (`None` follows `settings.agent_read_only`).
    agent_read_only: Option<bool>,
    /// Agent tool calls waiting for results, by id.
    agent_calls: std::collections::HashMap<u64, agent::AgentCall>,
    next_agent_call: u64,
    /// What the world said lately, for agents' commands.
    heard: agent::Heard,
    /// How deeply script actions are nested (a script typing input that runs a script...).
    script_depth: u32,
    /// When scripts sent lately, and whether they've been stopped from sending for flooding.
    script_sends: std::collections::VecDeque<Instant>,
    script_sends_off: bool,
    /// A web view's text is being handled as if the server had sent it: MCP doesn't see it.
    injecting: bool,
    /// Commands waiting to run (/delay).
    delays: Vec<Delay>,
    next_delay_id: u32,
}

/// Deeper nesting than this is assumed to be a loop.
const MAX_SCRIPT_DEPTH: u32 = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin { Live, Historical, Synthetic, Local }
impl Origin {
    fn interactive(self) -> bool { self != Self::Historical }
    fn protocol(self) -> bool { self == Self::Live }
    fn retain(self) -> bool { matches!(self, Self::Live | Self::Historical) }
}

impl Engine {
    pub fn new(config: &Config, world: World, character: Option<Character>) -> (Self, Vec<Output>) {
        let mut engine = Self {
            shared: None,
            workspace: Default::default(),
            proposals: BTreeMap::new(),
            review: Default::default(),
            settings: config.settings.clone(),
            bouncer: config.bouncer.clone(),
            via_bouncer: false,
            bouncer_resumed: false,
            in_backlog: false,
            world,
            character,
            scopes: Vec::new(),
            variables: Vec::new(),
            rules: CompiledRules::default(),
            ansi: AnsiParser::new(),
            logger: None,
            restore: None,
            handle: None,
            window_size: None,
            server_echo: false,
            stats: Stats::default(),
            tilemaps: Tilemaps::default(),
            avatars: Default::default(),
            avatars_requested: Default::default(),
            next_avatar: None,
            media: Media::default(),
            mcp: Mcp::default(),
            mcp_was_active: false,
            gmcp_debug: false,
            mcp_debug: false,
            telnet_debug: false,
            mssp: Vec::new(),
            user_disconnected: false,
            reconnect_at: None,
            reconnect_attempts: 0,
            skip_mccp_once: false,
            connected_at: None,
            active_encoding: Encoding::default(),
            compression_active: false,
            log_paused: false,
            triggers_enabled: true,
            aliases_enabled: true,
            disabled_groups: Default::default(),
            send_queue: Default::default(),
            send_queue_next: None,
            waiting_for_room: None,
            map_undo: Vec::new(),
            map_redo: Vec::new(),
            webviews_supported: false,
            agents_supported: false,
            keymap_platform: keymap::Platform::desktop(),
            script: None,
            pending_store: BTreeMap::new(),
            script_store: BTreeMap::new(),
            loaded_scripts: Vec::new(),
            puppets: Vec::new(),
            open_puppets: Default::default(),
            map: Atlas::default(),
            map_path: None,
            current_room: None,
            last_move: None,
            map_tracking: true,
            travel: Default::default(),
            room_info_seen: false,
            compile_watch: None,
            agent_tools: Vec::new(),
            agent_read_only: None,
            agent_calls: Default::default(),
            next_agent_call: 1,
            heard: Default::default(),
            script_depth: 0,
            script_sends: Default::default(),
            script_sends_off: false,
            injecting: false,
            delays: Vec::new(),
            next_delay_id: 1,
        };
        let mut out = engine.reload(config);
        engine.replay_restore(&mut out);
        let path = familiar_config::map_path(&engine.world.name);
        match Atlas::load(&path) {
            Ok(map) => {
                engine.map = map;
                engine.map_path = Some(path);
            }
            // The file is left alone: saving the empty map over it would lose whatever a repair
            // could still recover.
            Err(e) => out.push(Output::Notice(format!("Couldn't load the map, so this session's map won't be saved: {e}"))),
        }
        (engine, out)
    }

    /// Picks up changed rules, variables and settings. Returns notices for rules that failed to
    /// compile.
    pub fn reload(&mut self, config: &Config) -> Vec<Output> {
        self.settings = config.settings.clone();
        self.bouncer = config.bouncer.clone();
        if let Some(world) = config.world(&self.world.name) {
            self.world = world.clone();
        }
        // Pick up edits to the character (its puppets, login) from the config.
        if let Some(name) = self.character.as_ref().map(|c| c.name.clone())
            && let Some(saved) = config.world(&self.world.name).and_then(|w| w.characters.iter().find(|c| c.name == name))
        {
            self.character = Some(saved.clone());
        }
        if !self.character.as_ref().is_some_and(|c| c.restore_log) {
            self.restore = None;
        }
        let mut notices = Vec::new();
        self.puppets = self
            .character
            .iter()
            .flat_map(|c| c.puppets.iter())
            .filter(|p| !p.name.is_empty() && !p.receive_prefix.is_empty())
            .map(|p| {
                let regex = p.regex.then(|| fancy_regex::Regex::new(&p.receive_prefix));
                match regex {
                    Some(Err(e)) => {
                        notices.push(Output::Notice(format!("Puppet {}'s receive pattern is invalid: {e}", p.name)));
                        (p.clone(), None)
                    }
                    Some(Ok(re)) => (p.clone(), Some(re)),
                    None => (p.clone(), None),
                }
            })
            .filter(|(p, re)| !p.regex || re.is_some())
            .collect();
        let character = self.character.as_ref().map(|c| c.name.as_str());
        let scopes = config.scopes_for(&self.world.name, character);
        if self.scopes != scopes { self.proposals.clear(); }
        self.scopes = scopes;
        let layers: Vec<_> = self.scopes.iter().filter_map(|s| config.rules(s)).collect();
        self.variables = layers.iter().map(|r| r.variables.clone()).collect();
        let (rules, errors) = CompiledRules::compile(layers);
        self.rules = rules;
        self.update_trace_rules();
        let merged = self.merged_variables();
        let ctx = self.script_context();
        if let Some(script) = self.script.as_mut() {
            script.set_context(&ctx);
            script.set_variables(&merged);
        }
        notices.extend(errors.into_iter().map(Output::Notice));
        notices
    }

    /// All variables visible to this session; more specific scopes win.
    pub fn merged_variables(&self) -> BTreeMap<String, String> {
        let mut all = BTreeMap::new();
        for vars in self.variables.iter().rev() {
            all.extend(vars.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        all
    }

    pub fn title(&self) -> String {
        match &self.character {
            Some(c) if !c.name.is_empty() => format!("{} @ {}", c.name, self.world.name),
            _ if self.world.name.is_empty() => format!("{}:{}", self.world.host, self.world.port),
            _ => self.world.name.clone(),
        }
    }

    /// The character this session logs in as, if any.
    pub fn character_name(&self) -> Option<String> {
        self.character.as_ref().map(|c| c.name.clone())
    }

    pub fn world(&self) -> &World {
        &self.world
    }

    /// Apply shared display preferences without resetting compiled rule state.
    pub fn update_display_settings(&mut self, settings: &Settings) {
        self.settings.show_timestamps = settings.show_timestamps;
        self.settings.speak_output = settings.speak_output;
        self.settings.inline_images = settings.inline_images;
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// A world was renamed in the config, from `from` to `to`: has the sessions open on it (those
    /// of `engines` that are) follow it, and moves its files. Call this before reloading them.
    pub fn world_renamed<'a>(engines: impl IntoIterator<Item = &'a mut Engine>, from: &str, to: &str) {
        let mut open: Vec<&mut Engine> = engines.into_iter().filter(|e| e.world.name == from).collect();
        // Maps are written under the old name before the file moves to the new one.
        for engine in &mut open {
            let _ = engine.save_map();
        }
        familiar_config::rename_world_files(from, to);
        for engine in open {
            engine.rename_world(to);
        }
    }

    /// The world was renamed in the config. Without this, the next [`Engine::reload`] wouldn't
    /// find it there, and the session would lose its world's and character's rules. The map is
    /// saved under the new name from now on (see `familiar_config::rename_world_files`).
    pub fn rename_world(&mut self, name: &str) {
        self.world.name = name.to_string();
        if self.map_path.is_some() {
            self.map_path = Some(familiar_config::map_path(name));
        }
        let ctx = self.script_context();
        if let Some(script) = self.script.as_mut() {
            script.set_context(&ctx);
        }
    }

    pub fn scopes(&self) -> &[Scope] {
        &self.scopes
    }

    pub fn is_connected(&self) -> bool {
        self.handle.as_ref().is_some_and(|h| !h.is_closed())
    }

    /// True once the server has confirmed MCP 2.1 on this connection.
    pub fn is_mcp_active(&self) -> bool {
        self.world.mcp && self.is_connected() && self.mcp.server_confirmed()
    }

    /// Tells the engine the UI can show web views, so it advertises "WebView 1" over GMCP.
    pub fn set_webviews_supported(&mut self, supported: bool) {
        self.webviews_supported = supported;
    }

    /// Tells the engine the UI can run LLM agents beside the world: it offers MOOs the
    /// dns-com-familiar-agent MCP package from the next connection, and passes `/agent` on as
    /// [`Output::Agent`].
    pub fn set_agents_supported(&mut self, supported: bool) {
        self.agents_supported = supported;
        if !self.mcp.is_active() {
            self.mcp = Mcp::new(supported);
        }
    }

    /// Resets per-connection state and unsuspends runaway triggers.
    pub(super) fn reset_connection_state(&mut self) {
        self.bouncer_resumed = false;
        self.in_backlog = false;
        self.mssp.clear();
        self.connected_at = None;
        self.compression_active = false;
        self.send_queue.clear();
        self.send_queue_next = None;
        self.waiting_for_room = None;
        self.next_avatar = None;
        self.avatars.clear();
        self.avatars_requested.clear();
        self.last_move = None;
        self.room_info_seen = false;
        self.travel.confirmed = None;
        self.travel.estimated_step = None;
        self.travel.candidates.clear();
        self.workspace.ambiguous = false;
        self.workspace.pending.clear();
        self.compile_watch = None;
        self.media = Media::default();
        self.mcp = Mcp::new(self.agents_supported);
        self.mcp_was_active = false;
        for t in &mut self.rules.triggers {
            t.suspended = false;
            t.recent_sends.clear();
            t.spent = false;
            t.last_fired = None;
        }
        self.script_sends.clear();
        self.script_sends_off = false;
    }

    /// Which app's shortcuts notices should mention ([`keymap::Platform::Terminal`] for the
    /// terminal client).
    pub fn set_keymap_platform(&mut self, platform: keymap::Platform) {
        self.keymap_platform = platform;
    }

    /// How to reconnect, for notices: "Press Ctrl+R or type /reconnect to reconnect."
    pub(crate) fn reconnect_hint(&self) -> String {
        if self.keymap_platform.is_terminal() {
            return "Press Enter on an empty line or type /reconnect to reconnect.".into();
        }
        match Keymap::new(&self.settings, self.keymap_platform).label("reconnect") {
            Some(key) => format!("Press {key} or type /reconnect to reconnect."),
            None => "Type /reconnect to reconnect.".into(),
        }
    }

    pub fn mssp(&self) -> &[(String, Vec<String>)] {
        &self.mssp
    }

    pub fn is_logging(&self) -> bool {
        self.logger.is_some()
    }

    pub fn variable(&self, name: &str) -> Option<String> {
        self.variables.iter().find_map(|v| v.get(name)).cloned()
    }

    /// Uses an existing handle instead of opening a connection. For tests and embedding.
    pub fn attach(&mut self, handle: SessionHandle) {
        self.handle = Some(handle);
    }

    /// Opens the connection. Must be called inside a tokio runtime. The UI should feed every
    /// event from the returned receiver to [`Engine::handle_event`].
    pub fn connect(&mut self) -> (familiar_net::Events, Vec<Output>) {
        self.user_disconnected = false;
        self.reconnect_at = None;
        let mut connect = ConnectOptions::new(&self.world.host, self.world.port);
        connect.tls = self.world.tls;
        connect.verify_certificate = self.world.verify_certificate;
        connect.force_ipv4 = self.world.force_ipv4;
        let mut opts = SessionOptions::new(connect);
        opts.encoding = Encoding::from_name(&self.world.encoding).unwrap_or_default();
        self.active_encoding = opts.encoding;
        opts.prompt_timeout = Some(Duration::from_millis(self.settings.prompt_timeout_ms));
        opts.keepalive = (self.settings.keepalive_secs > 0).then(|| Duration::from_secs(self.settings.keepalive_secs));
        opts.telnet.client_name = familiar_config::APP_NAME.into();
        opts.telnet.enable_mccp2 = self.world.mccp && !self.skip_mccp_once;
        opts.telnet.enable_gmcp = self.world.gmcp;
        if self.settings.speak_output {
            opts.telnet.mtts |= familiar_net::mtts::SCREEN_READER;
        }
        // Advertise every GMCP package we handle, plus Room/Char for automap/scripts and any
        // extra packages configured for the world.
        let mut supports: Vec<String> = vec![
            "Beip.Stats 1".into(),
            "Beip.Tilemap 1".into(),
            "Beip.IDs 1".into(),
            "Client.Media 1".into(),
            "Room 1".into(),
            "Char 1".into(),
        ];
        if self.webviews_supported {
            supports.push("WebView 1".into());
        }
        for extra in &self.world.gmcp_supports {
            let trimmed = extra.trim();
            if !trimmed.is_empty() && !supports.iter().any(|s| s.eq_ignore_ascii_case(trimmed)) {
                supports.push(trimmed.to_string());
            }
        }
        opts.telnet.gmcp_supports = supports;
        self.reset_connection_state();
        // A server on this machine or network may serve its own sounds and pictures.
        crate::media::allow_host(&self.world.host);
        self.via_bouncer = self.world.bouncer && !self.bouncer.is_unset();
        if self.via_bouncer {
            let mut connect = ConnectOptions::new(&self.bouncer.host, self.bouncer.port);
            connect.tls = self.bouncer.tls;
            connect.verify_certificate = self.bouncer.verify_certificate;
            let login = self.character.as_ref().map(|c| c.login.as_str()).unwrap_or_default();
            let (steps, _) = familiar_net::login_script(login, scripting::parse_duration);
            opts.bouncer = Some(BouncerOptions {
                connect,
                password: self.bouncer.password.clone(),
                // The bouncer keys sessions by host, port and character, and needs a name.
                character: self.character_name().filter(|n| !n.is_empty()).unwrap_or_else(|| self.world.name.clone()),
                // Always send it, so a changed login (or a removed one) reaches the bouncer.
                login: Some(steps),
            });
        }

        let (handle, events) = spawn_session(opts);
        if let Some((w, h)) = self.window_size {
            handle.set_window_size(w, h);
        }
        self.handle = Some(handle);
        self.ansi = AnsiParser::new();
        let via = if self.via_bouncer { format!(" through the bouncer at {}:{}", self.bouncer.host, self.bouncer.port) } else { String::new() };
        // The last connection's stat panes go: the server sends them again if it still has them.
        let stale: Vec<Output> = self.stats.take_panes().into_iter().map(|pane| Output::Stats { pane, data: None }).collect();
        let mut out = vec![
            Output::Status(Status::Connecting),
            Output::Notice(format!(
                "Connecting to {}:{}{}{via}...",
                self.world.host,
                self.world.port,
                if self.world.tls { " with TLS" } else { "" }
            )),
        ];
        if self.world.bouncer && self.bouncer.is_unset() {
            out.push(Output::Notice("This world is set to use a bouncer, but config.toml has no [bouncer] section, so the connection is direct.".into()));
        }
        out.extend(stale);
        (events, out)
    }

    pub fn disconnect(&mut self) {
        self.user_disconnected = true;
        self.reconnect_at = None;
        self.reconnect_attempts = 0;
        self.skip_mccp_once = false;
        if let Some(handle) = &self.handle {
            handle.disconnect();
        }
    }

    pub fn set_window_size(&mut self, width: u16, height: u16) {
        if self.window_size == Some((width, height)) {
            return;
        }
        self.window_size = Some((width, height));
        if let Some(handle) = &self.handle {
            handle.set_window_size(width, height);
        }
    }

    /// Sends a GMCP message, e.g. from a web view.
    pub fn send_gmcp(&mut self, package: &str, data: Option<&str>) -> Vec<Output> {
        let mut out = Vec::new();
        if self.gmcp_debug {
            out.push(Output::Notice(format!("GMCP → {package} {}", data.unwrap_or(""))));
        }
        if let Some(handle) = &self.handle {
            handle.send_gmcp(package, data.map(str::to_string));
        }
        out
    }

    /// Sends text to the world for a web view: through aliases like typed input, or as is.
    ///
    /// A page isn't the user, so nothing it sends runs a client command: a line that is one, or
    /// that an alias turns into one, is dropped with a notice. (`//text` still sends `/text`.)
    pub fn send_text(&mut self, text: &str, process_aliases: bool) -> Vec<Output> {
        let mut out = Vec::new();
        if !process_aliases {
            for line in text.lines() {
                self.send_command(line, &mut out);
            }
            return out;
        }
        if !self.is_connected() {
            out.push(Output::Notice(format!("Not connected. {}", self.reconnect_hint())));
            return out;
        }
        let lines: Vec<&str> = if text.is_empty() { vec![""] } else { text.lines().collect() };
        let mut refused = false;
        for line in lines {
            if let Some(literal) = line.strip_prefix("//") {
                self.send_command(&format!("/{literal}"), &mut out);
            } else if line.starts_with('/') {
                refused = true;
            } else {
                for command in self.expand_aliases(line) {
                    match command.strip_prefix('/') {
                        Some(client) if !client.starts_with('/') => refused = true,
                        Some(literal) => self.send_command(literal, &mut out),
                        None => self.send_command(&command, &mut out),
                    }
                }
            }
        }
        if refused {
            out.push(Output::Notice("A web view tried to run a client command (a line starting with /), which only you can do; it was ignored.".into()));
        }
        out
    }

    fn program_language(&self) -> String {
        if self.world.program_language.is_empty() { "moo".into() } else { self.world.program_language.clone() }
    }

    /// Sends the user's edited text: back to the server for an MCP simpleedit request, or line
    /// by line for a scratch editor. Afterwards, compile errors in the replies are reported.
    /// Returns whether it was sent; if not, the notice says why and the editor should keep the
    /// text as unsent.
    pub fn save_edit(&mut self, request: &EditRequest, content: &str) -> (bool, Vec<Output>) {
        let unsent = |why: &str| (false, vec![Output::Notice(format!("\"{}\" wasn't sent: {why}", request.name))]);
        if content.lines().any(|l| matches!(l, "<<<<<<< draft" | ">>>>>>> server")) { return unsent("resolve the draft conflict first"); }
        if let Err(e) = self.autosave(request, content) { return unsent(&format!("could not save draft: {e}")); }
        if !self.is_connected() {
            return unsent("not connected");
        }
        let mut out = Vec::new();
        let lines: Vec<String> = if request.is_local() {
            content.lines().map(str::to_string).collect()
        } else {
            let lines = self.mcp.simpleedit_set(&request.reference, &request.kind, content);
            if lines.is_empty() {
                // After a reconnection, until the server starts MCP again.
                return unsent("the server hasn't started MCP on this connection");
            }
            lines
        };
        for line in &lines {
            if !request.is_local() && self.mcp_debug {
                out.push(Output::Notice(format!("MCP → {line}")));
            }
            if !self.send_raw(line) {
                out.push(Output::Notice(format!("\"{}\" wasn't sent: the connection closed", request.name)));
                return (false, out);
            }
        }
        if !self.handle.as_ref().is_some_and(SessionHandle::flush) { return unsent("connection closed before flush"); }
        self.workspace.ambiguous = self.compile_watch.as_ref().is_some_and(|(_, until)| *until >= Instant::now());
        self.workspace.pending.push_back(request.reference.clone());
        self.upload_state(&request.reference, "queued", &mut out);
        out.push(Output::Notice(if request.is_local() {
            format!("Queued {} lines", lines.len())
        } else {
            format!("Queued your changes to \"{}\"", request.name)
        }));
        self.compile_watch = Some((request.reference.clone(), Instant::now() + COMPILE_WATCH));
        (true, out)
    }

    /// Records a trigger send. Returns false (and suspends the trigger) if it's firing too often.
    fn note_trigger_send(&mut self, index: usize, out: &mut Vec<Output>) -> bool {
        let t = &mut self.rules.triggers[index];
        let now = Instant::now();
        while t.recent_sends.front().is_some_and(|&at| now.duration_since(at) > SEND_WINDOW_SLOW) {
            t.recent_sends.pop_front();
        }
        let over = [(MAX_SENDS, SEND_WINDOW), (MAX_SENDS_SLOW, SEND_WINDOW_SLOW)].into_iter().find(|&(max, window)| !within_rate(&t.recent_sends, now, max, window));
        if let Some((max, window)) = over {
            t.suspended = true;
            out.push(Output::Notice(format!(
                "Trigger \"{}\" fired more than {max} times in {} seconds, so it is off until you reconnect or edit your triggers.",
                t.label(),
                window.as_secs()
            )));
            return false;
        }
        t.recent_sends.push_back(now);
        true
    }

    /// Records a send by a script. Returns false, and stops scripts sending, if they send too
    /// often for too long (a script answering its own output through the server).
    fn note_script_send(&mut self, out: &mut Vec<Output>) -> bool {
        if self.script_sends_off {
            return false;
        }
        let now = Instant::now();
        while self.script_sends.front().is_some_and(|&at| now.duration_since(at) > SEND_WINDOW_SLOW) {
            self.script_sends.pop_front();
        }
        if !within_rate(&self.script_sends, now, MAX_SCRIPT_SENDS, SEND_WINDOW_SLOW) {
            self.script_sends_off = true;
            out.push(Output::Notice(format!(
                "Scripts sent more than {MAX_SCRIPT_SENDS} commands in {} seconds, so what they send is dropped until you reconnect or use /script reload.",
                SEND_WINDOW_SLOW.as_secs()
            )));
            return false;
        }
        self.script_sends.push_back(now);
        true
    }

    fn origin(&self) -> Origin {
        if self.in_backlog { Origin::Historical }
        else if self.injecting || self.script_depth != 0 { Origin::Synthetic }
        else { Origin::Live }
    }

    fn send_raw(&self, line: &str) -> bool {
        self.handle.as_ref().is_some_and(|h| h.send_line(line))
    }

    fn log(&mut self, text: &str, out: &mut Vec<Output>) {
        if self.log_paused {
            return;
        }
        if let Some(log) = self.logger.as_mut()
            && let Err(e) = log.line(text)
        {
            self.logger = None;
            self.log_paused = false;
            out.push(Output::Notice(format!("Logging stopped: {e}")));
            out.push(Output::LoggingChanged(None));
        }
    }

    pub(super) fn log_raw(&mut self, text: &str, out: &mut Vec<Output>) {
        if let Some(log) = self.logger.as_mut()
            && let Err(e) = log.line(text)
        {
            self.logger = None;
            self.log_paused = false;
            out.push(Output::Notice(format!("Logging stopped: {e}")));
            out.push(Output::LoggingChanged(None));
        }
    }

    pub(super) fn clear_send_queue(&mut self) -> usize {
        let n = self.send_queue.len();
        self.send_queue.clear();
        self.send_queue_next = None;
        self.waiting_for_room = None;
        n
    }

    /// Sends the first queued item immediately and schedules any remainder.
    pub(super) fn enqueue_commands(&mut self, items: Vec<QueuedSend>, out: &mut Vec<Output>) {
        if items.is_empty() {
            return;
        }
        let was_empty = self.send_queue.is_empty() && self.waiting_for_room.is_none() && self.send_queue_next.is_none();
        self.send_queue.extend(items);
        if was_empty {
            self.send_next_queued(Instant::now(), out);
        }
    }

    pub(super) fn send_next_queued(&mut self, now: Instant, out: &mut Vec<Output>) {
        let Some(item) = self.send_queue.pop_front() else {
            self.send_queue_next = None;
            self.waiting_for_room = None;
            return;
        };
        let mut expected = None;
        match item.kind {
            QueuedKind::Secret => {
                self.send_raw(&item.command);
            }
            QueuedKind::Paste => out.extend(self.submit_from(&item.command, false, Origin::Synthetic)),
            QueuedKind::File => self.send_command(&item.command, out),
            QueuedKind::Walk(destination) => {
                if destination.is_some() && self.current_room.and_then(|id| self.map.room(id)).and_then(|r| r.exit(&item.command))
                    .is_some_and(|e| e.unavailable || e.locked || e.requires.as_deref().is_some_and(|s| !self.meets(s))) {
                    self.clear_send_queue();
                    out.push(Output::Notice("Exit no longer available. Try /map replan".into()));
                    return;
                }
                if !self.send_checked(&item.command, out) {
                    self.clear_send_queue();
                    out.push(Output::Notice("Walk stopped (command changed or cancelled)".into()));
                    return;
                }
                if self.room_info_seen {
                    expected = destination;
                } else if let Some(room) = destination {
                    self.last_move = None;
                    self.travel.estimated_step = Some(now);
                    out.extend(self.map_set_current(Some(room)));
                }
            }
        }
        if self.send_queue.is_empty() && expected.is_none() {
            self.send_queue_next = None;
        } else {
            self.waiting_for_room = expected;
            self.send_queue_next = Some(now + if expected.is_some() { Duration::from_secs(5) } else { item.delay });
        }
    }

    pub(super) fn pump_send_queue(&mut self, now: Instant, out: &mut Vec<Output>) {
        if let Some(due) = self.send_queue_next
            && due <= now
        {
            if self.waiting_for_room.is_some() {
                self.clear_send_queue();
                self.last_move = None;
                out.push(Output::Notice(format!("Walk stopped (arrival not confirmed). {}. Try /map replan", self.position())));
                return;
            }
            self.send_queue_next = None;
            if self.is_connected() {
                self.send_next_queued(now, out);
            } else {
                self.send_queue.clear();
            }
        }
    }

    fn advance_walk_queue(&mut self, previous: Option<RoomId>, out: &mut Vec<Output>) {
        let Some(expected) = self.waiting_for_room else { return };
        if self.current_room == previous {
            return;
        }
        if self.current_room != Some(expected) || !self.is_connected() {
            self.clear_send_queue();
            out.push(Output::Notice(format!("Walk stopped (unexpected room). {}. Try /map replan", self.position())));
            return;
        }
        self.waiting_for_room = None;
        self.send_queue_next = None;
        self.send_next_queued(Instant::now(), out);
    }

    /// Starts the character's autolog when it connects, unless a log is already running.
    fn start_autolog(&mut self, out: &mut Vec<Output>) {
        let Some(character) = self.character.as_ref().filter(|c| !c.log_file.trim().is_empty()) else { return };
        if self.logger.is_some() {
            return;
        }
        let path = familiar_config::log_path(&character.log_file);
        match Logger::open_path(&path, character.log_date, self.settings.log_timestamps) {
            Ok(log) => {
                let path = log.path().to_path_buf();
                self.logger = Some(log);
                out.push(Output::LoggingChanged(Some(path.clone())));
                out.push(Output::Notice(format!("Logging to {}", path.display())));
            }
            Err(e) => out.push(Output::Notice(format!("Couldn't start logging to {}: {e}", path.display()))),
        }
    }

    fn restore_path(&self) -> Option<PathBuf> {
        let character = self.character.as_ref().filter(|c| c.restore_log && !c.name.is_empty())?;
        Some(familiar_config::restore_log_path(&self.world.name, &character.name))
    }

    /// Shows the end of the character's last sessions, if it keeps a restore log.
    fn replay_restore(&mut self, out: &mut Vec<Output>) {
        let Some(path) = self.restore_path() else { return };
        let entries = match RestoreLog::read(&path) {
            Ok(entries) => entries,
            Err(e) => {
                out.push(Output::Notice(format!("Couldn't read the restore log: {e}")));
                return;
            }
        };
        if entries.is_empty() {
            return;
        }
        let mut ansi = AnsiParser::new();
        for entry in entries {
            match entry {
                restore::Entry::Start(time) => {
                    ansi = AnsiParser::new();
                    out.push(Output::Notice(format!("--- Restored from the session of {} ---", time.format("%Y-%m-%d %H:%M"))));
                }
                restore::Entry::Line(raw) => {
                    let mut line = ansi.parse_line(&raw);
                    line.linkify();
                    out.push(Output::Line { line, target: Target::Main });
                }
            }
        }
        out.push(Output::Notice("--- End of the restored log ---".into()));
    }

    /// Starts recording the restore log when the character connects.
    fn start_restore(&mut self, out: &mut Vec<Output>) {
        if self.restore.is_some() {
            return;
        }
        let Some(path) = self.restore_path() else { return };
        match RestoreLog::open(&path) {
            Ok(log) => self.restore = Some(log),
            Err(e) => out.push(Output::Notice(format!("Couldn't open the restore log: {e}"))),
        }
    }

    fn record_restore(&mut self, raw: &str, out: &mut Vec<Output>) {
        if let Some(log) = self.restore.as_mut()
            && let Err(e) = log.line(raw)
        {
            self.restore = None;
            out.push(Output::Notice(format!("Stopped keeping the restore log: {e}")));
        }
    }

    /// Starts logging to the default log folder, or stops it.
    pub fn toggle_log(&mut self) -> Vec<Output> {
        self.log_paused = false;
        if let Some(log) = self.logger.take() {
            let mut out = vec![Output::LoggingChanged(None), Output::Notice("Logging stopped".into())];
            if let Err(e) = log.close() {
                out.push(Output::Notice(format!("Error closing the log: {e}")));
            }
            return out;
        }
        match Logger::open(&familiar_config::log_dir(), &self.title(), self.settings.log_timestamps) {
            Ok(log) => {
                let path = log.path().to_path_buf();
                self.logger = Some(log);
                vec![Output::LoggingChanged(Some(path.clone())), Output::Notice(format!("Logging to {}", path.display()))]
            }
            Err(e) => vec![Output::Notice(format!("Couldn't start logging: {e}"))],
        }
    }
}

struct Delay {
    id: String,
    due: Instant,
    every: Option<std::time::Duration>,
    command: String,
    secret: bool,
    from_trigger: bool,
}

pub(super) enum QueuedKind {
    Paste,
    File,
    Secret,
    Walk(Option<RoomId>),
}

pub(super) struct QueuedSend {
    pub command: String,
    pub kind: QueuedKind,
    pub delay: Duration,
}

impl QueuedSend {
    fn line(line: &str, kind: QueuedKind) -> Self {
        let kind = if crate::looks_like_login(line) { QueuedKind::Secret } else { kind };
        Self { command: line.into(), kind, delay: Duration::from_millis(50) }
    }
}

mod agent;
pub use agent::{AgentHeard, search_lines, timestamp_rfc3339};
mod commands;
mod incoming;
mod travel;
mod drafts;
mod proposals;
pub(crate) mod review;
mod map;
mod puppets;
mod scripting;
#[cfg(test)]
mod tests;

pub use commands::{AGENT_COMMAND, COMMANDS};
