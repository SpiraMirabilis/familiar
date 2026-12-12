use std::net::SocketAddr;
use std::time::Duration;

use familiar_telnet::{Event as TelnetEvent, LineSplitter, Telnet, TelnetConfig, mtts, opt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::bouncer::{BouncerOptions, BouncerRequest, ClientMsg, Deframer, Frame, ServerMsg, SessionId, TelnetPrefs, WorldSpec};
use crate::{ConnectOptions, Encoding, Stream, connect};

#[derive(Debug, Clone)]
pub struct SessionOptions {
    pub connect: ConnectOptions,
    pub telnet: TelnetConfig,
    pub encoding: Encoding,
    /// Show an unterminated line as a prompt after this much silence. Covers servers that don't
    /// send GA/EOR.
    pub prompt_timeout: Option<Duration>,
    /// Send a keepalive (`IAC NOP`, or bouncer `Ping`) after this much silence. `None` disables.
    pub keepalive: Option<Duration>,
    /// Connect to the world through this bouncer instead of directly.
    pub bouncer: Option<BouncerOptions>,
}

impl SessionOptions {
    pub fn new(connect: ConnectOptions) -> Self {
        Self {
            connect,
            telnet: TelnetConfig::default(),
            encoding: Encoding::default(),
            prompt_timeout: Some(Duration::from_millis(250)),
            keepalive: Some(Duration::from_secs(60)),
            bouncer: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    Connected { addr: SocketAddr },
    /// All output preceding a flush request has reached the transport.
    Flushed,
    /// A complete line, decoded but with ANSI codes still in it.
    Line(String),
    /// A prompt ended by GA/EOR.
    Prompt(String),
    /// Text with no newline yet that has sat for `prompt_timeout`. Usually a prompt. The full
    /// line still arrives later as `Line` if the server finishes it, so the UI should replace,
    /// not append, a shown partial line.
    PartialLine(String),
    Gmcp { package: String, data: String },
    Mssp(Vec<(String, Vec<String>)>),
    /// Telnet option state changed (for protocol debug logging).
    TelnetOption { option: u8, local: bool, enabled: bool },
    /// Unhandled Telnet subnegotiation (for scripts and protocol debug logging).
    Subnegotiation { option: u8, data: Vec<u8> },
    /// Server-side echo is on, so local echo should be off (usually a password prompt).
    ServerEcho(bool),
    EncodingChanged(Encoding),
    Compression(bool),
    /// Informational message about the connection, for the user.
    Notice(String),
    /// The bouncer resumed an already-connected session (sent right before `Connected`).
    BouncerResumed,
    /// A bouncer began (`true`) or finished (`false`) replaying historical backlog.
    Backlog(bool),
    /// The connection is closed. `error` is None for a normal close.
    Disconnected { error: Option<String> },
}

#[derive(Debug, Clone)]
pub enum SessionCommand {
    SendLine(String),
    Flush,
    SendGmcp { package: String, data: Option<String> },
    WindowSize { width: u16, height: u16 },
    /// Change the active encoding for this session.
    SetEncoding(Encoding),
    /// Only does something on a connection through a bouncer.
    Bouncer(BouncerRequest),
    /// Close the connection. Through a bouncer, this detaches: the bouncer stays connected to
    /// the world and keeps what arrives for next time.
    Disconnect,
}

type LatestSize = std::sync::Arc<std::sync::Mutex<Option<(u16, u16)>>>;

#[derive(Debug, Clone)]
pub struct SessionHandle {
    // A queued WindowSize is a wakeup. During a resize drag only its latest value matters.
    latest_size: Option<LatestSize>,
    tx: mpsc::UnboundedSender<SessionCommand>,
}

impl SessionHandle {
    /// A handle that isn't attached to a connection. Commands arrive on the returned receiver.
    /// Useful for tests and for UIs that want to inspect what would be sent.
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<SessionCommand>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { tx, latest_size: None }, rx)
    }

    /// Returns false if the session has already ended.
    pub fn send(&self, command: SessionCommand) -> bool {
        if let SessionCommand::WindowSize { width, height } = command
            && let Some(slot) = &self.latest_size
            && slot.lock().unwrap().replace((width, height)).is_some()
        {
            return !self.tx.is_closed();
        }
        self.tx.send(command).is_ok()
    }

    pub fn send_line(&self, line: impl Into<String>) -> bool {
        self.send(SessionCommand::SendLine(line.into()))
    }

    /// Request a Flushed event once all preceding commands have been written.
    pub fn flush(&self) -> bool {
        self.send(SessionCommand::Flush)
    }

    pub fn send_gmcp(&self, package: impl Into<String>, data: Option<String>) -> bool {
        self.send(SessionCommand::SendGmcp { package: package.into(), data })
    }

    pub fn set_window_size(&self, width: u16, height: u16) -> bool {
        self.send(SessionCommand::WindowSize { width, height })
    }

    pub fn set_encoding(&self, encoding: Encoding) -> bool {
        self.send(SessionCommand::SetEncoding(encoding))
    }

    pub fn bouncer(&self, request: BouncerRequest) -> bool {
        self.send(SessionCommand::Bouncer(request))
    }

    pub fn disconnect(&self) -> bool {
        self.send(SessionCommand::Disconnect)
    }

    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

/// Starts a connection on the current tokio runtime. Events arrive on the returned receiver,
/// ending with [`SessionEvent::Disconnected`]. The receiver can be polled from any executor.
pub fn spawn_session(mut opts: SessionOptions) -> (SessionHandle, crate::Events) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = crate::events::channel();
    if opts.connect.tls {
        opts.telnet.mtts |= mtts::SSL;
    }
    // Don't let CHARSET negotiation override an explicit legacy encoding chosen by the user, and
    // don't tell the server (through MTTS) that UTF-8 is fine: it would be read as that encoding.
    if !matches!(opts.encoding, Encoding::Auto | Encoding::Utf8) {
        opts.telnet.charsets.clear();
        opts.telnet.mtts &= !mtts::UTF8;
    }
    let latest_size = LatestSize::default();
    let slot = latest_size.clone();
    tokio::spawn(async move {
        let error = run(opts, cmd_rx, &event_tx, slot).await.err();
        let _ = event_tx.send(SessionEvent::Disconnected { error });
        event_tx.publish().await;
    });
    (SessionHandle { tx: cmd_tx, latest_size: Some(latest_size) }, event_rx)
}

struct Session<'a> {
    telnet: Telnet,
    lines: LineSplitter,
    encoding: Encoding,
    events: &'a crate::events::Producer,
    latest_size: LatestSize,
    /// Why the connection can't go on, once it can't.
    fatal: Option<String>,
    flush_requests: usize,
}

