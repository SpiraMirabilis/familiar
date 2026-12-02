//! Splits telnet application data into lines and prompts.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// Line bytes in the server's encoding, without CR/LF.
    pub bytes: Vec<u8>,
    /// True if the line ended with GA/EOR (or a prompt timeout) instead of a newline.
    pub prompt: bool,
}

#[derive(Debug, Default)]
pub struct LineSplitter {
    partial: Vec<u8>,
    /// Counts the changes to `partial`.
    changes: u64,
}

/// Maximum bytes accumulated for a single unterminated line before flushing a forced split.
const MAX_LINE_BYTES: usize = 256 * 1024;

impl LineSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Splits `data` on LF and returns the complete lines. CR and NUL are dropped.
    pub fn push(&mut self, data: &[u8]) -> Vec<Line> {
        let mut lines = Vec::new();
        if data.iter().any(|&b| b != b'\r' && b != 0) {
            self.changes += 1;
        }
        for &b in data {
            match b {
                b'\n' => lines.push(Line { bytes: std::mem::take(&mut self.partial), prompt: false }),
                b'\r' | 0 => {}
                _ => {
                    self.partial.push(b);
                    if self.partial.len() >= MAX_LINE_BYTES {
                        let rest = self.partial.split_off(safe_split(&self.partial));
                        lines.push(Line { bytes: std::mem::replace(&mut self.partial, rest), prompt: false });
                    }
                }
            }
        }
        lines
    }

    /// Ends the partial line as a prompt (after GA/EOR). Returns None if there is no partial line.
    pub fn take_prompt(&mut self) -> Option<Line> {
        if self.partial.is_empty() {
            None
        } else {
            self.changes += 1;
            Some(Line { bytes: std::mem::take(&mut self.partial), prompt: true })
        }
    }

    /// The text received since the last newline. Used to show an unterminated prompt without
    /// consuming it.
    pub fn partial(&self) -> &[u8] {
        &self.partial
    }

    /// A number that changes whenever the partial line was added to or ended, even if it ends up
    /// with the same bytes as before (the same prompt again after a command's output).
    pub fn changes(&self) -> u64 {
        self.changes
    }
}

/// Where to cut an overlong line: at its end, or a little before if that would cut a UTF-8
/// character or an escape sequence in two (the first half would be shown as garbage and the
/// second as text).
fn safe_split(bytes: &[u8]) -> usize {
    let mut at = bytes.len();
    // An escape sequence that started in the last few bytes and hasn't ended: CSI ends at a
    // byte from '@' to '~', and other sequences are short enough to treat the same way.
    let tail = at.saturating_sub(64);
    if let Some(esc) = bytes[tail..].iter().rposition(|&b| b == 0x1b) {
        let seq = &bytes[tail + esc + 1..];
        let body = seq.strip_prefix(b"[").unwrap_or(seq);
        let ended = seq.first().is_some_and(|&b| b != b'[' && b != b']') || body.iter().any(|b| (0x40..=0x7e).contains(b));
        if seq.first() != Some(&b']') && !ended && tail + esc > 0 {
            at = tail + esc;
        }
    }
    // A UTF-8 character whose last bytes haven't arrived.
    let start = at.saturating_sub(3);
    for i in (start..at).rev() {
        let b = bytes[i];
        if b & 0xc0 != 0x80 {
            let len = match b {
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                _ => 1,
            };
            if i + len > at && i > 0 {
                at = i;
            }
            break;
        }
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forced_split_keeps_characters_and_escapes_whole() {
        let mut s = LineSplitter::new();
        let mut data = vec![b'a'; MAX_LINE_BYTES - 2];
        data.extend_from_slice("☃ after\n".as_bytes());
        let lines = s.push(&data);
        assert_eq!(lines[0].bytes.len(), MAX_LINE_BYTES - 2);
        assert_eq!(lines[1].bytes, "☃ after".as_bytes());

        let mut data = vec![b'a'; MAX_LINE_BYTES - 4];
        data.extend_from_slice(b"\x1b[38;5;196mred\n");
        let lines = s.push(&data);
        assert_eq!(lines[0].bytes.len(), MAX_LINE_BYTES - 4);
        assert_eq!(lines[1].bytes, b"\x1b[38;5;196mred");

        // A finished sequence at the end is left alone.
        let mut data = vec![b'a'; MAX_LINE_BYTES - 4];
        data.extend_from_slice(b"\x1b[1mbold\n");
        let lines = s.push(&data);
        assert_eq!(lines[0].bytes.len(), MAX_LINE_BYTES);
        assert_eq!(lines[1].bytes, b"bold");
    }

    #[test]
    fn splits_and_strips_cr() {
        let mut s = LineSplitter::new();
        let lines = s.push(b"one\r\ntwo\n\rthr");
        assert_eq!(lines.iter().map(|l| l.bytes.as_slice()).collect::<Vec<_>>(), vec![b"one" as &[u8], b"two"]);
        assert_eq!(s.partial(), b"thr");
        let lines = s.push(b"ee\r\n");
        assert_eq!(lines[0].bytes, b"three");
    }

    #[test]
    fn prompt_takes_partial() {
        let mut s = LineSplitter::new();
        s.push(b"HP: 10> ");
        assert_eq!(s.take_prompt(), Some(Line { bytes: b"HP: 10> ".to_vec(), prompt: true }));
        assert_eq!(s.take_prompt(), None);
    }

    #[test]
    fn empty_lines_are_kept() {
        let mut s = LineSplitter::new();
        assert_eq!(s.push(b"\r\n\r\n").len(), 2);
    }

    #[test]
    fn overly_long_unterminated_line_is_flushed() {
        let mut s = LineSplitter::new();
        let data = vec![b'a'; MAX_LINE_BYTES + 10];
        let lines = s.push(&data);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].bytes.len(), MAX_LINE_BYTES);
        assert_eq!(s.partial().len(), 10);
    }
}
