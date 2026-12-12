//! Scripting and timers: the script host, `/delay`, and running what scripts ask for.

use super::*;

impl Engine {
    pub(super) fn script_context(&self) -> ScriptContext {
        let room = self.current_room.and_then(|id| self.map.room(id)).map(|r| crate::script::ScriptRoom {
            id: r.id,
            name: r.name.clone(),
            area: r.area.clone(),
            exits: r.exits.iter().map(|e| e.command.clone()).collect(),
            notes: r.notes.clone(),
            tags: r.tags.clone(),
            environment: r.environment.clone(),
            z: r.z,
        });
        ScriptContext {
            world: self.world.name.clone(),
            host: self.world.host.clone(),
            port: self.world.port,
            character: self.character.as_ref().map(|c| c.name.clone()),
            connected: self.is_connected(),
            mcp_active: self.is_mcp_active(),
            room,
        }
    }

    pub(super) fn sync_script_context(&mut self) {
        let context = self.script_context();
        if let Some(script) = self.script.as_mut() {
            script.set_context(&context);
        }
    }

    fn load_script_store(&mut self) {
        if !self.pending_store.is_empty() { return; }
        self.script_store.clear();
        if self.world.name.is_empty() {
            return;
        }
        let path = familiar_config::store_path(&self.world.name);
        const MAX_STORE_BYTES: u64 = 1024 * 1024;
        if let Ok(meta) = std::fs::metadata(&path)
            && meta.len() <= MAX_STORE_BYTES
            && let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(map) = serde_json::from_str::<BTreeMap<String, serde_json::Value>>(&text)
        {
            self.script_store = map;
        }
    }

    fn update_store(&mut self, change: Option<(String, Option<serde_json::Value>)>, out: &mut Vec<Output>) {
        let first = self.pending_store.is_empty();
        match change {
            Some((key, value)) => { self.pending_store.insert(key, value); }
            None => self.pending_store.extend(self.script_store.keys().map(|k| (k.clone(), None))),
        }
        apply_changes(&mut self.script_store, &self.pending_store);
        if first {
            match self.retry_store() {
                Ok(()) => return,
                Err(e) => out.push(Output::Notice(format!("Script store was not saved: {e}. Use /retry."))),
            }
        }
        self.push_script_store();
    }

    pub(super) fn push_script_store(&mut self) {
        if let Some(script) = self.script.as_mut()
            && let Ok(json) = serde_json::to_string(&self.script_store)
        {
            script.set_store(&json);
        }
    }

    pub fn retry_store(&mut self) -> Result<(), String> {
        if !self.pending_store.is_empty() {
            let path = (!self.world.name.is_empty()).then(|| familiar_config::store_path(&self.world.name));
            self.script_store = merge_store(path.as_deref(), &self.script_store, &self.pending_store).map_err(|e| e.to_string())?;
            self.pending_store.clear();
            self.publish_store();
            self.push_script_store();
        }
        Ok(())
    }

    /// Installs (or replaces) the script host. The caller loads the startup scripts after this.
    pub fn set_script_host(&mut self, mut host: Box<dyn ScriptHost>) -> Vec<Output> {
        self.load_script_store();
        self.loaded_scripts.clear();
        host.set_context(&self.script_context());
        host.set_variables(&self.merged_variables());
        let store_json = serde_json::to_string(&self.script_store).unwrap_or_else(|_| "{}".into());
        host.set_store(&store_json);
        self.script = Some(host);
        self.script_sends.clear();
        self.script_sends_off = false;
        let mut out = Vec::new();
        self.drain_script(&mut out);
        out
    }

    pub fn has_scripting(&self) -> bool {
        self.script.is_some()
    }

    /// Runs a script file in this session.
    pub fn load_script(&mut self, path: &std::path::Path) -> Vec<Output> {
        let mut out = Vec::new();
        let Some(script) = self.script.as_mut() else {
            out.push(Output::Notice("Scripting isn't available".into()));
            return out;
        };
        match script.load_file(path) {
            Ok(()) => {
                let p = path.to_path_buf();
                if !self.loaded_scripts.contains(&p) {
                    self.loaded_scripts.push(p);
                }
            }
            Err(e) => out.push(Output::Notice(format!("Script error in {}: {e}", path.display()))),
        }
        self.drain_script(&mut out);
        out
    }

