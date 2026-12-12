//! Local, bounded copies for inspection. Reports use side panes so they never enter
//! the main transcript, restore log, web receive hooks or agent last_lines.
use super::*;
use familiar_config::Trigger;
use fancy_regex::Regex;
use std::collections::VecDeque;
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(1);
fn next() -> u64 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}
static INBOX: Mutex<VecDeque<Message>> = Mutex::new(VecDeque::new());
static TRACES: Mutex<BTreeMap<u64, Trace>> = Mutex::new(BTreeMap::new());

#[derive(Clone)]
struct Entry {
    id: u64,
    original: String,
    prompt: bool,
    detail: String,
}
#[derive(Clone, Default)]
struct Trace {
    title: String,
    entries: VecDeque<Entry>,
    rules: Vec<Trigger>,
}
struct Message {
    id: u64,
    source: u64,
    title: String,
    puppet: Option<String>,
    group: String,
    text: String,
    context: Vec<String>,
    following: Vec<String>,
    read: bool,
}

pub(super) struct Review {
    pub enabled: bool,
    id: u64,
    watches: BTreeMap<String, Regex>,
    previous: VecDeque<String>,
    following: VecDeque<u64>,
}
impl Default for Review {
    fn default() -> Self {
        Self {
            enabled: false,
            id: next(),
            watches: BTreeMap::new(),
            previous: VecDeque::new(),
            following: VecDeque::new(),
        }
    }
}
impl Drop for Review {
    fn drop(&mut self) {
        if self.enabled {
            TRACES.lock().unwrap().remove(&self.id);
        }
    }
}

