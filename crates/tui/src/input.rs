//! The command line: a small multi-line editor with readline keys and history.

use std::path::PathBuf;

use familiar_engine::history::History;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub struct Input {
    pub text: String,
    /// Byte offset, always on a grapheme boundary.
    pub cursor: usize,
    history: History,
    /// Where command history is persisted, if anywhere.
    history_path: Option<PathBuf>,
    /// Whether shell-style ghost suggestions, prefix-filtered ↑/↓, and persistence are active.
    history_completion: bool,
    /// The last killed text, for Ctrl+Y.
    kill: String,
    /// Tab completion in progress: (start of the word, candidates, which one is shown).
    completion: Option<(usize, Vec<String>, usize)>,
    /// The other end of the selection, which runs from here to the cursor.
    anchor: Option<usize>,
    /// The text is a history entry, brought back with ↑ or ↓ and not changed since.
    pub recalled: bool,
}

impl Input {
    pub fn new(history_size: usize) -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            history: History::new(history_size),
            history_path: None,
            history_completion: true,
            kill: String::new(),
            completion: None,
            anchor: None,
            recalled: false,
        }
    }

    pub fn with_history_file(history_size: usize, path: PathBuf, enabled: bool) -> Self {
        let history = if enabled { History::load(&path, history_size) } else { History::new(history_size) };
        Self {
            text: String::new(),
            cursor: 0,
            history,
            history_path: Some(path),
            history_completion: enabled,
            kill: String::new(),
            completion: None,
            anchor: None,
            recalled: false,
        }
    }

    pub fn set_history_completion(&mut self, enabled: bool) {
        if self.history_completion == enabled {
            return;
        }
        self.history_completion = enabled;
        self.history.reset();
        if enabled
            && self.history.entries().is_empty()
            && let Some(path) = &self.history_path
        {
            self.history = History::load(path, self.history.max_entries());
        }
    }

    pub fn set_history_path(&mut self, path: PathBuf) {
        self.history_path = Some(path);
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn set(&mut self, text: &str) {
        self.text = text.to_string();
        self.cursor = self.text.len();
        self.edited();
    }

    /// Forgets what belonged to the text before it changed.
    fn edited(&mut self) {
        self.completion = None;
        self.anchor = None;
        self.recalled = false;
        self.history.reset();
    }

    /// The selected text's byte range, if any is selected.
    pub fn selection(&self) -> Option<std::ops::Range<usize>> {
        let anchor = self.anchor.filter(|a| *a != self.cursor)?;
        Some(anchor.min(self.cursor)..anchor.max(self.cursor))
    }

    pub fn selected_text(&self) -> Option<&str> {
        self.selection().map(|r| &self.text[r])
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.text.len();
    }

    /// Moves the cursor with `motion` (`Input::left` and the like), selecting what it passes.
    pub fn select(&mut self, motion: impl FnOnce(&mut Self)) {
        let anchor = self.anchor.take().unwrap_or(self.cursor);
        motion(self);
        self.anchor = Some(anchor);
    }

    /// Deletes the selected text. Returns false if nothing was selected.
    pub fn delete_selection(&mut self) -> bool {
        let Some(range) = self.selection() else { return false };
        self.cursor = range.start;
        self.text.replace_range(range, "");
        self.edited();
        true
    }

    /// Takes the text to send, remembering it in history.
    pub fn take(&mut self, remember: bool) -> String {
        let text = std::mem::take(&mut self.text);
        self.cursor = 0;
        self.edited();
        if remember {
            self.history.push(&text);
            if self.history_completion
                && let Some(path) = &self.history_path
            {
                let _ = self.history.save(path);
            }
        }
        text
    }

    pub fn history(&self) -> &[String] {
        self.history.entries()
    }

    /// Types `s`, in place of the selection if there is one.
    pub fn insert(&mut self, s: &str) {
        self.delete_selection();
        self.edited();
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
    }

    fn prev_boundary(&self, at: usize) -> usize {
        self.text[..at].grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
    }

    fn next_boundary(&self, at: usize) -> usize {
        self.text[at..].graphemes(true).next().map_or(at, |g| at + g.len())
    }

    pub fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.cursor > 0 {
            let start = self.prev_boundary(self.cursor);
            self.text.replace_range(start..self.cursor, "");
            self.cursor = start;
        }
        self.edited();
    }

    pub fn delete(&mut self) {
        if self.delete_selection() {
            return;
        }
        let end = self.next_boundary(self.cursor);
        self.text.replace_range(self.cursor..end, "");
        self.edited();
    }

    /// ← and →: with text selected, to that end of the selection.
    pub fn left(&mut self) {
        match self.selection() {
            Some(range) => self.cursor = range.start,
            None => self.cursor = self.prev_boundary(self.cursor),
        }
        self.anchor = None;
    }

    pub fn right(&mut self) {
        match self.selection() {
            Some(range) => self.cursor = range.end,
            None => self.cursor = self.next_boundary(self.cursor),
        }
        self.anchor = None;
    }

    fn word_start(&self, from: usize) -> usize {
        let before = &self.text[..from];
        let trimmed = before.trim_end();
        trimmed.rfind(char::is_whitespace).map_or(0, |i| i + trimmed[i..].chars().next().map_or(1, char::len_utf8))
    }

    fn word_end(&self, from: usize) -> usize {
        let after = &self.text[from..];
        let skip = after.len() - after.trim_start().len();
        let rest = &after[skip..];
        from + skip + rest.find(char::is_whitespace).unwrap_or(rest.len())
    }

    pub fn word_left(&mut self) {
        self.cursor = self.word_start(self.cursor);
        self.anchor = None;
    }

    pub fn word_right(&mut self) {
        self.cursor = self.word_end(self.cursor);
        self.anchor = None;
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..].find('\n').map_or(self.text.len(), |i| self.cursor + i)
    }

    pub fn home(&mut self) {
        self.cursor = self.line_start();
        self.anchor = None;
    }

    pub fn end(&mut self) {
        self.cursor = self.line_end();
        self.anchor = None;
    }

    fn kill_range(&mut self, start: usize, end: usize) {
        if start < end {
            self.kill = self.text[start..end].to_string();
            self.text.replace_range(start..end, "");
            self.cursor = start;
        }
        self.edited();
    }

    /// Ctrl+U: delete to the start of the line.
    pub fn kill_to_start(&mut self) {
        self.kill_range(self.line_start(), self.cursor);
    }

    /// Ctrl+K: delete to the end of the line.
    pub fn kill_to_end(&mut self) {
        self.kill_range(self.cursor, self.line_end());
    }

    /// Ctrl+W: delete the word before the cursor.
    pub fn kill_word(&mut self) {
        self.kill_range(self.word_start(self.cursor), self.cursor);
    }

    /// Alt+D: delete the word after the cursor.
    pub fn kill_word_forward(&mut self) {
        self.kill_range(self.cursor, self.word_end(self.cursor));
    }

    /// Clears the input and saves any cleared text to the kill buffer so Ctrl+Y can restore it.
    pub fn clear_to_kill(&mut self) {
        if !self.text.is_empty() {
            self.kill = self.text.clone();
            self.take(false);
        }
    }

    pub fn yank(&mut self) {
        let text = self.kill.clone();
        self.insert(&text);
    }

    /// Moves up a line inside multi-line text. Returns false on the first line.
    pub fn line_up(&mut self) -> bool {
        self.anchor = None;
        let start = self.line_start();
        if start == 0 {
            return false;
        }
        let col = UnicodeWidthStr::width(&self.text[start..self.cursor]);
        let prev_start = self.text[..start - 1].rfind('\n').map_or(0, |i| i + 1);
        self.cursor = column_to_byte(&self.text[prev_start..start - 1], col) + prev_start;
        true
    }

    /// Moves down a line. Returns false on the last line.
    pub fn line_down(&mut self) -> bool {
        self.anchor = None;
        let end = self.line_end();
        if end == self.text.len() {
            return false;
        }
        let col = UnicodeWidthStr::width(&self.text[self.line_start()..self.cursor]);
        let next_start = end + 1;
        let next_end = self.text[next_start..].find('\n').map_or(self.text.len(), |i| next_start + i);
        self.cursor = column_to_byte(&self.text[next_start..next_end], col) + next_start;
        true
    }

    pub fn history_older(&mut self) {
        let next = if self.history_completion { self.history.older_matching(&self.text) } else { self.history.older(&self.text) };
        if let Some(text) = next {
            self.text = text;
            self.cursor = self.text.len();
            self.completion = None;
            self.anchor = None;
            self.recalled = true;
        }
    }

    pub fn history_newer(&mut self) {
        let next = if self.history_completion { self.history.newer_matching() } else { self.history.newer() };
        if let Some(text) = next {
            self.text = text;
            self.cursor = self.text.len();
            self.completion = None;
            self.anchor = None;
            self.recalled = self.history.is_browsing();
        }
    }

    /// The rest of the most recent history entry starting with what's typed, for inline grey
    /// ghost text. Hidden when disabled, while browsing history, editing mid-line, selecting, or
    /// cycling Tab word completions.
    pub fn history_suggestion(&self) -> Option<&str> {
        if !self.history_completion || self.recalled || self.text.is_empty() || self.cursor != self.text.len() || self.selection().is_some() || self.completion.is_some() {
            return None;
        }
        self.history.suggest(&self.text)
    }

    /// Accepts the inline history suggestion into the input. Returns false if none is active.
    pub fn accept_history_suggestion(&mut self) -> bool {
        let Some(suffix) = self.history_suggestion().map(str::to_string) else { return false };
        self.text.push_str(&suffix);
        self.cursor = self.text.len();
        self.edited();
        true
    }

    /// The word before the cursor and where it starts, for completion.
    pub fn current_word(&self) -> (usize, &str) {
        // What the output's words are made of (`Buffer::words_starting`), so that a name can be
        // completed straight after a quote or a bracket: `"Gan` completes `Gan`.
        let start = self.text[..self.cursor]
            .char_indices()
            .rev()
            .find(|&(_, c)| !(c.is_alphanumeric() || c == '_' || c == '-' || c == '\''))
            .map_or(0, |(i, c)| i + c.len_utf8());
        let word = &self.text[start..self.cursor];
        // Not the quote or dash a word can't start with.
        let start = start + (word.len() - word.trim_start_matches(['\'', '-']).len());
        (start, &self.text[start..self.cursor])
    }

    /// Tab: completes the word before the cursor from `candidates` (called with the word), and
    /// cycles through them on repeated presses. Returns false if there was nothing to complete.
    pub fn complete(&mut self, candidates: impl FnOnce(&str) -> Vec<String>) -> bool {
        self.anchor = None;
        self.recalled = false;
        self.history.reset();
        // The cursor moves freely (keys, the mouse), so a completion only continues if the cursor
        // is still where it left it.
        if let Some((start, list, i)) = self.completion.take()
            && self.cursor == start + list[i].len()
            && self.text.get(start..self.cursor) == Some(list[i].as_str())
        {
            let next = (i + 1) % list.len();
            self.text.replace_range(start..self.cursor, &list[next]);
            self.cursor = start + list[next].len();
            self.completion = Some((start, list, next));
            return true;
        }
        let (start, word) = self.current_word();
        if word.is_empty() {
            return false;
        }
        let list = candidates(word);
        let Some(first) = list.first().cloned() else { return false };
        self.text.replace_range(start..self.cursor, &first);
        self.cursor = start + first.len();
        self.completion = Some((start, list, 0));
        true
    }

    /// The text broken into display rows of `width` columns, and the cursor's (column, row).
    pub fn layout(&self, width: u16) -> (Vec<String>, (u16, u16)) {
        let (rows, cursor) = self.layout_rows(width);
        (rows.into_iter().map(|(_, row)| row).collect(), cursor)
    }

    /// As `layout`, with where each row starts in the text.
    pub fn layout_rows(&self, width: u16) -> (Vec<(usize, String)>, (u16, u16)) {
        let width = width.max(2) as usize;
        let mut rows = Vec::new();
        let mut cursor = (0, 0);
        let mut offset = 0;
        for line in self.text.split('\n') {
            let mut row = String::new();
            let mut start = offset;
            let mut used = 0;
            for (i, g) in line.grapheme_indices(true) {
                let w = UnicodeWidthStr::width(g);
                if used + w > width {
                    rows.push((start, std::mem::take(&mut row)));
                    start = offset + i;
                    used = 0;
                }
                if offset + i == self.cursor {
                    cursor = (used as u16, rows.len() as u16);
                }
                row.push_str(g);
                used += w;
            }
            if offset + line.len() == self.cursor {
                if used >= width {
                    rows.push((start, std::mem::take(&mut row)));
                    start = offset + line.len();
                    used = 0;
                }
                cursor = (used as u16, rows.len() as u16);
            }
            rows.push((start, row));
            offset += line.len() + 1;
        }
        (rows, cursor)
    }
}