impl Session<'_> {
    fn emit(&self, event: SessionEvent) {
        let _ = self.events.send(event);
    }

    /// Handles bytes from the world. The telnet parser inflates only so much at a time: while
    /// `self.telnet.has_pending()`, call this again with nothing for the next part.
    fn on_data(&mut self, data: &[u8]) {
        let events = self.telnet.feed(data);
        self.handle(events, true);
    }

    /// Everything the telnet parser is holding back, at once.
    fn drain(&mut self) {
        while self.telnet.has_pending() {
            self.on_data(&[]);
        }
    }

    /// Handles the telnet parser's events. `live` is false for what a bouncer replays: its text
    /// and messages are shown, but the state of a connection that's over (echo off for a
    /// password, a charset) isn't this one's.
    fn handle(&mut self, events: Vec<TelnetEvent>, live: bool) {
        for event in events {
            match event {
                TelnetEvent::Data(bytes) => {
                    for line in self.lines.push(&bytes) {
                        self.emit(SessionEvent::Line(self.encoding.decode(&line.bytes)));
                    }
                }
                TelnetEvent::Prompt => {
                    if let Some(line) = self.lines.take_prompt() {
                        self.emit(SessionEvent::Prompt(self.encoding.decode(&line.bytes)));
                    }
                }
                TelnetEvent::Gmcp { package, data } => self.emit(SessionEvent::Gmcp { package, data }),
                TelnetEvent::Mssp(vars) if live => self.emit(SessionEvent::Mssp(vars)),
                TelnetEvent::Mssp(_) => {}
                TelnetEvent::ServerEcho(_) | TelnetEvent::CharsetChanged(_) | TelnetEvent::CompressionStarted | TelnetEvent::CompressionEnded | TelnetEvent::CompressionError(_)
                    if !live => {}
                TelnetEvent::ServerEcho(on) => self.emit(SessionEvent::ServerEcho(on)),
                TelnetEvent::CharsetChanged(name) => match Encoding::from_name(&name) {
                    Some(encoding) => {
                        self.encoding = encoding;
                        self.emit(SessionEvent::EncodingChanged(encoding));
                    }
                    None => self.emit(SessionEvent::Notice(format!("Server chose unknown charset {name}"))),
                },
                TelnetEvent::CompressionStarted => self.emit(SessionEvent::Compression(true)),
                TelnetEvent::CompressionEnded => self.emit(SessionEvent::Compression(false)),
                // The server goes on compressing until it reads the refusal, and where that
                // happens in the stream can't be known: nothing after this can be read, so the
                // connection ends here rather than showing the rest as garbage.
                TelnetEvent::CompressionError(e) => {
                    self.emit(SessionEvent::Compression(false));
                    self.fatal = Some(format!("MCCP decompression failed: {e}"));
                }
                TelnetEvent::OptionChanged { option, local, enabled } if live => {
                    self.emit(SessionEvent::TelnetOption { option, local, enabled });
                }
                TelnetEvent::Subnegotiation { option, data } if live => {
                    self.emit(SessionEvent::Subnegotiation { option, data });
                }
                TelnetEvent::OptionChanged { .. } | TelnetEvent::Subnegotiation { .. } => {}
            }
        }
    }

    fn on_command(&mut self, command: SessionCommand) {
        match command {
            SessionCommand::Flush => self.flush_requests += 1,
            SessionCommand::SendLine(line) => {
                let bytes = self.encoding.encode(&line);
                self.telnet.send_line(&bytes);
            }
            SessionCommand::SendGmcp { package, data } => {
                if !self.telnet.send_gmcp(&package, data.as_deref()) {
                    self.emit(SessionEvent::Notice(format!("GMCP is not enabled; {package} not sent")));
                }
            }
            SessionCommand::WindowSize { width, height } => {
                let (w, h) = self.latest_size.lock().unwrap().take().unwrap_or((width, height));
                self.telnet.set_window_size(w, h);
            }
            SessionCommand::SetEncoding(encoding) => {
                self.encoding = encoding;
                self.emit(SessionEvent::EncodingChanged(encoding));
            }
            SessionCommand::Bouncer(_) => self.emit(SessionEvent::Notice("Not connected through a bouncer".into())),
            SessionCommand::Disconnect => {}
        }
    }
}

