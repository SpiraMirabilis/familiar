//! Runs a session against a scripted fake MUD on localhost.

use std::time::Duration;

use flate2::{Compress, Compression, FlushCompress};
use familiar_net::{ConnectOptions, Encoding, SessionEvent, SessionOptions, spawn_session};
use familiar_telnet::{cmd::*, opt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::UnboundedReceiver;

async fn next_event(rx: &mut UnboundedReceiver<SessionEvent>) -> SessionEvent {
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("timed out").expect("closed");
        if !matches!(ev, SessionEvent::TelnetOption { .. }) {
            return ev;
        }
    }
}

/// Reads from the client until `needle` shows up, and returns everything read.
async fn read_until(sock: &mut TcpStream, needle: &[u8]) -> Vec<u8> {
    let mut got = Vec::new();
    let mut buf = [0u8; 1024];
    while !got.windows(needle.len()).any(|w| w == needle) {
        let n = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf)).await.unwrap().unwrap();
        assert!(n > 0, "client closed; got {got:?}");
        got.extend_from_slice(&buf[..n]);
    }
    got
}

#[tokio::test]
async fn full_session() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        sock.write_all(&[IAC, WILL, opt::GMCP, IAC, DO, opt::NAWS, IAC, WILL, opt::MCCP2]).await.unwrap();
        let got = read_until(&mut sock, b"Core.Hello").await;
        assert!(got.windows(3).any(|w| w == [IAC, WILL, opt::NAWS]));

        sock.write_all(b"Welcome!\r\n\x1b[31mred\x1b[0m line\r\nName: ").await.unwrap();
        sock.write_all(&[IAC, GA]).await.unwrap();
        read_until(&mut sock, b"bob\r\n").await;

        let mut gmcp = vec![IAC, SB, opt::GMCP];
        gmcp.extend_from_slice(br#"Char.Vitals {"hp":5}"#);
        gmcp.extend_from_slice(&[IAC, SE]);
        sock.write_all(&gmcp).await.unwrap();

        // Start compression and send the rest compressed, in a single write.
        let mut out = vec![IAC, SB, opt::MCCP2, IAC, SE];
        let mut z = Compress::new(Compression::default(), true);
        let mut compressed = Vec::with_capacity(256);
        z.compress_vec("caf\u{e9} compressed\r\nHP> ".as_bytes(), &mut compressed, FlushCompress::Sync).unwrap();
        out.extend_from_slice(&compressed);
        sock.write_all(&out).await.unwrap();
        // No GA, so the client should time out and show "HP> " as a partial line.
        read_until(&mut sock, b"quit\r\n").await;
    });

    let mut opts = SessionOptions::new(ConnectOptions::new("127.0.0.1", port));
    opts.encoding = Encoding::Utf8;
    opts.prompt_timeout = Some(Duration::from_millis(50));
    let (handle, mut rx) = spawn_session(opts);
    handle.set_window_size(100, 40);

    assert!(matches!(next_event(&mut rx).await, SessionEvent::Connected { .. }));
    assert_eq!(next_event(&mut rx).await, SessionEvent::Line("Welcome!".into()));
    assert_eq!(next_event(&mut rx).await, SessionEvent::Line("\x1b[31mred\x1b[0m line".into()));
    assert_eq!(next_event(&mut rx).await, SessionEvent::Prompt("Name: ".into()));
    handle.send_line("bob");
    assert_eq!(
        next_event(&mut rx).await,
        SessionEvent::Gmcp { package: "Char.Vitals".into(), data: r#"{"hp":5}"#.into() }
    );
    assert_eq!(next_event(&mut rx).await, SessionEvent::Compression(true));
    assert_eq!(next_event(&mut rx).await, SessionEvent::Line("café compressed".into()));
    assert_eq!(next_event(&mut rx).await, SessionEvent::PartialLine("HP> ".into()));
    handle.send_line("quit");

    server.await.unwrap();
    // The partial line was provisional: when the server closes, it's what the line was.
    assert_eq!(next_event(&mut rx).await, SessionEvent::Prompt("HP> ".into()));
    assert_eq!(next_event(&mut rx).await, SessionEvent::Disconnected { error: None });
}

