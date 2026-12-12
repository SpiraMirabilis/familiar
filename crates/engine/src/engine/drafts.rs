//! Drafts survive closed tabs and unacknowledged uploads. The server controls
//! program references, so they are data, never path components.
use super::*;
use familiar_config::paths::{ensure_private_dir, write_atomic_private};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, fs, io, path::Path};

#[derive(Serialize, Deserialize)]
struct Draft {
    base: EditRequest,
    working: String,
    attempt: Option<String>,
    state: String,
    // The old editor may still be open on a different version after a merge.
    #[serde(default)]
    merged_version: Option<String>,
}
impl Draft {
    fn new(base: &EditRequest) -> Self {
        Self {
            base: base.clone(),
            working: base.content.clone(),
            attempt: None,
            state: "edited".into(),
            merged_version: None,
        }
    }
    fn edit(&self) -> EditRequest {
        EditRequest { content: self.working.clone(), ..self.base.clone() }
    }
    fn read(path: &Path) -> io::Result<Self> {
        if fs::metadata(path)?.len() > 16 * 1024 * 1024 {
            return Err(io::Error::other("draft exceeds 16 MiB"));
        }
        let mut draft: Self = serde_json::from_slice(&fs::read(path)?)?;
        let external = path.with_extension("work");
        if external.exists() && fs::metadata(&external)?.len() <= 4 * 1024 * 1024 {
            let text = fs::read_to_string(external)?;
            if text != draft.working {
                draft.working = text;
                draft.state = "edited".into()
            }
        }
        Ok(draft)
    }
    fn write(&self, path: &Path) -> io::Result<()> {
        let data = serde_json::to_vec(self)?;
        if data.len() > 16 * 1024 * 1024 {
            return Err(io::Error::other("draft exceeds 16 MiB"));
        }
        write_atomic_private(path, &data)
    }
}
fn key(value: &str) -> String {
    // Stable across Rust toolchain upgrades (DefaultHasher is not).
    let hash = value.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("{hash:016x}")
}

fn merge(base: &str, local: &str, remote: &str) -> String {
    if local == base || local == remote {
        return remote.into();
    }
    if remote == base {
        return local.into();
    }
    let lines = |s: &str| s.split_inclusive('\n').map(String::from).collect::<Vec<_>>();
    let (a, b, c) = (lines(base), lines(local), lines(remote));
    if a.len() == b.len() && b.len() == c.len() {
        let mut result = String::new();
        for ((old, mine), theirs) in a.iter().zip(&b).zip(&c) {
            if mine == old {
                result.push_str(theirs)
            } else if theirs == old || theirs == mine {
                result.push_str(mine)
            } else {
                result.push_str(&conflict(mine, theirs))
            }
        }
        result
    } else {
        conflict(local, remote)
    }
}
fn conflict(local: &str, remote: &str) -> String {
    format!("<<<<<<< draft\n{local}\n=======\n{remote}\n>>>>>>> server\n")
}