const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Waits for `fut` while still honoring `Disconnect` or a dropped command channel.
async fn cancellable<T>(
    fut: impl std::future::Future<Output = Result<T, String>>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
    queued: &mut Vec<SessionCommand>,
) -> Result<Option<T>, String> {
    tokio::pin!(fut);
    loop {
        tokio::select! {
            res = &mut fut => return res.map(Some),
            cmd = commands.recv() => match cmd {
                None | Some(SessionCommand::Disconnect) => return Ok(None),
                Some(size @ SessionCommand::WindowSize { .. }) => {
                    queued.retain(|c| !matches!(c, SessionCommand::WindowSize { .. }));
                    queued.push(size);
                }
                Some(other) => queued.push(other),
            },
        }
    }
}

async fn run(
    opts: SessionOptions,
    mut commands: mpsc::UnboundedReceiver<SessionCommand>,
    events: &crate::events::Producer,
    latest_size: LatestSize,
) -> Result<(), String> {
    let target = opts.bouncer.as_ref().map_or(&opts.connect, |b| &b.connect);
    let mut pre_commands = Vec::new();
    let Some((mut stream, addr)) = cancellable(async { connect(target).await.map_err(|e| e.to_string()) }, &mut commands, &mut pre_commands).await? else {
        return Ok(());
    };
    let mut bouncer = match &opts.bouncer {
        Some(b) => {
            let wait = opts.connect.timeout.max(Duration::from_secs(30));
            // The size the window has now, if it has been said, for the bouncer to give the world.
            let naws = *latest_size.lock().unwrap();
            let open = async {
                tokio::time::timeout(wait, BouncerLink::open(&mut stream, &opts, b, naws, events))
                    .await
                    .map_err(|_| "the bouncer didn't answer".to_string())?
            };
            let Some(link) = cancellable(open, &mut commands, &mut pre_commands).await? else {
                let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, stream.shutdown()).await;
                return Ok(());
            };
            Some(link)
        }
        None => None,
    };
    if bouncer.as_ref().is_some_and(|link| link.resumed) && events.send(SessionEvent::BouncerResumed).is_err() {
        return Ok(());
    }
    if events.send(SessionEvent::Connected { addr }).is_err() {
        return Ok(());
    }

    let mut session = Session {
        telnet: Telnet::new(opts.telnet.clone()),
        lines: LineSplitter::new(),
        encoding: opts.encoding,
        events,
        latest_size,
        fatal: None,
        flush_requests: 0,
    };
    for command in pre_commands {
        match command {
            SessionCommand::Bouncer(request) if bouncer.is_some() => bouncer.as_mut().unwrap().request(request),
            other => session.on_command(other),
        }
    }
    // Drain any frames that arrived in the same TCP read as ServerMsg::Attached.
    if let Some(link) = bouncer.as_mut()
        && !link.frames.is_empty()
        && !link.on_read(&[], &mut session)?
    {
        return Ok(());
    }

    // Reading and writing go on side by side: a server that has stopped reading mustn't stop
    // this end from reading (or from being told to disconnect) while what's to be sent waits.
    let (mut reader, mut writer) = tokio::io::split(stream);
    let mut out: Vec<u8> = Vec::new();
    let mut need_flush = false;
    // When the oldest unsent bytes last got anywhere.
    let mut write_progress: Option<tokio::time::Instant> = None;
    // Last read or write activity, for application-level keepalives.
    let mut last_activity = tokio::time::Instant::now();
    let mut buf = vec![0u8; 16384];
    let mut partial_shown = false;

    loop {
        if events.is_closed() {
            break;
        }
        if let Some(error) = session.fatal.take() {
            return Err(error);
        }
        collect_output(&mut session.telnet, bouncer.as_mut(), &mut out);
        if out.is_empty() && !need_flush {
            write_progress = None;
            for _ in 0..std::mem::take(&mut session.flush_requests) {
                session.emit(SessionEvent::Flushed);
            }
        } else if write_progress.is_none() {
            write_progress = Some(tokio::time::Instant::now());
        }
        if !events.publish().await { break; }
        let prompt_wait = match opts.prompt_timeout {
            Some(t) if !partial_shown && !session.lines.partial().is_empty() => Some(t),
            _ => None,
        };
        // Compressed output still to inflate comes before reading more, a part at a time with
        // the other tasks (whoever takes the events) given a turn in between.
        let inflating = session.telnet.has_pending();
        tokio::select! {
            read = reader.read(&mut buf), if !inflating => match read {
                // A TLS server that closes without saying so is still a server that closed.
                Ok(0) => {
                    end_partial(&mut session);
                    if bouncer.is_some() {
                        return Err("the bouncer closed the connection".into());
                    }
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && bouncer.is_none() => {
                    end_partial(&mut session);
                    break;
                }
                Ok(n) => {
                    last_activity = tokio::time::Instant::now();
                    let before = session.lines.changes();
                    match bouncer.as_mut() {
                        Some(link) => {
                            if !link.on_read(&buf[..n], &mut session)? {
                                break;
                            }
                        }
                        None => session.on_data(&buf[..n]),
                    }
                    // Not a comparison of the bytes: after a command the same prompt arrives
                    // again, and it has to be shown again.
                    if session.lines.changes() != before {
                        partial_shown = false;
                    }
                }
                // What the server said last (often why it's closing) may have no newline.
                Err(e) => {
                    end_partial(&mut session);
                    return Err(e.to_string());
                }
            },
            _ = tokio::task::yield_now(), if inflating => {
                let before = session.lines.changes();
                session.on_data(&[]);
                if session.lines.changes() != before {
                    partial_shown = false;
                }
            }
            command = commands.recv() => match command {
                None | Some(SessionCommand::Disconnect) => {
                    if let Some(link) = bouncer.as_mut() {
                        link.send(&ClientMsg::Detach { session: link.session });
                        collect_output(&mut session.telnet, bouncer.as_mut(), &mut out);
                    }
                    let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, async {
                        if bouncer.is_some() {
                            let _ = writer.write_all(&out).await;
                            let _ = writer.flush().await;
                        }
                        writer.shutdown().await
                    })
                    .await;
                    break;
                }
                Some(SessionCommand::Bouncer(request)) if bouncer.is_some() => {
                    bouncer.as_mut().unwrap().request(request);
                }
                Some(command) => session.on_command(command),
            },
            // One step of sending: more of what's waiting, or the flush once it has all gone.
            wrote = async {
                if out.is_empty() { writer.flush().await.map(|()| None) } else { writer.write(&out).await.map(Some) }
            }, if !out.is_empty() || need_flush => match wrote {
                Ok(Some(0)) => return Err("the connection closed while writing to the server".into()),
                Ok(Some(n)) => {
                    out.drain(..n);
                    need_flush = true;
                    let now = tokio::time::Instant::now();
                    write_progress = Some(now);
                    last_activity = now;
                }
                Ok(None) => need_flush = false,
                Err(e) => return Err(e.to_string()),
            },
            _ = tokio::time::sleep_until(write_progress.unwrap_or_else(tokio::time::Instant::now) + WRITE_TIMEOUT), if write_progress.is_some() => {
                return Err("timed out writing to the server".into());
            }
            _ = tokio::time::sleep(prompt_wait.unwrap_or_default()), if prompt_wait.is_some() => {
                let text = session.encoding.decode_partial(session.lines.partial());
                session.emit(SessionEvent::PartialLine(text));
                partial_shown = true;
            }
            _ = tokio::time::sleep_until(last_activity + opts.keepalive.unwrap_or_default()), if opts.keepalive.is_some() => {
                match bouncer.as_mut() {
                    Some(link) => link.ping(),
                    None => session.telnet.send_nop(),
                }
                last_activity = tokio::time::Instant::now();
            }
        }
    }
    Ok(())
}

