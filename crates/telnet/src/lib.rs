//! Telnet protocol state machine for MU* clients.
//!
//! Feed raw socket bytes into [`Telnet::feed`]. It returns application events (text, prompts,
//! GMCP messages, option changes) and queues any negotiation replies, which you collect with
//! [`Telnet::take_output`] and write back to the socket.
//!
//! MCCP2 is handled here, because compression can begin in the middle of a read: every byte
//! after `IAC SB COMPRESS2 IAC SE` is compressed, including the rest of the same buffer.

mod lines;

pub use lines::{Line, LineSplitter};

use flate2::{Decompress, FlushDecompress, Status};

pub mod cmd {
    pub const SE: u8 = 240;
    pub const NOP: u8 = 241;
    pub const GA: u8 = 249;
    pub const SB: u8 = 250;
    pub const WILL: u8 = 251;
    pub const WONT: u8 = 252;
    pub const DO: u8 = 253;
    pub const DONT: u8 = 254;
    pub const IAC: u8 = 255;
    pub const EOR: u8 = 239;
}

pub mod opt {
    pub const BINARY: u8 = 0;
    pub const ECHO: u8 = 1;
    pub const SGA: u8 = 3;
    pub const TIMING_MARK: u8 = 6;
    pub const TTYPE: u8 = 24;
    pub const EOR: u8 = 25;
    pub const NAWS: u8 = 31;
    pub const CHARSET: u8 = 42;
    pub const MSSP: u8 = 70;
    pub const MCCP2: u8 = 86;
    pub const GMCP: u8 = 201;
}

/// Human-readable name for common Telnet option codes, for debug logs.
pub fn option_name(option: u8) -> Option<&'static str> {
    Some(match option {
        opt::BINARY => "BINARY",
        opt::ECHO => "ECHO",
        opt::SGA => "SGA",
        opt::TIMING_MARK => "TIMING-MARK",
        opt::TTYPE => "TTYPE",
        opt::EOR => "EOR",
        opt::NAWS => "NAWS",
        opt::CHARSET => "CHARSET",
        opt::MSSP => "MSSP",
        opt::MCCP2 => "MCCP2",
        opt::GMCP => "GMCP",
        _ => return None,
    })
}

const TTYPE_IS: u8 = 0;
const TTYPE_SEND: u8 = 1;
const CHARSET_REQUEST: u8 = 1;
const CHARSET_ACCEPTED: u8 = 2;
const CHARSET_REJECTED: u8 = 3;
const MSSP_VAR: u8 = 1;
const MSSP_VAL: u8 = 2;

/// MTTS capability bits, see <https://tintin.mudhalla.net/protocols/mtts/>.
pub mod mtts {
    pub const ANSI: u32 = 1;
    pub const UTF8: u32 = 4;
    pub const COLORS_256: u32 = 8;
    pub const SCREEN_READER: u32 = 128;
    pub const TRUECOLOR: u32 = 256;
    pub const MSLP: u32 = 1024;
    pub const SSL: u32 = 2048;
}

#[derive(Debug, Clone)]
pub struct TelnetConfig {
    /// First TTYPE reply, the client name.
    pub client_name: String,
    pub client_version: String,
    /// Second TTYPE reply.
    pub terminal_type: String,
    pub mtts: u32,
    pub enable_mccp2: bool,
    pub enable_gmcp: bool,
    /// Package list sent with `Core.Supports.Set` when GMCP turns on.
    pub gmcp_supports: Vec<String>,
    /// Charsets we accept from a CHARSET REQUEST, in order of preference.
    pub charsets: Vec<String>,
}

const MAX_SB_LEN: usize = 256 * 1024;
/// The most a single [`Telnet::feed`] inflates before it returns, with the rest left for the
/// next call (see [`Telnet::has_pending`]). Bounds the work and memory of one call, however well
/// the server's output compresses.
const MAX_INFLATE_PER_FEED: usize = 2 * 1024 * 1024;

