//! Client configuration: worlds, characters and settings, stored as TOML.

mod address;
pub mod directory;
pub mod examples;
pub mod paths;
mod rules;
mod sync;
pub use sync::lock_for_update;

pub use address::Address;
pub use rules::{Alias, Highlight, Macro, Pattern, Rules, Scope, Trigger};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Directory name under the XDG config and data dirs.
pub const APP_DIR: &str = "familiar";
/// The folder name used before the client was named, for [`migrate_old_dirs`].
const OLD_APP_DIR: &str = "mu-client";

/// The client's name, for the UI and for servers that ask (telnet TTYPE, MCP, GMCP).
pub const APP_NAME: &str = "Familiar";

/// What [`Config::load`] migrated on its own, for the next [`migrate_old_dirs`] to report.
static MIGRATED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Copies settings and data from the pre-release folder name (`mu-client`) the first time the
/// new folders are missing. Copies rather than moves, so an older build still finds its files.
/// Returns what was copied and what couldn't be, to tell the user.
///
/// [`Config::load`] does this itself when the default config isn't there yet, so a frontend
/// that loads before it migrates still gets the old settings; what that did is returned here.
pub fn migrate_old_dirs() -> Vec<String> {
    let mut done = MIGRATED.lock().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default();
    done.extend(migrate());
    done
}

fn migrate() -> Vec<String> {
    let mut done = Vec::new();
    let pairs = [(dirs::config_dir(), config_dir()), (dirs::data_local_dir(), data_dir())];
    for (base, new) in pairs {
        let Some(old) = base.map(|b| b.join(OLD_APP_DIR)) else { continue };
        if old.is_dir() && !new.exists() {
            done.push(migrate_dir(&old, &new));
        }
    }
    done
}

/// Copies `old` to `new`, which doesn't exist: into a folder beside `new` first, renamed into
/// place when it's complete, so that a copy that was interrupted is made again next time
/// instead of leaving half the settings behind for good. Returns what to tell the user.
fn migrate_dir(old: &Path, new: &Path) -> String {
    let mut name = new.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".migrating-{}", std::process::id()));
    let tmp = new.with_file_name(name);
    let _ = std::fs::remove_dir_all(&tmp);
    let mut failed = Vec::new();
    let result = copy_dir(old, &tmp, 0, &mut failed).and_then(|()| std::fs::rename(&tmp, new));
    match result {
        Ok(()) if failed.is_empty() => format!("Copied {} to {}", old.display(), new.display()),
        Ok(()) => format!("Copied {} to {}, except for {} (the first: {})", old.display(), new.display(), plural(failed.len(), "file"), failed[0]),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp);
            // Another client may have got there first.
            if new.exists() {
                return format!("Copied {} to {}", old.display(), new.display());
            }
            format!("Couldn't copy {} to {}: {e}", old.display(), new.display())
        }
    }
}

fn plural(n: usize, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{n} {what}s") }
}