    /// Runs timers that are due. The UI calls this at [`Engine::next_deadline`].
    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        if self.shared.as_ref().is_some_and(|s| s.next_sync <= now) { self.sync_world(&mut out); }
        self.agent_shown(&mut out);
        if let Some(script) = self.script.as_mut() {
            script.tick(now);
            self.drain_script(&mut out);
        }
        let mut due: Vec<(String, bool, bool)> = Vec::new();
        let connected = self.is_connected();
        self.delays.retain_mut(|d| {
            if d.due > now {
                return true;
            }
            // While disconnected, a repeating command for the world waits rather than filling
            // the window with "Not connected". Client commands (/reconnect, say) still run.
            if connected || (d.command.starts_with('/') && !d.command.starts_with("//")) {
                due.push((d.command.clone(), d.secret, d.from_trigger));
            }
            match d.every {
                Some(every) => {
                    d.due = now.checked_add(every).unwrap_or(now);
                    true
                }
                None => false,
            }
        });
        for (command, secret, from_trigger) in due {
            if secret {
                self.send_raw(&command);
            } else if from_trigger {
                // Trigger-scheduled delays cannot run arbitrary client commands (e.g. /script
                // injected via $1). Send as plain game text.
                out.extend(self.send_text(&command, false));
            } else {
                out.extend(self.submit_from(&command, false, Origin::Synthetic));
            }
        }
        self.pump_send_queue(now, &mut out);
        self.agent_timeouts(now, &mut out);
        if self.reconnect_at.is_some_and(|at| at <= now) {
            self.reconnect_at = None;
            if !self.is_connected() && !self.user_disconnected {
                out.push(Output::Reconnect);
            }
        }
        out
    }

    pub fn next_deadline(&mut self) -> Option<Instant> {
        let script = self.script.as_mut().and_then(|s| s.next_deadline());
        let delay = self.delays.iter().map(|d| d.due).min();
        script
            .into_iter()
            .chain(delay)
            .chain(self.shared.as_ref().map(|s| s.next_sync))
            .chain(self.send_queue_next)
            .chain(self.agent_deadline())
            .chain(self.reconnect_at)
            .min()
    }

    /// `/delay [id NAME] [every] TIME COMMAND`, `/delay list`, `/delay kill NAME`,
    /// `/delay killall`. TIME is like 5s, 1.5m, 2h, 500ms or 1m30s.
    pub(super) fn delay_command(&mut self, args: &str, out: &mut Vec<Output>) {
        self.delay_command_opts(args, false, false, out);
    }

    pub(super) fn delay_command_inner(&mut self, args: &str, secret: bool, out: &mut Vec<Output>) {
        self.delay_command_opts(args, secret, false, out);
    }

    pub(super) fn delay_command_from_trigger(&mut self, args: &str, out: &mut Vec<Output>) {
        self.delay_command_opts(args, false, true, out);
    }

    fn delay_command_opts(&mut self, args: &str, secret: bool, from_trigger: bool, out: &mut Vec<Output>) {
        let mut words = args.split_whitespace();
        match words.next().map(str::to_ascii_lowercase).as_deref() {
            None | Some("list") => {
                if self.delays.is_empty() {
                    out.push(Output::Notice("No delayed commands. Add one with /delay 5s command".into()));
                }
                let now = Instant::now();
                for d in &self.delays {
                    let left = d.due.saturating_duration_since(now).as_secs_f64();
                    let every = d.every.map(|e| format!(", every {}s", e.as_secs_f64())).unwrap_or_default();
                    let shown = if d.secret { "(hidden)" } else { d.command.as_str() };
                    out.push(Output::Notice(format!("[{}] in {left:.1}s{every}: {shown}", d.id)));
                }
                return;
            }
            Some("killall") => {
                self.delays.clear();
                out.push(Output::Notice("All delayed commands cancelled".into()));
                return;
            }
            Some("kill") => {
                let id = words.next().unwrap_or("");
                let before = self.delays.len();
                self.delays.retain(|d| !d.id.eq_ignore_ascii_case(id));
                let message = if self.delays.len() < before { format!("Cancelled {id}") } else { format!("No delayed command called {id}") };
                out.push(Output::Notice(message));
                return;
            }
            _ => {}
        }
        let mut rest = args.trim_start();
        let mut word = || {
            let (w, r) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            rest = r.trim_start();
            w.to_string()
        };
        let mut id = None;
        let mut every = false;
        let mut time = word();
        if time.eq_ignore_ascii_case("id") {
            id = Some(word());
            time = word();
        }
        if time.eq_ignore_ascii_case("every") {
            every = true;
            time = word();
        }
        // BeipMU quotes the command: /delay 3s "connect bob pw".
        let command = unquote_delay(rest.trim());
        let Some(wait) = parse_duration(&time) else {
            out.push(Output::Notice("Usage: /delay [id NAME] [every] TIME COMMAND, with TIME like 5s, 2m or 500ms. Also /delay list, /delay kill NAME, /delay killall".into()));
            return;
        };
        let Some(due) = Instant::now().checked_add(wait) else {
            out.push(Output::Notice("/delay time is too far in the future".into()));
            return;
        };
        if command.is_empty() {
            out.push(Output::Notice("/delay needs a command to run".into()));
            return;
        }
        // A repeating delay of less than 100 ms would flood the server.
        let every = every.then(|| wait.max(std::time::Duration::from_millis(100)));
        let id = id.unwrap_or_else(|| {
            let id = self.next_delay_id.to_string();
            self.next_delay_id += 1;
            id
        });
        self.delays.retain(|d| !d.id.eq_ignore_ascii_case(&id));
        self.delays.push(Delay { id, due, every, command, secret, from_trigger });
    }

    /// Applies what scripts asked for since the last hook.
    pub(super) fn drain_script(&mut self, out: &mut Vec<Output>) {
        let Some(actions) = self.script.as_mut().map(|s| s.take_actions()) else { return };
        if actions.is_empty() {
            return;
        }
        if self.script_depth >= MAX_SCRIPT_DEPTH {
            out.push(Output::Notice("Script actions are nested too deeply (a script loop?); some were skipped.".into()));
            return;
        }
        self.script_depth += 1;
        for action in actions {
            match action {
                ScriptAction::Send(text) => {
                    for line in text.lines() {
                        if self.note_script_send(out) && self.send_raw(line) {
                            out.push(Output::Sent(line.to_string()));
                            if self.settings.local_echo {
                                out.push(Output::Echo(line.to_string()));
                            }
                        }
                    }
                }
                ScriptAction::Input(text) => {
                    if self.note_script_send(out) {
                        out.extend(self.submit_from(&text, false, Origin::Synthetic));
                    }
                }
                ScriptAction::Notice(text) => out.push(Output::Notice(text)),
                ScriptAction::Display(text) => {
                    let mut line = AnsiParser::new().parse_line(&text);
                    line.linkify();
                    out.push(Output::Line { line, target: Target::Main });
                }
                ScriptAction::Spawn { window, text } => {
                    let mut line = AnsiParser::new().parse_line(&text);
                    line.linkify();
                    out.push(Output::Line { line, target: Target::Spawn(window) });
                }
                ScriptAction::Gmcp { package, data } => out.extend(self.send_gmcp(&package, data.as_deref())),
                ScriptAction::SetVariable { name, value } => self.set_variable(&name, value.as_deref(), true, out),
                ScriptAction::Speak(text) => out.push(Output::Speak(text)),
                ScriptAction::Receive(text) => {
                    for line in text.lines() {
                        self.incoming(line, None, out);
                    }
                }
                ScriptAction::SetInput(text) => out.push(Output::SetInput(text)),
                ScriptAction::PlaySound(path) => out.push(Output::PlaySound(path)),
                ScriptAction::Notify { title, body } => out.push(Output::Notify {
                    title: if title.is_empty() { self.title() } else { title },
                    body,
                }),
                ScriptAction::ClearOutput => out.push(Output::ClearOutput),
                ScriptAction::StatusText(text) => out.push(Output::StatusText(text)),
                ScriptAction::Log(text) => self.log(&text, out),
                ScriptAction::MapGo(target) => self.map_command(&format!("go {target}"), out),
                ScriptAction::MapHere(target) => self.map_command(&format!("here {target}"), out),
                ScriptAction::StoreSet { key, value } => self.update_store(Some((key, value)), out),
                ScriptAction::StoreClear => self.update_store(None, out),
                ScriptAction::Error(e) => out.push(Output::Notice(format!("Script error: {e}"))),
            }
        }
        // Applying actions can run more hooks, which can queue more actions; recurse while depth is incremented.
        self.drain_script(out);
        self.script_depth -= 1;
    }

    pub(super) fn script_event(&mut self, name: &str, out: &mut Vec<Output>) {
        let context = self.script_context();
        if let Some(script) = self.script.as_mut() {
            script.set_context(&context);
            script.on_event(name);
            self.drain_script(out);
        }
    }

    /// Scripts to run when scripting starts: the global startup.js, then the world's script.
    pub fn startup_scripts(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        let startup = familiar_config::startup_script_path();
        if startup.is_file() {
            paths.push(startup);
        }
        let script = self.world.script.trim();
        if !script.is_empty() {
            paths.push(familiar_config::paths::expand(script));
        }
        paths
    }

    pub(super) fn eval_script(&mut self, code: &str, out: &mut Vec<Output>) {
        let Some(script) = self.script.as_mut() else {
            out.push(Output::Notice("Scripting isn't available".into()));
            return;
        };
        let result = script.eval(code);
        self.drain_script(out);
        match result {
            Ok(Some(value)) => out.push(Output::Notice(value)),
            Ok(None) => {}
            Err(e) => out.push(Output::Notice(format!("Script error: {e}"))),
        }
    }
}