impl Default for TelnetConfig {
    fn default() -> Self {
        Self {
            client_name: "MU".into(),
            client_version: env!("CARGO_PKG_VERSION").into(),
            terminal_type: "XTERM-256COLOR".into(),
            mtts: mtts::ANSI | mtts::UTF8 | mtts::COLORS_256 | mtts::TRUECOLOR,
            enable_mccp2: true,
            enable_gmcp: true,
            gmcp_supports: Vec::new(),
            charsets: vec!["UTF-8".into(), "UTF8".into()],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Application data, still in the server's encoding. Contains no telnet commands.
    Data(Vec<u8>),
    /// The server sent GA or EOR, so the text since the last newline is a prompt.
    Prompt,
    Gmcp { package: String, data: String },
    /// Server sent the MSSP variables.
    Mssp(Vec<(String, Vec<String>)>),
    /// Unhandled subnegotiation, passed through for logging.
    Subnegotiation { option: u8, data: Vec<u8> },
    /// The server switched echo on (true) or off. Server-side echo usually means a password prompt.
    ServerEcho(bool),
    /// An option was turned on or off. `local` is true for options we perform (WILL/WONT).
    OptionChanged { option: u8, local: bool, enabled: bool },
    /// The server accepted one of our charsets.
    CharsetChanged(String),
    CompressionStarted,
    CompressionEnded,
    /// The compressed stream was corrupt. What the server sends from here on can't be read (it
    /// keeps compressing until it sees the refusal, and there's no telling where that is in the
    /// stream), so nothing more comes out of [`Telnet::feed`]: the connection should be closed.
    CompressionError(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Data,
    Iac,
    Will,
    Wont,
    Do,
    Dont,
    Sb,
    SbData,
    SbIac,
}

pub struct Telnet {
    config: TelnetConfig,
    state: State,
    sb_option: u8,
    sb_data: Vec<u8>,
    sb_overflow: bool,
    data: Vec<u8>,
    events: Vec<Event>,
    out: Vec<u8>,
    /// Indexed by option code.
    local: [bool; 256],
    remote: [bool; 256],
    inflate: Option<Decompress>,
    /// Compressed bytes not inflated yet, because the last feed reached its limit.
    pending: Vec<u8>,
    /// The last feed stopped at its limit: there may be more to inflate, even with no input.
    more: bool,
    /// The compressed stream broke, so the rest of the connection is unreadable.
    broken: bool,
    ttype_index: usize,
    window_size: Option<(u16, u16)>,
}

impl Telnet {
    pub fn new(config: TelnetConfig) -> Self {
        Self {
            config,
            state: State::Data,
            sb_option: 0,
            sb_data: Vec::new(),
            sb_overflow: false,
            data: Vec::new(),
            events: Vec::new(),
            out: Vec::new(),
            local: [false; 256],
            remote: [false; 256],
            inflate: None,
            pending: Vec::new(),
            more: false,
            broken: false,
            ttype_index: 0,
            window_size: None,
        }
    }

    pub fn config(&self) -> &TelnetConfig {
        &self.config
    }

    pub fn is_local_enabled(&self, option: u8) -> bool {
        self.local[option as usize]
    }

    pub fn is_remote_enabled(&self, option: u8) -> bool {
        self.remote[option as usize]
    }

    pub fn is_compressed(&self) -> bool {
        self.inflate.is_some()
    }

    /// Bytes that must be written to the server (negotiation replies, NAWS, GMCP).
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    /// True if the last [`Telnet::feed`] stopped before it had inflated everything it was given.
    /// Call `feed(&[])` for the next part, until this is false. (Feeding more bytes also carries
    /// on, but then what's held grows.)
    pub fn has_pending(&self) -> bool {
        self.more
    }

    /// True once the compressed stream has broken (see [`Event::CompressionError`]).
    pub fn is_broken(&self) -> bool {
        self.broken
    }

    /// Feeds raw bytes from the socket and returns the events they produced.
    pub fn feed(&mut self, input: &[u8]) -> Vec<Event> {
        if self.broken {
            return Vec::new();
        }
        let held = std::mem::take(&mut self.pending);
        let joined;
        let mut input = if held.is_empty() {
            input
        } else {
            joined = [held.as_slice(), input].concat();
            joined.as_slice()
        };
        // After a feed that stopped at its limit, the decompressor may have output waiting even
        // if there's no input left.
        let mut resume = std::mem::take(&mut self.more);
        while (!input.is_empty() || resume) && !self.broken {
            resume = false;
            if self.inflate.is_some() {
                input = self.feed_compressed(input);
                if self.more {
                    self.pending = input.to_vec();
                    break;
                }
            } else {
                let used = self.parse(input);
                input = &input[used..];
            }
        }
        self.flush_data();
        std::mem::take(&mut self.events)
    }

    /// Inflates as much of `input` as possible and returns whatever comes after the end of the
    /// compressed stream, if it ended, or what's left to inflate if it stopped at the limit for
    /// one feed (`self.more` is set then).
    fn feed_compressed<'a>(&mut self, input: &'a [u8]) -> &'a [u8] {
        let mut buf = [0u8; 16384];
        let mut input = input;
        let mut total_inflated: usize = 0;
        loop {
            let z = self.inflate.as_mut().unwrap();
            let before_in = z.total_in();
            let before_out = z.total_out();
            let result = z.decompress(input, &mut buf, FlushDecompress::None);
            let consumed = (z.total_in() - before_in) as usize;
            let produced = (z.total_out() - before_out) as usize;
            input = &input[consumed..];
            total_inflated = total_inflated.saturating_add(produced);

            // Parse the inflated bytes. If they turn compression off again (they shouldn't), the
            // remaining inflated bytes are still plain telnet, so parse them all.
            let mut plain = &buf[..produced];
            while !plain.is_empty() {
                let used = self.parse(plain);
                plain = &plain[used..];
            }

            match result {
                Ok(Status::StreamEnd) => {
                    self.inflate = None;
                    // The option is off again, as if the server had said WONT: it starts the
                    // next stream (after a copyover, say) by offering WILL, which gets a DO
                    // only if the option isn't still thought to be on.
                    self.remote[opt::MCCP2 as usize] = false;
                    self.flush_data();
                    self.events.push(Event::CompressionEnded);
                    return input;
                }
                Ok(_) => {
                    if input.is_empty() && produced < buf.len() {
                        return input;
                    }
                    if consumed == 0 && produced == 0 {
                        if !input.is_empty() {
                            self.abort_compression("decompressor made no progress".into());
                        }
                        return &input[input.len()..];
                    }
                    if total_inflated >= MAX_INFLATE_PER_FEED {
                        self.more = true;
                        return input;
                    }
                }
                Err(e) => {
                    self.abort_compression(e.to_string());
                    return &input[input.len()..];
                }
            }
        }
    }

    fn abort_compression(&mut self, reason: String) {
        self.inflate = None;
        self.broken = true;
        if self.remote[opt::MCCP2 as usize] {
            self.remote[opt::MCCP2 as usize] = false;
            self.send_cmd(cmd::DONT, opt::MCCP2);
            self.flush_data();
            self.events.push(Event::OptionChanged { option: opt::MCCP2, local: false, enabled: false });
        } else {
            self.flush_data();
        }
        self.events.push(Event::CompressionError(reason));
    }

    fn handle_iac(&mut self, b: u8) {
        self.state = State::Data;
        match b {
            cmd::IAC => self.data.push(cmd::IAC),
            cmd::WILL => self.state = State::Will,
            cmd::WONT => self.state = State::Wont,
            cmd::DO => self.state = State::Do,
            cmd::DONT => self.state = State::Dont,
            cmd::SB => self.state = State::Sb,
            cmd::GA | cmd::EOR => {
                self.flush_data();
                self.events.push(Event::Prompt);
            }
            _ => {} // NOP, AYT, etc.
        }
    }

    fn push_sb_byte(&mut self, b: u8) {
        if self.sb_overflow {
            return;
        }
        if self.sb_data.len() >= MAX_SB_LEN {
            self.sb_data.clear();
            self.sb_overflow = true;
        } else {
            self.sb_data.push(b);
        }
    }

    /// Parses uncompressed telnet bytes. Returns how many were used. That is fewer than
    /// `input.len()` only when compression started partway through.
    fn parse(&mut self, input: &[u8]) -> usize {
        for (i, &b) in input.iter().enumerate() {
            match self.state {
                State::Data => {
                    if b == cmd::IAC {
                        self.state = State::Iac;
                    } else {
                        self.data.push(b);
                    }
                }
                State::Iac => self.handle_iac(b),
                State::Will => {
                    self.state = State::Data;
                    self.on_will(b);
                }
                State::Wont => {
                    self.state = State::Data;
                    self.on_wont(b);
                }
                State::Do => {
                    self.state = State::Data;
                    self.on_do(b);
                }
                State::Dont => {
                    self.state = State::Data;
                    self.on_dont(b);
                }
                State::Sb => {
                    self.sb_data.clear();
                    self.sb_overflow = false;
                    if b == cmd::IAC {
                        self.state = State::Iac;
                    } else {
                        self.sb_option = b;
                        self.state = State::SbData;
                    }
                }
                State::SbData => {
                    if b == cmd::IAC {
                        self.state = State::SbIac;
                    } else {
                        self.push_sb_byte(b);
                    }
                }
                State::SbIac => match b {
                    cmd::IAC => {
                        self.push_sb_byte(cmd::IAC);
                        self.state = State::SbData;
                    }
                    cmd::SE => {
                        self.state = State::Data;
                        if self.on_subnegotiation() {
                            return i + 1;
                        }
                    }
                    _ => {
                        // Malformed subnegotiation. Drop it and handle the new IAC command.
                        self.sb_data.clear();
                        self.sb_overflow = false;
                        self.handle_iac(b);
                    }
                },
            }
        }
        input.len()
    }

    fn flush_data(&mut self) {
        if !self.data.is_empty() {
            self.events.push(Event::Data(std::mem::take(&mut self.data)));
        }
    }

    fn wants_remote(&self, option: u8) -> bool {
        match option {
            opt::BINARY | opt::ECHO | opt::SGA | opt::EOR | opt::MSSP => true,
            opt::CHARSET => !self.config.charsets.is_empty(),
            opt::MCCP2 => self.config.enable_mccp2,
            opt::GMCP => self.config.enable_gmcp,
            _ => false,
        }
    }

    fn wants_local(&self, option: u8) -> bool {
        match option {
            opt::BINARY | opt::TTYPE | opt::NAWS => true,
            opt::CHARSET => !self.config.charsets.is_empty(),
            _ => false,
        }
    }

    fn send_cmd(&mut self, command: u8, option: u8) {
        self.out.extend_from_slice(&[cmd::IAC, command, option]);
    }

    fn on_will(&mut self, option: u8) {
        if self.remote[option as usize] {
            return;
        }
        if self.wants_remote(option) {
            self.remote[option as usize] = true;
            self.send_cmd(cmd::DO, option);
            self.remote_enabled(option);
        } else {
            self.send_cmd(cmd::DONT, option);
        }
    }

    fn on_wont(&mut self, option: u8) {
        if !self.remote[option as usize] {
            return;
        }
        self.remote[option as usize] = false;
        self.send_cmd(cmd::DONT, option);
        self.flush_data();
        if option == opt::ECHO {
            self.events.push(Event::ServerEcho(false));
        }
        self.events.push(Event::OptionChanged { option, local: false, enabled: false });
    }

    fn on_do(&mut self, option: u8) {
        // RFC 860: TIMING-MARK is answered with WILL each time without latching state.
        if option == opt::TIMING_MARK {
            self.send_cmd(cmd::WILL, option);
            self.flush_data();
            self.events.push(Event::OptionChanged { option, local: true, enabled: true });
            return;
        }
        if self.local[option as usize] {
            return;
        }
        if self.wants_local(option) {
            self.local[option as usize] = true;
            self.send_cmd(cmd::WILL, option);
            self.flush_data();
            self.events.push(Event::OptionChanged { option, local: true, enabled: true });
            if option == opt::NAWS {
                self.send_naws();
            }
        } else {
            self.send_cmd(cmd::WONT, option);
        }
    }

    fn on_dont(&mut self, option: u8) {
        if !self.local[option as usize] {
            return;
        }
        self.local[option as usize] = false;
        self.send_cmd(cmd::WONT, option);
        if option == opt::TTYPE {
            self.ttype_index = 0;
        }
        self.flush_data();
        self.events.push(Event::OptionChanged { option, local: true, enabled: false });
    }

    fn remote_enabled(&mut self, option: u8) {
        self.flush_data();
        self.events.push(Event::OptionChanged { option, local: false, enabled: true });
        match option {
            opt::ECHO => self.events.push(Event::ServerEcho(true)),
            opt::GMCP => {
                let hello = serde_json::json!({
                    "client": self.config.client_name,
                    "version": self.config.client_version,
                });
                self.send_gmcp("Core.Hello", Some(&hello.to_string()));
                if !self.config.gmcp_supports.is_empty() {
                    let supports = serde_json::to_string(&self.config.gmcp_supports).unwrap();
                    self.send_gmcp("Core.Supports.Set", Some(&supports));
                }
            }
            _ => {}
        }
    }

    /// Handles a finished subnegotiation. Returns true if compression begins now, which means
    /// every byte after this one is compressed.
    fn on_subnegotiation(&mut self) -> bool {
        let overflowed = std::mem::take(&mut self.sb_overflow);
        let data = std::mem::take(&mut self.sb_data);
        if overflowed {
            return false;
        }
        match self.sb_option {
            opt::MCCP2 if self.remote[opt::MCCP2 as usize] && self.inflate.is_none() && data.is_empty() => {
                self.flush_data();
                self.inflate = Some(Decompress::new(true));
                self.events.push(Event::CompressionStarted);
                return true;
            }
            opt::MCCP2 => {}
            opt::GMCP => {
                self.flush_data();
                let text = String::from_utf8_lossy(&data);
                let trimmed = text.trim_start();
                let (package, payload) = match trimmed.split_once(|c: char| c.is_ascii_whitespace()) {
                    Some((p, d)) => (p.to_string(), d.trim_start().to_string()),
                    None => (trimmed.to_string(), String::new()),
                };
                self.events.push(Event::Gmcp { package, data: payload });
            }
            opt::TTYPE if self.local[opt::TTYPE as usize] && data.first() == Some(&TTYPE_SEND) => self.send_ttype(),
            opt::CHARSET if data.first() == Some(&CHARSET_REQUEST) => self.on_charset_request(&data[1..]),
            opt::MSSP => {
                self.flush_data();
                self.events.push(Event::Mssp(parse_mssp(&data)));
            }
            option => {
                self.flush_data();
                self.events.push(Event::Subnegotiation { option, data });
            }
        }
        false
    }

    fn send_ttype(&mut self) {
        let names = [
            // In capitals, as MTTS asks.
            self.config.client_name.to_uppercase(),
            self.config.terminal_type.clone(),
            format!("MTTS {}", self.config.mtts),
        ];
        // Per MTTS, the last value repeats so the server can spot the end of the cycle.
        let name = &names[self.ttype_index.min(names.len() - 1)];
        self.ttype_index = self.ttype_index.saturating_add(1);
        let mut payload = vec![TTYPE_IS];
        payload.extend_from_slice(name.as_bytes());
        self.send_sb(opt::TTYPE, &payload);
    }

    fn on_charset_request(&mut self, data: &[u8]) {
        // An optional "[TTABLE]" prefix plus version byte, then a separator byte, then
        // separator-delimited names.
        let mut data = data;
        if let Some(rest) = data.strip_prefix(b"[TTABLE]") {
            data = rest.get(1..).unwrap_or(&[]);
        }
        let Some((&sep, rest)) = data.split_first() else {
            self.send_sb(opt::CHARSET, &[CHARSET_REJECTED]);
            return;
        };
        let offered: Vec<String> = rest
            .split(|&b| b == sep)
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        let choice = self
            .config
            .charsets
            .iter()
            .find_map(|want| offered.iter().find(|o| o.eq_ignore_ascii_case(want)))
            .cloned();
        match choice {
            Some(name) => {
                let mut payload = vec![CHARSET_ACCEPTED];
                payload.extend_from_slice(name.as_bytes());
                self.send_sb(opt::CHARSET, &payload);
                self.flush_data();
                self.events.push(Event::CharsetChanged(name));
            }
            None => self.send_sb(opt::CHARSET, &[CHARSET_REJECTED]),
        }
    }

    fn send_sb(&mut self, option: u8, payload: &[u8]) {
        self.out.extend_from_slice(&[cmd::IAC, cmd::SB, option]);
        escape_iac_into(payload, &mut self.out);
        self.out.extend_from_slice(&[cmd::IAC, cmd::SE]);
    }

    /// Records the window size and sends NAWS if the server asked for it.
    pub fn set_window_size(&mut self, width: u16, height: u16) {
        if self.window_size == Some((width, height)) {
            return;
        }
        self.window_size = Some((width, height));
        if self.local[opt::NAWS as usize] {
            self.send_naws();
        }
    }

    fn send_naws(&mut self) {
        if let Some((w, h)) = self.window_size {
            let [w1, w2] = w.to_be_bytes();
            let [h1, h2] = h.to_be_bytes();
            self.send_sb(opt::NAWS, &[w1, w2, h1, h2]);
        }
    }

    /// Queues a GMCP message. Returns false if GMCP isn't enabled.
    pub fn send_gmcp(&mut self, package: &str, data: Option<&str>) -> bool {
        if !self.remote[opt::GMCP as usize] {
            return false;
        }
        let mut payload = package.as_bytes().to_vec();
        if let Some(data) = data {
            payload.push(b' ');
            payload.extend_from_slice(data.as_bytes());
        }
        self.send_sb(opt::GMCP, &payload);
        true
    }

    /// Queues a Telnet NOP (`IAC NOP`) keepalive.
    pub fn send_nop(&mut self) {
        self.out.extend_from_slice(&[cmd::IAC, cmd::NOP]);
    }

    /// Queues a line of already-encoded text. Strips embedded CR/LF, escapes IAC, and appends CRLF.
    pub fn send_line(&mut self, text: &[u8]) {
        for &b in text {
            if b == b'\r' || b == b'\n' {
                continue;
            }
            self.out.push(b);
            if b == cmd::IAC {
                self.out.push(cmd::IAC);
            }
        }
        self.out.extend_from_slice(b"\r\n");
    }
}

pub fn escape_iac_into(data: &[u8], out: &mut Vec<u8>) {
    for &b in data {
        out.push(b);
        if b == cmd::IAC {
            out.push(cmd::IAC);
        }
    }
}

fn parse_mssp(data: &[u8]) -> Vec<(String, Vec<String>)> {
    let mut vars: Vec<(String, Vec<String>)> = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let marker = data[i];
        let start = i + 1;
        let mut end = start;
        while end < data.len() && data[end] != MSSP_VAR && data[end] != MSSP_VAL {
            end += 1;
        }
        let text = String::from_utf8_lossy(&data[start..end]).into_owned();
        match marker {
            MSSP_VAR => vars.push((text, Vec::new())),
            MSSP_VAL => {
                if let Some((_, values)) = vars.last_mut() {
                    values.push(text);
                }
            }
            _ => {}
        }
        i = end;
    }
    vars
}