/// Copies a folder. A file or folder that can't be read is left out and named in `failed`,
/// rather than stopping the rest. Files are private to the user, as the config (which holds
/// logins) and what's written beside it are.
fn copy_dir(from: &Path, to: &Path, depth: usize, failed: &mut Vec<String>) -> std::io::Result<()> {
    paths::ensure_private_dir(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        // Following links, so a linked folder or file is copied as what it points to.
        let copied = match std::fs::metadata(&source) {
            // A link back up the tree would otherwise never end.
            Ok(meta) if meta.is_dir() && depth >= 32 => Err(std::io::Error::other("too deeply nested")),
            Ok(meta) if meta.is_dir() => copy_dir(&source, &target, depth + 1, failed),
            Ok(_) => std::fs::copy(&source, &target).map(|_| paths::make_private(&target)),
            Err(e) => Err(e),
        };
        if let Err(e) = copied {
            // Running out of room fails every file after this one too.
            if e.kind() == std::io::ErrorKind::StorageFull {
                return Err(e);
            }
            failed.push(format!("{}: {e}", source.display()));
        }
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    /// Shown without the line of the file the mistake is on, which toml's own message quotes:
    /// that line can be a character's login, password and all.
    #[error("{}: {}", .path.display(), parse_summary(.source, *.line))]
    Parse { path: PathBuf, source: Box<toml::de::Error>, line: Option<usize> },
    #[error(transparent)]
    Serialize(#[from] toml::ser::Error),
}

fn parse_summary(source: &toml::de::Error, line: Option<usize>) -> String {
    match line {
        Some(line) => format!("line {line}: {}", source.message()),
        None => source.message().to_string(),
    }
}

impl Error {
    fn parse(path: &Path, text: &str, mut source: toml::de::Error) -> Self {
        let line = source.span().map(|span| text[..span.start.min(text.len())].matches('\n').count() + 1);
        // So that nothing that prints the source quotes the file either.
        source.set_input(None);
        Self::Parse { path: path.into(), source: Box::new(source), line }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub settings: Settings,
    /// An mbnc bouncer that worlds with `bouncer = true` connect through.
    #[serde(skip_serializing_if = "Bouncer::is_unset")]
    pub bouncer: Bouncer,
    /// Rules that apply to every world.
    #[serde(skip_serializing_if = "Rules::is_empty")]
    pub rules: Rules,
    // Leave the key out when empty: `world = []` would clash with [[world]] tables added by
    // hand later.
    #[serde(rename = "world", skip_serializing_if = "Vec::is_empty")]
    pub worlds: Vec<World>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The default font, as a Pango font description, e.g. "Monospace 11". Worlds can have
    /// their own.
    pub font: String,
    pub scrollback_lines: usize,
    /// Show sent commands in the output window.
    pub local_echo: bool,
    pub input_history_size: usize,
    /// Prefix each line in log files with the time.
    pub log_timestamps: bool,
    /// Prefix each displayed output line with a dimmed `[HH:MM:SS]` timestamp.
    #[serde(skip_serializing_if = "is_false")]
    pub show_timestamps: bool,
    /// Milliseconds of silence before an unterminated line is shown as a prompt.
    pub prompt_timeout_ms: u64,
    /// Seconds of silence before sending a keepalive (`IAC NOP` or bouncer ping). 0 disables.
    pub keepalive_secs: u64,
    /// Automatically reconnect with exponential backoff when a connection drops unexpectedly.
    pub auto_reconnect: bool,
    /// Show a thumbnail under lines that link to images. Off by default: fetching an image
    /// someone posted tells that site your IP address.
    pub inline_images: bool,
    /// Speak every line that arrives (for screen-reader and text-to-speech users).
    pub speak_output: bool,
    /// Underline misspellings in the input.
    pub spellcheck: bool,
    /// Desktop apps: shell-style history autosuggestions (grey ghost text completed with Tab),
    /// prefix-filtered Up/Down scrolling, and per-world history kept between runs. Off by default.
    pub history_completion: bool,
    /// Terminal client: shell-style history autosuggestions, prefix-filtered Up/Down scrolling,
    /// and per-world history kept between runs. On by default.
    pub terminal_history_completion: bool,
    /// Terminal client: draw the 16 basic colours with the terminal's own theme instead of the
    /// standard ones. Themes often change them a lot (a pastel "red"), which misrepresents
    /// what a server meant, so this is off by default.
    pub terminal_colors: bool,
    /// Terminal client: run `$EDITOR` in a tab of its own, so the worlds stay in view. When
    /// off, the editor takes over the whole terminal until it exits.
    pub editor_in_tab: bool,
    /// Terminal client: when `$EDITOR` would open in a tab, put it beside the world it came
    /// from instead, where the sidebar goes, if that world has nothing in its sidebar.
    pub editor_in_sidebar: bool,
    /// Terminal client: the hint that `/editor syntax` installs MOO highlighting for `$EDITOR`
    /// has been shown. It's shown once, after the first MOO edit in an editor without it.
    pub editor_syntax_hint_shown: bool,
    /// Terminal client: LLM agents `/agent` can run beside a world, besides the built-in ones
    /// ([`Agent::builtin`]). One with a built-in one's name replaces it.
    #[serde(rename = "agent", skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<Agent>,
    /// Whether the default `[[settings.agent]]` entry for `agy` (with its startup `initial_input`)
    /// has already been seeded into `config.toml`. Prevents re-adding it if the user later removes it.
    #[serde(skip_serializing_if = "is_false")]
    pub agy_initial_input_seeded: bool,
    /// Terminal client: the agents `/agent` tries, in order, when it isn't given a name. It runs
    /// the first one whose program is installed.
    #[serde(skip_serializing_if = "is_default_agent_order")]
    pub agent_order: Vec<String>,
    /// Agents: when true, agents can only read output/map/stats/variables and cannot send commands.
    #[serde(skip_serializing_if = "is_false")]
    pub agent_read_only: bool,
    /// Agents: if non-empty, `send_command` only allows commands starting with one of these prefixes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub agent_allowed_commands: Vec<String>,
    /// Agents: `send_command` rejects commands starting with any of these prefixes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub agent_denied_commands: Vec<String>,
    /// Agents: maximum MCP tool/command calls per minute per agent session (0 = unlimited).
    #[serde(skip_serializing_if = "is_default_agent_rate_limit")]
    pub agent_rate_limit_per_min: u32,
    /// Desktop apps: keyboard shortcuts changed from their defaults, by action ("next-tab"),
    /// as key chords ("Ctrl+Page_Down"). An empty list leaves the action without a key.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub keys: BTreeMap<String, Vec<String>>,
    /// Terminal client: the same, for its own shortcuts (terminals can't send every key).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub terminal_keys: BTreeMap<String, Vec<String>>,
}

/// The agents `/agent` tries when the config doesn't say.
pub const DEFAULT_AGENT_ORDER: [&str; 4] = ["claude", "codex", "agy", "grok"];

fn default_agent_order() -> Vec<String> {
    DEFAULT_AGENT_ORDER.iter().map(|s| s.to_string()).collect()
}

fn is_default_agent_order(order: &Vec<String>) -> bool {
    *order == default_agent_order()
}

const DEFAULT_AGENT_RATE_LIMIT: u32 = 60;

fn is_default_agent_rate_limit(v: &u32) -> bool {
    *v == DEFAULT_AGENT_RATE_LIMIT
}

/// Default startup input sent to `agy` so its lazy-loaded MCP tools finish loading on the first turn.
pub const DEFAULT_AGY_INITIAL_INPUT: &str = "Loading MCP tools, say anything";

/// An LLM agent (Claude Code, Codex, ...) the client can run beside a world, with the
/// world's tools served to it over MCP (Model Context Protocol).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub name: String,
    /// The program and its arguments. `{url}` in them is replaced by the address of the MCP
    /// server for the world, and `{world}` by the world's name. The program also gets the
    /// address in the environment, as FAMILIAR_MCP_URL.
    ///
    /// The address holds a secret token, and other users of the machine can read a program's
    /// arguments. So an argument is better off naming a file from `files` that holds the
    /// address, or using `{endpoint}`: the address without the token, for an agent that can
    /// send the token itself as a bearer token, taking it from FAMILIAR_MCP_TOKEN in its
    /// environment.
    ///
    /// When overriding a built-in agent in `[[settings.agent]]`, leaving `command` empty keeps the
    /// built-in command.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Files written into the agent's folder before it starts, by path within the folder, with
    /// `{url}` and `{world}` filled in as in `command`. This is for agents that read their MCP
    /// servers from a file in the project rather than from their command line.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub files: std::collections::BTreeMap<String, String>,
    /// Optional text sent into the agent's terminal right after `/agent` starts it (followed by
    /// Enter), e.g. to warm up a harness that lazy-loads MCP tools on its first turn.
    /// Set to `""` in `[[settings.agent]]` to disable a built-in agent's default initial input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_input: Option<String>,
    /// Milliseconds to wait before sending `initial_input` (defaults to 1500 ms so TUI harnesses
    /// finish initializing their prompt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_input_delay_ms: Option<u64>,
}

/// The file in the agent's folder that the built-in `claude` agent reads its MCP server from.
const MCP_CONFIG_FILE: &str = ".familiar-mcp.json";

/// An agent's MCP address without its token: `http://host:port/<token>/mcp` as
/// `http://host:port/mcp`.
fn endpoint_of(url: &str) -> String {
    let after_scheme = url.find("://").map_or(0, |i| i + 3);
    match (url[after_scheme..].find('/'), url.rfind('/')) {
        (Some(first), Some(last)) if after_scheme + first < last => format!("{}{}", &url[..after_scheme + first], &url[last..]),
        _ => url.to_string(),
    }
}

impl Agent {
    /// The agents there are without any in the config.
    pub fn builtin() -> Vec<Agent> {
        let agent = |name: &str, command: &[&str], files: &[(&str, &str)]| Agent {
            name: name.into(),
            command: command.iter().map(|s| s.to_string()).collect(),
            files: files.iter().map(|(path, text)| (path.to_string(), text.to_string())).collect(),
            initial_input: None,
            initial_input_delay_ms: None,
        };
        vec![
            // Neither puts the address's token on its command line: see `command`.
            agent("claude", &["claude", "--mcp-config", MCP_CONFIG_FILE], &[(MCP_CONFIG_FILE, r#"{"mcpServers":{"familiar":{"type":"http","url":"{url}"}}}"#)]),
            agent(
                "codex",
                &["codex", "-c", r#"mcp_servers.familiar.url="{endpoint}""#, "-c", r#"mcp_servers.familiar.bearer_token_env_var="FAMILIAR_MCP_TOKEN""#],
                &[],
            ),
            // Antigravity's CLI reads a workspace's servers from .agents/mcp_config.json.
            // Eagerly register the client's two always-present tools so agy can call them directly
            // without an extra turn reading their lazy-loaded schema files from disk.
            agent(
                "agy",
                &["agy"],
                &[(
                    ".agents/mcp_config.json",
                    r#"{"mcpServers":{"familiar":{"serverUrl":"{url}","tools":{"world_output":{"eager":true},"send_command":{"eager":true}}}}}"#,
                )],
            ),
            // Grok Build reads Claude Code's project file, .mcp.json.
            agent("grok", &["grok"], &[(".mcp.json", r#"{"mcpServers":{"familiar":{"type":"http","url":"{url}"}}}"#)]),
        ]
    }

    fn fill(&self, text: &str, url: &str, world: &str) -> String {
        // Single-pass substitution so `{world}` inside `url` isn't re-expanded, and escape
        // JSON/TOML string characters when the placeholder sits inside double quotes.
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        let escape_quoted = |s: &str, out: &mut String| {
            for c in s.chars() {
                match c {
                    '\\' => out.push_str("\\\\"),
                    '"' => out.push_str("\\\""),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c => out.push(c),
                }
            }
        };
        let endpoint = endpoint_of(url);
        let values = [("{url}", url), ("{endpoint}", endpoint.as_str()), ("{world}", world)];
        while !rest.is_empty() {
            let next = values.iter().filter_map(|&(token, val)| Some((rest.find(token)?, token, val))).min_by_key(|&(pos, _, _)| pos);
            let Some((pos, token, val)) = next else {
                out.push_str(rest);
                break;
            };
            out.push_str(&rest[..pos]);
            let after = &rest[pos + token.len()..];
            let quoted = out.ends_with('"') && after.starts_with('"');
            if quoted {
                escape_quoted(val, &mut out);
            } else {
                out.push_str(val);
            }
            rest = after;
        }
        out
    }

    /// The command with `{url}` and `{world}` filled in.
    pub fn command_for(&self, url: &str, world: &str) -> Vec<String> {
        self.command.iter().map(|arg| self.fill(arg, url, world)).collect()
    }

    /// The files to write into the agent's folder, with `{url}` and `{world}` filled in.
    pub fn files_for(&self, url: &str, world: &str) -> Vec<(String, String)> {
        self.files.iter().map(|(path, text)| (path.clone(), self.fill(text, url, world))).collect()
    }

    /// Initial input to send once the agent starts, with `{world}` filled in, if configured.
    pub fn initial_input_for(&self, url: &str, world: &str) -> Option<String> {
        self.initial_input.as_deref().filter(|s| !s.is_empty()).map(|s| self.fill(s, url, world))
    }

    /// Milliseconds to wait before sending `initial_input`.
    pub fn initial_input_delay(&self) -> u64 {
        self.initial_input_delay_ms.unwrap_or(1500)
    }
}

impl Settings {
    /// The agents `/agent` can run: the built-in ones, customized or joined by the configured
    /// ones. Overriding a built-in agent by name preserves its `command`/`files` when left empty.
    pub fn agents(&self) -> Vec<Agent> {
        let mut agents = Agent::builtin();
        for agent in &self.agents {
            match agents.iter_mut().find(|a| a.name.eq_ignore_ascii_case(&agent.name)) {
                Some(builtin) => {
                    if !agent.command.is_empty() {
                        builtin.command = agent.command.clone();
                    }
                    if !agent.files.is_empty() {
                        builtin.files = agent.files.clone();
                    }
                    if agent.initial_input.is_some() {
                        builtin.initial_input = agent.initial_input.clone();
                    }
                    if agent.initial_input_delay_ms.is_some() {
                        builtin.initial_input_delay_ms = agent.initial_input_delay_ms;
                    }
                }
                None => agents.push(agent.clone()),
            }
        }
        agents
    }

    /// Seeds the default `[[settings.agent]]` entry for `agy` (with its startup `initial_input`)
    /// the first time the user launches `agy` without already having an `agy` entry in their
    /// config. Returns `true` if `self` changed and should be saved.
    pub fn seed_agent_defaults(&mut self, agent_name: &str) -> bool {
        if !agent_name.eq_ignore_ascii_case("agy") || self.agy_initial_input_seeded {
            return false;
        }
        self.agy_initial_input_seeded = true;
        if !self.agents.iter().any(|a| a.name.eq_ignore_ascii_case("agy")) {
            self.agents.push(Agent {
                name: "agy".into(),
                initial_input: Some(DEFAULT_AGY_INITIAL_INPUT.into()),
                ..Agent::default()
            });
        }
        true
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            // Pango's "Monospace" is Courier New on Windows, which reads poorly at this size.
            font: if cfg!(windows) {
                "Consolas 11"
            } else if cfg!(target_os = "macos") {
                "Menlo 12"
            } else {
                "Monospace 11"
            }
            .into(),
            scrollback_lines: 10_000,
            local_echo: true,
            input_history_size: 500,
            log_timestamps: true,
            show_timestamps: false,
            prompt_timeout_ms: 250,
            keepalive_secs: 60,
            auto_reconnect: false,
            inline_images: false,
            speak_output: false,
            spellcheck: true,
            history_completion: false,
            terminal_history_completion: true,
            terminal_colors: false,
            editor_in_tab: true,
            editor_in_sidebar: false,
            editor_syntax_hint_shown: false,
            agents: Vec::new(),
            agy_initial_input_seeded: false,
            agent_order: default_agent_order(),
            agent_read_only: false,
            agent_allowed_commands: Vec::new(),
            agent_denied_commands: Vec::new(),
            agent_rate_limit_per_min: DEFAULT_AGENT_RATE_LIMIT,
            keys: BTreeMap::new(),
            terminal_keys: BTreeMap::new(),
        }
    }
}

/// An mbnc bouncer (a BNC for M*s). It holds the
/// connection to the world while the client is away and replays what was missed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bouncer {
    pub host: String,
    pub port: u16,
    pub tls: bool,
    pub verify_certificate: bool,
    /// Stored in plain text, like character logins.
    pub password: String,
}

impl Default for Bouncer {
    fn default() -> Self {
        Self { host: String::new(), port: 7777, tls: true, verify_certificate: true, password: String::new() }
    }
}

impl Bouncer {
    pub fn is_unset(&self) -> bool {
        self.host.is_empty()
    }
}

/// When to send [`World::reconnect_command`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconnectCommandMode {
    /// Only when reattaching to an existing session through the bouncer.
    #[default]
    Bouncer,
    /// On every connect/reconnect (direct or through the bouncer).
    Always,
}

impl ReconnectCommandMode {
    fn is_default(&self) -> bool {
        *self == Self::Bouncer
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct World {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub tls: bool,
    pub verify_certificate: bool,
    /// Charset name understood by `familiar_net::Encoding::from_name`. "Auto" reads UTF-8 and falls
    /// back to Windows-1252 line by line.
    pub encoding: String,
    /// Speak MCP 2.1 if the server offers it (MOOs and MUCKs).
    pub mcp: bool,
    /// Allow MCCP2 (zlib) compression if the server offers it.
    #[serde(skip_serializing_if = "is_true")]
    pub mccp: bool,
    /// Allow GMCP if the server offers it.
    #[serde(skip_serializing_if = "is_true")]
    pub gmcp: bool,
    /// Prefer IPv4 only when resolving this server's address.
    #[serde(skip_serializing_if = "is_false")]
    pub force_ipv4: bool,
    /// Override global `auto_reconnect` for this world. None uses the global setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_reconnect: Option<bool>,
    /// Extra GMCP packages advertised in `Core.Supports.Set` (e.g. `"IRE.Rift 1"`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gmcp_supports: Vec<String>,
    /// The language programs from this world are written in, for the code editor:
    /// "moo", "muf", "lua" or any GtkSourceView language id. Empty means MOO.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub program_language: String,
    /// A JavaScript file to run for this world, after the global startup.js.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub script: String,
    /// This world's font, as a Pango font description. Empty means the default font from the
    /// settings.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub font: String,
    /// Whether the server may open web views (GMCP webview.open). None means ask.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_webviews: Option<bool>,
    /// Connect through the bouncer in the config's `[bouncer]` section instead of directly.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub bouncer: bool,
    /// Command(s) sent after reconnecting — e.g. to ask a MOO to renegotiate MCP when
    /// reattaching through the bouncer. Supports multiple lines and `/delay`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reconnect_command: String,
    /// When to send `reconnect_command`: `"bouncer"` (default) or `"always"`.
    #[serde(skip_serializing_if = "ReconnectCommandMode::is_default")]
    pub reconnect_command_mode: ReconnectCommandMode,
    #[serde(skip_serializing_if = "Rules::is_empty")]
    pub rules: Rules,
    #[serde(rename = "character", skip_serializing_if = "Vec::is_empty")]
    pub characters: Vec<Character>,
}

impl Default for World {
    fn default() -> Self {
        Self {
            name: String::new(),
            host: String::new(),
            port: 4000,
            tls: false,
            verify_certificate: true,
            encoding: "Auto".into(),
            mcp: true,
            mccp: true,
            gmcp: true,
            force_ipv4: false,
            auto_reconnect: None,
            gmcp_supports: Vec::new(),
            program_language: String::new(),
            script: String::new(),
            font: String::new(),
            allow_webviews: None,
            bouncer: false,
            reconnect_command: String::new(),
            reconnect_command_mode: ReconnectCommandMode::Bouncer,
            rules: Rules::default(),
            characters: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Character {
    pub name: String,
    /// Sent right after connecting, e.g. "connect bob secret". Stored in plain text.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub login: String,
    #[serde(skip_serializing_if = "Rules::is_empty")]
    pub rules: Rules,
    #[serde(rename = "puppet", skip_serializing_if = "Vec::is_empty")]
    pub puppets: Vec<Puppet>,
    /// Log to this file whenever the character connects (unless a log is already running). A
    /// relative path is in the logs folder; `~/` is the home folder. Empty means no autolog.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub log_file: String,
    /// Put the date in the log's file name (`Bob.log` becomes `Bob-2024-12-09.log`), starting a
    /// new file at midnight.
    #[serde(skip_serializing_if = "is_false")]
    pub log_date: bool,
    /// Keep the end of this character's output and show it again when its tab opens.
    #[serde(skip_serializing_if = "is_false")]
    pub restore_log: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_true(b: &bool) -> bool {
    *b
}

/// A second character controlled through this one's connection (e.g. a MUCK zombie or a MUSH
/// puppet), with its own tab. As in BeipMU.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Puppet {
    pub name: String,
    /// Lines starting with this (or matching it, as a regex) belong to the puppet.
    pub receive_prefix: String,
    pub regex: bool,
    /// Remove the prefix from lines shown in the puppet's tab.
    pub hide_prefix: bool,
    /// Put in front of everything typed in the puppet's tab, e.g. "z1 " or "@force puppet=".
    pub send_prefix: String,
    /// Open the puppet's tab when one of its lines arrives.
    pub auto_open: bool,
    /// Open the puppet's tab when the character connects.
    pub open_on_connect: bool,
    /// If something typed already starts with the send prefix, don't add it twice.
    pub remove_accidental_prefix: bool,
}

impl Default for Puppet {
    fn default() -> Self {
        Self {
            name: String::new(),
            receive_prefix: String::new(),
            regex: false,
            hide_prefix: true,
            send_prefix: String::new(),
            auto_open: true,
            open_on_connect: false,
            remove_accidental_prefix: false,
        }
    }
}

pub use paths::{config_dir, data_dir};

pub fn default_config_path() -> PathBuf {
    config_dir().join("config.toml")
}

/// Runs for every session, if it exists.
pub fn startup_script_path() -> PathBuf {
    config_dir().join("startup.js")
}

/// Path lookup must never move a different world's file.
fn world_path(dir: &str, world: &str, fallback: &str, ext: &str) -> PathBuf {
    let (name, _) = paths::unique_file_name(world, fallback);
    data_dir().join(dir).join(format!("{name}{ext}"))
}

/// Where a world's map is saved.
pub fn map_path(world: &str) -> PathBuf {
    world_path("maps", world, "map", ".json")
}

/// Where a world's input command history is saved.
pub fn history_path(world: &str) -> PathBuf {
    world_path("history", world, "world", ".txt")
}

/// Where a world's persistent script store (`mu.store`) is saved.
pub fn store_path(world: &str) -> PathBuf {
    world_path("store", world, "world", ".json")
}

/// Where the persistent JSONL audit log of agent actions is saved.
pub fn agent_audit_path() -> PathBuf {
    data_dir().join("agents").join("audit.jsonl")
}

fn identity_path(world: &str) -> PathBuf {
    world_path("identities", world, "world", ".id")
}

/// A display-name-independent identifier shared by local sessions and drafts.
pub fn world_id(world: &str) -> std::io::Result<String> {
    use std::hash::{BuildHasher, Hasher};
    let path = identity_path(world);
    paths::ensure_private_dir(path.parent().unwrap())?;
    let _lock = lock_for_update(&path)?;
    match std::fs::read_to_string(&path) {
        Ok(id) if id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()) => Ok(id),
        Ok(_) => Err(std::io::Error::other("Invalid world identity")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let id = format!("{:016x}", std::collections::hash_map::RandomState::new().build_hasher().finish());
            paths::write_atomic_private(&path, id.as_bytes())?;
            Ok(id)
        }
        Err(e) => Err(e),
    }
}

/// Moves what's kept under a world's name (its map, history, script store, agent folder) when the
/// world is renamed, unless the new name already has its own. Open sessions should save their map
/// first.
pub fn rename_world_files(from: &str, to: &str) {
    for (old, new) in [
        (map_path(from), map_path(to)),
        (history_path(from), history_path(to)),
        (store_path(from), store_path(to)),
        (identity_path(from), identity_path(to)),
        (agent_dir(from), agent_dir(to)),
    ] {
        if old != new && old.exists() && !new.exists() {
            let _ = std::fs::rename(old, new);
        }
    }
}

/// Where an agent working on a world runs, so it can keep notes about the world there.
pub fn agent_dir(world: &str) -> PathBuf {
    world_path("agents", world, "world", "")
}

pub fn log_dir() -> PathBuf {
    data_dir().join("logs")
}

/// Where a log file named in the settings goes: a relative path is in [`log_dir`]; `~` is the
/// home folder.
pub fn log_path(name: &str) -> PathBuf {
    let path = paths::expand(name);
    if path.is_absolute() { path } else { log_dir().join(path) }
}

/// Where a character's restore log (the end of its last session's output) is kept.
pub fn restore_log_path(world: &str, character: &str) -> PathBuf {
    let (name, _) = restore_names(world, character);
    data_dir().join("restore").join(format!("{name}.txt"))
}

fn restore_names(world: &str, character: &str) -> (String, String) {
    let (world_name, character_name) = (paths::file_name(world, "world"), paths::file_name(character, "character"));
    let old = format!("{world_name}-{character_name}");
    // The two names joined say which is which only if neither was changed to make it safe and
    // the world's has no `-` of its own ("a-b" and "c" would be "a" and "b-c" too).
    let plain = world_name == world && character_name == character && !world.contains('-');
    let name = if plain { old.clone() } else { format!("{old}-{}", paths::tag(format!("{world}\0{character}").as_bytes())) };
    (name, old)
}

// Only consider legacy names once, with all configured owners present.
// Ambiguous sources stay in place even if one owner is later deleted.
fn migrate_names(config: &Config, root: &Path) -> std::io::Result<()> {
    let marker = root.join(".world-names-v1");
    if marker.exists() {
        return Ok(());
    }
    let _lock = lock_for_update(&marker)?;
    if marker.exists() {
        return Ok(());
    }
    let mut owners = BTreeMap::<String, usize>::new();
    let mut moves = Vec::new();
    let mut register = |dir: &str, ext: &str, (name, old): (String, String)| {
        let dir = root.join(dir);
        let from = dir.join(format!("{old}{ext}"));
        let to = dir.join(format!("{name}{ext}"));
        for key in [&from, &to] {
            *owners.entry(key.to_string_lossy().to_lowercase()).or_default() += 1;
        }
        if from != to {
            moves.push((from, to));
        }
    };
    for world in &config.worlds {
        for (dir, ext, fallback) in [("maps", ".json", "map"), ("history", ".txt", "world"), ("store", ".json", "world"), ("agents", "", "world")] {
            register(dir, ext, paths::unique_file_name(&world.name, fallback));
        }
        for character in &world.characters {
            register("restore", ".txt", restore_names(&world.name, &character.name));
        }
    }
    for (from, to) in moves {
        if from.try_exists()? && !to.try_exists()? && [&from, &to].iter().all(|p| owners[&p.to_string_lossy().to_lowercase()] == 1) {
            std::fs::rename(from, to)?;
        }
    }
    paths::write_atomic_private(&marker, b"1")
}

impl Config {
    /// If the only change to the worlds' names from this config to `new` is that one world has
    /// a different name, in the same place in the list: its (old name, new name). That is what
    /// editing a world's name does, and what sessions open on the world have to be told (see
    /// `Engine::world_renamed` in the engine), since they find their world by its name.
    pub fn renamed_world(&self, new: &Config) -> Option<(String, String)> {
        let gone: Vec<usize> = (0..self.worlds.len()).filter(|&i| new.world(&self.worlds[i].name).is_none()).collect();
        let added: Vec<usize> = (0..new.worlds.len()).filter(|&i| self.world(&new.worlds[i].name).is_none()).collect();
        match (gone.as_slice(), added.as_slice()) {
            ([from], [to]) if from == to => Some((self.worlds[*from].name.clone(), new.worlds[*to].name.clone())),
            _ => None,
        }
    }

    pub fn world(&self, name: &str) -> Option<&World> {
        self.worlds.iter().find(|w| w.name == name)
    }

    /// The rules stored at `scope`, if that world or character exists.
    pub fn rules(&self, scope: &Scope) -> Option<&Rules> {
        match scope {
            Scope::Global => Some(&self.rules),
            Scope::World { world } => self.world(world).map(|w| &w.rules),
            Scope::Character { world, character } => self
                .world(world)
                .and_then(|w| w.characters.iter().find(|c| &c.name == character))
                .map(|c| &c.rules),
        }
    }

    pub fn rules_mut(&mut self, scope: &Scope) -> Option<&mut Rules> {
        match scope {
            Scope::Global => Some(&mut self.rules),
            Scope::World { world } => self.worlds.iter_mut().find(|w| &w.name == world).map(|w| &mut w.rules),
            Scope::Character { world, character } => self
                .worlds
                .iter_mut()
                .find(|w| &w.name == world)
                .and_then(|w| w.characters.iter_mut().find(|c| &c.name == character))
                .map(|c| &mut c.rules),
        }
    }

    /// The scopes that apply to a session, most specific first. A world or character that isn't
    /// saved in the config (e.g. a quick connect) has no scope of its own.
    pub fn scopes_for(&self, world: &str, character: Option<&str>) -> Vec<Scope> {
        let mut scopes = Vec::new();
        if let Some(character) = character {
            let scope = Scope::Character { world: world.into(), character: character.into() };
            if self.rules(&scope).is_some() {
                scopes.push(scope);
            }
        }
        if self.world(world).is_some() {
            scopes.push(Scope::World { world: world.into() });
        }
        scopes.push(Scope::Global);
        scopes
    }

    /// Loads the config, or returns the default if the file doesn't exist yet.
    ///
    /// If it's the default config that doesn't exist yet, settings from the pre-release folder
    /// are copied first ([`migrate_old_dirs`]), whether or not the frontend has done that.
    pub fn load(path: &Path) -> Result<Self, Error> {
        let mut text = std::fs::read_to_string(path);
        if matches!(&text, Err(e) if e.kind() == std::io::ErrorKind::NotFound) && path == default_config_path() {
            let done = migrate();
            if !done.is_empty() {
                if let Ok(mut migrated) = MIGRATED.lock() {
                    migrated.extend(done);
                }
                text = std::fs::read_to_string(path);
            }
        }
        let config = match text {
            Ok(text) => {
                // A config from before saves were private, or one copied from somewhere.
                paths::make_private(path);
                match toml::from_str(&text) {
                    Ok(config) => config,
                    Err(source) => {
                        sync::forget(path);
                        return Err(Error::parse(path, &text, source));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(source) => return Err(Error::Io { path: path.into(), source }),
        };
        if path == default_config_path()
            && let Err(e) = migrate_names(&config, &data_dir())
            && let Ok(mut messages) = MIGRATED.lock()
        {
            messages.push(format!("Could not migrate world files: {e}"));
        }
        sync::loaded(path, &config);
        Ok(config)
    }

    /// Saves by writing a temporary file and renaming it over the old one, so a crash can't leave
    /// a half-written config. Uses owner-only permissions on Unix because config.toml may hold
    /// bouncer passwords and character logins.
    ///
    /// What is written is the file as it is on disk now with this config's changes since it
    /// was loaded (or last saved) made to it, rather than this config alone. So what another
    /// running client saved meanwhile, or what was added to the file by hand, stays, and so do
    /// keys this version doesn't know (a newer version's settings). See [`sync`].
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        sync::save(self, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_renamed_world_is_recognised() {
        let world = |name: &str| World { name: name.into(), ..World::default() };
        let config = |names: &[&str]| Config { worlds: names.iter().map(|n| world(n)).collect(), ..Config::default() };
        let old = config(&["A", "B", "C"]);
        assert_eq!(old.renamed_world(&config(&["A", "Bee", "C"])), Some(("B".into(), "Bee".into())));
        assert_eq!(old.renamed_world(&old), None);
        // Removing one world and adding another isn't a rename, nor is anything less clear-cut.
        assert_eq!(old.renamed_world(&config(&["A", "C", "D"])), None);
        assert_eq!(old.renamed_world(&config(&["A", "C"])), None);
        assert_eq!(old.renamed_world(&config(&["X", "Y", "C"])), None);
    }

    #[test]
    fn built_in_agents_keep_the_token_off_the_command_line() {
        let url = "http://127.0.0.1:4000/5ecr3t/mcp";
        for agent in Agent::builtin() {
            let command = agent.command_for(url, "World");
            assert!(command.iter().all(|arg| !arg.contains("5ecr3t")), "{command:?}");
        }
        let codex = Agent::builtin().into_iter().find(|a| a.name == "codex").unwrap();
        assert!(codex.command_for(url, "World").contains(&r#"mcp_servers.familiar.url="http://127.0.0.1:4000/mcp""#.to_string()));
        let claude = Agent::builtin().into_iter().find(|a| a.name == "claude").unwrap();
        assert!(claude.files_for(url, "World")[0].1.contains(url));
    }

    #[test]
    fn round_trip() {
        let config = Config {
            settings: Settings { font: "Fira Mono 12".into(), ..Settings::default() },
            bouncer: Bouncer { host: "bnc.example".into(), password: "pw".into(), ..Bouncer::default() },
            rules: Rules::default(),
            worlds: vec![World {
                name: "Test".into(),
                host: "example.com".into(),
                port: 7777,
                tls: true,
                bouncer: true,
                characters: vec![Character {
                    name: "Bob".into(),
                    login: "connect bob pw".into(),
                    rules: Rules {
                        aliases: vec![Alias { replacement: "kill $1".into(), ..Alias::default() }],
                        ..Rules::default()
                    },
                    puppets: vec![Puppet { name: "Zed".into(), receive_prefix: "Zed>".into(), send_prefix: "z ".into(), ..Puppet::default() }],
                    log_file: "~/logs/Bob.log".into(),
                    log_date: true,
                    restore_log: true,
                }],
                ..World::default()
            }],
        };
        let text = toml::to_string_pretty(&config).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), config);
    }

    #[test]
    fn scopes() {
        let mut config = Config::default();
        config.worlds.push(World {
            name: "W".into(),
            characters: vec![Character { name: "C".into(), ..Character::default() }],
            ..World::default()
        });
        let char_scope = Scope::Character { world: "W".into(), character: "C".into() };
        assert_eq!(
            config.scopes_for("W", Some("C")),
            vec![char_scope.clone(), Scope::World { world: "W".into() }, Scope::Global]
        );
        assert_eq!(config.scopes_for("adhoc", Some("C")), vec![Scope::Global]);
        config.rules_mut(&char_scope).unwrap().variables.insert("x".into(), "1".into());
        assert_eq!(config.worlds[0].characters[0].rules.variables["x"], "1");
    }

    #[test]
    fn worlds_can_be_added_by_hand_after_saving() {
        let mut text = toml::to_string_pretty(&Config::default()).unwrap();
        assert!(!text.contains("world"), "{text}");
        text.push_str("\n[[world]]\nname = \"Hand\"\nhost = \"h\"\n");
        assert_eq!(toml::from_str::<Config>(&text).unwrap().worlds[0].name, "Hand");
    }

    #[test]
    fn missing_fields_use_defaults() {
        let config: Config = toml::from_str("[[world]]\nname = \"A\"\nhost = \"a.org\"\n").unwrap();
        assert_eq!(config.settings, Settings::default());
        assert_eq!(config.worlds[0].port, 4000);
        assert!(config.worlds[0].verify_certificate);
    }

    #[test]
    fn agy_initial_input_is_seeded_once_on_first_use() {
        let mut config = Config::default();
        // Other agents do not seed agy into config.toml.
        assert!(!config.settings.seed_agent_defaults("claude"));
        assert!(config.settings.agents.is_empty());
        assert!(!config.settings.agy_initial_input_seeded);

        // First agy launch seeds the config entry and persists cleanly to TOML.
        assert!(config.settings.seed_agent_defaults("agy"));
        assert!(config.settings.agy_initial_input_seeded);
        let agy = config.settings.agents().into_iter().find(|a| a.name == "agy").unwrap();
        assert_eq!(agy.initial_input_for("http://127.0.0.1:1/t/mcp", "W").as_deref(), Some(DEFAULT_AGY_INITIAL_INPUT));
        let text = toml::to_string_pretty(&config).unwrap();
        assert!(text.contains("[[settings.agent]]"), "{text}");
        assert!(text.contains(DEFAULT_AGY_INITIAL_INPUT), "{text}");

        // Removing the [[settings.agent]] block afterwards stays removed.
        config.settings.agents.clear();
        assert!(!config.settings.seed_agent_defaults("agy"));
        let agy = config.settings.agents().into_iter().find(|a| a.name == "agy").unwrap();
        assert_eq!(agy.initial_input_for("http://127.0.0.1:1/t/mcp", "W"), None);

        // An existing user who already customized agy keeps their custom initial_input.
        let mut custom: Config = toml::from_str(
            r#"
[[settings.agent]]
name = "agy"
initial_input = "Custom warmup"
"#,
        )
        .unwrap();
        assert!(custom.settings.seed_agent_defaults("agy"));
        let agy = custom.settings.agents().into_iter().find(|a| a.name == "agy").unwrap();
        assert_eq!(agy.initial_input_for("http://127.0.0.1:1/t/mcp", "W").as_deref(), Some("Custom warmup"));
    }

    #[test]
    fn save_and_load() {
        let dir = std::env::temp_dir().join(format!("mu-config-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        let config = Config { worlds: vec![World { name: "X".into(), ..World::default() }], ..Config::default() };
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