/// Ends the text since the last newline as a prompt, when no more is coming. Also when it has
/// been shown as a partial line: that was provisional, and this is what replaces it.
fn end_partial(session: &mut Session) {
    if let Some(line) = session.lines.take_prompt() {
        session.emit(SessionEvent::Prompt(session.encoding.decode(&line.bytes)));
    }
}

/// Moves what's waiting to be sent (through the bouncer, as frames) to the end of `out`.
fn collect_output(telnet: &mut Telnet, bouncer: Option<&mut BouncerLink>, out: &mut Vec<u8>) {
    let bytes = telnet.take_output();
    match bouncer {
        Some(link) => {
            link.data(&bytes);
            out.append(&mut link.out);
        }
        None => out.extend_from_slice(&bytes),
    }
}

/// The state of a connection through a bouncer, once attached to a session.
struct BouncerLink {
    session: SessionId,
    /// True when reattaching to an existing live world session (so the world didn't see a new
    /// connection and won't negotiate MCP on its own).
    resumed: bool,
    frames: Deframer,
    /// Encoded frames waiting to be written.
    out: Vec<u8>,
    next_req: u64,
    /// When the last replayed backlog chunk arrived at the bouncer, while replaying.
    backlog_at: Option<i64>,
    /// Reads the replayed backlog, apart from the live connection's parser: the negotiation in
    /// it is history, and mustn't be answered or change what this connection thinks is on.
    backlog_telnet: Telnet,
}

