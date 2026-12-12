//! What the user sends: input, aliases, macros, and the client commands (`/set`, `/log`, ...).

use super::*;

/// Client commands, for help and for completion in frontends: (usage, description).
pub const COMMANDS: &[(&str, &str)] = &[
    ("/set [<name> [<value>]]", "show variables, or set one (use as %name% in triggers and aliases)"),
    ("/unset <name>", "remove a variable"),
    ("/delay [every] <time> <command>", "run a command later (or repeatedly); /delay list, kill ID, killall"),
    ("/echo <text>", "show text locally"),
    ("/log [<path>|status|pause|resume|note <text>]", "start, stop, pause, annotate or check logging"),
    ("/clear", "clear the output"),
    ("/stop", "cancel queued walks/pastes and stop speech and sounds"),
    ("/inbox [all|watch NAME REGEX|unwatch NAME|watches|show ID|read ID|reply ID]", "catch up across sessions"),
    ("/trace [on|off|clear|ID]", "inspect recent lines and trigger decisions"),
    ("/draft [diff|open REFERENCE]", "inspect or recover local edits"),
    ("/proposal [show|apply|discard ID]", "review a change suggested by an agent"),
    ("/retry", "retry saving the map and pending script changes"),
    ("/status", "show connection, protocol, room and rule diagnostics"),
    ("/raw <text>", "send text directly to the server without alias or / processing"),
    ("/sendfile <path>", "send a local text file line by line (throttled)"),
    ("/encoding [<name>]", "show or switch the session text encoding"),
    ("/triggers [on|off|groups|enable|disable|unsuspend]", "toggle triggers, groups, or unsuspend runaway triggers"),
    ("/aliases [on|off]", "turn aliases on or off for this session"),
    ("/reconnect", "connect again"),
    ("/disconnect", "close the connection (through a bouncer: detach, leaving the character online)"),
    ("/bnc [list|reconnect|close]", "bouncer: list its sessions, reconnect it to the world, or log off and forget this session"),
    ("/gmcp [<Package> <json>]", "show or hide GMCP traffic, or send a GMCP message"),
    ("/mcp [debug]", "show MCP status, or show and hide MCP traffic"),
    ("/telnet", "show or hide Telnet negotiation traffic"),
    ("/webview <url>", "open a web page in a web view"),
    ("/@<code>", "run JavaScript (multi-line with Shift+Enter)"),
    ("/script load <path>", "run a script file"),
    ("/script reload", "restart scripting and reload the startup scripts"),
    ("/script <code>", "run JavaScript (like /@)"),
    ("/edit [<language>]", "open an editor whose text is sent line by line (moo, muf, lua)"),
    ("/map [position|preview|go|replan|require|recognize|here|addroom|import|track|clear] ...", "show the map, walk to a room, add rooms, import a BeipMU map"),
    ("/images on|off", "show thumbnails under links to images"),
    ("/puppet [<name>]", "list this character's puppets, or open one's tab"),
    ("/speech on|off|stop", "speak incoming lines aloud"),
    ("/speak <text>", "say something aloud"),
    ("/help", "list client commands"),
];

impl Engine {
    /// Handles text the user entered. `secret` is for password entry: sent as is, never echoed,
    /// expanded or logged.
    pub fn submit(&mut self, text: &str, secret: bool) -> Vec<Output> {
        self.submit_from(text, secret, Origin::Local)
    }

