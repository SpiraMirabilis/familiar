//! Input history with shell-style navigation, prefix autosuggestions, and flat-file persistence.
//! The unsent text is kept as a draft while browsing.

use std::io;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct History {
    entries: Vec<String>,
    max: usize,
    pending: usize,
    /// Index of the entry being shown, or None while editing new text.
    cursor: Option<usize>,
    draft: String,
}

impl History {
    pub fn new(max: usize) -> Self {
        Self { pending: 0, entries: Vec::new(), max: max.max(1), cursor: None, draft: String::new() }
    }

    /// Loads history from `path` (one escaped entry per line). A missing or unreadable file starts
    /// empty.
    pub fn load(path: &Path, max: usize) -> Self {
        let mut history = Self::new(max);
        let Ok(text) = std::fs::read_to_string(path) else {
            return history;
        };
        for line in text.lines() {
            let entry = unescape_line(line);
            history.push(&entry);
        }
        history.pending = 0;
        history
    }

    /// Writes the history to `path` atomically with owner-only permissions.
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        if self.pending == 0 {
            return Ok(());
        }
        let _lock = familiar_config::lock_for_update(path)?;
        let mut merged = Self::new(self.max);
        match std::fs::read_to_string(path) {
            Ok(text) => {
                for line in text.lines() {
                    merged.push(&unescape_line(line));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        for entry in &self.entries[self.entries.len() - self.pending..] {
            merged.push(entry);
        }
        let mut out = String::new();
        for entry in &merged.entries {
            escape_line(entry, &mut out);
            out.push('\n');
        }
        familiar_config::paths::write_atomic_private(path, out.as_bytes())?;
        self.pending = 0;
        Ok(())
    }

    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    pub fn max_entries(&self) -> usize {
        self.max
    }

    pub fn is_browsing(&self) -> bool {
        self.cursor.is_some()
    }

    /// Records a sent line. Blank lines, typed logins with passwords, and repeats of the last
    /// entry are skipped.
    pub fn push(&mut self, line: &str) {
        self.cursor = None;
        self.draft.clear();
        if line.trim().is_empty() || looks_like_login(line) || self.entries.last().is_some_and(|l| l == line) {
            return;
        }
        self.entries.push(line.to_string());
        self.pending = (self.pending + 1).min(self.max);
        if self.entries.len() > self.max {
            let excess = self.entries.len() - self.max;
            self.entries.drain(..excess);
        }
    }

    /// The rest of the most recent entry starting with `prefix` (ASCII case-insensitive), or None
    /// if `prefix` is empty, browsing is in progress, or no longer match exists.
    pub fn suggest(&self, prefix: &str) -> Option<&str> {
        if prefix.is_empty() || self.cursor.is_some() {
            return None;
        }
        self.entries
            .iter()
            .rev()
            .find_map(|entry| strip_prefix_ci(entry, prefix).filter(|rest| !rest.is_empty()))
    }

    /// Moves to an older entry. `current` is the text in the input box, saved as the draft when
    /// browsing starts. Returns None if there is nothing older.
    pub fn older(&mut self, current: &str) -> Option<String> {
        let index = match self.cursor {
            None if self.entries.is_empty() => return None,
            None => {
                self.draft = current.to_string();
                self.entries.len() - 1
            }
            Some(0) => return None,
            Some(i) => i - 1,
        };
        self.cursor = Some(index);
        Some(self.entries[index].clone())
    }

    /// Moves to a newer entry, ending with the saved draft. Returns None if not browsing.
    pub fn newer(&mut self) -> Option<String> {
        let i = self.cursor?;
        if i + 1 < self.entries.len() {
            self.cursor = Some(i + 1);
            Some(self.entries[i + 1].clone())
        } else {
            self.cursor = None;
            Some(std::mem::take(&mut self.draft))
        }
    }

    /// Moves to an older entry starting with the draft (`current` when browsing starts). When the
    /// draft is empty, matches every entry. Skips consecutive duplicates and entries identical to
    /// the draft.
    pub fn older_matching(&mut self, current: &str) -> Option<String> {
        let (start, prefix, shown) = match self.cursor {
            None => (self.entries.len(), current, current),
            Some(i) => (i, self.draft.as_str(), self.entries[i].as_str()),
        };
        let index = (0..start).rev().find(|&i| {
            let entry = self.entries[i].as_str();
            strip_prefix_ci(entry, prefix).is_some() && entry != shown && entry != prefix
        })?;
        if self.cursor.is_none() {
            self.draft = current.to_string();
        }
        self.cursor = Some(index);
        Some(self.entries[index].clone())
    }

    /// Moves to a newer entry starting with the saved draft, ending with the draft itself.
    pub fn newer_matching(&mut self) -> Option<String> {
        let cur = self.cursor?;
        let prefix = self.draft.as_str();
        let shown = self.entries[cur].as_str();
        if let Some(index) = (cur + 1..self.entries.len()).find(|&i| {
            let entry = self.entries[i].as_str();
            strip_prefix_ci(entry, prefix).is_some() && entry != shown && entry != prefix
        }) {
            self.cursor = Some(index);
            Some(self.entries[index].clone())
        } else {
            self.cursor = None;
            Some(std::mem::take(&mut self.draft))
        }
    }

    /// Stops browsing, for example when the user edits the recalled text.
    pub fn reset(&mut self) {
        self.cursor = None;
    }
}

/// Whether a typed line is a MOO/MUSH-style login with a password: `connect <name> <password>`
/// or `create <name> <password>`, or a short form of either.
pub fn looks_like_login(text: &str) -> bool {
    text.split(['\r', '\n']).any(is_login_line)
}

fn is_login_line(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let Some(verb) = words.next() else { return false };
    let verb = verb.to_ascii_lowercase();
    let is_login = verb.len() >= 2 && ["connect", "create"].iter().any(|full| full.starts_with(&verb));
    is_login && words.count() >= 2
}

/// Strips `prefix` from `entry` (exact match first, then ASCII case-insensitive).
fn strip_prefix_ci<'a>(entry: &'a str, prefix: &str) -> Option<&'a str> {
    if let Some(rest) = entry.strip_prefix(prefix) {
        return Some(rest);
    }
    let mut entry_chars = entry.char_indices();
    for p in prefix.chars() {
        let (_, e) = entry_chars.next()?;
        if !e.eq_ignore_ascii_case(&p) {
            return None;
        }
    }
    let end = entry_chars.next().map_or(entry.len(), |(i, _)| i);
    Some(&entry[end..])
}