fn unquote_delay(command: &str) -> String {
    if let Some(inner) = command.strip_prefix('"').and_then(|c| c.strip_suffix('"')) {
        let mut escaped = false;
        let mut has_inner_quote = false;
        for c in inner.chars() {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                has_inner_quote = true;
                break;
            }
        }
        if !has_inner_quote {
            return inner.replace("\\\"", "\"");
        }
    }
    command.to_string()
}

/// Maximum accepted `/delay` duration (30 days) so `Instant::now() + wait` can't overflow.
const MAX_DELAY_SECS: f64 = 30.0 * 24.0 * 3600.0;

/// Parses "5", "5s", "1.5m", "2h", "500ms" or "1m30s".
pub(super) fn parse_duration(text: &str) -> Option<std::time::Duration> {
    let text = text.trim().to_ascii_lowercase();
    if text.is_empty() {
        return None;
    }
    if let Ok(seconds) = text.parse::<f64>() {
        return (seconds.is_finite() && (0.0..=MAX_DELAY_SECS).contains(&seconds))
            .then(|| std::time::Duration::try_from_secs_f64(seconds).ok())
            .flatten();
    }
    let mut total = 0.0;
    let mut rest = text.as_str();
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
        let value: f64 = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        let unit = rest.find(|c: char| c.is_ascii_digit() || c == '.').unwrap_or(rest.len());
        total += value
            * match &rest[..unit] {
                "ms" => 0.001,
                "s" | "sec" | "secs" | "" => 1.0,
                "m" | "min" | "mins" => 60.0,
                "h" | "hr" | "hrs" => 3600.0,
                _ => return None,
            };
        rest = &rest[unit..];
    }
    if !total.is_finite() || !(0.0..=MAX_DELAY_SECS).contains(&total) {
        return None;
    }
    std::time::Duration::try_from_secs_f64(total).ok()
}