    pub(super) fn submit_from(&mut self, text: &str, secret: bool, origin: Origin) -> Vec<Output> {
        let mut out = Vec::new();
        if !self.is_connected() && !text.starts_with('/') {
            out.push(Output::Notice(format!("Not connected. {}", self.reconnect_hint())));
            return out;
        }
        if secret {
            self.send_raw(text);
            return out;
        }
        if text == "/proposal" || text.starts_with("/proposal ") {
            if origin != Origin::Local || text.contains(['\n', '\r']) { return out; }
            self.proposal_command(text["/proposal".len()..].trim(), &mut out);
            return out;
        }
        // "/@" runs the whole input as JavaScript, so functions can span lines.
        if let Some(code) = text.strip_prefix("/@") {
            self.eval_script(code, &mut out);
            return out;
        }
        // Enter on an empty input still sends an empty line, which many MUDs use.
        let lines: Vec<&str> = if text.is_empty() { vec![""] } else { text.lines().collect() };
        // Throttle large pastes (> 20 lines) so pasting a big block doesn't flood-kick the session.
        if lines.len() > 20 && lines.iter().all(|l| !l.starts_with('/')) {
            let queued: Vec<QueuedSend> = lines
                .into_iter()
                .map(|l| QueuedSend::line(l, QueuedKind::Paste))
                .collect();
            let count = queued.len();
            self.enqueue_commands(queued, &mut out);
            out.push(Output::Notice(format!("Queued {count} lines (/stop to cancel)")));
            return out;
        }
        for line in lines {
            if let Some(literal) = line.strip_prefix("//") {
                self.send_command(&format!("/{literal}"), &mut out);
            } else if let Some(command) = line.strip_prefix('/') {
                self.client_command(command, &mut out);
            } else if crate::looks_like_login(line) {
                // Typed login with a password: send directly without exposing it to scripts,
                // web views, or local echo.
                if !self.send_raw(line) {
                    out.push(Output::Notice(format!("Not connected. {}", self.reconnect_hint())));
                }
            } else {
                for command in self.expand_aliases(line) {
                    // An alias can expand to client commands (BeipMU aliases often run /script).
                    match command.strip_prefix('/') {
                        Some(client) if !client.starts_with('/') => self.client_command(client, &mut out),
                        Some(literal) => self.send_command(literal, &mut out),
                        None => self.send_command(&command, &mut out),
                    }
                }
            }
        }
        out
    }

    pub(super) fn send_command(&mut self, command: &str, out: &mut Vec<Output>) {
        self.send_checked(command, out);
    }

    /// Whether the original command was sent unchanged (needed for route tracking).
    pub(super) fn send_checked(&mut self, original: &str, out: &mut Vec<Output>) -> bool {
        let changed;
        let mut command = original;
        if let Some(script) = self.script.as_mut() {
            let result = script.on_send(command);
            self.drain_script(out);
            match result {
                Some(c) => {
                    changed = c;
                    command = &changed;
                }
                None => return false, // A script dropped it.
            }
        }
        // Remember movement, for the automapper and live tracking.
        if familiar_map::offset(command).is_some() || self.current_room.and_then(|r| self.map.room(r)).is_some_and(|r| r.exit(command).is_some()) {
            self.last_move = Some((command.to_string(), Instant::now()));
        }
        if self.send_raw(command) {
            out.push(Output::Sent(command.to_string()));
            if self.settings.local_echo {
                out.push(Output::Echo(command.to_string()));
            }
            command == original
        } else {
            out.push(Output::Notice(format!("Not connected. {}", self.reconnect_hint())));
            false
        }
    }

    /// Applies aliases. Substituting aliases edit the line in place and processing carries on;
    /// the first other alias that matches replaces the whole line and ends it. Results aren't
    /// expanded again, so aliases can't loop.
    pub fn expand_aliases(&self, line: &str) -> Vec<String> {
        if !self.aliases_enabled {
            return vec![line.to_string()];
        }
        let mut text = line.to_string();
        for alias in &self.rules.aliases {
            if alias.alias.substitute {
                if let Some(changed) = alias.substitute(&text, |name| self.variable(name)) {
                    text = changed;
                    if alias.alias.stop {
                        break;
                    }
                }
            } else if let Some(caps) = alias.matches(&text) {
                text = expand(&alias.alias.replacement, &caps, |name| self.variable(name));
                break;
            }
        }
        if text.is_empty() {
            // An empty line sends an empty line; an alias that expands to nothing swallows the
            // command.
            return if line.is_empty() { vec![text] } else { Vec::new() };
        }
        text.lines().map(str::to_string).collect()
    }