/// Pasted text as an input box can hold and show it: line ends as `\n` (or as spaces where
/// there's one line), tabs as spaces, and no other control characters. A terminal draws a tab
/// or an escape character as nothing at all, so left in, the cursor would be somewhere other
/// than where it's shown and an escape would go to the world unseen.
pub fn clean_paste(text: &str, multiline: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' | '\n' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(if multiline { '\n' } else { ' ' });
            }
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn column_to_byte(line: &str, col: usize) -> usize {
    let mut used = 0;
    for (i, g) in line.grapheme_indices(true) {
        if used >= col {
            return i;
        }
        used += UnicodeWidthStr::width(g);
    }
    line.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> Input {
        let mut i = Input::new(50);
        i.insert(text);
        i
    }

    #[test]
    fn pasted_text_is_made_showable() {
        assert_eq!(clean_paste("a\r\nb\rc\nd", true), "a\nb\nc\nd");
        assert_eq!(clean_paste("a\r\nb", false), "a b");
        assert_eq!(clean_paste("\tif (x)\x1b[31m\x07", true), "    if (x)[31m", "tabs as spaces, no escapes or bells");
        // What's laid out is then what's drawn: a column for every character.
        let i = typed(&clean_paste("\ta", true));
        assert_eq!(i.layout(20), (vec!["    a".to_string()], (5, 0)));
    }

    #[test]
    fn the_word_to_complete_starts_after_punctuation() {
        assert_eq!(typed("\"Gan").current_word(), (1, "Gan"));
        assert_eq!(typed("say (to Gan").current_word(), (8, "Gan"));
        assert_eq!(typed("give sword to 'Gan").current_word(), (15, "Gan"));
        assert_eq!(typed("look at half-elf").current_word(), (8, "half-elf"));
        assert_eq!(typed("page O'Br").current_word(), (5, "O'Br"));
        assert_eq!(typed("hello ").current_word(), (6, ""));
    }

    #[test]
    fn editing_keys() {
        let mut i = typed("say héllo world");
        i.word_left();
        i.kill_word();
        assert_eq!(i.text, "say world");
        i.yank();
        assert_eq!(i.text, "say héllo world");
        i.home();
        i.kill_to_end();
        assert_eq!(i.text, "");
        i.insert("ab");
        i.left();
        i.backspace();
        assert_eq!((i.text.as_str(), i.cursor), ("b", 0));
    }

    #[test]
    fn multiline_movement_and_layout() {
        let mut i = typed("first line\nsecond");
        assert!(i.line_up());
        assert_eq!(&i.text[i.cursor..], "line\nsecond", "same column on the line above");
        assert!(!i.line_up());
        assert!(i.line_down());
        let (rows, cursor) = typed("abcdefgh").layout(4);
        assert_eq!(rows, ["abcd", "efgh", ""]);
        assert_eq!(cursor, (0, 2));
        let (rows, cursor) = typed("ab\ncd").layout(10);
        assert_eq!((rows, cursor), (vec!["ab".to_string(), "cd".to_string()], (2, 1)));
    }

    #[test]
    fn history_and_completion() {
        let mut i = typed("look");
        i.take(true);
        // Empty input recalls history and returns to empty on ↓.
        i.history_older();
        assert_eq!(i.text, "look");
        i.history_newer();
        assert_eq!(i.text, "");
        assert!(!i.recalled);

        i.insert("kill g");
        // No history starts with "kill g", so ↑ leaves the typed text alone.
        i.history_older();
        assert_eq!(i.text, "kill g");
        let names = |w: &str| ["Gandalf", "Gimli"].iter().filter(|n| n.to_lowercase().starts_with(&w.to_lowercase())).map(|n| n.to_string()).collect();
        assert!(i.complete(names));
        assert_eq!(i.text, "kill Gandalf");
        assert!(i.complete(|_| unreachable!()));
        assert_eq!(i.text, "kill Gimli", "repeated Tab cycles");

        // Moving the cursor ends the cycle, so the next Tab starts afresh where the cursor is.
        i.home();
        assert!(!i.complete(names), "nothing before the cursor to complete");
        assert_eq!(i.text, "kill Gimli");

        // Multi-byte whitespace before the cursor must not slice mid-char.
        let mut nbsp = typed("say\u{00A0}Gand");
        assert!(nbsp.complete(names));
        assert_eq!(nbsp.text, "say\u{00A0}Gandalf");
    }

    #[test]
    fn history_suggestions_and_prefix_browsing() {
        let mut i = Input::new(50);
        for cmd in ["get katana", "look north", "get sword"] {
            i.insert(cmd);
            i.take(true);
        }

        // Typing shows the rest of the most recent matching command.
        i.insert("get ");
        assert_eq!(i.history_suggestion(), Some("sword"));

        // Moving off the end or selecting hides the inline suggestion.
        i.left();
        assert_eq!(i.history_suggestion(), None);
        i.right();
        assert_eq!(i.history_suggestion(), Some("sword"));
        i.select(Input::left);
        assert_eq!(i.history_suggestion(), None);
        i.right();
        assert_eq!(i.history_suggestion(), Some("sword"));

        // ↑ / ↓ scrolls only through commands starting with "get ", returning to the draft.
        i.history_older();
        assert_eq!(i.text, "get sword");
        assert!(i.recalled);
        assert_eq!(i.history_suggestion(), None);
        i.history_older();
        assert_eq!(i.text, "get katana");
        i.history_older();
        assert_eq!(i.text, "get katana");
        i.history_newer();
        assert_eq!(i.text, "get sword");
        i.history_newer();
        assert_eq!(i.text, "get ");
        assert!(!i.recalled);
        assert_eq!(i.history_suggestion(), Some("sword"));

        // Tab accepts the inline suggestion.
        assert!(i.accept_history_suggestion());
        assert_eq!(i.text, "get sword");
        assert_eq!(i.cursor, i.text.len());
        assert_eq!(i.history_suggestion(), None);

        // Editing a recalled command starts a fresh prefix search.
        i.take(false);
        i.insert("get ");
        i.history_older();
        assert_eq!(i.text, "get sword");
        for _ in 0..5 {
            i.backspace();
        }
        i.insert("k");
        assert_eq!(i.history_suggestion(), Some("atana"));
        i.history_older();
        assert_eq!(i.text, "get katana");

        // Turning history completion off disables ghost text and restores unfiltered ↑/↓.
        i.set_history_completion(false);
        i.take(false);
        i.insert("get ");
        assert_eq!(i.history_suggestion(), None);
        assert!(!i.accept_history_suggestion());
        i.history_older();
        assert_eq!(i.text, "get sword");
        i.history_older();
        assert_eq!(i.text, "look north");
        i.history_newer();
        assert_eq!(i.text, "get sword");
        i.history_newer();
        assert_eq!(i.text, "get ");
    }

    #[test]
    fn recalled_until_changed() {
        let mut i = typed("/world Vale");
        i.take(true);
        i.history_older();
        assert!(i.recalled);
        i.right();
        assert!(i.recalled, "moving about isn't a change");
        i.insert("x");
        assert!(!i.recalled);
    }

    #[test]
    fn selection() {
        let mut i = typed("say hello");
        i.select_all();
        assert_eq!(i.selected_text(), Some("say hello"));
        i.insert("w");
        assert_eq!((i.text.as_str(), i.selection()), ("w", None), "typing replaces the selection");
        let mut i = typed("say héllo");
        i.select(Input::word_left);
        assert_eq!(i.selected_text(), Some("héllo"));
        i.select(Input::left);
        assert_eq!(i.selected_text(), Some(" héllo"), "selecting goes on from the same end");
        i.backspace();
        assert_eq!(i.text, "say");
        let mut i = typed("abc");
        i.select(Input::home);
        i.right();
        assert_eq!((i.cursor, i.selection()), (3, None), "→ goes to the end of the selection");
        i.select(Input::left);
        i.delete();
        assert_eq!(i.text, "ab");
    }
}