type Store = BTreeMap<String, serde_json::Value>;

/// Mutate only the requested key under the file lock. Clear removes only
/// keys visible to this session, leaving concurrent additions intact.
type Changes = BTreeMap<String, Option<serde_json::Value>>;

fn apply_changes(store: &mut Store, changes: &Changes) {
    for (key, value) in changes {
        if let Some(v) = value { store.insert(key.clone(), v.clone()); } else { store.remove(key); }
    }
}

fn merge_store(path: Option<&std::path::Path>, local: &Store, changes: &Changes) -> std::io::Result<Store> {
    const LIMIT: usize = 1024 * 1024;
    if let Some(parent) = path.and_then(|p| p.parent()) {
        familiar_config::paths::ensure_private_dir(parent)?;
    }
    let _lock = path.map(familiar_config::lock_for_update).transpose()?;
    let mut store = if let Some(path) = path {
        match std::fs::metadata(path) {
            Ok(meta) if meta.len() > LIMIT as u64 => return Err(std::io::Error::other("file exceeds 1 MiB")),
            Ok(_) => serde_json::from_slice::<Store>(&std::fs::read(path)?)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Store::new(),
            Err(e) => return Err(e),
        }
    } else {
        local.clone()
    };
    apply_changes(&mut store, changes);
    if let Some(path) = path {
        let bytes = serde_json::to_vec_pretty(&store)?;
        if bytes.len() > LIMIT {
            return Err(std::io::Error::other("store exceeds 1 MiB"));
        }
        familiar_config::paths::write_atomic_private(path, &bytes)?;
    }
    Ok(store)
}

#[test]
fn independent_store_writers_keep_unrelated_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.json");
    let put = |key: &str| merge_store(Some(&path), &Store::new(), &Changes::from([(key.into(), Some(1.into()))])).unwrap();
    let first = put("a");
    assert_eq!(put("b").len(), 2);
    let saved = merge_store(Some(&path), &first, &first.keys().map(|k| (k.clone(), None)).collect()).unwrap();
    assert!(saved.contains_key("b") && !saved.contains_key("a"));
}