/// A stream that stops being zlib can't be read from there on: the session ends, rather than
/// showing what the server goes on compressing as text.
#[tokio::test]
async fn a_broken_compressed_stream_ends_the_session() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        sock.write_all(&[IAC, WILL, opt::MCCP2]).await.unwrap();
        read_until(&mut sock, &[IAC, DO, opt::MCCP2]).await;
        sock.write_all(b"fine\r\n").await.unwrap();
        sock.write_all(&[IAC, SB, opt::MCCP2, IAC, SE]).await.unwrap();
        sock.write_all(b"this is not zlib\r\nnor is this\r\n").await.unwrap();
        // Until the client hangs up.
        let mut buf = [0u8; 256];
        while sock.read(&mut buf).await.is_ok_and(|n| n > 0) {}
    });

    let (_handle, mut rx) = spawn_session(SessionOptions::new(ConnectOptions::new("127.0.0.1", port)));
    let mut seen = Vec::new();
    let error = loop {
        match next_event(&mut rx).await {
            SessionEvent::Disconnected { error } => break error,
            other => seen.push(other),
        }
    };
    assert!(error.is_some_and(|e| e.contains("MCCP")));
    assert!(seen.contains(&SessionEvent::Line("fine".into())));
    assert!(!seen.iter().any(|e| matches!(e, SessionEvent::Line(text) if text.contains("zlib") || text.contains("nor"))), "{seen:?}");
    server.await.unwrap();
}

/// Output that compresses very well is inflated a part at a time, and all of it arrives.
#[tokio::test]
async fn very_compressible_output_all_arrives() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    const LINES: usize = 40_000;
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        sock.write_all(&[IAC, WILL, opt::MCCP2]).await.unwrap();
        read_until(&mut sock, &[IAC, DO, opt::MCCP2]).await;
        let mut text = Vec::new();
        for _ in 0..LINES {
            text.extend_from_slice(format!("{:<158}\r\n", "x").as_bytes());
        }
        text.extend_from_slice(b"done\r\n");
        let mut out = vec![IAC, SB, opt::MCCP2, IAC, SE];
        let mut z = Compress::new(Compression::default(), true);
        let mut compressed = Vec::with_capacity(text.len());
        z.compress_vec(&text, &mut compressed, FlushCompress::Sync).unwrap();
        out.extend_from_slice(&compressed);
        sock.write_all(&out).await.unwrap();
        read_until(&mut sock, b"quit\r\n").await;
    });

    let (handle, mut rx) = spawn_session(SessionOptions::new(ConnectOptions::new("127.0.0.1", port)));
    let mut lines = 0;
    loop {
        match next_event(&mut rx).await {
            SessionEvent::Line(text) if text == "done" => break,
            SessionEvent::Line(_) => lines += 1,
            SessionEvent::Disconnected { error } => panic!("disconnected: {error:?}"),
            SessionEvent::Notice(text) => panic!("{text}"),
            _ => {}
        }
    }
    assert_eq!(lines, LINES);
    handle.send_line("quit");
    server.await.unwrap();
}

/// A server that drops the connection may have said why without a newline.
#[tokio::test]
async fn text_without_a_newline_is_kept_when_the_connection_is_reset() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        sock.write_all(b"Too many connections").await.unwrap();
        // Wait for the client to have read it, then reset rather than close.
        tokio::time::sleep(Duration::from_millis(200)).await;
        #[allow(deprecated)]
        sock.set_linger(Some(Duration::ZERO)).unwrap();
    });

    let mut opts = SessionOptions::new(ConnectOptions::new("127.0.0.1", port));
    opts.prompt_timeout = None;
    let (_handle, mut rx) = spawn_session(opts);
    assert!(matches!(next_event(&mut rx).await, SessionEvent::Connected { .. }));
    assert_eq!(next_event(&mut rx).await, SessionEvent::Prompt("Too many connections".into()));
    assert!(matches!(next_event(&mut rx).await, SessionEvent::Disconnected { .. }));
    server.await.unwrap();
}

