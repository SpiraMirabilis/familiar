//! A program running on a pseudo-terminal with its screen kept by a terminal emulator, so an
//! editor or agent can live in a pane instead of taking over the whole terminal.

use std::io::{Read, Write};

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use tokio::sync::mpsc::UnboundedSender;
use vt100::{MouseProtocolEncoding, MouseProtocolMode};

/// Lines of scrollback kept for programs running on the normal screen (LLM agents, shells).
/// Editors use the alternate screen, which has no scrollback.
const SCROLLBACK: usize = 10_000;

pub enum PtyEvent {
    Output(Vec<u8>),
    /// The program ended; true if it reported success.
    Exited(bool),
}

/// Events from the programs, each with the id it was started with.
pub type PtySender = UnboundedSender<(u64, PtyEvent)>;

/// A cell in a terminal's scrollback + live screen, addressed by a stable row index (0 is the
/// first line printed on the normal screen; on the alternate screen, it's the screen row) and a
/// 0-based column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TermPos {
    pub row: usize,
    pub col: u16,
}

/// Text selected with the mouse in a [`Term`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermSelection {
    pub anchor: TermPos,
    pub head: TermPos,
}

impl TermSelection {
    /// The first and last cells, in reading order (inclusive).
    pub fn ends(&self) -> (TermPos, TermPos) {
        if self.anchor <= self.head { (self.anchor, self.head) } else { (self.head, self.anchor) }
    }

    /// Whether cell `(row, col)` is inside the selection.
    pub fn contains(&self, row: usize, col: u16) -> bool {
        let (lo, hi) = self.ends();
        let pos = TermPos { row, col };
        pos >= lo && pos <= hi
    }
}

/// Answers to what programs ask the terminal, waiting to be sent back to them, plus a count of
/// normal-screen rows evicted from the top of scrollback so selections stay anchored to text.
#[derive(Default)]
struct Replies {
    bytes: Vec<u8>,
    evicted: usize,
    /// A cursor movement the emulator doesn't know, as one it does: see [`process`].
    moved: Vec<u8>,
    /// The kitty keyboard protocol's flags, as the program pushed them (the last is current).
    kitty: Vec<u16>,
    /// xterm's modifyOtherKeys level, if the program set one.
    modify_other_keys: u16,
}

/// Feeds a program's output to the emulator, with the tab movements it leaves out (`CSI n Z`
/// back, `CSI n I` forward). Programs that draw with relative movements (Bubble Tea's renderer
/// does) lose their place for good when one is dropped, and draw rows away from where they should.
fn process(parser: &mut vt100::Parser<Replies>, bytes: &[u8]) {
    // The emulator reports a sequence it doesn't know but can't be told to move the cursor, so
    // stop after each byte that could end one and say where the cursor goes in terms it knows.
    for chunk in bytes.split_inclusive(|b| matches!(b, b'Z' | b'I')) {
        parser.process(chunk);
        let moved = std::mem::take(&mut parser.callbacks_mut().moved);
        if !moved.is_empty() {
            parser.process(&moved);
        }
    }
}