/// A gap this long in the replayed backlog gets a timestamp.
const BACKLOG_GAP_MS: i64 = 5 * 60 * 1000;

impl BouncerLink {
    /// Logs in to the bouncer and attaches to (or creates) the session for this world and
    /// character.
    async fn open(
        stream: &mut Box<dyn Stream>,
        opts: &SessionOptions,
        bouncer: &BouncerOptions,
        naws: Option<(u16, u16)>,
        events: &crate::events::Producer,
    ) -> Result<Self, String> {
        let mut frames = Deframer::default();
        match read_control(stream, &mut frames).await? {
            ServerMsg::Hello { protocol: 1, .. } => {}
            ServerMsg::Hello { protocol, server } => {
                return Err(format!("the bouncer ({server}) speaks protocol {protocol}, but this client only knows version 1"));
            }
            other => return Err(format!("the bouncer didn't say hello ({other:?})")),
        }
        let client = format!("{}/{}", opts.telnet.client_name, opts.telnet.client_version);
        let auth = ClientMsg::Auth { password: bouncer.password.clone(), client };
        stream.write_all(&Frame::control(&auth).encode()).await.map_err(|e| e.to_string())?;
        stream.flush().await.map_err(|e| e.to_string())?;
        match read_control(stream, &mut frames).await? {
            ServerMsg::AuthOk => {}
            ServerMsg::Error { message } => return Err(format!("bouncer: {message}")),
            other => return Err(format!("unexpected reply from the bouncer: {other:?}")),
        }

        let t = &opts.telnet;
        let mut mtts = t.mtts;
        if opts.connect.tls {
            mtts |= familiar_telnet::mtts::SSL;
        }
        let telnet = TelnetPrefs {
            server_options: vec![opt::ECHO, opt::SGA, opt::EOR, opt::MSSP, opt::GMCP]
                .into_iter()
                .filter(|&o| o != opt::GMCP || t.enable_gmcp)
                .collect(),
            client_options: vec![opt::TTYPE, opt::NAWS],
            ttype: vec![t.client_name.to_uppercase(), t.terminal_type.clone(), format!("MTTS {mtts}")],
            naws: naws.unwrap_or((80, 24)),
        };
        let open = ClientMsg::Open {
            req: 1,
            world: WorldSpec {
                host: opts.connect.host.clone(),
                port: opts.connect.port,
                tls: opts.connect.tls,
                verify_cert: opts.connect.verify_certificate,
            },
            character: bouncer.character.clone(),
            login: bouncer.login.clone(),
            telnet,
        };
        stream.write_all(&Frame::control(&open).encode()).await.map_err(|e| e.to_string())?;
        stream.flush().await.map_err(|e| e.to_string())?;
        let (created, info) = loop {
            match read_control(stream, &mut frames).await? {
                ServerMsg::Attached { created, info } => {
                    let _ = events.send(SessionEvent::Notice(if created {
                        format!("Bouncer: started session #{} for {}; it connects and logs in from here on", info.session, info.character)
                    } else {
                        format!("Bouncer: resumed session #{} ({})", info.session, info.describe())
                    }));
                    break (created, info);
                }
                ServerMsg::Error { message } => return Err(format!("bouncer: {message}")),
                _ => {}
            }
        };
        let resumed = !created && info.state == crate::bouncer::ConnState::Connected;
        // The bouncer inflates what it keeps, so the backlog is never compressed.
        let backlog_telnet = Telnet::new(TelnetConfig { enable_mccp2: false, ..opts.telnet.clone() });
        Ok(Self { session: info.session, resumed, frames, out: Vec::new(), next_req: 2, backlog_at: None, backlog_telnet })
    }

