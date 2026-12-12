//! What arrives from the server: session events, GMCP, and each line through triggers and highlights.

use super::*;

/// How long a movement command explains the next room the server reports.
const MOVE_TIMEOUT: Duration = Duration::from_secs(15);

impl Engine {
    pub fn handle_event(&mut self, event: SessionEvent) -> Vec<Output> {
        let mut out = Vec::new();
        match event {
            SessionEvent::Flushed => {
                if let Some(reference) = self.workspace.pending.pop_front() {
                    self.upload_state(&reference, "written", &mut out);
                    out.push(Output::Notice(format!("Upload {reference} written to transport")));
                }
            }
            SessionEvent::Connected { addr } => {
                self.reconnect_at = None;
                self.reconnect_attempts = 0;
                self.connected_at = Some(Instant::now());
                out.push(Output::Status(Status::Connected));
                out.push(Output::Notice(format!("Connected to {addr}")));
                let login = self.character.as_ref().map(|c| c.login.clone()).unwrap_or_default();
                // What the last connection's login left waiting would log in twice, or run
                // beside the copy of itself this login starts.
                self.delays.retain(|d| !d.secret);
                // Through a bouncer, the bouncer sends the login (and only when it connects to
                // the world, not when resuming); client commands it can't run still run here.
                let login = if self.via_bouncer { familiar_net::login_script(&login, scripting::parse_duration).1.join("\n") } else { login };
                for line in login.lines().filter(|l| !l.is_empty()) {
                    // Client commands work in logins (e.g. /delay 2s connect bob pw); "//"
                    // sends a line that starts with "/".
                    match line.strip_prefix('/') {
                        Some(rest) if !rest.starts_with('/') => {
                            let (cmd_name, cmd_args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                            if cmd_name.eq_ignore_ascii_case("delay") {
                                self.delay_command_inner(cmd_args.trim(), true, &mut out);
                            } else {
                                self.client_command(rest, &mut out);
                            }
                        }
                        _ => {
                            self.send_raw(line.strip_prefix('/').unwrap_or(line));
                        }
                    }
                }
                let cmd = self.world.reconnect_command.trim().to_string();
                let run_reconnect = !cmd.is_empty()
                    && match self.world.reconnect_command_mode {
                        familiar_config::ReconnectCommandMode::Always => true,
                        familiar_config::ReconnectCommandMode::Bouncer => self.bouncer_resumed,
                    };
                if run_reconnect {
                    out.extend(self.submit_from(&cmd, false, Origin::Synthetic));
                }
                self.start_autolog(&mut out);
                self.start_restore(&mut out);
                let on_connect: Vec<String> = self.puppets().filter(|p| p.open_on_connect).map(|p| p.name.clone()).collect();
                for name in on_connect {
                    self.open_puppet(&name, false, &mut out);
                }
                self.script_event("connect", &mut out);
            }
            SessionEvent::Line(text) => self.incoming(&text, None, &mut out),
            SessionEvent::Prompt(text) => self.incoming(&text, Some(true), &mut out),
            // MCP lines are never prompts; the whole line is handled when it arrives.
            SessionEvent::PartialLine(_) if self.in_backlog => {}
            SessionEvent::PartialLine(text) if self.world.mcp && familiar_ansi::AnsiParser::new().parse_line(&text).text.starts_with("#$") => {}
            SessionEvent::PartialLine(text) => {
                // Parse with a copy of the ANSI state: the full line will be parsed again later.
                let line = self.ansi.clone().parse_line(&text);
                out.push(Output::Prompt { line, terminated: false });
                out.push(Output::Activity { important: false });
            }
            SessionEvent::ServerEcho(on) => {
                self.server_echo = on;
                out.push(Output::PasswordMode(on));
            }
            SessionEvent::EncodingChanged(e) => {
                self.active_encoding = e;
                out.push(Output::Notice(format!("Server switched encoding to {}", e.name())));
            }
            SessionEvent::Notice(text) => out.push(Output::Notice(text)),
            SessionEvent::BouncerResumed => self.bouncer_resumed = true,
            SessionEvent::Backlog(on) => self.in_backlog = on,
            SessionEvent::Gmcp { package, data } => self.gmcp(package, data, &mut out),
            SessionEvent::Mssp(_) if self.in_backlog => {}
            SessionEvent::Mssp(vars) => {
                self.mssp = vars.clone();
                if self.telnet_debug {
                    let summary: Vec<String> = vars.iter().map(|(k, v)| format!("{k}={}", v.join(","))).collect();
                    out.push(Output::Notice(format!("Telnet MSSP: {}", summary.join("; "))));
                }
                if let Some(script) = self.script.as_mut() {
                    script.on_mssp(&vars);
                    self.drain_script(&mut out);
                }
            }
            SessionEvent::TelnetOption { option, local, enabled } => {
                if self.telnet_debug {
                    let who = if local { "client" } else { "server" };
                    let verb = if enabled { "WILL" } else { "WONT" };
                    let name = familiar_net::option_name(option)
                        .map_or_else(|| format!("opt {option}"), |n| format!("{n} ({option})"));
                    out.push(Output::Notice(format!("Telnet: {who} {verb} {name}")));
                }
            }
            SessionEvent::Subnegotiation { option, data } => {
                if self.telnet_debug {
                    let name = familiar_net::option_name(option)
                        .map_or_else(|| format!("opt {option}"), |n| format!("{n} ({option})"));
                    out.push(Output::Notice(format!("Telnet SB {name}: {} bytes", data.len())));
                }
                if !self.in_backlog
                    && let Some(script) = self.script.as_mut()
                {
                    script.on_subnegotiation(option, &data);
                    self.drain_script(&mut out);
                }
            }
            SessionEvent::Compression(on) => {
                self.compression_active = on;
                if self.telnet_debug {
                    out.push(Output::Notice(format!("Telnet: MCCP2 compression {}", if on { "started" } else { "ended" })));
                }
            }
            SessionEvent::Disconnected { error } => {
                let mccp_failed = error.as_deref().is_some_and(|e| e.contains("MCCP decompression failed"));
                if mccp_failed {
                    self.skip_mccp_once = true;
                }
                let reason = match &error {
                    Some(e) => format!("Disconnected: {e}"),
                    None => "Disconnected".to_string(),
                };
                out.push(Output::Notice(format!("{reason}. {}", self.reconnect_hint())));
                if mccp_failed {
                    out.push(Output::Notice("The next reconnect will connect without MCCP compression.".into()));
                }
                self.log(&format!("--- {reason} ---"), &mut out);
                out.push(Output::Status(Status::Disconnected(error.clone())));
                if self.server_echo {
                    self.server_echo = false;
                    out.push(Output::PasswordMode(false));
                }
                self.handle = None;
                let was_mcp = self.mcp_was_active;
                while let Some(reference) = self.workspace.pending.pop_front() {
                    self.upload_state(&reference, "interrupted", &mut out);
                    out.push(Output::Notice(format!("Upload {reference} interrupted. Check /draft")));
                }
                self.reset_connection_state();
                if was_mcp {
                    out.push(Output::McpActive(false));
                }
                // Commands waiting to be sent have nowhere to go, and shouldn't reach the next
                // connection instead. Repeating ones the user set wait for it (see `tick`).
                self.delays.retain(|d| d.every.is_some() && !d.secret);
                self.agent_disconnected(&mut out);
                if let Err(e) = self.save_map() {
                    out.push(Output::Notice(format!("Couldn't save the map: {e}")));
                }
                let auto = self.world.auto_reconnect.unwrap_or(self.settings.auto_reconnect);
                const MAX_RECONNECT_ATTEMPTS: u32 = 8;
                if auto && !self.user_disconnected && error.is_some() && self.reconnect_attempts < MAX_RECONNECT_ATTEMPTS {
                    let base_secs = (2u64 << self.reconnect_attempts.min(5)).min(60);
                    // Small jitter (0..25% of base) so simultaneous tabs don't hammer the server together.
                    let jitter_ms = (std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .subsec_millis() as u64)
                        % (base_secs * 250).max(1);
                    let delay = Duration::from_secs(base_secs) + Duration::from_millis(jitter_ms);
                    self.reconnect_attempts += 1;
                    self.reconnect_at = Some(Instant::now() + delay);
                    out.push(Output::Notice(format!(
                        "Reconnecting in {}s (attempt {}/{MAX_RECONNECT_ATTEMPTS})...",
                        delay.as_secs().max(1),
                        self.reconnect_attempts
                    )));
                }
                self.script_event("disconnect", &mut out);
            }
        }
        self.hear(&out);
        out
    }

    pub(super) fn gmcp(&mut self, package: String, data: String, out: &mut Vec<Output>) {
        if self.gmcp_debug {
            out.push(Output::Notice(format!("GMCP ← {package} {data}")));
        }
        // Historical bouncer backlog must not trigger live media, web views, map moves or scripts.
        if self.in_backlog {
            return;
        }
        let lower = package.to_ascii_lowercase();
        match lower.as_str() {
            "beip.stats" => match self.stats.apply(&data) {
                Ok(panes) => {
                    for pane in panes {
                        let data = self.stats.pane(&pane).cloned();
                        out.push(Output::Stats { pane, data });
                    }
                }
                Err(e) => out.push(Output::Notice(e)),
            },
            "beip.line.image-url" => {
                let url: Option<String> = serde_json::from_str::<String>(&data).ok().filter(|u| crate::media::is_http_url(u));
                self.next_avatar = url.map(|url| Avatar { url: Some(url), ..Avatar::default() });
            }
            "beip.line.id" => {
                if let Ok(id) = serde_json::from_str::<String>(&data) {
                    let known = self.avatars.get(&id).cloned();
                    if known.is_none() && self.avatars_requested.len() < 2048 && self.avatars_requested.insert(id.clone()) {
                        let request = serde_json::to_string(&id).unwrap_or_default();
                        if let Some(handle) = &self.handle {
                            handle.send_gmcp("beip.id.request", Some(request));
                        }
                    }
                    self.next_avatar = Some(known.unwrap_or(Avatar { id: Some(id), ..Avatar::default() }));
                }
            }
            "beip.ids" => {
                if let Ok(serde_json::Value::Object(ids)) = serde_json::from_str::<serde_json::Value>(&data) {
                    for (id, fields) in ids {
                        if !self.avatars.contains_key(&id) && self.avatars.len() >= 2048 {
                            continue;
                        }
                        let avatar = self.avatars.entry(id.clone()).or_insert_with(|| Avatar { id: Some(id.clone()), ..Avatar::default() });
                        let s = |k: &str| fields.get(k).and_then(|v| v.as_str()).map(str::to_string);
                        // Only the fields sent change; URLs must be http:// or https://.
                        if let Some(url) = s("url").filter(|u| crate::media::is_http_url(u)) {
                            avatar.url = Some(url);
                        }
                        if let Some(text) = s("hover-text") {
                            avatar.hover = Some(text);
                        }
                        if let Some(url) = s("click-url").filter(|u| crate::media::is_safe_open_uri(u)) {
                            avatar.click_url = Some(url);
                        }
                        out.push(Output::AvatarUpdated(avatar.clone()));
                    }
                }
            }
            "beip.tilemap.info" | "beip.tilemap.data" => {
                let result = if lower.ends_with("info") { self.tilemaps.info(&data) } else { self.tilemaps.data(&data) };
                match result {
                    Ok(names) => {
                        for name in names {
                            if let Some(map) = self.tilemaps.get(&name) {
                                out.push(Output::Tilemap { name, map: map.clone() });
                            }
                        }
                    }
                    Err(e) => out.push(Output::Notice(e)),
                }
            }
            "room.info" => match RoomInfo::parse(&data) {
                Some(info) => {
                    self.room_info_seen = true;
                    let last = self.recent_move();
                    self.last_move = None;
                    let previous = self.current_room;
                    let (room, changed) = self.map.observe_room(&info, previous, last.as_deref());
                    if changed {
                        // Whole-map undo snapshots predate the new server observations.
                        self.map_undo.clear();
                        self.map_redo.clear();
                    }
                    if let Some(room) = room {
                        self.travel.confirmed = Some(room);
                        self.current_room = Some(room);
                    }
                    self.sync_script_context();
                    out.push(Output::MapChanged);
                    self.advance_walk_queue(previous, out);
                }
                None => out.push(Output::Notice("Room.Info: couldn't read it".into())),
            },
            "room.wrongdir" => {
                self.last_move = None;
                if self.waiting_for_room.is_some() {
                    self.clear_send_queue();
                    out.push(Output::Notice("Walk stopped (wrong direction)".into()));
                }
            }
            "webview.open" => match parse_webview_open(&data) {
                Ok(open) => out.push(Output::WebView(WebViewCommand::Open(open))),
                Err(e) => out.push(Output::Notice(e)),
            },
            "webview.close" => {
                let id = serde_json::from_str::<serde_json::Value>(&data)
                    .ok()
                    .and_then(|v| v.get("id").and_then(|i| i.as_str()).map(str::to_string));
                if let Some(id) = id {
                    out.push(Output::WebView(WebViewCommand::Close { id }));
                }
            }
            _ => {
                if let Some(message) = lower.strip_prefix("client.media.") {
                    match self.media.handle(message, &data) {
                        Ok(commands) => out.extend(commands.into_iter().map(Output::Media)),
                        Err(e) => out.push(Output::Notice(e)),
                    }
                }
            }
        }
        if let Some(script) = self.script.as_mut() {
            script.on_gmcp(&package, &data);
            self.drain_script(out);
        }
        out.push(Output::Gmcp { package, data });
    }

    /// Handles text as if the server had sent it, e.g. from a web view.
    pub fn inject_line(&mut self, text: &str) -> Vec<Output> {
        let mut out = Vec::new();
        // A page can't speak MCP for the server (open editors, answer an agent's tool calls).
        self.injecting = true;
        self.incoming(text, None, &mut out);
        self.injecting = false;
        out
    }

    /// The movement command just sent, unless it's old: one the server never answered (a walk
    /// into a wall) mustn't be taken for how the player got to a room much later.
    fn recent_move(&self) -> Option<String> {
        self.last_move.as_ref().filter(|(_, at)| at.elapsed() <= MOVE_TIMEOUT).map(|(command, _)| command.clone())
    }

    /// Looks for "Line 3:  syntax error" (MOO) or "Error in line 3: ..." (FuzzBall MUF) soon
    /// after an upload.
    pub(super) fn check_compile_error(&mut self, text: &str, out: &mut Vec<Output>) {
        let Some((reference, until)) = &self.compile_watch else { return };
        if Instant::now() > *until {
            self.compile_watch = None;
            return;
        }
        // Cores that colour every line would otherwise hide "Line 3:" behind escape codes.
        let plain;
        let text = if text.contains('\x1b') {
            plain = familiar_ansi::AnsiParser::new().parse_line(text).text;
            plain.as_str()
        } else {
            text
        };
        let rest = text
            .trim_start()
            .strip_prefix("Line ")
            .or_else(|| text.trim_start().strip_prefix("Error in line "));
        let Some(rest) = rest else { return };
        let Some((number, message)) = rest.split_once(':') else { return };
        if let Ok(line) = number.trim().parse::<u32>()
            && line > 0
        {
            if self.workspace.ambiguous {
                out.push(Output::Notice(format!("Unassigned compiler message after multiple uploads: {text}")));
                return;
            }
            self.upload_state(reference, "rejected", out);
            out.push(Output::CompileError { reference: reference.clone(), line, message: message.trim().to_string() });
        }
    }

    /// Handles a line (prompt = None) or prompt (prompt = Some(terminated)) from the server.
    pub(super) fn incoming(&mut self, text: &str, prompt: Option<bool>, out: &mut Vec<Output>) {
        let origin = self.origin();
        let begin = out.len();
        let quoted;
        // Some cores' :tell wraps every line in colour codes, which would hide the #$# that
        // marks an MCP line; look past them.
        // Such cores often add a space before the reset code too, so trailing spaces go as well.
        let uncoloured;
        let mcp_on = self.world.mcp && origin != Origin::Synthetic;
        let mcp_text = if mcp_on && text.contains('\x1b') {
            uncoloured = familiar_ansi::AnsiParser::new().parse_line(text).text;
            // Don't trim trailing spaces from #$* continuation lines: they may be intentional.
            if uncoloured.starts_with("#$*") {
                uncoloured.as_str()
            } else if uncoloured.starts_with("#$") {
                uncoloured.trim_end()
            } else {
                text
            }
        } else {
            text
        };
        if !origin.interactive() && mcp_on && mcp_text.starts_with("#$") {
            return;
        }
        if mcp_on && self.mcp_debug && mcp_text.starts_with("#$") {
            // The raw line, with escape characters made visible.
            out.push(Output::Notice(format!("MCP ← {}", text.replace('\x1b', "␛"))));
        }
        let text = if mcp_on && origin.protocol() {
            let mut events = Vec::new();
            let (disposition, sends) = self.mcp.on_line(mcp_text, &mut events);
            for line in sends {
                if self.mcp_debug {
                    out.push(Output::Notice(format!("MCP → {line}")));
                }
                self.send_raw(&line);
            }
            for event in events {
                let output = match event {
                    McpEvent::AgentTools(tools) => {
                        self.agent_tools = tools.clone();
                        Output::AgentTools(tools)
                    }
                    McpEvent::AgentResult { id, ok, content } => {
                        self.agent_result(id, ok, content, out);
                        continue;
                    }
                    McpEvent::Status(text) => Output::StatusText(text),
                    McpEvent::Edit { reference, name, kind, content } => {
                        let language = (kind == "moo-code").then(|| self.program_language());
                        Output::Edit(self.recover(EditRequest { reference, name, kind, content, language }, out))
                    }
                    McpEvent::Notice(text) => Output::Notice(text),
                };
                out.push(output);
            }
            let now_active = self.is_mcp_active();
            if now_active != self.mcp_was_active {
                self.mcp_was_active = now_active;
                out.push(Output::McpActive(now_active));
                self.sync_script_context();
            }
            match disposition {
                Disposition::Hide => return,
                Disposition::Quoted(text) => {
                    quoted = text;
                    quoted.as_str()
                }
                // Not MCP after all: as it came, with its colours.
                Disposition::Display => text,
            }
        } else {
            text
        };
        if origin.interactive() {
            out.push(Output::Received(text.to_string()));
            if origin.protocol() { self.check_compile_error(text, out); }
            if let Some(script) = self.script.as_mut() {
                script.on_receive(text);
                self.drain_script(out);
            }
        }
        let mut line = self.ansi.parse_line(text);
        line.linkify();
        let mut plain = line.text.clone();
        if origin.protocol()
            && self.map_tracking
            && !self.travel.enabled
            && !self.room_info_seen
            && let Some(current) = self.current_room
            && let Some(next) = self.map.track(current, &plain, self.recent_move().as_deref())
        {
            self.current_room = Some(next);
            self.last_move = None;
            self.sync_script_context();
            out.push(Output::MapChanged);
        }

        if origin.interactive() && !self.room_info_seen && self.travel.enabled && self.reviewable(&plain) {
            self.recognize(&plain, out);
        }

        // A puppet's line goes to its tab (and its own rules, not the main window's triggers).
        if prompt.is_none()
            && let Some((i, start, end)) = self.match_puppet(&plain)
        {
            let puppet = self.puppets[i].0.clone();
            let open = self.open_puppets.contains(&puppet.name);
            if open || puppet.auto_open {
                self.next_avatar.take();
                if !open {
                    self.open_puppet(&puppet.name, false, out);
                }
                if puppet.hide_prefix {
                    line.remove_range(start, end);
                }
                self.catch_up(&plain, Some(&puppet.name), None);
                if self.review.enabled { self.capture_trace(plain.clone(), false, format!("Puppet {}", puppet.name)); }
                self.log(&plain, out);
                out.push(Output::PuppetLine { name: puppet.name, line });
                return;
            }
        }

        let mut original = (self.review.enabled && self.reviewable(&plain)).then(|| plain.clone());
        let mut detail = String::new();
        let mut gag = false;
        let mut gag_log = false;
        let mut important = false;
        let mut spawns: Vec<String> = Vec::new();
        let mut sends: Vec<String> = Vec::new();
        let mut client_sends: Vec<String> = Vec::new();
        let mut var_sets: Vec<(String, String)> = Vec::new();
        let mut calls: Vec<(String, Vec<String>)> = Vec::new();
        let mut speech: Vec<String> = Vec::new();

        let now = Instant::now();
        if self.triggers_enabled {
            for i in 0..self.rules.triggers.len() {
                let t = &self.rules.triggers[i];
                if t.spent {
                    continue;
                }
                if t.trigger.prompt_only && prompt.is_none() {
                    continue;
                }
                if !t.trigger.group.trim().is_empty()
                    && self.disabled_groups.contains(&t.trigger.group.trim().to_ascii_lowercase())
                {
                    continue;
                }
                if t.trigger.cooldown_ms > 0
                    && t.last_fired.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(t.trigger.cooldown_ms))
                {
                    continue;
                }
                // A suspended trigger only stops sending: it still gags, highlights and the rest.
                let suspended = t.suspended;
                let all = t.trigger.replace.is_some() || t.trigger.highlight.as_ref().is_some_and(|h| !h.whole_line);
                let matches: Vec<_> = t.regex.captures_iter(plain.as_str()).take(if all { usize::MAX } else { 1 }).flatten().collect();
                let Some(caps) = matches.first() else { continue };
                let trigger = &t.trigger;
                if original.is_some() && detail.len() < 4096 {
                    let scope = self.scopes[t.layer].label();
                    let groups = Captures::from_regex(&t.regex, caps).numbered;
                    detail.push_str(&format!("\n{scope} · {} · captures {groups:?} · highlight {} · gag {} · stop {} · suspended {suspended} · hook {}",
                        t.label(), trigger.highlight.is_some(), trigger.gag, trigger.stop, trigger.script));
                }
                if let Some(h) = &trigger.highlight {
                    if h.whole_line {
                        line.restyle(0, plain.len(), |s| apply_highlight(s, h));
                    } else if h.groups && t.regex.captures_len() > 1 {
                        for c in &matches {
                            for m in (1..c.len()).filter_map(|g| c.get(g)) {
                                line.restyle(m.start(), m.end(), |s| apply_highlight(s, h));
                            }
                        }
                    } else {
                        for c in &matches {
                            if let Some(m) = c.get(0) {
                                line.restyle(m.start(), m.end(), |s| apply_highlight(s, h));
                            }
                        }
                    }
                }
                gag |= trigger.gag;
                gag_log |= trigger.gag_log;
                important |= trigger.important;
                if !trigger.spawn.is_empty() && !spawns.contains(&trigger.spawn) {
                    spawns.push(trigger.spawn.clone());
                }
                if origin.interactive() {
                    if !trigger.sound.is_empty() {
                        out.push(Output::PlaySound(trigger.sound.clone()));
                    }
                    if trigger.notify {
                        out.push(Output::Notify { title: self.title(), body: plain.clone() });
                    }
                }
                let stop = trigger.stop;
                let one_shot = trigger.one_shot;
                if origin.interactive() && !trigger.set_var.is_empty() {
                    let c = Captures::from_regex(&t.regex, caps);
                    for (k, tmpl) in &trigger.set_var {
                        let val = expand(tmpl, &c, |name| self.variable(name)).replace(['\r', '\n'], "");
                        var_sets.push((k.clone(), val));
                    }
                }
                if origin.interactive() && !trigger.speak.is_empty() {
                    let caps = Captures::from_regex(&t.regex, caps);
                    speech.push(expand(&trigger.speak, &caps, |name| self.variable(name)));
                }
                if origin.interactive() && !trigger.script.is_empty() {
                    let mut args = vec![plain.clone()];
                    if trigger.script.starts_with("beipmu:") {
                        // BeipMU passes match ranges (in UTF-16 units, as JavaScript counts).
                        let utf16 = |byte: usize| plain[..byte].encode_utf16().count().to_string();
                        for g in 0..caps.len() {
                            match caps.get(g) {
                                Some(m) => args.extend([utf16(m.start()), utf16(m.end())]),
                                None => args.extend(["-1".to_string(), "-1".to_string()]),
                            }
                        }
                    } else {
                        args.extend((1..caps.len()).map(|i| caps.get(i).map_or(String::new(), |m| m.as_str().to_string())));
                    }
                    calls.push((trigger.script.clone(), args));
                }
                let mut edits: Vec<(usize, usize, String)> = Vec::new();
                if let Some(replacement) = &trigger.replace {
                    edits = matches
                        .iter()
                        .filter_map(|c| {
                            let m = c.get(0).filter(|m| m.start() < m.end())?;
                            Some((m.start(), m.end(), expand(replacement, &Captures::from_regex(&t.regex, c), |name| self.variable(name))))
                        })
                        .collect();
                }
                if origin.interactive() && !trigger.send.is_empty() {
                    let c = Captures::from_regex(&t.regex, caps);
                    let template = trigger.send.clone();
                    if !suspended && self.note_trigger_send(i, out) {
                        for tmpl_line in template.lines() {
                            // Inspect the unexpanded template so untrusted captures can never inject
                            // client commands (e.g. /script). Only a safe allowlist runs locally.
                            if let Some(cmd_tmpl) = safe_trigger_client_command(tmpl_line) {
                                let expanded = expand(cmd_tmpl, &c, |name| self.variable(name)).replace(['\r', '\n'], "");
                                client_sends.push(expanded);
                            } else {
                                let expanded = expand(tmpl_line, &c, |name| self.variable(name));
                                sends.extend(expanded.lines().map(str::to_string));
                            }
                        }
                    }
                }
                let t_mut = &mut self.rules.triggers[i];
                t_mut.matches += 1;
                if origin.interactive() {
                    t_mut.last_fired = Some(now);
                    if one_shot {
                        t_mut.spent = true;
                    }
                }
                if !edits.is_empty() {
                    for (start, end, text) in edits.into_iter().rev() {
                        line.replace_range(start, end, &text);
                    }
                    if original.is_some() && !self.reviewable(&line.text) { original = None; }
                    if original.is_some() && detail.len() < 4096 { detail.push_str(&format!(" → {}", line.text)); }
                    // Later triggers see the changed line.
                    plain = line.text.clone();
                }
                if stop {
                    break;
                }
            }
        }
        for (name, val) in var_sets {
            self.set_variable(&name, Some(&val), true, out);
        }

        if origin.interactive()
            && let Some(script) = self.script.as_mut()
        {
            for (function, args) in &calls {
                script.call(function, args);
            }
            let effect = script.on_line(&plain);
            if original.is_some() {
                detail.push_str(&format!("\nScript · gag {} · rewrite {} · restyled {}", effect.gag, effect.rewrite.is_some(),
                    effect.fg.is_some() || effect.bg.is_some() || effect.bold || effect.italic || effect.underline));
            }
            if effect.gag {
                gag = true;
            }
            if let Some(rewrite) = effect.rewrite {
                line = AnsiParser::new().parse_line(&rewrite);
                line.linkify();
                plain = line.text.clone();
            }
            if effect.fg.is_some() || effect.bg.is_some() || effect.bold || effect.italic || effect.underline {
                let h = Highlight {
                    fg: effect.fg,
                    bg: effect.bg,
                    bold: effect.bold,
                    italic: effect.italic,
                    underline: effect.underline,
                    whole_line: true,
                    groups: false,
                };
                let len = line.text.len();
                line.restyle(0, len, |s| apply_highlight(s, &h));
            }
        }
        if !gag_log {
            self.log(&plain, out);
        }
        if origin.interactive() && line.bell {
            out.push(Output::Bell);
        }
        let avatar = self.next_avatar.take();
        if !gag {
            self.record_restore(text, out);
            match prompt {
                Some(terminated) => out.push(Output::Prompt { line: line.clone(), terminated }),
                None => {
                    if let Some(avatar) = avatar {
                        out.push(Output::LineAvatar(avatar));
                    }
                    out.push(Output::Line { line: line.clone(), target: Target::Main });
                    if origin.interactive() && self.settings.speak_output && speech.is_empty() {
                        speech.push(plain.clone());
                    }
                    if self.settings.inline_images {
                        for url in image_links(&plain).into_iter().take(3) {
                            out.push(Output::InlineImage { url });
                        }
                    }
                }
            }
        }
        if !gag_log && (!gag || !spawns.is_empty()) && prompt.is_none() {
            let group = spawns.first().map(String::as_str).or(important.then_some("Important"));
            self.catch_up(&plain, None, group);
        }
        if original.is_some() {
            detail.push_str(&format!("\nFinal · {plain}\nMain {} · panes {spawns:?} · important {important}", !gag));
        }
        let shown_elsewhere = !spawns.is_empty();
        for name in spawns {
            out.push(Output::Line { line: line.clone(), target: Target::Spawn(name) });
        }
        out.extend(speech.into_iter().map(Output::Speak));
        // A line nobody sees isn't activity, and historical backlog isn't new activity.
        if origin.interactive() && (!gag || important || shown_elsewhere) {
            out.push(Output::Activity { important });
        }
        self.drain_script(out);
        for cmd in client_sends {
            let (name, args) = cmd.split_once(char::is_whitespace).unwrap_or((cmd.as_str(), ""));
            if name.eq_ignore_ascii_case("delay") {
                self.delay_command_from_trigger(args.trim(), out);
            } else {
                self.client_command(&cmd, out);
            }
        }
        for command in sends {
            if self.send_raw(&command) {
                out.push(Output::Sent(command.clone()));
                if self.settings.local_echo {
                    out.push(Output::Echo(command));
                }
            }
        }
        if let Some(original) = original && !gag_log && self.reviewable(&plain) {
            let mut sound = false;
            for effect in &out[begin..] {
                match effect {
                    Output::PlaySound(_) | Output::Bell => sound = true,
                    Output::Sent(s) if detail.len() < 4096 => detail.push_str(&format!("\nSent {}", if self.reviewable(s) { s } else { "[redacted]" })),
                    _ => {}
                }
            }
            detail.push_str(&format!(" · sound {sound}"));
            self.capture_trace(original, prompt.is_some(), detail);
        }
    }
}