impl vt100::Callbacks for Replies {
    fn unhandled_csi(&mut self, screen: &mut vt100::Screen, i1: Option<u8>, _i2: Option<u8>, params: &[&[u16]], c: char) {
        let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        let reply = match (i1, c, first) {
            // Back or forward by tab stops, which are every eight columns.
            (None, 'Z' | 'I', count) => {
                let last = screen.size().1.get() - 1;
                let mut col = screen.cursor_position().1.min(last);
                for _ in 0..count.max(1) {
                    col = if c == 'Z' { col.saturating_sub(1) / 8 * 8 } else { (col / 8 * 8 + 8).min(last) };
                }
                self.moved = format!("\x1b[{}G", col + 1).into_bytes();
                return;
            }
            // How the program wants modified keys sent: the kitty protocol's flags (pushed, set
            // and popped) and xterm's modifyOtherKeys. Only Enter with a modifier is sent that
            // way here, which is what tells Shift+Enter from Enter.
            (Some(b'>'), 'u', flags) => {
                if self.kitty.len() < 32 {
                    self.kitty.push(flags);
                }
                return;
            }
            (Some(b'='), 'u', flags) => {
                match self.kitty.last_mut() {
                    Some(top) => *top = flags,
                    None => self.kitty.push(flags),
                }
                return;
            }
            (Some(b'<'), 'u', count) => {
                let keep = self.kitty.len().saturating_sub(usize::from(count.max(1)));
                self.kitty.truncate(keep);
                return;
            }
            (Some(b'>'), 'm', 4) => {
                self.modify_other_keys = params.get(1).and_then(|p| p.first()).copied().unwrap_or(0);
                return;
            }
            // Device status: fine, and where the cursor is.
            (None, 'n', 5) => "\x1b[0n".to_string(),
            (None, 'n', 6) => {
                let (row, col) = screen.cursor_position();
                format!("\x1b[{};{}R", row + 1, col + 1)
            }
            // What kind of terminal: a VT220 with colour, and a version for those who ask.
            (None, 'c', 0) => "\x1b[?62;22c".to_string(),
            (Some(b'>'), 'c', 0) => "\x1b[>1;10;0c".to_string(),
            _ => return,
        };
        self.bytes.extend_from_slice(reply.as_bytes());
    }

    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        // The default colours. The real ones aren't known here; the client's look is light on dark.
        let color = match params {
            [b"10", b"?"] => "c0c0/c0c0/c0c0",
            [b"11", b"?"] => "0000/0000/0000",
            _ => return,
        };
        self.bytes.extend_from_slice(format!("\x1b]{};rgb:{color}\x1b\\", String::from_utf8_lossy(params[0])).as_bytes());
    }

    fn on_scroll(&mut self, _: vt100::capture::RowContents<'_>, alternate_screen: bool) {
        if !alternate_screen {
            self.evicted += 1;
        }
    }
}

pub struct Term {
    parser: vt100::Parser<Replies>,
    /// What's typed goes to a thread that writes it, so a program that isn't reading (a big
    /// paste into one that's busy) can't stop the client.
    writer: std::sync::mpsc::Sender<Vec<u8>>,
    master: Box<dyn MasterPty + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    /// Columns and rows.
    size: (u16, u16),
}

fn pty_size((cols, rows): (u16, u16)) -> PtySize {
    PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }
}

fn nonzero(n: u16) -> std::num::NonZeroU16 {
    std::num::NonZeroU16::new(n).unwrap_or(std::num::NonZeroU16::MIN)
}

