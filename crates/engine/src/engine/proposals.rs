//! MCP clients can stage, never approve, local changes.
use super::*;
use familiar_config::{Trigger, paths};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(1);
pub(super) enum Change {
    Watch(String, String),
    Trigger(Box<Trigger>),
    Script(String, String),
}
impl Change {
    fn describe(&self) -> String {
        match self {
            Self::Watch(label, pattern) => format!("Inbox watch {label:?} · {pattern:?}"),
            Self::Trigger(rule) => serde_json::to_string_pretty(rule).unwrap(),
            Self::Script(name, code) => format!(
                "Save {name}.js without running it\n{}",
                code.lines().enumerate().map(|(n, l)| format!("{} | {:?}", n + 1, l)).collect::<Vec<_>>().join("\n")
            ),
        }
    }
}
impl Engine {
    pub fn propose(&mut self, args: &Value) -> Result<String, String> {
        if self.agent_read_only() {
            return Err("Read-only session".into());
        }
        if self.proposals.len() >= 10 || args.to_string().len() > 32768 {
            return Err("Proposal limit reached".into());
        }
        let name = args["name"].as_str().ok_or("Missing name")?;
        if name.is_empty() || name.len() > 64 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        {
            return Err("Choose a short name with letters, numbers, _ or -".into());
        }
        let mut matches = Vec::new();
        let change = match args["kind"].as_str() {
            Some("script") => Change::Script(name.into(), args["code"].as_str().ok_or("Missing code")?.into()),
            Some(kind @ ("inbox" | "trigger")) => {
                let pattern = args["pattern"].as_str().ok_or("Missing pattern")?;
                if pattern.is_empty() || pattern.len() > 1024 || pattern.contains(['\n', '\r']) {
                    return Err("Invalid pattern length or line break".into());
                }
                let regex = fancy_regex::Regex::new(pattern).map_err(|e| e.to_string())?;
                for line in args["examples"].as_array().into_iter().flatten().take(20) {
                    matches.push(regex.is_match(line.as_str().ok_or("Expected text")?).map_err(|e| e.to_string())?);
                }
                if kind == "inbox" {
                    Change::Watch(name.into(), pattern.into())
                } else {
                    if self.scopes.first().is_none_or(|s| matches!(s, Scope::Global)) {
                        return Err("Save this world before adding triggers".into());
                    }
                    let mut rule: Trigger =
                        serde_json::from_value(args.get("rule").cloned().unwrap_or_else(|| serde_json::json!({})))
                            .map_err(|e| e.to_string())?;
                    rule.name = name.into();
                    rule.matcher = familiar_config::Pattern {
                        pattern: pattern.into(),
                        regex: true,
                        case_sensitive: true,
                        ..Default::default()
                    };
                    Change::Trigger(Box::new(rule))
                }
            }
            _ => return Err("Expected inbox, trigger or script".into()),
        };
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        self.proposals.insert(id, (change, false));
        Ok(format!("Example matches {matches:?}. Pending player review with /proposal show {id}. Nothing applied."))
    }
    pub(super) fn proposal_command(&mut self, args: &str, out: &mut Vec<Output>) {
        let (action, id) = args.split_once(' ').unwrap_or((args, ""));
        let Some(id) = id.parse::<u64>().ok().filter(|id| self.proposals.contains_key(id)) else {
            out.push(Output::Notice(format!(
                "Pending IDs {:?}. /proposal show|apply|discard ID",
                self.proposals.keys()
            )));
            return;
        };
        let (change, seen) = self.proposals.get_mut(&id).unwrap();
        match action {
            "discard" => {
                self.proposals.remove(&id);
                out.push(Output::Notice("Discarded proposal".into()))
            }
            "show" => {
                *seen = true;
                review::report(
                    "Proposals",
                    &format!(
                        "Proposal {id} · {}\n{}\n/proposal apply {id} or /proposal discard {id}",
                        self.scopes[0].label(),
                        change.describe()
                    ),
                    out,
                )
            }
            "apply" if *seen => {
                if matches!(change, Change::Trigger(_)) && matches!(self.scopes.first(), None | Some(Scope::Global)) {
                    out.push(Output::Notice("This character or world is no longer saved. Discard the proposal.".into()));
                    return;
                }
                match change {
                    Change::Watch(name, pattern) => {
                        let command = format!("watch {name} {pattern}");
                        self.inbox_command(&command, out)
                    }
                    Change::Trigger(rule) => {
                        out.push(Output::AddTrigger { scope: self.scopes[0].clone(), rule: rule.clone() })
                    }
                    Change::Script(name, code) => {
                        let dir = familiar_config::data_dir().join("proposed-scripts");
                        let path = dir.join(format!("{name}.js"));
                        let save = || -> std::io::Result<()> {
                            paths::ensure_private_dir(&dir)?;
                            let _lock = familiar_config::lock_for_update(&path)?;
                            if path.symlink_metadata().is_ok() {
                                return Err(std::io::Error::other("File already exists"));
                            }
                            paths::write_atomic_private(&path, code.as_bytes())
                        };
                        if let Err(e) = save() {
                            out.push(Output::Notice(format!("Could not save: {e}")));
                            return;
                        }
                        out.push(Output::Notice(format!("Saved {}. Review before using /script load.", path.display())))
                    }
                }
                self.proposals.remove(&id);
            }
            _ => out.push(Output::Notice(format!("Review with /proposal show {id} first"))),
        }
    }
}