/// If a trigger's *unexpanded* send line invokes a safe client command, returns the command
/// without its leading `/`. Checking before expansion guarantees server text captured in `$1`
/// can never inject `/script`, `/webview`, `/agent`, or other privileged commands.
fn safe_trigger_client_command(template_line: &str) -> Option<&str> {
    let rest = template_line.strip_prefix('/')?;
    if rest.starts_with('/') {
        return None;
    }
    let name = rest.split_whitespace().next()?.to_ascii_lowercase();
    matches!(name.as_str(), "set" | "unset" | "echo" | "delay" | "speech" | "speak" | "stop" | "triggers" | "trigger" | "aliases" | "alias")
        .then_some(rest)
}

/// Links in `text` that point at images, by file extension.
pub(super) fn image_links(text: &str) -> Vec<String> {
    familiar_ansi::find_urls(text)
        .into_iter()
        .map(|(a, b)| text[a..b].to_string())
        .filter(|url| {
            let path = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
            [".png", ".jpg", ".jpeg", ".gif", ".webp"].iter().any(|ext| path.ends_with(ext))
        })
        .collect()
}

pub(super) fn parse_webview_open(json: &str) -> Result<WebViewOpen, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("webview.open: {e}"))?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    let n = |k: &str| v.get(k).and_then(|x| x.as_i64()).map(|x| x.clamp(50, 10_000) as i32);
    let url = s("url");
    if let Some(ref u) = url
        && !crate::media::is_http_url(u)
    {
        return Err("webview.open: url must be http:// or https://".into());
    }
    let source = s("source");
    if url.is_none() && source.is_none() {
        return Err("webview.open: needs a url or source".into());
    }
    let headers = v
        .get("http-request-headers")
        .and_then(|h| h.as_object())
        .map(|h| {
            h.iter()
                .map(|(k, v)| {
                    let clean = |s: &str| s.replace(['\r', '\n'], "");
                    let val = v.as_str().map_or_else(|| v.to_string(), str::to_string);
                    (clean(k), clean(&val))
                })
                .filter(|(k, _)| !k.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Ok(WebViewOpen {
        id: s("id").or_else(|| url.clone()).unwrap_or_else(|| "Web View".into()),
        url,
        source,
        dock: s("dock"),
        width: n("width"),
        height: n("height"),
        headers,
        from_server: true,
    })
}

pub(super) fn parse_hex(color: &str) -> Option<Color> {
    let hex = color.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(hex, 16).ok()?;
    Some(Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

pub(super) fn apply_highlight(style: &mut familiar_ansi::Style, h: &Highlight) {
    if let Some(fg) = h.fg.as_deref().and_then(parse_hex) {
        style.fg = fg;
    }
    if let Some(bg) = h.bg.as_deref().and_then(parse_hex) {
        style.bg = bg;
    }
    style.bold |= h.bold;
    style.italic |= h.italic;
    style.underline |= h.underline;
}
