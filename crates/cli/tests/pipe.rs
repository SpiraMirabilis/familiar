//! An EOF on stdin can precede both the connection and the bouncer handshake.
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{sleep, timeout};

async fn control(socket: &mut TcpStream, json: &str) {
    socket.write_u32(1 + json.len() as u32).await.unwrap();
    socket.write_u8(1).await.unwrap();
    socket.write_all(json.as_bytes()).await.unwrap();
}

async fn frame(socket: &mut TcpStream) -> Vec<u8> {
    let len = socket.read_u32().await.unwrap();
    let mut bytes = vec![0; len as usize];
    socket.read_exact(&mut bytes).await.unwrap();
    bytes
}

#[tokio::test]
async fn piped_command_survives_slow_bouncer_attach() {
    timeout(Duration::from_secs(15), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_familiar-cli"))
            .args(["localhost", "7777", "--bnc-plaintext", "--bnc", &listener.local_addr().unwrap().to_string()])
            .env_remove("FAMILIAR_BNC_PASSWORD")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn().unwrap();
        child.stdin.take().unwrap().write_all(b"look\n").await.unwrap();
        let (mut socket, _) = listener.accept().await.unwrap();
        // Longer than the CLI's two-second post-write quiet period.
        sleep(Duration::from_millis(2200)).await;
        control(&mut socket, r#"{"type":"hello","protocol":1}"#).await;
        assert_eq!(frame(&mut socket).await[0], 1);
        control(&mut socket, r#"{"type":"auth_ok"}"#).await;
        assert_eq!(frame(&mut socket).await[0], 1);
        control(&mut socket, r#"{"type":"attached","created":true,"info":{"session":1,"host":"localhost","port":7777,"character":"test","state":"connected","attached":1,"backlog_bytes":0}}"#).await;
        // Raw BACKLOG and DATA frames may arrive together with the attach reply.
        socket.write_all(b"\x00\x00\x00\x12\x03\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x01old\r\n").await.unwrap();
        socket.write_all(b"\x00\x00\x00\x0a\x02\x00\x00\x00\x01new\r\n").await.unwrap();
        let data = frame(&mut socket).await;
        assert_eq!(data[0], 2);
        assert!(data.ends_with(b"look\r\n"));
        let output = child.wait_with_output().await.unwrap();
        assert!(output.status.success());
        let printed = String::from_utf8_lossy(&output.stdout);
        assert!(printed.find("old").unwrap() < printed.find("new").unwrap());
    }).await.unwrap();
}
