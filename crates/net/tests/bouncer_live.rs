//! Runs a session through a real mbnc bouncer against a fake MUD. Only with `MBNC_BIN` set to
//! the bouncer's binary (`MBNC_BIN=../moo-bnc/target/debug/mbnc cargo test -p familiar-net --test bouncer_live -- --ignored`):
//! the bouncer is a separate project.

use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use familiar_net::{BouncerOptions, ConnectOptions, SessionEvent, SessionHandle, SessionOptions, spawn_session};
use familiar_telnet::{cmd::*, opt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

type Received = Arc<Mutex<Vec<u8>>>;

/// Waits until the MUD has been sent `needle`.
async fn mud_got(received: &Received, needle: &[u8], what: &str) {
    for _ in 0..200 {
        if received.lock().unwrap().windows(needle.len()).any(|w| w == needle) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the MUD never got {what}; it got {:?}", String::from_utf8_lossy(&received.lock().unwrap()));
}

async fn line(rx: &mut familiar_net::Events, wanted: &str) {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("timed out").expect("closed") {
            SessionEvent::Line(text) if text.contains(wanted) => return,
            SessionEvent::Disconnected { error } => panic!("disconnected: {error:?}"),
            _ => {}
        }
    }
}

fn naws(width: u16, height: u16) -> Vec<u8> {
    let mut sb = vec![IAC, SB, opt::NAWS];
    sb.extend_from_slice(&width.to_be_bytes());
    sb.extend_from_slice(&height.to_be_bytes());
    sb.extend_from_slice(&[IAC, SE]);
    sb
}

fn attach(mud: u16, bouncer: u16, size: (u16, u16)) -> (SessionHandle, familiar_net::Events) {
    let mut opts = SessionOptions::new(ConnectOptions::new("127.0.0.1", mud));
    opts.bouncer = Some(BouncerOptions { connect: ConnectOptions::new("127.0.0.1", bouncer), password: "pw".into(), character: "Bob".into(), login: Some(Vec::new()) });
    let (handle, events) = spawn_session(opts);
    handle.set_window_size(size.0, size.1);
    (handle, events)
}

#[tokio::test]
#[ignore = "requires MBNC_BIN"]
async fn window_size_and_gmcp_reach_the_world_through_the_bouncer() {
    let mbnc = std::env::var("MBNC_BIN").expect("set MBNC_BIN to the bouncer executable");

    // The MUD: asks for the window size, offers GMCP, and says what it's told to.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mud = listener.local_addr().unwrap().port();
    let received: Received = Default::default();
    let (say, mut said): (UnboundedSender<Vec<u8>>, _) = unbounded_channel();
    let got = received.clone();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        sock.write_all(&[IAC, WILL, opt::GMCP, IAC, DO, opt::NAWS]).await.unwrap();
        sock.write_all(b"Welcome\r\n").await.unwrap();
        let mut buf = [0u8; 4096];
        loop {
            tokio::select! {
                n = sock.read(&mut buf) => match n {
                    Ok(n) if n > 0 => got.lock().unwrap().extend_from_slice(&buf[..n]),
                    _ => return,
                },
                Some(bytes) = said.recv() => sock.write_all(&bytes).await.unwrap(),
            }
        }
    });

    // The bouncer, on a port of its own.
    let dir = std::env::temp_dir().join(format!("familiar-bouncer-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut hasher = Command::new(&mbnc).arg("hash-password").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    std::io::Write::write_all(hasher.stdin.as_mut().unwrap(), b"pw\n").unwrap();
    let hash = String::from_utf8(hasher.wait_with_output().unwrap().stdout).unwrap();
    let bouncer = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let config = dir.join("mbnc.toml");
    std::fs::write(&config, format!("listen = \"127.0.0.1:{bouncer}\"\ndata_dir = {:?}\npassword_hash = \"{}\"\nallow_plaintext = true\n", dir.join("data"), hash.trim())).unwrap();
    let mut child = Command::new(&mbnc).arg("--config").arg(&config).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", bouncer)).is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // First time: the bouncer connects to the MUD and gives it the size the window has.
    let (handle, mut events) = attach(mud, bouncer, (100, 30));
    line(&mut events, "Welcome").await;
    mud_got(&received, &naws(100, 30), "the first window size").await;
    mud_got(&received, b"Core.Hello", "Core.Hello").await;
    handle.set_window_size(120, 40);
    mud_got(&received, &naws(120, 40), "a resize").await;
    handle.send_gmcp("Test.One", None);
    mud_got(&received, b"Test.One", "a GMCP message").await;

    // Away: what the MUD says is kept, old negotiation included.
    handle.disconnect();
    while !matches!(events.recv().await, Some(SessionEvent::Disconnected { .. }) | None) {}
    let mut away = vec![IAC, WILL, opt::ECHO];
    away.extend_from_slice(b"Password: ");
    away.extend_from_slice(&[IAC, WONT, opt::ECHO]);
    away.extend_from_slice(b"\r\nwhile away\r\n");
    say.send(away).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Back: a new client, on a connection that was negotiated before it arrived.
    let (handle, mut events) = attach(mud, bouncer, (90, 20));
    let mut echo = false;
    loop {
        match tokio::time::timeout(Duration::from_secs(5), events.recv()).await.expect("timed out").expect("closed") {
            SessionEvent::Line(text) if text.contains("while away") => break,
            SessionEvent::ServerEcho(on) => echo = on,
            SessionEvent::Disconnected { error } => panic!("disconnected: {error:?}"),
            _ => {}
        }
    }
    assert!(!echo, "the backlog's negotiation is history, not the connection's state");
    mud_got(&received, &naws(90, 20), "the new client's window size").await;
    handle.set_window_size(91, 21);
    mud_got(&received, &naws(91, 21), "a resize after attaching again").await;
    handle.send_gmcp("Test.Two", None);
    mud_got(&received, b"Test.Two", "a GMCP message after attaching again").await;

    handle.disconnect();
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}