#[derive(Default)]
pub(super) struct Workspace {
    pub root: Option<PathBuf>,
    pub pending: VecDeque<String>,
    pub ambiguous: bool,
}
impl Engine {
    pub fn enable_workspace(&mut self) -> Result<(), String> {
        let world = if self.world.name.is_empty() {
            format!("{}:{}", self.world.host, self.world.port)
        } else {
            self.world.name.clone()
        };
        let id = familiar_config::world_id(&world).map_err(|e| e.to_string())?;
        self.join_world(&id);
        self.workspace.root = Some(
            familiar_config::data_dir().join("drafts").join(id).join(key(&self.character_name().unwrap_or_default())),
        );
        self.load_watches()
    }
    fn draft_path(&self, reference: &str) -> Option<PathBuf> {
        self.workspace.root.as_ref().map(|d| d.join(key(reference)).with_extension("json"))
    }
    fn change_draft(&self, reference: &str, change: impl FnOnce(Option<Draft>) -> Option<Draft>) -> io::Result<()> {
        let Some(path) = self.draft_path(reference) else { return Ok(()) };
        ensure_private_dir(path.parent().unwrap())?;
        let _lock = familiar_config::lock_for_update(&path)?;
        let old = match Draft::read(&path) {
            Ok(d) if d.base.reference == reference => Some(d),
            Ok(_) => return Err(io::Error::other("draft key collision")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if let Some(draft) = change(old) {
            draft.write(&path)?;
            let external = path.with_extension("work");
            if external.exists() && fs::read_to_string(&external)? != draft.working {
                write_atomic_private(&external, draft.working.as_bytes())?;
            }
        }
        Ok(())
    }
    pub fn autosave(&self, request: &EditRequest, text: &str) -> Result<(), String> {
        let mut stale = false;
        self.change_draft(&request.reference, |old| {
            let mut d = old.unwrap_or_else(|| Draft::new(request));
            if let Some(version) = &d.merged_version
                && version != &key(&request.content)
                && request.content != d.working
            {
                stale = true;
                return None;
            }
            if d.working != text {
                d.working = text.into();
                d.state = "edited".into();
            }
            Some(d)
        })
        .map_err(|e| e.to_string())?;
        if stale {
            return Err(format!(
                "Server copy changed. Copy any new edits aside, close this editor and use /draft open {}",
                request.reference
            ));
        }
        Ok(())
    }
    pub fn external_draft(&self, request: &EditRequest) -> Result<Option<PathBuf>, String> {
        let Some(path) = self.draft_path(&request.reference) else { return Ok(None) };
        self.autosave(request, &request.content)?;
        let file = path.with_extension("work");
        write_atomic_private(&file, request.content.as_bytes()).map_err(|e| e.to_string())?;
        Ok(Some(file))
    }
    pub(super) fn recover(&self, request: EditRequest, out: &mut Vec<Output>) -> EditRequest {
        let mut result = request.clone();
        let status = self.change_draft(&request.reference, |old| {
            let mut d = old?;
            if d.base.kind != request.kind {
                return None;
            }
            let merged = merge(&d.base.content, &d.working, &request.content);
            if d.merged_version.is_some()
                || (merged != d.working && d.working != d.base.content && d.attempt.as_ref() != Some(&d.working))
            {
                d.merged_version = Some(key(&merged));
            }
            d.working = merged;
            d.base = request.clone();
            d.state = if d.attempt.as_ref() == Some(&request.content) && d.working == request.content {
                "confirmed by server copy"
            } else {
                "recovered"
            }
            .into();
            result = d.edit();
            Some(d)
        });
        if let Err(e) = status {
            out.push(Output::Notice(format!("Could not recover draft: {e}")))
        }
        if result.content != request.content {
            out.push(Output::Notice("Recovered local changes. Review /draft diff before uploading.".into()))
        }
        result
    }
    pub(super) fn upload_state(&self, reference: &str, state: &str, out: &mut Vec<Output>) {
        if let Err(e) = self.change_draft(reference, |old| {
            let mut d = old?;
            if state == "queued" {
                d.merged_version = None;
                d.attempt = Some(d.working.clone());
            } else if d.state == "rejected" || d.working != *d.attempt.as_ref()? {
                return None;
            }
            d.state = state.into();
            Some(d)
        }) {
            out.push(Output::Notice(format!("Draft status failed: {e}")))
        }
    }
    pub(super) fn draft_command(&self, args: &str, out: &mut Vec<Output>) {
        let (cmd, name) = args.split_once(' ').unwrap_or((args, ""));
        let Some(dir) = &self.workspace.root else { return };
        let mut found = false;
        if let Ok(files) = fs::read_dir(dir) {
            for file in files.flatten() {
                let path = file.path();
                if path.extension().is_none_or(|e| e != "json") {
                    continue;
                }
                let Ok(d) = Draft::read(&path) else { continue };
                let reference = if d.base.reference.is_empty() { "scratch" } else { &d.base.reference };
                if !name.is_empty() && name != reference {
                    continue;
                }
                found = true;
                review::report("Drafts", &format!("{reference} · {} · {}", d.base.name, d.state), out);
                if cmd == "open" && !name.is_empty() {
                    out.push(Output::Edit(d.edit()));
                    return;
                }
                if cmd == "diff" {
                    if out.len() > 2000 {
                        break;
                    }
                    let original: Vec<_> = d.base.content.lines().collect();
                    let current: Vec<_> = d.working.lines().collect();
                    for i in 0..original.len().max(current.len()) {
                        if out.len() > 2000 {
                            review::report("Drafts", "Diff truncated. Open the draft to inspect the whole file.", out);
                            break;
                        }
                        if original.get(i) != current.get(i) {
                            if let Some(line) = original.get(i) {
                                review::report("Drafts", &format!("- {} {line}", i + 1), out)
                            }
                            if let Some(line) = current.get(i) {
                                review::report("Drafts", &format!("+ {} {line}", i + 1), out)
                            }
                        }
                    }
                }
            }
        }
        if !found {
            out.push(Output::Notice("No matching drafts".into()))
        }
    }
}
#[test]
fn independent_changes_and_conflicts() {
    assert_eq!(merge("a\nb", "A\nb", "a\nB"), "A\nB");
    assert!(merge("a", "b", "c").contains("<<<<<<< draft"));
}