impl Term {
    /// Runs `command` on a new pseudo-terminal of `size` (columns, rows). Its output and exit
    /// arrive on `tx`, tagged with `id`.
    pub fn spawn(command: &std::process::Command, size: (u16, u16), id: u64, tx: PtySender) -> Result<Self, String> {
        let size = (size.0.max(2), size.1.max(2));
        let pair = native_pty_system().openpty(pty_size(size)).map_err(|e| e.to_string())?;
        let mut builder = CommandBuilder::new(command.get_program());
        builder.args(command.get_args());
        match command.get_current_dir() {
            Some(dir) => builder.cwd(dir),
            None => {
                if let Ok(dir) = std::env::current_dir() {
                    builder.cwd(dir);
                }
            }
        }
        for (name, value) in command.get_envs() {
            match value {
                Some(value) => builder.env(name, value),
                None => builder.env_remove(name),
            }
        }
        // What the emulator here understands, whatever the real terminal is.
        builder.env("TERM", "xterm-256color");
        builder.env("COLORTERM", "truecolor");
        for name in ["TERM_PROGRAM", "TERM_PROGRAM_VERSION", "KITTY_WINDOW_ID", "TMUX", "TMUX_PANE"] {
            builder.env_remove(name);
        }
        let mut child = pair.slave.spawn_command(builder).map_err(|e| e.to_string())?;
        drop(pair.slave);
        let mut killer = child.clone_killer();
        let mut reader = match pair.master.try_clone_reader() {
            Ok(r) => r,
            Err(e) => {
                let _ = killer.kill();
                return Err(e.to_string());
            }
        };
        let mut pty_writer = match pair.master.take_writer() {
            Ok(w) => w,
            Err(e) => {
                let _ = killer.kill();
                return Err(e.to_string());
            }
        };
        let (writer, to_write) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            for bytes in to_write {
                if pty_writer.write_all(&bytes).and_then(|()| pty_writer.flush()).is_err() {
                    return;
                }
            }
        });

        let output = tx.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(n) if n > 0 => {
                        if output.send((id, PtyEvent::Output(buf[..n].to_vec()))).is_err() {
                            return;
                        }
                    }
                    _ => return,
                }
            }
        });
        // Reading doesn't end when the program does on every system, so wait for it as well.
        std::thread::spawn(move || {
            let ok = child.wait().is_ok_and(|status| status.success());
            let _ = tx.send((id, PtyEvent::Exited(ok)));
        });
        Ok(Self { parser: vt100::Parser::new_with_callbacks(nonzero(size.1), nonzero(size.0), SCROLLBACK, Replies::default()), writer, master: pair.master, killer, size })
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        process(&mut self.parser, bytes);
        let replies = std::mem::take(&mut self.parser.callbacks_mut().bytes);
        if !replies.is_empty() {
            self.send(&replies);
        }
    }

    /// Sends `bytes` to the running PTY after `delay` (no-op if the terminal closes first).
    pub fn send_delayed(&self, bytes: Vec<u8>, delay: std::time::Duration) {
        let writer = self.writer.clone();
        std::thread::spawn(move || {
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            let _ = writer.send(bytes);
        });
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    /// Whether a mouse click/drag with `modifiers` should go to the running program rather than
    /// start a terminal text selection.
    pub fn takes_mouse(&self, modifiers: KeyModifiers) -> bool {
        self.screen().mouse_protocol_mode() != MouseProtocolMode::None && !modifiers.contains(KeyModifiers::SHIFT)
    }

    /// The stable row index of visual row 0 on screen.
    pub fn top_row(&self) -> usize {
        let screen = self.screen();
        if screen.alternate_screen() {
            0
        } else {
            (self.parser.callbacks().evicted + screen.scrollback_len()).saturating_sub(screen.scrollback())
        }
    }

    /// The stable cell address for visual screen position `(col, row)`.
    pub fn pos_at(&self, col: u16, row: u16) -> TermPos {
        let max_col = self.size.0.saturating_sub(1);
        let max_row = self.size.1.saturating_sub(1);
        TermPos { row: self.top_row() + row.min(max_row) as usize, col: col.min(max_col) }
    }

    /// Extracts the text covered by `selection`, including rows currently outside the viewport in
    /// scrollback. Wrapped lines are joined without inserting a newline.
    pub fn selected_text(&mut self, selection: &TermSelection) -> String {
        let (lo, hi) = selection.ends();
        let (rows, cols) = (self.size.1 as usize, self.size.0);
        let alt = self.screen().alternate_screen();
        let (min_row, max_row, total) = if alt {
            (0, rows.saturating_sub(1), 0)
        } else {
            let evicted = self.parser.callbacks().evicted;
            let total = evicted + self.screen().scrollback_len();
            (evicted, total + rows - 1, total)
        };
        if hi.row < min_row || lo.row > max_row {
            return String::new();
        }
        let start_row = lo.row.max(min_row);
        let end_row = hi.row.min(max_row);
        let saved_scrollback = self.screen().scrollback();

        let mut out = String::new();
        for abs_row in start_row..=end_row {
            let v = if alt {
                abs_row as u16
            } else {
                let top = total - self.screen().scrollback();
                if abs_row < top || abs_row >= top + rows {
                    let wanted = total.saturating_sub(abs_row);
                    self.parser.screen_mut().set_scrollback(wanted);
                }
                let top = total - self.screen().scrollback();
                (abs_row - top) as u16
            };
            let screen = self.screen();
            let mut c0 = if abs_row == lo.row { lo.col.min(cols - 1) } else { 0 };
            if c0 > 0 && screen.cell(v, c0).is_some_and(|c| c.is_wide_continuation()) {
                c0 -= 1;
            }
            let mut c1 = if abs_row == hi.row { hi.col.min(cols - 1) } else { cols - 1 };
            if c1 + 1 < cols && screen.cell(v, c1).is_some_and(|c| c.is_wide()) {
                c1 += 1;
            }
            let width = c1.saturating_sub(c0) + 1;
            let mut text = screen.rows(c0, width).nth(v as usize).unwrap_or_default();
            let wrapped = screen.row_wrapped(v);
            if !wrapped && (abs_row < hi.row || c1 >= cols - 1) {
                let trimmed = text.trim_end_matches(' ').len();
                text.truncate(trimmed);
            }
            out.push_str(&text);
            if abs_row < end_row && !wrapped {
                out.push('\n');
            }
        }

        if !alt {
            self.parser.screen_mut().set_scrollback(saved_scrollback);
        }
        out
    }

    /// Moves through the normal screen's scrollback: positive goes up into older lines, negative
    /// goes down toward the live screen. Does nothing on the alternate screen.
    pub fn scroll_by(&mut self, delta: isize) {
        let screen = self.parser.screen_mut();
        if screen.alternate_screen() {
            return;
        }
        let current = screen.scrollback();
        let next = if delta >= 0 { current.saturating_add(delta as usize) } else { current.saturating_sub(delta.unsigned_abs()) };
        screen.set_scrollback(next);
    }

    /// Jumps back to the live bottom of the screen.
    pub fn scroll_to_bottom(&mut self) {
        self.parser.screen_mut().set_scrollback(0);
    }

    /// Resizes the terminal if `(cols, rows)` differs from its current size. Returns true when it
    /// actually resized.
    pub fn resize(&mut self, cols: u16, rows: u16) -> bool {
        let size = (cols.max(2), rows.max(2));
        if size != self.size {
            self.size = size;
            self.parser.screen_mut().set_size(nonzero(size.1), nonzero(size.0));
            let _ = self.master.resize(pty_size(size));
            true
        } else {
            false
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        let _ = self.writer.send(bytes.to_vec());
    }

    /// Enter with Shift or Ctrl held, which is a new line rather than "send" in the programs
    /// that tell them apart: in the form the program asked for, or else as a line feed (Ctrl+J),
    /// which is a new line to those and Enter to everything else.
    fn modified_enter(&self, key: KeyEvent) -> Option<Vec<u8>> {
        let mods = key.modifiers;
        if key.code != KeyCode::Enter || !mods.intersects(KeyModifiers::SHIFT | KeyModifiers::CONTROL) {
            return None;
        }
        let modifier = 1 + u8::from(mods.contains(KeyModifiers::SHIFT)) + 2 * u8::from(mods.contains(KeyModifiers::ALT)) + 4 * u8::from(mods.contains(KeyModifiers::CONTROL));
        let callbacks = self.parser.callbacks();
        Some(if callbacks.kitty.last().is_some_and(|flags| flags & 1 != 0) {
            format!("\x1b[13;{modifier}u").into_bytes()
        } else if callbacks.modify_other_keys > 0 {
            format!("\x1b[27;{modifier};13~").into_bytes()
        } else if mods.contains(KeyModifiers::ALT) {
            b"\x1b\n".to_vec()
        } else {
            b"\n".to_vec()
        })
    }

    pub fn key(&mut self, key: KeyEvent) {
        let screen = self.screen();
        if !screen.alternate_screen() {
            let page = (self.size.1 as isize - 2).max(1);
            let mods = key.modifiers;
            if mods == KeyModifiers::SHIFT {
                match key.code {
                    KeyCode::PageUp => return self.scroll_by(page),
                    KeyCode::PageDown => return self.scroll_by(-page),
                    KeyCode::Home => return self.parser.screen_mut().set_scrollback(usize::MAX),
                    KeyCode::End => return self.scroll_to_bottom(),
                    _ => {}
                }
            } else if mods.is_empty() && screen.scrollback() > 0 {
                match key.code {
                    KeyCode::PageUp => return self.scroll_by(page),
                    KeyCode::PageDown => return self.scroll_by(-page),
                    _ => {}
                }
            }
        }
        let bytes = self.modified_enter(key).unwrap_or_else(|| encode_key(key, self.screen().application_cursor()));
        if !bytes.is_empty() {
            self.scroll_to_bottom();
            self.send(&bytes);
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.scroll_to_bottom();
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.screen().bracketed_paste() {
            // Strip bracketed-paste delimiters so pasted text cannot break out of paste mode.
            let safe = text.replace("\x1b[200~", "").replace("\x1b[201~", "");
            self.send(format!("\x1b[200~{safe}\x1b[201~").as_bytes());
        } else {
            self.send(text.as_bytes());
        }
    }

    /// A mouse event at `col`, `row` of the program's screen.
    pub fn mouse(&mut self, event: MouseEvent, col: u16, row: u16) {
        let screen = self.screen();
        let (mode, encoding) = (screen.mouse_protocol_mode(), screen.mouse_protocol_encoding());
        let wheel = matches!(event.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown);
        // Without mouse tracking (or with Shift held on the normal screen), the wheel scrolls the
        // terminal's own scrollback on the normal screen, or moves the cursor on the alternate one.
        if mode == MouseProtocolMode::None || (wheel && !screen.alternate_screen() && event.modifiers.contains(KeyModifiers::SHIFT)) {
            if wheel {
                if screen.alternate_screen() {
                    let code = if event.kind == MouseEventKind::ScrollUp { KeyCode::Up } else { KeyCode::Down };
                    let bytes = encode_key(KeyEvent::new(code, KeyModifiers::NONE), screen.application_cursor()).repeat(3);
                    self.send(&bytes);
                } else {
                    let delta = if event.kind == MouseEventKind::ScrollUp { 3 } else { -3 };
                    self.scroll_by(delta);
                }
            }
            return;
        }
        let button = |b: MouseButton| match b {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
        };
        let (mut code, release) = match event.kind {
            MouseEventKind::Down(b) => (button(b), false),
            MouseEventKind::Up(b) if mode != MouseProtocolMode::Press => (button(b), true),
            MouseEventKind::Drag(b) if matches!(mode, MouseProtocolMode::ButtonMotion | MouseProtocolMode::AnyMotion) => (button(b) + 32, false),
            MouseEventKind::Moved if mode == MouseProtocolMode::AnyMotion => (35, false),
            MouseEventKind::ScrollUp => (64, false),
            MouseEventKind::ScrollDown => (65, false),
            _ => return,
        };
        for (modifier, bit) in [(KeyModifiers::SHIFT, 4), (KeyModifiers::ALT, 8), (KeyModifiers::CONTROL, 16)] {
            if event.modifiers.contains(modifier) {
                code += bit;
            }
        }
        let bytes = match encoding {
            MouseProtocolEncoding::Sgr => format!("\x1b[<{code};{};{}{}", col + 1, row + 1, if release { 'm' } else { 'M' }).into_bytes(),
            // The older encodings: a byte each, which runs out at column 223.
            _ if col < 223 && row < 223 => {
                let code = if release { 3 | (code & !3) } else { code };
                vec![0x1b, b'[', b'M', code as u8 + 32, col as u8 + 33, row as u8 + 33]
            }
            _ => return,
        };
        self.send(&bytes);
    }

    pub fn kill(&mut self) {
        let _ = self.killer.kill();
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        self.kill();
    }
}

/// A key as the bytes an xterm would send for it. `application_cursor` is the mode programs set
/// to get `ESC O A` rather than `ESC [ A` for the arrow keys.
pub fn encode_key(key: KeyEvent, application_cursor: bool) -> Vec<u8> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    // ESC [ 1 ; modifier letter, or the short forms without modifiers.
    let letter = |c: char, ss3: bool| match (modifier, ss3) {
        (1, true) => format!("\x1bO{c}"),
        (1, false) => format!("\x1b[{c}"),
        _ => format!("\x1b[1;{modifier}{c}"),
    };
    let tilde = |n: u8| if modifier == 1 { format!("\x1b[{n}~") } else { format!("\x1b[{n};{modifier}~") };
    let escaped = |bytes: &[u8]| {
        let mut out = if alt { vec![0x1b] } else { Vec::new() };
        out.extend_from_slice(bytes);
        out
    };
    let text = match key.code {
        KeyCode::Char(c) => {
            let control = match c {
                _ if !ctrl => None,
                'a'..='z' | 'A'..='Z' => Some(c as u8 & 0x1f),
                '@' | ' ' | '2' => Some(0),
                '[' | '3' => Some(0x1b),
                '\\' | '4' => Some(0x1c),
                ']' | '5' => Some(0x1d),
                '^' | '6' => Some(0x1e),
                '_' | '-' | '/' | '7' => Some(0x1f),
                '?' | '8' => Some(0x7f),
                _ => None,
            };
            return match control {
                Some(byte) => escaped(&[byte]),
                None => escaped(c.encode_utf8(&mut [0; 4]).as_bytes()),
            };
        }
        KeyCode::Enter => return escaped(b"\r"),
        KeyCode::Tab => return escaped(b"\t"),
        KeyCode::Esc => return escaped(b"\x1b"),
        KeyCode::Backspace => return escaped(if ctrl { b"\x08" } else { b"\x7f" }),
        KeyCode::BackTab => "\x1b[Z".to_string(),
        KeyCode::Up => letter('A', application_cursor),
        KeyCode::Down => letter('B', application_cursor),
        KeyCode::Right => letter('C', application_cursor),
        KeyCode::Left => letter('D', application_cursor),
        KeyCode::Home => letter('H', application_cursor),
        KeyCode::End => letter('F', application_cursor),
        KeyCode::Insert => tilde(2),
        KeyCode::Delete => tilde(3),
        KeyCode::PageUp => tilde(5),
        KeyCode::PageDown => tilde(6),
        KeyCode::F(n @ 1..=4) => letter(['P', 'Q', 'R', 'S'][n as usize - 1], true),
        KeyCode::F(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][n as usize - 5]),
        _ => String::new(),
    };
    text.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(code: KeyCode, modifiers: KeyModifiers) -> String {
        String::from_utf8(encode_key(KeyEvent::new(code, modifiers), false)).unwrap()
    }

    #[test]
    fn keys_as_xterm_sends_them() {
        let none = KeyModifiers::NONE;
        assert_eq!(enc(KeyCode::Char('é'), none), "é");
        assert_eq!(enc(KeyCode::Char('c'), KeyModifiers::CONTROL), "\x03");
        assert_eq!(enc(KeyCode::Char('['), KeyModifiers::CONTROL), "\x1b");
        assert_eq!(enc(KeyCode::Char('x'), KeyModifiers::ALT), "\x1bx");
        assert_eq!(enc(KeyCode::Enter, none), "\r");
        assert_eq!(enc(KeyCode::Backspace, none), "\x7f");
        assert_eq!(enc(KeyCode::Up, none), "\x1b[A");
        assert_eq!(enc(KeyCode::Right, KeyModifiers::CONTROL), "\x1b[1;5C");
        assert_eq!(enc(KeyCode::Delete, none), "\x1b[3~");
        assert_eq!(enc(KeyCode::PageUp, KeyModifiers::SHIFT), "\x1b[5;2~");
        assert_eq!(enc(KeyCode::F(1), none), "\x1bOP");
        assert_eq!(enc(KeyCode::F(5), none), "\x1b[15~");
        assert_eq!(encode_key(KeyEvent::new(KeyCode::Up, none), true), b"\x1bOA", "application cursor keys");
    }

    #[cfg(unix)]
    #[test]
    fn modified_enter_is_sent_as_the_program_asked() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "sleep 5"]);
        let mut term = Term::spawn(&command, (40, 5), 1, tx).unwrap();
        let shift_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT);
        assert_eq!(term.modified_enter(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), None);
        assert_eq!(term.modified_enter(shift_enter).unwrap(), b"\n", "a line feed until it asks for more");
        term.feed(b"\x1b[>4;2m");
        assert_eq!(term.modified_enter(shift_enter).unwrap(), b"\x1b[27;2;13~");
        term.feed(b"\x1b[>5u");
        assert_eq!(term.modified_enter(shift_enter).unwrap(), b"\x1b[13;2u");
        assert_eq!(term.modified_enter(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)).unwrap(), b"\x1b[13;5u");
        term.feed(b"\x1b[<1u\x1b[>4m");
        assert_eq!(term.modified_enter(shift_enter).unwrap(), b"\n");
    }

    #[test]
    fn tab_movements_move_the_cursor() {
        let mut parser = vt100::Parser::new_with_callbacks(nonzero(5), nonzero(40), 0, Replies::default());
        let mut at = |bytes: &[u8]| {
            process(&mut parser, bytes);
            parser.screen().cursor_position()
        };
        assert_eq!(at(b"\x1b[2;21H\x1b[Z"), (1, 16), "back to the stop before");
        assert_eq!(at(b"\x1b[2Z"), (1, 0));
        assert_eq!(at(b"\x1b[Z"), (1, 0), "no further than the first column");
        assert_eq!(at(b"\x1b[3I"), (1, 24));
        assert_eq!(at(b"\x1b[9I"), (1, 39), "no further than the last column");
        // A sequence that arrives in two reads.
        assert_eq!(at(b"\x1b["), (1, 39));
        assert_eq!(at(b"Z"), (1, 32));
        // The letters themselves are text, and what follows a movement is drawn from where it went.
        assert_eq!(at(b"\rZIZ\x1b[Zab"), (1, 2));
        assert_eq!(parser.screen().rows(0, 40).nth(1).unwrap(), "abZ");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runs_a_program_and_keeps_its_screen() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut command = std::process::Command::new("sh");
        // It asks the terminal's status, then reads a line: the answer plus what's typed.
        command.args(["-c", "printf 'hello \\033[1mworld\\033[0m\\033[5n'; read -r line; printf \"\\r\\ngot ${#line}\"; exit 3"]);
        let mut term = Term::spawn(&command, (40, 5), 7, tx).unwrap();
        let mut typed = false;
        let mut exit = None;
        while let Ok(Some((id, event))) = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv()).await {
            assert_eq!(id, 7);
            match event {
                PtyEvent::Output(bytes) => term.feed(&bytes),
                PtyEvent::Exited(ok) => exit = Some(ok),
            }
            if !typed && term.screen().contents().contains("hello world") {
                typed = true;
                term.paste("abc\n");
            }
            if exit.is_some() && term.screen().contents().contains("got ") {
                break;
            }
        }
        assert_eq!(exit, Some(false), "a failing exit is reported");
        let screen = term.screen();
        assert!(screen.rows(0, 40).next().unwrap().starts_with("hello world"), "{:?}", screen.contents());
        assert!(screen.cell(0, 6).unwrap().bold() && !screen.cell(0, 0).unwrap().bold());
        // ESC [ 0 n (the answer to its question) and then "abc".
        assert!(screen.contents().contains("got 7"), "{:?}", screen.contents());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn passes_the_commands_environment_and_folder() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let dir = std::env::temp_dir();
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "printf \"$FAMILIAR_TEST_VAR $(pwd)\""]).env("FAMILIAR_TEST_VAR", "here").current_dir(&dir);
        let mut term = Term::spawn(&command, (200, 5), 1, tx).unwrap();
        let mut exited = false;
        while let Ok(Some((_, event))) = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv()).await {
            match event {
                PtyEvent::Output(bytes) => term.feed(&bytes),
                PtyEvent::Exited(_) => exited = true,
            }
            if exited && term.screen().contents().contains("here") {
                break;
            }
        }
        let contents = term.screen().contents();
        let expected = dir.canonicalize().unwrap();
        let name = expected.file_name().unwrap().to_string_lossy();
        assert!(contents.starts_with("here /") && contents.trim_end().ends_with(&*name), "{contents:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn normal_screen_keeps_scrollback_for_wheel_and_keys() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "i=1; while [ $i -le 20 ]; do printf 'line %02d\\r\\n' $i; i=$((i+1)); done; sleep 10"]);
        let mut term = Term::spawn(&command, (40, 5), 1, tx).unwrap();
        while let Ok(Some((_, event))) = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv()).await {
            if let PtyEvent::Output(bytes) = event {
                term.feed(&bytes);
                if term.screen().contents().contains("line 20") {
                    break;
                }
            }
        }
        assert_eq!(term.screen().scrollback(), 0);
        assert!(term.screen().scrollback_len() >= 15);
        assert!(!term.screen().contents().contains("line 01"));

        let wheel = |kind, modifiers| MouseEvent { kind, column: 0, row: 0, modifiers };
        // Mouse wheel scrolls up into older output and back down.
        term.mouse(wheel(MouseEventKind::ScrollUp, KeyModifiers::NONE), 0, 0);
        assert_eq!(term.screen().scrollback(), 3);
        term.mouse(wheel(MouseEventKind::ScrollDown, KeyModifiers::NONE), 0, 0);
        assert_eq!(term.screen().scrollback(), 0);

        // Shift+Home jumps to the oldest line; Shift+End jumps back to the live screen.
        term.key(KeyEvent::new(KeyCode::Home, KeyModifiers::SHIFT));
        assert!(term.screen().contents().contains("line 01"), "{:?}", term.screen().contents());
        assert_eq!(term.screen().scrollback(), term.screen().scrollback_len());
        term.key(KeyEvent::new(KeyCode::End, KeyModifiers::SHIFT));
        assert_eq!(term.screen().scrollback(), 0);
        assert!(term.screen().contents().contains("line 20"));

        // Shift+PageUp scrolls by a page (rows - 2 = 3); plain PageUp keeps paging while scrolled back.
        term.key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::SHIFT));
        assert_eq!(term.screen().scrollback(), 3);
        term.key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert_eq!(term.screen().scrollback(), 6);
        term.key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        assert_eq!(term.screen().scrollback(), 3);

        // Typing a key jumps back to the live bottom.
        term.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        assert_eq!(term.screen().scrollback(), 0);

        // Even if a normal-screen program enables mouse tracking, Shift+wheel still scrolls scrollback.
        term.feed(b"\x1b[?1000h\x1b[?1006h");
        term.mouse(wheel(MouseEventKind::ScrollUp, KeyModifiers::NONE), 0, 0);
        assert_eq!(term.screen().scrollback(), 0, "plain wheel goes to the program when mouse tracking is on");
        term.mouse(wheel(MouseEventKind::ScrollUp, KeyModifiers::SHIFT), 0, 0);
        assert_eq!(term.screen().scrollback(), 3, "Shift+wheel scrolls scrollback");
        term.paste("hi");
        assert_eq!(term.screen().scrollback(), 0, "pasting jumps back to the live bottom");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn alternate_screen_wheel_does_not_scroll_scrollback() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "printf '\\033[?1049hready'; read -r line; printf '\\r\\ngot %d' ${#line}"]);
        let mut term = Term::spawn(&command, (40, 5), 1, tx).unwrap();
        let mut sent = false;
        let mut exited = false;
        while let Ok(Some((_, event))) = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv()).await {
            match event {
                PtyEvent::Output(bytes) => term.feed(&bytes),
                PtyEvent::Exited(_) => exited = true,
            }
            if !sent && term.screen().alternate_screen() && term.screen().contents().contains("ready") {
                sent = true;
                let up = MouseEvent { kind: MouseEventKind::ScrollUp, column: 0, row: 0, modifiers: KeyModifiers::NONE };
                term.mouse(up, 0, 0);
                assert_eq!(term.screen().scrollback(), 0);
                term.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            }
            if exited && term.screen().contents().contains("got ") {
                break;
            }
        }
        // Three Up arrows (`ESC [ A` x 3 = 9 bytes), echoed as ^[[A^[[A^[[A.
        let contents = term.screen().contents();
        assert!(contents.contains("^[[A^[[A^[[A") && contents.contains("got 9"), "{contents:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn selection_copies_across_scrollback_and_wrapped_lines() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "sleep 10"]);
        let mut term = Term::spawn(&command, (10, 4), 1, tx).unwrap();
        let _ = rx.try_recv();

        // Feed 8 numbered lines plus one 14-char line that soft-wraps across 2 rows of width 10.
        for i in 1..=8 {
            term.feed(format!("line {i:02}   \r\n").as_bytes());
        }
        term.feed(b"abcdefghijklmno\r\nend");
        assert!(!term.takes_mouse(KeyModifiers::NONE));

        // Anchor on "end" (bottom live row, col 2 -> 'd'), scroll up into scrollback, drag to "line 02" col 5 -> '0'.
        let anchor = term.pos_at(2, 3);
        term.scroll_by(8);
        let saved = term.screen().scrollback();
        assert!(saved > 0);
        // Visual row 0 is now line 01 or 02; find "line 02" directly by checking top_row.
        let line02_row = 1; // 0-indexed: line 01 is row 0, line 02 is row 1.
        let head = TermPos { row: line02_row, col: 5 };
        let sel = TermSelection { anchor, head };
        assert!(sel.contains(line02_row, 5));
        assert!(!sel.contains(line02_row, 4));
        assert!(sel.contains(anchor.row, 2));
        assert!(!sel.contains(anchor.row, 3));

        let text = term.selected_text(&sel);
        assert_eq!(term.screen().scrollback(), saved, "extracting text restores scrollback offset");
        assert_eq!(text, "02\nline 03\nline 04\nline 05\nline 06\nline 07\nline 08\nabcdefghijklmno\nend");

        // Single-line backward selection on "end" (col 2 back to col 0).
        let single = TermSelection { anchor: TermPos { row: anchor.row, col: 2 }, head: TermPos { row: anchor.row, col: 0 } };
        assert_eq!(term.selected_text(&single), "end");

        // New output arriving keeps the existing selection anchored to the same lines.
        let before = term.selected_text(&sel);
        term.feed(b"\r\nmore 1\r\nmore 2\r\nmore 3");
        assert_eq!(term.selected_text(&sel), before);

        // Mouse-tracking programs take clicks unless Shift is held.
        term.feed(b"\x1b[?1000h\x1b[?1006h");
        assert!(term.takes_mouse(KeyModifiers::NONE));
        assert!(!term.takes_mouse(KeyModifiers::SHIFT));
    }
}