#[tokio::test]
async fn connection_refused() {
    // Bind and drop to get a port nothing listens on.
    let port = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
    let (_handle, mut rx) = spawn_session(SessionOptions::new(ConnectOptions::new("127.0.0.1", port)));
    match next_event(&mut rx).await {
        SessionEvent::Disconnected { error: Some(e) } => assert!(e.to_lowercase().contains("refused"), "{e}"),
        other => panic!("unexpected {other:?}"),
    }
}

/// Without GA/EOR, the prompt after a command is the same bytes as the one before it. It still
/// has to be shown again.
#[tokio::test]
async fn the_same_prompt_is_shown_again() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        sock.write_all(b"Welcome\r\n> ").await.unwrap();
        read_until(&mut sock, b"look\r\n").await;
        sock.write_all(b"You look around.\r\n> ").await.unwrap();
        read_until(&mut sock, b"quit\r\n").await;
    });

    let mut opts = SessionOptions::new(ConnectOptions::new("127.0.0.1", port));
    opts.prompt_timeout = Some(Duration::from_millis(50));
    let (handle, mut rx) = spawn_session(opts);
    assert!(matches!(next_event(&mut rx).await, SessionEvent::Connected { .. }));
    assert_eq!(next_event(&mut rx).await, SessionEvent::Line("Welcome".into()));
    assert_eq!(next_event(&mut rx).await, SessionEvent::PartialLine("> ".into()));
    handle.send_line("look");
    assert_eq!(next_event(&mut rx).await, SessionEvent::Line("> You look around.".into()));
    assert_eq!(next_event(&mut rx).await, SessionEvent::PartialLine("> ".into()));
    handle.send_line("quit");
    server.await.unwrap();
}

/// A server that has stopped reading holds up what's sent to it, not the rest of the session.
#[tokio::test]
async fn a_server_that_is_not_reading_does_not_stall_the_session() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        // Never reads. Says something once the client has more queued than the socket takes.
        tokio::time::sleep(Duration::from_millis(300)).await;
        sock.write_all(b"still here\r\n").await.unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
    });

    let (handle, mut rx) = spawn_session(SessionOptions::new(ConnectOptions::new("127.0.0.1", port)));
    assert!(matches!(next_event(&mut rx).await, SessionEvent::Connected { .. }));
    let line = "x".repeat(64 * 1024);
    for _ in 0..512 {
        handle.send_line(line.clone());
    }
    assert_eq!(next_event(&mut rx).await, SessionEvent::Line("still here".into()));
    handle.disconnect();
    assert_eq!(next_event(&mut rx).await, SessionEvent::Disconnected { error: None });
    server.abort();
}

#[tokio::test]
async fn idle_session_sends_iac_nop_keepalive() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        read_until(&mut sock, &[IAC, NOP]).await;
    });

    let mut opts = SessionOptions::new(ConnectOptions::new("127.0.0.1", port));
    opts.keepalive = Some(Duration::from_millis(60));
    let (handle, mut rx) = spawn_session(opts);
    assert!(matches!(next_event(&mut rx).await, SessionEvent::Connected { .. }));
    server.await.unwrap();
    handle.disconnect();
}

#[tokio::test]
async fn flush_before_connect_waits_for_queued_output() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (handle, mut rx) = spawn_session(SessionOptions::new(ConnectOptions::new("127.0.0.1", port)));
    assert!(handle.send_line("look"));
    assert!(handle.flush());
    let (mut socket, _) = listener.accept().await.unwrap();
    assert!(matches!(next_event(&mut rx).await, SessionEvent::Connected { .. }));
    assert_eq!(next_event(&mut rx).await, SessionEvent::Flushed);
    read_until(&mut socket, b"look\r\n").await;
    handle.disconnect();
}
