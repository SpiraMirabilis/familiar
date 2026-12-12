use super::*;
use fancy_regex::Regex;
#[derive(Default)]
pub(super) struct Travel {
    pub confirmed: Option<RoomId>,
    pub goal: Option<RoomId>,
    pub enabled: bool,
    patterns: BTreeMap<String, Regex>,
    pub candidates: Vec<RoomId>,
    pub estimated_step: Option<Instant>,
}
impl Engine {
    pub(super) fn position(&self) -> String {
        let last = self.travel.confirmed.map_or("none".into(), |id| format!("#{id}"));
        match self.current_room {
            Some(id) if self.travel.confirmed == Some(id) => format!("Confirmed #{id}"),
            Some(id) => format!("Estimated #{id} · last confirmed {last}"),
            None => format!("Unknown position · last confirmed {last}"),
        }
    }
    pub(super) fn meets(&self, condition: &str) -> bool {
        if let Some((key, min)) = condition.split_once(">=") {
            return self
                .variable(key)
                .and_then(|v| v.parse::<i64>().ok())
                .zip(min.parse::<i64>().ok())
                .is_some_and(|(n, m)| n >= m);
        }
        if let Some((key, want)) = condition.split_once('=') {
            return self.variable(key).as_deref() == Some(want);
        }
        self.variable(condition)
            .is_some_and(|v| !matches!(v.to_lowercase().as_str(), "" | "0" | "false" | "off" | "no"))
    }
    pub(super) fn preview(&self, goal: RoomId, out: &mut Vec<Output>) {
        out.push(Output::Notice(self.position()));
        let Some(mut from) = self.current_room else { return };
        let Some(route) = self.map.route_with(from, goal, |s| self.meets(s)) else {
            out.push(Output::Notice("No available path".into()));
            return;
        };
        let mut total = 0u64;
        for (cmd, dest) in route {
            if let Some(to) = dest {
                if let Some(exit) = self.map.room(from).and_then(|r| r.exit(&cmd)) {
                    let cost = exit.weight.max(1);
                    total += u64::from(cost);
                    let evidence = if exit.from_server { "server" } else { "unverified" };
                    let condition = exit.requires.as_ref().map(|r| format!(" · requires {r}")).unwrap_or_default();
                    out.push(Output::Notice(format!("{cmd} → #{to} · {cost} · {evidence}{condition}")));
                }
                from = to;
            } else {
                out.push(Output::Notice(format!("{cmd} · door")))
            }
        }
        out.push(Output::Notice(format!("Cost {total} · /map go #{goal}")));
    }
    pub(super) fn recognizer_command(&mut self, args: &str, out: &mut Vec<Output>) {
        let (kind, pattern) = args.split_once(' ').unwrap_or((args, ""));
        self.travel.candidates.clear();
        let result = match kind {
            "on" if !self.travel.patterns.is_empty() => {
                self.travel.enabled = true;
                "Text recognition on".into()
            }
            "off" => {
                self.travel.enabled = false;
                "Text recognition off".into()
            }
            "title" | "exits" | "failure" if !pattern.is_empty() => {
                let source = if let Some(id) = pattern.strip_prefix('#').and_then(|s| s.parse().ok()) {
                    let Some(example) = self.trace_example(id) else {
                        out.push(Output::Notice("Unknown or expired trace ID".into()));
                        return;
                    };
                    format!("^({})$", fancy_regex::escape(&example))
                } else {
                    pattern.into()
                };
                match Regex::new(&source) {
                    Ok(regex) => {
                        self.travel.enabled = false;
                        self.travel.patterns.insert(kind.into(), regex);
                        "Pattern stored. /map recognize test then /map recognize on".into()
                    }
                    Err(e) => e.to_string(),
                }
            }
            "test" => {
                let mut count = 0;
                for line in self.sample_lines() {
                    if let Some((kind, value)) = self.evidence(&line) {
                        count += 1;
                        review::report("Trace", &format!("{kind} · {value}"), out);
                    }
                }
                format!("{count} matches in recent trace")
            }
            _ => "Use /map recognize title|exits|failure REGEX or #traceID, then test, on or off. \
                  Capture the room name or list of exits in group 1."
                .into(),
        };
        out.push(Output::Notice(result));
    }
    fn evidence(&self, line: &str) -> Option<(String, String)> {
        for kind in ["failure", "exits", "title"] {
            if let Some(re) = self.travel.patterns.get(kind)
                && let Ok(Some(c)) = re.captures(line)
            {
                return Some((kind.into(), c.get(1).or_else(|| c.get(0))?.as_str().into()));
            }
        }
        None
    }
    pub(super) fn recognize(&mut self, line: &str, out: &mut Vec<Output>) {
        let Some((kind, value)) = self.evidence(line) else { return };
        match kind.as_str() {
            "failure" => {
                if self.last_move.as_ref().is_some_and(|(_, at)| at.elapsed() < Duration::from_secs(15))
                    || self.travel.estimated_step.take().is_some_and(|at| at.elapsed() < Duration::from_secs(15))
                    || self.send_queue.iter().any(|q| matches!(q.kind, QueuedKind::Walk(_)))
                {
                    self.clear_send_queue();
                    self.last_move = None;
                    self.current_room = None;
                    out.push(self.map_changed());
                    out.push(Output::Notice(format!(
                        "Movement failed. {}. Set /map here before /map replan",
                        self.position()
                    )));
                }
                self.travel.candidates.clear();
                return;
            }
            "title" => {
                self.travel.candidates =
                    self.map.rooms().filter(|r| r.name.eq_ignore_ascii_case(value.trim())).map(|r| r.id).collect()
            }
            _ if !self.travel.candidates.is_empty() => {
                let exits: Vec<_> = value.split([',', ' ']).filter(|s| !s.is_empty()).collect();
                self.travel
                    .candidates
                    .retain(|&id| self.map.room(id).is_some_and(|r| exits.iter().all(|e| r.exit(e).is_some())));
            }
            _ => return,
        }
        let found = match self.travel.candidates.as_slice() {
            [id] => Some(*id),
            [] => None,
            ids => {
                out.push(Output::Notice(format!("Possible rooms {ids:?}. Use /map here #id")));
                None
            }
        };
        if self.send_queue.iter().any(|q| matches!(q.kind, QueuedKind::Walk(_))) && found != self.current_room {
            self.clear_send_queue();
            out.push(Output::Notice("Unexpected location. Try /map replan".into()));
        }
        self.travel.estimated_step = None;
        self.current_room = found;
        self.last_move = None;
        out.push(self.map_changed());
    }
}