    /// Queues bytes for the world, in frames no longer than the bouncer takes.
    fn data(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(crate::bouncer::MAX_FRAME_LEN - 5) {
            self.out.extend(Frame::Data { session: self.session, bytes: chunk.to_vec() }.encode());
        }
    }

    fn send(&mut self, msg: &ClientMsg) {
        self.out.extend(Frame::control(msg).encode());
    }

    fn ping(&mut self) {
        let req = self.next_req;
        self.next_req += 1;
        self.send(&ClientMsg::Ping { req });
    }

    fn request(&mut self, request: BouncerRequest) {
        let req = self.next_req;
        self.next_req += 1;
        let session = self.session;
        self.send(&match request {
            BouncerRequest::List => ClientMsg::List { req },
            BouncerRequest::Reconnect => ClientMsg::Reconnect { req, session },
            BouncerRequest::Close => ClientMsg::Close { req, session },
        });
    }

    /// Handles bytes from the bouncer. Returns false when the session is over.
    fn on_read(&mut self, data: &[u8], session: &mut Session) -> Result<bool, String> {
        self.frames.push(data);
        while let Some(frame) = self.frames.next()? {
            match frame {
                Frame::Data { session: id, bytes } if id == self.session => {
                    if self.backlog_at.take().is_some() {
                        end_partial(session);
                        session.emit(SessionEvent::Backlog(false));
                    }
                    session.on_data(&bytes);
                    session.drain();
                }
                Frame::Backlog { session: id, ts_ms, bytes } if id == self.session => {
                    match self.backlog_at {
                        None => {
                            session.emit(SessionEvent::Backlog(true));
                            session.emit(SessionEvent::Notice(format!("Bouncer: what arrived while you were away, from {}:", time(ts_ms))));
                        }
                        Some(last) if ts_ms.saturating_sub(last) >= BACKLOG_GAP_MS => session.emit(SessionEvent::Notice(format!("Bouncer: {}", time(ts_ms)))),
                        _ => {}
                    }
                    self.backlog_at = Some(ts_ms);
                    // Historical backlog may contain telnet negotiations; never send replies back to the live world.
                    let events = self.backlog_telnet.feed(&bytes);
                    let _ = self.backlog_telnet.take_output();
                    session.handle(events, false);
                }
                Frame::Data { .. } | Frame::Backlog { .. } => {}
                Frame::Control(json) => {
                    if !self.on_control(ServerMsg::parse(&json)?, session) {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    fn on_control(&mut self, msg: ServerMsg, session: &mut Session) -> bool {
        // Complete any replayed fragment before switching back to live triggers.
        if matches!(&msg, ServerMsg::BacklogEnd { session: id, .. } if *id == self.session) && self.backlog_at.is_some() {
            end_partial(session);
        }
        let notice = |text: String| session.emit(SessionEvent::Notice(text));
        match msg {
            ServerMsg::BacklogEnd { session: id, bytes, truncated } if id == self.session => {
                let was_replaying = self.backlog_at.take().is_some();
                if was_replaying {
                    session.emit(SessionEvent::Backlog(false));
                }
                if was_replaying || bytes > 0 {
                    let dropped = if truncated { "; older output was dropped" } else { "" };
                    notice(format!("Bouncer: end of what arrived while you were away ({}{dropped})", size(bytes)));
                }
            }
            ServerMsg::Notice { session: id, ts_ms, message } if id == self.session => match self.backlog_at {
                Some(_) => notice(format!("Bouncer, {}: {message}", time(ts_ms))),
                None => notice(format!("Bouncer: {message}")),
            },
            ServerMsg::Status { session: id, state, message } if id == self.session => {
                if let Some(message) = message {
                    notice(format!("Bouncer: {message}"));
                }
                // The bouncer doesn't reconnect while a client is attached, in case the user
                // quit, so end the session here; /reconnect asks it to connect again.
                if state == crate::bouncer::ConnState::Disconnected {
                    return false;
                }
            }
            ServerMsg::Closed { session: id, reason } | ServerMsg::Detached { session: id, reason } if id == self.session => {
                notice(format!("Bouncer: {reason}"));
                return false;
            }
            ServerMsg::Error { message } => notice(format!("Bouncer: {message}")),
            ServerMsg::Sessions { sessions } => {
                if sessions.is_empty() {
                    notice("Bouncer: no sessions".into());
                }
                for info in sessions {
                    let this = if info.session == self.session { " (this one)" } else { "" };
                    notice(format!("Bouncer: {}{this}", info.describe()));
                }
            }
            _ => {}
        }
        true
    }
}

/// Reads frames until a control message arrives. Only used before attaching, when there's no
/// session data yet.
async fn read_control(stream: &mut Box<dyn Stream>, frames: &mut Deframer) -> Result<ServerMsg, String> {
    let mut buf = [0u8; 4096];
    loop {
        while let Some(frame) = frames.next()? {
            if let Frame::Control(json) = frame {
                return ServerMsg::parse(&json);
            }
        }
        match stream.read(&mut buf).await {
            Ok(0) => return Err("the bouncer closed the connection".into()),
            Ok(n) => frames.push(&buf[..n]),
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// A bouncer timestamp in local time, with the date if it isn't today.
fn time(ts_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    let Some(t) = Local.timestamp_millis_opt(ts_ms).single() else { return "an unknown time".into() };
    if t.date_naive() == Local::now().date_naive() { t.format("%H:%M").to_string() } else { t.format("%a %b %-d, %H:%M").to_string() }
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}