pub(super) fn report(name: &str, body: &str, out: &mut Vec<Output>) {
    if !matches!(out.last(), Some(Output::Line { target: Target::Spawn(n), .. }) if n == name) {
        out.push(Output::ShowReport(name.into()));
    }
    let target = Target::Spawn(name.into());
    for text in body.lines() {
        let mut line = StyledLine::plain(text);
        let id = match name {
            "Trace" => text.split_whitespace().next(),
            "Inbox" => {
                text.strip_prefix("• ").or_else(|| text.strip_prefix("  ")).and_then(|s| s.split_whitespace().next())
            }
            _ => None,
        };
        if let Some(id) = id.and_then(|s| s.parse::<u64>().ok()) {
            line.restyle(0, text.len(), |style| {
                style.link = Some(format!("familiar-review:{name}/{id}").into());
                style.underline = true;
            });
        }
        out.push(Output::Line { target: target.clone(), line })
    }
}
fn split(s: &str) -> (&str, &str) {
    s.split_once(' ').unwrap_or((s, ""))
}
pub(super) fn safe(text: &str) -> bool {
    if text.len() > 4096 {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    !text.is_empty()
        && !crate::looks_like_login(text)
        && !text.starts_with("#$")
        && !["password", "passwd", "auth-key", "bearer "].iter().any(|key| lower.contains(key))
}
impl Engine {
    pub(super) fn reviewable(&self, text: &str) -> bool {
        !self.server_echo
            && self.origin().retain()
            && (self.bouncer.password.is_empty() || !text.contains(&self.bouncer.password))
            && !self.variables.iter().flatten().any(|(k, v)| {
                !v.is_empty()
                    && text.contains(v)
                    && ["pass", "secret", "token", "pwd", "auth", "apikey", "api_key"]
                        .iter()
                        .any(|s| k.to_ascii_lowercase().contains(s))
            })
            && safe(text)
            && !self.character.as_ref().is_some_and(|c| c.login.lines().any(|l| !l.is_empty() && text.contains(l)))
    }
    pub(super) fn capture_trace(&self, original: String, prompt: bool, detail: String) {
        if !self.review.enabled || !self.reviewable(&original) {
            return;
        }
        let mut traces = TRACES.lock().unwrap();
        let trace = traces.entry(self.review.id).or_default();
        if trace.entries.len() == 100 {
            trace.entries.pop_front();
        }
        let origin = if self.in_backlog {
            "historical"
        } else if prompt {
            "prompt"
        } else {
            "live"
        };
        trace.entries.push_back(Entry {
            id: next(),
            original,
            prompt,
            detail: format!("{origin} {}", detail.chars().take(4096).collect::<String>()),
        });
    }
    pub(super) fn trace_example(&self, id: u64) -> Option<String> {
        TRACES.lock().unwrap().get(&self.review.id)?.entries.iter().find(|e| e.id == id).map(|e| e.original.clone())
    }

    pub(super) fn sample_lines(&self) -> Vec<String> {
        TRACES
            .lock()
            .unwrap()
            .get(&self.review.id)
            .map(|t| t.entries.iter().map(|e| e.original.clone()).collect())
            .unwrap_or_default()
    }
    pub(super) fn update_trace_rules(&self) {
        if self.review.enabled {
            let mut traces = TRACES.lock().unwrap();
            let trace = traces.entry(self.review.id).or_default();
            trace.title = self.title();
            trace.rules = self.rules.triggers.iter().map(|t| t.trigger.clone()).collect();
        }
    }
    pub(super) fn trace_command(&mut self, args: &str, out: &mut Vec<Output>) {
        match args {
            "on" => {
                self.review.enabled = true;
                self.update_trace_rules();
                out.push(Output::Notice(
                    "Tracing up to 100 recent lines. /trace lists them, /trace off erases them.".into(),
                ));
            }
            "off" | "clear" => {
                self.review.enabled = args == "clear" && self.review.enabled;
                TRACES.lock().unwrap().remove(&self.review.id);
                self.update_trace_rules();
                report("Trace", "Trace erased", out);
            }
            _ => {
                let traces = TRACES.lock().unwrap();
                let Some(trace) = traces.get(&self.review.id) else {
                    out.push(Output::Notice("Enable with /trace on".into()));
                    return;
                };
                report("Trace", "Recent events · /trace ID for details", out);
                for e in &trace.entries {
                    if args.is_empty() {
                        report("Trace", &format!("{}  {}", e.id, e.original), out)
                    } else if args == e.id.to_string() {
                        report("Trace", &format!("{}  {}\n{}", e.id, e.original, e.detail), out)
                    }
                }
            }
        }
    }
    pub(super) fn catch_up(&mut self, text: &str, puppet: Option<&str>, default: Option<&str>) {
        if !self.reviewable(text) {
            return;
        }
        let group = self
            .review
            .watches
            .iter()
            .find_map(|(label, re)| {
                let caps = re.captures(text).ok()??;
                Some(caps.get(1).map_or_else(|| label.clone(), |m| format!("{label} · {}", m.as_str())))
            })
            .or_else(|| default.map(str::to_owned));
        if !self.review.following.is_empty() {
            let mut inbox = INBOX.lock().unwrap();
            self.review.following.retain(|&id| {
                let Some(m) = inbox.iter_mut().rev().find(|m| m.id == id) else { return false };
                m.following.push(text.to_string());
                m.following.len() < 2
            });
        }
        if let Some(group) = group {
            let mut inbox = INBOX.lock().unwrap();
            if inbox.len() == 500 {
                inbox.pop_front();
            }
            let id = next();
            self.review.following.push_back(id);
            inbox.push_back(Message {
                id,
                following: Vec::new(),
                source: self.review.id,
                title: self.title(),
                puppet: puppet.map(str::to_owned),
                group,
                text: text.into(),
                context: self.review.previous.iter().cloned().collect(),
                read: false,
            });
        }
        if self.review.previous.len() == 2 {
            self.review.previous.pop_front();
        }
        self.review.previous.push_back(text.into());
    }
    pub(super) fn load_watches(&mut self) -> Result<(), String> {
        let Some(root) = &self.workspace.root else { return Ok(()) };
        let file = root.join("inbox.rules");
        if !file.exists() {
            return Ok(());
        }
        let watches: BTreeMap<String, String> =
            serde_json::from_slice(&std::fs::read(file).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        for (k, v) in watches.into_iter().take(64) {
            self.review.watches.insert(k, Regex::new(&v).map_err(|e| e.to_string())?);
        }
        Ok(())
    }
    fn save_watches(&self, out: &mut Vec<Output>) {
        let Some(root) = &self.workspace.root else { return };
        let watches: BTreeMap<_, _> = self.review.watches.iter().map(|(key, r)| (key, r.as_str())).collect();
        let save = || -> std::io::Result<()> {
            familiar_config::paths::ensure_private_dir(root)?;
            let path = root.join("inbox.rules");
            let _lock = familiar_config::lock_for_update(&path)?;
            familiar_config::paths::write_atomic_private(&path, &serde_json::to_vec(&watches)?)
        };
        if let Err(e) = save() {
            out.push(Output::Notice(format!("Could not persist inbox watches: {e}")))
        }
    }
    pub(super) fn inbox_command(&mut self, args: &str, out: &mut Vec<Output>) {
        let (cmd, rest) = split(args);
        let (key, arg) = split(rest);
        match cmd {
            "watch" if !arg.is_empty() && (self.review.watches.len() < 64 || self.review.watches.contains_key(key)) => {
                match Regex::new(arg) {
                    Ok(r) => {
                        self.review.watches.insert(key.into(), r);
                        self.save_watches(out);
                        out.push(Output::Notice(format!("Watching {key} for {}", self.title())));
                    }
                    Err(e) => out.push(Output::Notice(e.to_string())),
                }
                return;
            }
            "watch" => {
                out.push(Output::Notice("Use /inbox watch NAME REGEX. A character can have up to 64 watches.".into()));
                return;
            }
            "unwatch" => {
                self.review.watches.remove(key);
                self.save_watches(out);
                out.push(Output::Notice(format!("Removed watch {key}")));
                return;
            }
            "watches" => {
                report("Inbox", "Watches · /inbox watch NAME REGEX · /inbox unwatch NAME", out);
                for (name, r) in &self.review.watches {
                    report("Inbox", &format!("{name}  {r}"), out)
                }
                return;
            }
            _ => {}
        }
        let mut inbox = INBOX.lock().unwrap();
        if matches!(cmd, "show" | "read" | "reply") {
            let Some(index) = inbox.iter().position(|m| m.id.to_string() == key) else {
                out.push(Output::Notice("Unknown or expired message".into()));
                return;
            };
            let m = &inbox[index];
            let who = format!("{}{}", m.title, m.puppet.as_ref().map(|p| format!(" as {p}")).unwrap_or_default());
            if cmd == "read" {
                let thread = (m.source, m.puppet.clone(), m.group.clone());
                for item in inbox.iter_mut() {
                    if item.source == thread.0 && item.puppet == thread.1 && item.group == thread.2 {
                        item.read = true
                    }
                }
                drop(inbox);
                self.inbox_command("", out);
                out.push(Output::Notice("Conversation marked read".into()));
            } else if cmd == "show" {
                report(
                    "Inbox",
                    &format!(
                        "{who} · {} · #{key}\n{}\n▶ {}\n{}\n/inbox reply {key} · /inbox read {key}",
                        m.group,
                        m.context.join("\n"),
                        m.text,
                        m.following.join("\n")
                    ),
                    out,
                )
            } else if self.review.id != m.source || self.title() != m.title {
                out.push(Output::Notice(format!("Reply from the original session for {who}.")));
            } else if arg.is_empty() {
                out.push(Output::Notice(format!("Replying as {who}. Enter the full game command.")));
                out.push(Output::SetInput(format!("/inbox reply {key} ")));
            } else {
                let puppet = m.puppet.clone();
                drop(inbox);
                if let Some(p) = puppet {
                    out.extend(self.puppet_submit(&p, arg))
                } else if !self.send_raw(arg) {
                    out.push(Output::Notice("Not connected".into()))
                } else {
                    out.push(Output::Sent(arg.into()))
                }
            }
            return;
        }
        report("Inbox", "Catch-up · /inbox show|read|reply ID · /inbox all · /inbox watch NAME REGEX", out);
        let mut groups = BTreeMap::new();
        for m in inbox.iter().filter(|m| !m.read || cmd == "all") {
            groups.entry((&m.title, &m.puppet, &m.group, m.source)).or_insert_with(Vec::new).push(m);
        }
        for ((title, puppet, group, _), items) in groups {
            report(
                "Inbox",
                &format!("{} · {group}", puppet.as_ref().map_or_else(|| title.clone(), |p| format!("{title} as {p}"))),
                out,
            );
            for m in items {
                report("Inbox", &format!("{} {} {}", if m.read { " " } else { "•" }, m.id, m.text), out)
            }
        }
    }
}

// Replay only pure declarative effects. No Engine, transport, file or script host.
fn simulate(rules: &[(Trigger, Regex)], e: &Entry) -> (bool, Vec<String>, String, Vec<String>) {
    let mut text = e.original.clone();
    let mut gag = false;
    let mut sends = Vec::new();
    let mut panes = Vec::new();
    for (t, r) in rules {
        if !t.enabled || t.prompt_only && !e.prompt {
            continue;
        }
        let Some(c) = r.captures(text.as_str()).ok().flatten() else { continue };
        gag |= t.gag;
        if !t.spawn.is_empty() {
            panes.push(t.spawn.clone())
        }
        if !t.send.is_empty() {
            let send = expand(&t.send, &Captures::from_regex(r, &c), |k| Some(format!("%{k}%")));
            sends.push(if safe(&send) { send } else { "[redacted]".into() });
        }
        if let Some(repl) = &t.replace {
            let mut replaced = String::new();
            let mut start = 0;
            for c in r.captures_iter(text.as_str()).flatten() {
                let Some(m) = c.get(0) else { continue };
                if m.start() == m.end() {
                    continue;
                }
                replaced.push_str(&text[start..m.start()]);
                replaced.push_str(&expand(repl, &Captures::from_regex(r, &c), |k| Some(format!("%{k}%"))));
                if replaced.len() > 64 * 1024 {
                    return (gag, sends, "[preview limit]".into(), panes);
                }
                start = m.end();
            }
            replaced.push_str(&text[start..]);
            text = replaced;
        }
        if t.stop {
            break;
        }
    }
    (gag, sends, text, panes)
}
pub(crate) fn recent(proposed: &Trigger) -> Result<String, String> {
    let traces = TRACES.lock().unwrap().clone();
    let mut report = Vec::new();
    for trace in traces.values() {
        let compile = |t: &Trigger| crate::rules::compile_pattern(&t.matcher).map(|r| (t.clone(), r));
        let current = trace.rules.iter().map(compile).collect::<Result<Vec<_>, _>>()?;
        let mut new = trace.rules.clone();
        let index = new.iter().position(|t| {
            if proposed.name.is_empty() { t.matcher == proposed.matcher } else { t.name == proposed.name }
        });
        if let Some(i) = index {
            new[i] = proposed.clone()
        } else {
            new.push(proposed.clone())
        }
        let new = new.iter().map(compile).collect::<Result<Vec<_>, _>>()?;
        let mut changes = 0;
        let mut matched = 0;
        for e in &trace.entries {
            let selected = &new[index.unwrap_or(new.len() - 1)];
            if (!selected.0.prompt_only || e.prompt) && selected.1.is_match(e.original.as_str()).unwrap_or(false) {
                matched += 1;
            }
            let old = simulate(&current, e);
            let after = simulate(&new, e);
            if old != after {
                changes += 1;
                if changes <= 10 {
                    report.push(format!(
                        "#{} {} · {} · would send {:?} · panes {:?}",
                        e.id,
                        e.original,
                        if !old.0 && after.0 {
                            "newly gagged"
                        } else if after.0 {
                            "hidden"
                        } else {
                            "visible"
                        },
                        after.1,
                        after.3
                    ));
                }
            }
        }
        report.push(format!(
            "{} · {matched} original matches · {changes}/{} changed ({})",
            trace.title,
            trace.entries.len(),
            if index.is_some() { "replace first matching name or pattern" } else { "append" }
        ));
    }
    Ok(if report.is_empty() { "Use /trace on in a session first".into() } else { report.join("\n") })
}