    /// Runs the macro bound to a key. None if there isn't one.
    pub fn run_macro(&mut self, chord: &KeyChord) -> Option<Vec<Output>> {
        let m = self.rules.macro_for(chord)?.clone();
        let command = expand(&m.command, &Captures::default(), |name| self.variable(name));
        Some(if m.insert { vec![Output::SetInput(command)] } else { self.submit_from(&command, false, Origin::Synthetic) })
    }

    pub(super) fn client_command(&mut self, command: &str, out: &mut Vec<Output>) {
        if let Some(code) = command.strip_prefix('@') {
            self.eval_script(code, out);
            return;
        }
        let (name, args) = command.split_once(char::is_whitespace).unwrap_or((command, ""));
        let args = args.trim();
        match name.to_lowercase().as_str() {
            "help" | "?" => out.push(Output::Notice(help_text(self.agents_supported))),
            "agent" | "agents" if self.agents_supported => out.push(Output::Agent(args.to_string())),
            "set" if args.is_empty() => {
                let all = self.merged_variables();
                if all.is_empty() {
                    out.push(Output::Notice("No variables. Set one with /set name value".into()));
                }
                for (k, v) in all {
                    out.push(Output::Notice(format!("%{k}% = {v}")));
                }
            }
            "set" => match args.split_once(char::is_whitespace) {
                Some((var, value)) => {
                    if !var.chars().all(|c| c.is_alphanumeric() || c == '_') {
                        out.push(Output::Notice("Variable names can only contain letters, digits and _".into()));
                        return;
                    }
                    self.set_variable(var, Some(value.trim_start()), false, out);
                }
                None => match self.variable(args) {
                    Some(v) => out.push(Output::Notice(format!("%{args}% = {v}"))),
                    None => out.push(Output::Notice(format!("%{args}% is not set"))),
                },
            },
            "unset" if !args.is_empty() => self.set_variable(args, None, false, out),
            "script" => {
                let (sub, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
                match sub {
                    "load" if !rest.trim().is_empty() => out.extend(self.load_script(std::path::Path::new(rest.trim()))),
                    "reload" => out.push(Output::ReloadScripts),
                    "status" => {
                        let Some(script) = self.script.as_mut() else {
                            out.push(Output::Notice("Scripting is off".into()));
                            return;
                        };
                        let details = script.status_summary().unwrap_or_default();
                        let files = if self.loaded_scripts.is_empty() {
                            "none".into()
                        } else {
                            self.loaded_scripts.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
                        };
                        let store_keys = self.script_store.len();
                        let mut msg = format!("Scripting is on · Loaded files: {files} · Store keys: {store_keys}");
                        if !details.is_empty() {
                            msg.push('\n');
                            msg.push_str(&details);
                        }
                        out.push(Output::Notice(msg));
                    }
                    // BeipMU's form of /@: /script code.
                    _ if !args.is_empty() => self.eval_script(args, out),
                    _ => out.push(Output::Notice(format!(
                        "Scripting is {}. Use /@code, /script status, /script load path or /script reload.",
                        if self.script.is_some() { "on" } else { "off" }
                    ))),
                }
            }
            "timestamps" | "timestamp" => {
                let next = match args.to_ascii_lowercase().as_str() {
                    "" => !self.settings.show_timestamps,
                    "on" | "true" | "1" => true,
                    "off" | "false" | "0" => false,
                    _ => {
                        out.push(Output::Notice("Usage: /timestamps [on|off]".into()));
                        return;
                    }
                };
                self.settings.show_timestamps = next;
                out.push(Output::SettingsChanged(self.settings.clone()));
                out.push(Output::Notice(format!("Line timestamps {}", if next { "on" } else { "off" })));
            }
            "echo" => out.push(Output::Notice(args.to_string())),
            "delay" => self.delay_command(args, out),
            "clear" => out.push(Output::ClearOutput),
            "stop" => {
                let cancelled = self.clear_send_queue();
                out.push(Output::SpeechStop);
                out.push(Output::Media(crate::media::MediaCommand::Stop { name: None }));
                if cancelled > 0 {
                    out.push(Output::Notice(format!("Stopped (cancelled {cancelled} queued commands)")));
                } else {
                    out.push(Output::Notice("Stopped speech and sounds".into()));
                }
            }
            "raw" => {
                if args.is_empty() {
                    out.push(Output::Notice("Usage: /raw <text>".into()));
                } else {
                    self.send_command(args, out);
                }
            }
            "sendfile" => {
                if args.is_empty() {
                    out.push(Output::Notice("Usage: /sendfile <path>".into()));
                    return;
                }
                if !self.is_connected() {
                    out.push(Output::Notice(format!("Not connected. {}", self.reconnect_hint())));
                    return;
                }
                let path = familiar_config::paths::expand(args.trim_matches('"'));
                const MAX_FILE_BYTES: u64 = 1024 * 1024;
                const MAX_FILE_LINES: usize = 5000;
                match std::fs::metadata(&path) {
                    Ok(meta) if meta.len() > MAX_FILE_BYTES => {
                        out.push(Output::Notice(format!("{} is larger than 1 MiB", path.display())));
                        return;
                    }
                    Err(e) => {
                        out.push(Output::Notice(format!("Couldn't read {}: {e}", path.display())));
                        return;
                    }
                    _ => {}
                }
                match std::fs::read_to_string(&path) {
                    Ok(content) => {
                        let lines: Vec<QueuedSend> = content
                            .lines()
                            .take(MAX_FILE_LINES)
                            .map(|l| QueuedSend::line(l, QueuedKind::File))
                            .collect();
                        let count = lines.len();
                        if count == 0 {
                            out.push(Output::Notice(format!("{} is empty", path.display())));
                        } else {
                            self.enqueue_commands(lines, out);
                            out.push(Output::Notice(format!("Sending {count} lines from {} (/stop to cancel)", path.display())));
                        }
                    }
                    Err(e) => out.push(Output::Notice(format!("Couldn't read {}: {e}", path.display()))),
                }
            }
            "status" => {
                let state = match self.connected_at {
                    Some(at) if self.is_connected() => {
                        let s = at.elapsed().as_secs();
                        format!("connected ({}h {}m {}s)", s / 3600, (s % 3600) / 60, s % 60)
                    }
                    _ if self.is_connected() => "connected".into(),
                    _ => "disconnected".into(),
                };
                let via = if self.via_bouncer { " via bouncer" } else { "" };
                let tls = if self.world.tls { "TLS" } else { "plain" };
                let mcp = if self.is_mcp_active() { "active" } else if self.world.mcp { "on (inactive)" } else { "off" };
                let mccp = if self.compression_active { "on" } else { "off" };
                let log = match &self.logger {
                    Some(l) if self.log_paused => format!("paused ({})", l.path().display()),
                    Some(l) => l.path().display().to_string(),
                    None => "off".into(),
                };
                let room = self
                    .current_room
                    .and_then(|id| self.map.room(id))
                    .map(|r| {
                        let area = if r.area.is_empty() { String::new() } else { format!(" [{}]", r.area) };
                        format!("#{} {}{area}", r.id, r.name)
                    })
                    .unwrap_or_else(|| "none".into());
                let suspended = self.rules.triggers.iter().filter(|t| t.suspended).count();
                let summary = format!(
                    "World: {} ({}:{}, {tls}{via})\nStatus: {state} · Encoding: {} · MCCP: {mccp} · MCP: {mcp}\nLog: {log}\nRoom: {room}\nRules: triggers {} ({} active, {suspended} suspended), aliases {} · Queue: {} · Delays: {}",
                    self.title(),
                    self.world.host,
                    self.world.port,
                    self.active_encoding.name(),
                    if self.triggers_enabled { "on" } else { "off" },
                    self.rules.triggers.len(),
                    if self.aliases_enabled { "on" } else { "off" },
                    self.send_queue.len(),
                    self.delays.len(),
                );
                out.push(Output::Notice(summary));
            }
            "encoding" => {
                if args.is_empty() {
                    out.push(Output::Notice(format!("Active encoding: {} (Auto, UTF-8, Windows-1252, CP437)", self.active_encoding.name())));
                } else if let Some(enc) = Encoding::from_name(args) {
                    self.active_encoding = enc;
                    if let Some(handle) = &self.handle {
                        handle.set_encoding(enc);
                    }
                    out.push(Output::Notice(format!("Encoding set to {}", enc.name())));
                } else {
                    out.push(Output::Notice(format!("Unknown encoding \"{args}\". Try Auto, UTF-8, Windows-1252, or CP437.")));
                }
            }
            "triggers" | "trigger" => {
                let (sub, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
                let rest = rest.trim();
                match sub.to_ascii_lowercase().as_str() {
                    "" => {
                        let suspended = self.rules.triggers.iter().filter(|t| t.suspended).count();
                        let disabled = if self.disabled_groups.is_empty() {
                            String::new()
                        } else {
                            let mut g: Vec<&str> = self.disabled_groups.iter().map(String::as_str).collect();
                            g.sort();
                            format!("; disabled groups: {}", g.join(", "))
                        };
                        out.push(Output::Notice(format!(
                            "Triggers are {} ({} loaded, {suspended} suspended{disabled})",
                            if self.triggers_enabled { "on" } else { "off" },
                            self.rules.triggers.len()
                        )));
                    }
                    "on" => {
                        self.triggers_enabled = true;
                        out.push(Output::Notice("Triggers are on".into()));
                    }
                    "off" => {
                        self.triggers_enabled = false;
                        out.push(Output::Notice("Triggers are off".into()));
                    }
                    "unsuspend" => {
                        let mut count = 0;
                        for t in &mut self.rules.triggers {
                            if t.suspended {
                                t.suspended = false;
                                t.recent_sends.clear();
                                count += 1;
                            }
                        }
                        out.push(Output::Notice(if count == 0 {
                            "No triggers were suspended".into()
                        } else {
                            format!("Unsuspended {count} trigger(s)")
                        }));
                    }
                    "groups" => {
                        let mut groups: Vec<String> = self
                            .rules
                            .triggers
                            .iter()
                            .filter(|t| !t.trigger.group.trim().is_empty())
                            .map(|t| t.trigger.group.trim().to_string())
                            .collect();
                        groups.sort_by_key(|g| g.to_ascii_lowercase());
                        groups.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
                        if groups.is_empty() {
                            out.push(Output::Notice("No trigger groups defined".into()));
                        } else {
                            let desc: Vec<String> = groups
                                .into_iter()
                                .map(|g| {
                                    let on = !self.disabled_groups.contains(&g.to_ascii_lowercase());
                                    format!("{g} ({})", if on { "on" } else { "off" })
                                })
                                .collect();
                            out.push(Output::Notice(format!("Trigger groups: {}", desc.join(", "))));
                        }
                    }
                    "enable" if !rest.is_empty() => {
                        self.disabled_groups.remove(&rest.to_ascii_lowercase());
                        out.push(Output::Notice(format!("Enabled trigger group \"{rest}\"")));
                    }
                    "disable" if !rest.is_empty() => {
                        self.disabled_groups.insert(rest.to_ascii_lowercase());
                        out.push(Output::Notice(format!("Disabled trigger group \"{rest}\"")));
                    }
                    _ => out.push(Output::Notice("Usage: /triggers [on|off|groups|enable <group>|disable <group>|unsuspend]".into())),
                }
            }
            "aliases" | "alias" => match args.to_ascii_lowercase().as_str() {
                "" => out.push(Output::Notice(format!("Aliases are {} ({} loaded)", if self.aliases_enabled { "on" } else { "off" }, self.rules.aliases.len()))),
                "on" => {
                    self.aliases_enabled = true;
                    out.push(Output::Notice("Aliases are on".into()));
                }
                "off" => {
                    self.aliases_enabled = false;
                    out.push(Output::Notice("Aliases are off".into()));
                }
                _ => out.push(Output::Notice("Usage: /aliases [on|off]".into())),
            },
            "log" if args.is_empty() => out.extend(self.toggle_log()),
            "log" => {
                let (sub, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
                let rest = rest.trim();
                match sub.to_ascii_lowercase().as_str() {
                    "status" => match &self.logger {
                        Some(l) if self.log_paused => out.push(Output::Notice(format!("Logging is paused ({})", l.path().display()))),
                        Some(l) => out.push(Output::Notice(format!("Logging to {}", l.path().display()))),
                        None => out.push(Output::Notice("Not logging".into())),
                    },
                    "pause" => {
                        if self.logger.is_some() {
                            self.log_paused = true;
                            out.push(Output::Notice("Logging paused (/log resume to continue)".into()));
                        } else {
                            out.push(Output::Notice("Not logging".into()));
                        }
                    }
                    "resume" => {
                        if self.logger.is_some() {
                            self.log_paused = false;
                            out.push(Output::Notice("Logging resumed".into()));
                        } else {
                            out.push(Output::Notice("Not logging".into()));
                        }
                    }
                    "note" if !rest.is_empty() => {
                        if self.logger.is_some() {
                            self.log_raw(&format!("--- Note: {rest} ---"), out);
                            out.push(Output::Notice(format!("Logged note: {rest}")));
                        } else {
                            out.push(Output::Notice("Not logging; start a log first with /log".into()));
                        }
                    }
                    _ => {
                        if let Some(old) = self.logger.take() {
                            let _ = old.close();
                        }
                        self.log_paused = false;
                        let path = familiar_config::log_path(args.trim_matches('"'));
                        match Logger::open_path(&path, false, self.settings.log_timestamps) {
                            Ok(log) => {
                                let opened = log.path().to_path_buf();
                                self.logger = Some(log);
                                out.push(Output::LoggingChanged(Some(opened.clone())));
                                out.push(Output::Notice(format!("Logging to {}", opened.display())));
                            }
                            Err(e) => out.push(Output::Notice(format!("Couldn't start logging to {}: {e}", path.display()))),
                        }
                    }
                }
            }
            "reconnect" | "connect" => {
                if self.is_connected() {
                    out.push(Output::Notice("Already connected.".into()));
                } else {
                    out.push(Output::Reconnect);
                }
            }
            "disconnect" | "quit" => self.disconnect(),
            "bnc" | "bouncer" => {
                let request = match args.to_ascii_lowercase().as_str() {
                    "" | "list" => familiar_net::BouncerRequest::List,
                    "reconnect" => familiar_net::BouncerRequest::Reconnect,
                    "close" => familiar_net::BouncerRequest::Close,
                    _ => {
                        out.push(Output::Notice("Usage: /bnc [list|reconnect|close]".into()));
                        return;
                    }
                };
                match &self.handle {
                    Some(handle) if self.via_bouncer => {
                        handle.bouncer(request);
                    }
                    _ if !self.world.bouncer => out.push(Output::Notice("This world doesn't use the bouncer. Turn on bouncer for it in the world's settings.".into())),
                    _ if self.bouncer.is_unset() => out.push(Output::Notice("No bouncer is set up. Add a [bouncer] section to config.toml.".into())),
                    _ => out.push(Output::Notice("Not connected to the bouncer. Type /reconnect first.".into())),
                }
            }
            "gmcp" if args.is_empty() => {
                self.gmcp_debug = !self.gmcp_debug;
                out.push(Output::Notice(format!("GMCP traffic is {}", if self.gmcp_debug { "shown" } else { "hidden" })));
            }
            "gmcp" => {
                let (package, data) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
                let data = data.trim();
                out.extend(self.send_gmcp(package, (!data.is_empty()).then_some(data)));
            }
            "mcp" if args == "debug" => {
                self.mcp_debug = !self.mcp_debug;
                out.push(Output::Notice(format!("MCP traffic is {}", if self.mcp_debug { "shown" } else { "hidden" })));
            }
            "telnet" => {
                self.telnet_debug = !self.telnet_debug;
                out.push(Output::Notice(format!("Telnet negotiation traffic is {}", if self.telnet_debug { "shown" } else { "hidden" })));
            }
            "mcp" => out.push(Output::Notice(if !self.world.mcp {
                "MCP is off for this world (mcp = false in its config)".into()
            } else if self.mcp.server_confirmed() {
                "MCP 2.1 is active".into()
            } else if self.mcp.is_active() {
                "The server started MCP and the client answered with its key, but the server hasn't replied. \
                 If it's a MOO built with OUT_OF_BAND_PREFIX, the answer went to #0:do_out_of_band_command. \
                 /mcp debug shows the traffic."
                    .into()
            } else {
                "MCP is on, but the server hasn't started it (no #$#mcp line yet)".into()
            })),
            "map" => self.map_command(args, out),
            "trace" => self.trace_command(args, out),
            "inbox" => self.inbox_command(args, out),
            "draft" => self.draft_command(args, out),
            "retry" => {
                out.push(Output::RetryConfig);
                out.push(Output::Notice(match self.save_map().and_then(|_| self.retry_store()) {
                    Ok(()) => "Map and script store saved".into(),
                    Err(e) => format!("Save failed: {e}. Use /retry."),
                }));
            }
            "puppet" | "puppets" if args.is_empty() => {
                let names: Vec<String> = self.puppets().map(|p| p.name.clone()).collect();
                out.push(Output::Notice(if names.is_empty() {
                    "This character has no puppets. Add them in the Connect dialog (edit the world).".into()
                } else {
                    format!("Puppets: {}. /puppet name opens one.", names.join(", "))
                }));
            }
            "puppet" => {
                let found = self.puppets().find(|p| p.name.eq_ignore_ascii_case(args)).map(|p| p.name.clone());
                match found {
                    Some(name) => self.open_puppet(&name, true, out),
                    None => out.push(Output::Notice(format!("There's no puppet called {args}"))),
                }
            }
            "speak" if !args.is_empty() => out.push(Output::Speak(args.to_string())),
            "speech" => match args {
                "on" | "off" => {
                    self.settings.speak_output = args == "on";
                    out.push(Output::SettingsChanged(self.settings.clone()));
                    out.push(Output::Notice(format!("Speaking incoming lines is {args}")));
                }
                "stop" => out.push(Output::SpeechStop),
                _ => out.push(Output::Notice("/speech on|off speaks every incoming line; /speech stop stops; /speak text says something.".into())),
            },
            "images" => {
                match args {
                    "on" | "off" => {
                        self.settings.inline_images = args == "on";
                        out.push(Output::SettingsChanged(self.settings.clone()));
                    }
                    _ => {}
                }
                out.push(Output::Notice(if self.settings.inline_images {
                    "Inline images are on: links to images show a thumbnail. Fetching an image tells its site your IP address. /images off turns them off.".into()
                } else {
                    "Inline images are off. /images on shows thumbnails under links to images.".into()
                }));
            }
            "edit" => {
                let language = if args.is_empty() { self.program_language() } else { args.to_lowercase() };
                out.push(Output::Edit(EditRequest {
                    reference: String::new(),
                    name: format!("Scratch ({language})"),
                    kind: "local".into(),
                    content: String::new(),
                    language: Some(language),
                }));
            }
            "webview" if !args.is_empty() => {
                // Accept BeipMU's form, /webview url="...", as well as a bare URL.
                let url = args.strip_prefix("url=").unwrap_or(args).trim_matches('"').to_string();
                if !crate::media::is_http_url(&url) {
                    out.push(Output::Notice("/webview: the address must start with http:// or https://".into()));
                    return;
                }
                out.push(Output::WebView(WebViewCommand::Open(WebViewOpen {
                    id: url.clone(),
                    url: Some(url),
                    source: None,
                    dock: Some("right".into()),
                    width: None,
                    height: None,
                    headers: Vec::new(),
                    from_server: false,
                })));
            }
            _ => out.push(Output::Notice(format!(
                "Unknown command /{name}. Type /help for client commands, or start the line with // to send a /."
            ))),
        }
    }

    /// Sets or removes a variable at the most specific scope. `quiet` skips the notice (for
    /// scripts).
    pub(super) fn set_variable(&mut self, name: &str, value: Option<&str>, quiet: bool, out: &mut Vec<Output>) {
        let Some(vars) = self.variables.first_mut() else { return };
        match value {
            Some(value) => {
                vars.insert(name.to_string(), value.to_string());
                if !quiet {
                    out.push(Output::Notice(format!("%{name}% = {value}")));
                }
            }
            None => {
                if vars.remove(name).is_none() {
                    if !quiet {
                        out.push(Output::Notice(format!("%{name}% isn't set here")));
                    }
                    return;
                }
                if !quiet {
                    out.push(Output::Notice(format!("%{name}% removed")));
                }
            }
        }
        out.push(Output::VariablesChanged { scope: self.scopes[0].clone(), variables: vars.clone() });
        let merged = self.merged_variables();
        if let Some(script) = self.script.as_mut() {
            script.set_variables(&merged);
        }
    }

    /// Handles a clicked link: `send:` sends a command, `prompt:` fills the input, anything
    /// else is opened by the UI (restricted to safe URL schemes).
    pub fn follow_link(&mut self, uri: &str) -> Vec<Output> {
        let mut out = Vec::new();
        if let Some(link) = uri.strip_prefix("familiar-review:") {
            if let Some((name, n)) = link.split_once('/') && n.parse::<u64>().is_ok() {
                match name {
                    "Trace" => self.trace_command(n, &mut out),
                    "Inbox" => self.inbox_command(&format!("show {n}"), &mut out),
                    _ => {}
                }
            }
        } else if let Some(command) = uri.strip_prefix("send:") {
            let decoded = familiar_config::paths::percent_decode(command).replace(['\r', '\n'], "");
            self.send_command(&decoded, &mut out);
        } else if let Some(text) = uri.strip_prefix("prompt:") {
            // One line only: a second one could hide a client command behind what's shown.
            let decoded = familiar_config::paths::percent_decode(text);
            let line = decoded.lines().next().unwrap_or("");
            // The server means text for the world: a leading "/" is doubled so that Enter sends
            // it rather than running a client command the link chose.
            let line = if line.starts_with('/') && !line.starts_with("//") { format!("/{line}") } else { line.to_string() };
            out.push(Output::SetInput(line));
        } else if crate::media::is_safe_open_uri(uri) {
            out.push(Output::OpenUri(uri.to_string()));
        } else {
            out.push(Output::Notice(format!("Refused to open unsafe link: {uri}")));
        }
        out
    }
}

/// `/agent`, for frontends that can run agents ([`Engine::set_agents_supported`]).
pub const AGENT_COMMAND: (&str, &str) = ("/agent [<name>|stop|list]", "run an LLM agent (claude, codex, agy, grok) beside the world, with the world's tools");

pub(super) fn help_text(agents: bool) -> String {
    let mut text = String::from("Client commands:");
    for (usage, description) in COMMANDS.iter().chain(agents.then_some(&AGENT_COMMAND)) {
        text.push_str(&format!("\n  {usage:<34} {description}"));
    }
    text.push_str("\n  //<text>                           send text that starts with a /");
    text
}