#[cfg(test)]
mod tests {
    use super::cmd::*;
    use super::*;
    use flate2::{Compress, Compression, FlushCompress};

    fn telnet() -> Telnet {
        Telnet::new(TelnetConfig::default())
    }

    fn data_of(events: &[Event]) -> Vec<u8> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Data(d) => Some(d.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn plain_data_and_escaped_iac() {
        let mut t = telnet();
        let ev = t.feed(b"hello \xFF\xFF world");
        assert_eq!(data_of(&ev), b"hello \xFF world");
    }

    #[test]
    fn commands_split_across_reads() {
        let mut t = telnet();
        let mut ev = t.feed(&[b'a', IAC]);
        ev.extend(t.feed(&[WILL]));
        ev.extend(t.feed(&[opt::GMCP, b'b']));
        assert_eq!(data_of(&ev), b"ab");
        assert!(t.is_remote_enabled(opt::GMCP));
    }

    #[test]
    fn refuses_unknown_options_and_does_not_loop() {
        let mut t = telnet();
        t.feed(&[IAC, WILL, 99, IAC, DO, 99]);
        assert_eq!(t.take_output(), vec![IAC, DONT, 99, IAC, WONT, 99]);
        // A repeated request for an already-enabled option gets no reply.
        t.feed(&[IAC, WILL, opt::EOR]);
        assert_eq!(t.take_output(), vec![IAC, DO, opt::EOR]);
        t.feed(&[IAC, WILL, opt::EOR]);
        assert!(t.take_output().is_empty());
    }

    #[test]
    fn ga_and_eor_mark_prompts() {
        let mut t = telnet();
        let ev = t.feed(&[b'>', b' ', IAC, GA, b'x', IAC, EOR]);
        assert_eq!(
            ev,
            vec![Event::Data(b"> ".to_vec()), Event::Prompt, Event::Data(b"x".to_vec()), Event::Prompt]
        );
    }

    #[test]
    fn gmcp_enable_sends_hello_and_parses_messages() {
        let mut t = Telnet::new(TelnetConfig {
            client_name: "Test".into(),
            client_version: "1".into(),
            gmcp_supports: vec!["Char 1".into()],
            ..Default::default()
        });
        t.feed(&[IAC, WILL, opt::GMCP]);
        let out = t.take_output();
        let text = String::from_utf8_lossy(&out);
        assert!(out.starts_with(&[IAC, DO, opt::GMCP]));
        assert!(text.contains(r#"Core.Hello {"client":"Test","version":"1"}"#));
        assert!(text.contains(r#"Core.Supports.Set ["Char 1"]"#));

        // An escaped IAC inside the payload must survive (BeipMU drops such messages).
        let mut msg = vec![IAC, SB, opt::GMCP];
        msg.extend_from_slice(b"Char.Vitals {\"hp\":10,\"raw\":\"");
        msg.extend_from_slice(&[IAC, IAC]);
        msg.extend_from_slice(b"\"}");
        msg.extend_from_slice(&[IAC, SE]);
        let ev = t.feed(&msg);
        assert_eq!(
            ev,
            vec![Event::Gmcp { package: "Char.Vitals".into(), data: "{\"hp\":10,\"raw\":\"\u{FFFD}\"}".into() }]
        );
    }

    #[test]
    fn gmcp_without_payload() {
        let mut t = telnet();
        t.feed(&[IAC, WILL, opt::GMCP]);
        let mut msg = vec![IAC, SB, opt::GMCP];
        msg.extend_from_slice(b"Core.Ping");
        msg.extend_from_slice(&[IAC, SE]);
        assert_eq!(t.feed(&msg), vec![Event::Gmcp { package: "Core.Ping".into(), data: String::new() }]);
    }

    #[test]
    fn ttype_cycles_then_repeats_last() {
        let mut t = telnet();
        t.feed(&[IAC, DO, opt::TTYPE]);
        t.take_output();
        let send = [IAC, SB, opt::TTYPE, TTYPE_SEND, IAC, SE];
        let mut replies = Vec::new();
        for _ in 0..4 {
            t.feed(&send);
            let out = t.take_output();
            replies.push(String::from_utf8_lossy(&out[4..out.len() - 2]).into_owned());
        }
        let mtts = format!("MTTS {}", TelnetConfig::default().mtts);
        assert_eq!(replies, vec!["MU".to_string(), "XTERM-256COLOR".into(), mtts.clone(), mtts]);
    }

    #[test]
    fn naws_sent_on_enable_and_resize() {
        let mut t = telnet();
        t.set_window_size(80, 24);
        assert!(t.take_output().is_empty());
        t.feed(&[IAC, DO, opt::NAWS]);
        assert_eq!(t.take_output(), vec![IAC, WILL, opt::NAWS, IAC, SB, opt::NAWS, 0, 80, 0, 24, IAC, SE]);
        // A width of 255 has to be escaped.
        t.set_window_size(255, 24);
        assert_eq!(t.take_output(), vec![IAC, SB, opt::NAWS, 0, 255, 255, 0, 24, IAC, SE]);
    }

    #[test]
    fn charset_request_accepts_utf8() {
        let mut t = telnet();
        t.feed(&[IAC, WILL, opt::CHARSET]);
        t.take_output();
        let mut req = vec![IAC, SB, opt::CHARSET, CHARSET_REQUEST];
        req.extend_from_slice(b" ISO-8859-1 utf-8");
        req.extend_from_slice(&[IAC, SE]);
        let ev = t.feed(&req);
        assert_eq!(ev, vec![Event::CharsetChanged("utf-8".into())]);
        let mut expected = vec![IAC, SB, opt::CHARSET, CHARSET_ACCEPTED];
        expected.extend_from_slice(b"utf-8");
        expected.extend_from_slice(&[IAC, SE]);
        assert_eq!(t.take_output(), expected);
    }

    #[test]
    fn charset_request_rejects_unknown() {
        let mut t = telnet();
        let mut req = vec![IAC, SB, opt::CHARSET, CHARSET_REQUEST];
        req.extend_from_slice(b";KOI8-R");
        req.extend_from_slice(&[IAC, SE]);
        t.feed(&req);
        assert_eq!(t.take_output(), vec![IAC, SB, opt::CHARSET, CHARSET_REJECTED, IAC, SE]);
    }

    #[test]
    fn server_echo_events() {
        let mut t = telnet();
        let ev = t.feed(&[IAC, WILL, opt::ECHO]);
        assert!(ev.contains(&Event::ServerEcho(true)));
        let ev = t.feed(&[IAC, WONT, opt::ECHO]);
        assert!(ev.contains(&Event::ServerEcho(false)));
    }

    #[test]
    fn mssp_parsing() {
        let mut t = telnet();
        let mut msg = vec![IAC, SB, opt::MSSP];
        msg.extend_from_slice(b"\x01NAME\x02Test MUD\x01PORT\x024000\x024001");
        msg.extend_from_slice(&[IAC, SE]);
        let ev = t.feed(&msg);
        assert_eq!(
            ev,
            vec![Event::Mssp(vec![
                ("NAME".into(), vec!["Test MUD".into()]),
                ("PORT".into(), vec!["4000".into(), "4001".into()]),
            ])]
        );
    }

    fn compress(data: &[u8], finish: bool) -> Vec<u8> {
        let mut c = Compress::new(Compression::default(), true);
        let mut out = Vec::with_capacity(data.len() + 64);
        let flush = if finish { FlushCompress::Finish } else { FlushCompress::Sync };
        c.compress_vec(data, &mut out, flush).unwrap();
        out
    }

    #[test]
    fn mccp2_starts_mid_buffer() {
        let mut t = telnet();
        t.feed(&[IAC, WILL, opt::MCCP2]);
        assert_eq!(t.take_output(), vec![IAC, DO, opt::MCCP2]);

        let mut stream = b"before ".to_vec();
        stream.extend_from_slice(&[IAC, SB, opt::MCCP2, IAC, SE]);
        let mut inner = b"compressed ".to_vec();
        inner.extend_from_slice(&[IAC, GA]);
        stream.extend_from_slice(&compress(&inner, true));
        stream.extend_from_slice(b"after");

        let ev = t.feed(&stream);
        assert_eq!(
            ev,
            vec![
                Event::Data(b"before ".to_vec()),
                Event::CompressionStarted,
                Event::Data(b"compressed ".to_vec()),
                Event::Prompt,
                Event::CompressionEnded,
                Event::Data(b"after".to_vec()),
            ]
        );
        assert!(!t.is_compressed());
    }

    #[test]
    fn mccp2_byte_at_a_time() {
        let mut t = telnet();
        t.feed(&[IAC, WILL, opt::MCCP2]);
        let mut stream = vec![IAC, SB, opt::MCCP2, IAC, SE];
        let text: Vec<u8> = (0..2000).map(|i| b'a' + (i % 26) as u8).collect();
        stream.extend_from_slice(&compress(&text, false));
        let mut got = Vec::new();
        for b in stream {
            got.extend(data_of(&t.feed(&[b])));
        }
        assert_eq!(got, text);
        assert!(t.is_compressed());
    }

    #[test]
    fn mccp2_corrupt_stream() {
        let mut t = telnet();
        t.feed(&[IAC, WILL, opt::MCCP2]);
        let mut stream = vec![IAC, SB, opt::MCCP2, IAC, SE];
        stream.extend_from_slice(b"definitely not zlib");
        let ev = t.feed(&stream);
        assert!(matches!(ev.last(), Some(Event::CompressionError(_))));
        assert!(!t.is_compressed());
    }

    #[test]
    fn send_line_escapes_iac() {
        let mut t = telnet();
        t.send_line(b"a\xFFb");
        assert_eq!(t.take_output(), b"a\xFF\xFFb\r\n");
    }

    #[test]
    fn highly_compressed_output_is_inflated_in_bounded_steps() {
        let mut t = telnet();
        t.feed(&[IAC, WILL, opt::MCCP2]);
        t.take_output();
        // Compresses to a few kilobytes: one read from the socket.
        let mut text = vec![b' '; 3 * MAX_INFLATE_PER_FEED + 12345];
        text.extend_from_slice(b"the end");
        let mut stream = vec![IAC, SB, opt::MCCP2, IAC, SE];
        stream.extend_from_slice(&compress(&text, false));
        let mut got = 0;
        let mut steps = 1;
        let mut ev = t.feed(&stream);
        loop {
            assert!(!ev.iter().any(|e| matches!(e, Event::CompressionError(_))));
            let data = data_of(&ev);
            assert!(data.len() <= MAX_INFLATE_PER_FEED + 16384, "one feed inflated {}", data.len());
            got += data.len();
            if got == text.len() {
                assert!(data.ends_with(b"the end"));
            }
            if !t.has_pending() {
                break;
            }
            ev = t.feed(&[]);
            steps += 1;
        }
        assert_eq!(got, text.len());
        assert!(steps >= 3, "{steps}");
        assert!(t.is_compressed());
        assert!(t.take_output().is_empty(), "compression wasn't refused");
        // What arrives while some is held back comes after it.
        let mut rest = vec![b'x'; MAX_INFLATE_PER_FEED + 10];
        rest.extend_from_slice(b"\n");
        let mut c = Compress::new(Compression::default(), true);
        let mut all = text.clone();
        all.extend_from_slice(&rest);
        let mut out = Vec::with_capacity(all.len() + 64);
        c.compress_vec(&all, &mut out, FlushCompress::Sync).unwrap();
        let mut t = telnet();
        t.feed(&[IAC, WILL, opt::MCCP2, IAC, SB, opt::MCCP2, IAC, SE]);
        let (first, second) = out.split_at(out.len() / 2);
        let mut data = data_of(&t.feed(first));
        data.extend(data_of(&t.feed(second)));
        while t.has_pending() {
            data.extend(data_of(&t.feed(&[])));
        }
        assert!(data == all);
    }

    #[test]
    fn nothing_is_read_after_a_broken_compressed_stream() {
        let mut t = telnet();
        t.feed(&[IAC, WILL, opt::MCCP2, IAC, SB, opt::MCCP2, IAC, SE]);
        t.take_output();
        let ev = t.feed(b"definitely not zlib");
        assert!(matches!(ev.last(), Some(Event::CompressionError(_))));
        assert!(t.is_broken());
        assert_eq!(t.take_output(), vec![IAC, DONT, opt::MCCP2]);
        // The server is still compressing: these bytes mean nothing, and must not be answered.
        assert!(t.feed(&[b'x', IAC, DO, opt::TTYPE, IAC, SB, 1, 2]).is_empty());
        assert!(t.take_output().is_empty());
    }

    #[test]
    fn mccp2_starts_again_after_the_stream_ends() {
        let mut t = telnet();
        t.feed(&[IAC, WILL, opt::MCCP2]);
        assert_eq!(t.take_output(), vec![IAC, DO, opt::MCCP2]);
        let mut stream = vec![IAC, SB, opt::MCCP2, IAC, SE];
        stream.extend_from_slice(&compress(b"before the copyover\n", true));
        // A new stream without a new offer isn't one.
        stream.extend_from_slice(&[IAC, SB, opt::MCCP2, IAC, SE]);
        stream.extend_from_slice(b"plain\n");
        let ev = t.feed(&stream);
        assert_eq!(data_of(&ev), b"before the copyover\nplain\n");
        assert!(ev.contains(&Event::CompressionEnded));
        assert!(!t.is_compressed() && !t.is_remote_enabled(opt::MCCP2));
        // The server offers it again, and is told yes again.
        t.feed(&[IAC, WILL, opt::MCCP2]);
        assert_eq!(t.take_output(), vec![IAC, DO, opt::MCCP2]);
        let mut stream = vec![IAC, SB, opt::MCCP2, IAC, SE];
        stream.extend_from_slice(&compress(b"after\n", false));
        let ev = t.feed(&stream);
        assert_eq!(data_of(&ev), b"after\n");
        assert!(t.is_compressed());
    }

    #[test]
    fn nested_mccp2_start_inside_compressed_stream_is_ignored() {
        let mut t = telnet();
        t.feed(&[IAC, WILL, opt::MCCP2]);
        let mut inner = b"hi ".to_vec();
        inner.extend_from_slice(&[IAC, SB, opt::MCCP2, IAC, SE]);
        inner.extend_from_slice(b"still ok");
        let mut stream = vec![IAC, SB, opt::MCCP2, IAC, SE];
        stream.extend_from_slice(&compress(&inner, true));
        let ev = t.feed(&stream);
        assert_eq!(data_of(&ev), b"hi still ok");
        assert!(!ev.iter().any(|e| matches!(e, Event::CompressionError(_))));
    }

    #[test]
    fn oversized_and_malformed_subnegotiations_stay_bounded_and_in_sync() {
        let mut t = telnet();
        let mut stream = vec![IAC, SB, opt::GMCP];
        stream.extend(std::iter::repeat_n(b'x', MAX_SB_LEN + 1024));
        stream.extend_from_slice(&[IAC, SE]);
        stream.extend_from_slice(b"after");
        let ev = t.feed(&stream);
        assert_eq!(data_of(&ev), b"after");
        assert!(!ev.iter().any(|e| matches!(e, Event::Gmcp { .. })));

        // Malformed SB interrupted by IAC WILL ECHO must not leak ECHO byte into text.
        let ev = t.feed(&[IAC, SB, opt::GMCP, b'a', IAC, WILL, opt::ECHO, b'z']);
        assert!(ev.contains(&Event::ServerEcho(true)));
        assert_eq!(data_of(&ev), b"z");

        // Missing option byte (IAC SB IAC SE) must not get stuck swallowing text.
        let ev = t.feed(&[IAC, SB, IAC, SE, b'o', b'k']);
        assert_eq!(data_of(&ev), b"ok");
    }

    #[test]
    fn unnegotiated_ttype_is_ignored() {
        let mut t = telnet();
        t.feed(&[IAC, SB, opt::TTYPE, TTYPE_SEND, IAC, SE]);
        assert!(t.take_output().is_empty());
    }

    #[test]
    fn charset_declined_when_no_charsets_configured() {
        let mut t = Telnet::new(TelnetConfig { charsets: Vec::new(), ..TelnetConfig::default() });
        t.feed(&[IAC, WILL, opt::CHARSET, IAC, DO, opt::CHARSET]);
        assert_eq!(t.take_output(), vec![IAC, DONT, opt::CHARSET, IAC, WONT, opt::CHARSET]);
    }

    #[test]
    fn send_line_strips_embedded_crlf_and_timing_mark_answers_each_time() {
        let mut t = telnet();
        t.send_line(b"say hi\r\ninjected\nmore");
        assert_eq!(t.take_output(), b"say hiinjectedmore\r\n");

        t.send_nop();
        assert_eq!(t.take_output(), vec![IAC, NOP]);

        t.feed(&[IAC, DO, opt::TIMING_MARK, IAC, DO, opt::TIMING_MARK]);
        assert_eq!(t.take_output(), vec![IAC, WILL, opt::TIMING_MARK, IAC, WILL, opt::TIMING_MARK]);
    }
}