fn escape_line(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
}

fn unescape_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_keeps_draft() {
        let mut h = History::new(10);
        h.push("one");
        h.push("two");
        assert_eq!(h.older("dra").as_deref(), Some("two"));
        assert_eq!(h.older("two").as_deref(), Some("one"));
        assert_eq!(h.older("one"), None);
        assert_eq!(h.newer().as_deref(), Some("two"));
        assert_eq!(h.newer().as_deref(), Some("dra"));
        assert_eq!(h.newer(), None);
    }

    #[test]
    fn prefix_suggestions_and_filtered_navigation() {
        let mut h = History::new(20);
        for cmd in ["look", "get katana", "get sword", "look north", "get sword"] {
            h.push(cmd);
        }

        // Suggestions return the suffix of the most recent prefix match.
        assert_eq!(h.suggest(""), None);
        assert_eq!(h.suggest("g"), Some("et sword"));
        assert_eq!(h.suggest("get k"), Some("atana"));
        assert_eq!(h.suggest("GET "), Some("sword"));
        assert_eq!(h.suggest("get sword"), None);
        assert_eq!(h.suggest("xyz"), None);

        // Filtered ↑ / ↓ scrolls only through entries starting with what was typed,
        // skipping consecutive duplicates and returning to the draft.
        assert_eq!(h.older_matching("get ").as_deref(), Some("get sword"));
        assert_eq!(h.suggest("get sword"), None);
        assert_eq!(h.older_matching("get sword").as_deref(), Some("get katana"));
        assert_eq!(h.older_matching("get katana"), None);
        assert_eq!(h.newer_matching().as_deref(), Some("get sword"));
        assert_eq!(h.newer_matching().as_deref(), Some("get "));
        assert_eq!(h.newer_matching(), None);
        assert!(!h.is_browsing());

        // Non-matching prefix leaves browsing inactive.
        assert_eq!(h.older_matching("xyz"), None);
        assert!(!h.is_browsing());

        // Empty input browses everything.
        assert_eq!(h.older_matching("").as_deref(), Some("get sword"));
        assert_eq!(h.older_matching("get sword").as_deref(), Some("look north"));
        h.reset();

        // Typing an exact existing command skips that exact match.
        assert_eq!(h.older_matching("look").as_deref(), Some("look north"));
        assert_eq!(h.older_matching("look north"), None);
        assert_eq!(h.newer_matching().as_deref(), Some("look"));
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history/world.txt");
        let mut h = History::new(3);
        for cmd in ["old", "say hi\\there", "first\nsecond", "look"] {
            h.push(cmd);
        }
        h.save(&path).unwrap();

        let loaded = History::load(&path, 10);
        assert_eq!(loaded.entries(), ["say hi\\there", "first\nsecond", "look"]);

        let capped = History::load(&path, 2);
        assert_eq!(capped.entries(), ["first\nsecond", "look"]);

        let missing = History::load(&dir.path().join("missing.txt"), 5);
        assert!(missing.entries().is_empty());
    }

    #[test]
    fn skips_blank_and_repeats_and_caps_size() {
        let mut h = History::new(2);
        for line in ["a", "a", " ", "connect Bob hunter2", "b", "c"] {
            h.push(line);
        }
        assert_eq!(h.entries(), ["b", "c"]);
        assert!(looks_like_login("connect Bob hunter2"));
        assert!(looks_like_login("  CO bob hunter2"));
        assert!(!looks_like_login("say connect red wire"));
    }

    #[test]
    fn concurrent_history_appends_only_new_safe_commands() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        let mut a = History::new(10);
        a.push("look");
        a.save(&path).unwrap();
        let mut b = History::load(&path, 10);
        a.push("north");
        a.save(&path).unwrap();
        b.push("look\nconnect Test dummy\n");
        b.push("east");
        b.save(&path).unwrap();
        assert_eq!(History::load(&path, 10).entries(), ["look", "north", "east"]);
    }

    #[test]
    fn empty_history() {
        let mut h = History::new(5);
        assert_eq!(h.older("x"), None);
        assert_eq!(h.newer(), None);
        assert_eq!(h.older_matching("x"), None);
        assert_eq!(h.newer_matching(), None);
    }
}
