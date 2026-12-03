//! An agent's program in a pseudo-terminal (ConPTY on Windows), for apps that draw the
//! terminal themselves and leave running the program to us (the Windows app, with xterm.js).
//! What it prints is collected for `session.poll`, which hands it to the app.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use familiar_agent::Launch;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// What the program has printed since the last poll, and whether it has exited.
#[derive(Default)]
pub struct TtyOutput {
    pub bytes: Vec<u8>,
    pub exited: bool,
}

const MAX_TTY_BYTES: usize = 8 * 1024 * 1024;

pub struct Tty {
    master: Box<dyn MasterPty + Send>,
    /// What's typed, for the thread that writes it: a program that isn't reading would
    /// otherwise hold up the app's main thread.
    typed: std::sync::mpsc::Sender<Vec<u8>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    output: Arc<Mutex<TtyOutput>>,
}

struct KillOnError(Option<Box<dyn ChildKiller + Send + Sync>>);
impl Drop for KillOnError {
    fn drop(&mut self) {
        if let Some(mut killer) = self.0.take() {
            let _ = killer.kill();
        }
    }
}

impl Tty {
    /// Starts the program. Its output is collected internally (read with [`Self::take_output`]),
    /// and `wake` is called whenever there is some, or when it exits.
    pub fn spawn(launch: &Launch, cols: u16, rows: u16, wake: impl Fn() + Send + Clone + 'static) -> Result<Self, String> {
        let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).map_err(|e| e.to_string())?;
        let mut command = CommandBuilder::new(&launch.program);
        command.args(&launch.args);
        command.cwd(&launch.dir);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        for (key, value) in &launch.env {
            command.env(key, value);
        }
        let mut child = pair.slave.spawn_command(command).map_err(|e| e.to_string())?;
        // The program has its end; ours closing it lets the reader see the end on Unix.
        drop(pair.slave);
        let mut guard = KillOnError(Some(child.clone_killer()));
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let mut writer = pair.master.take_writer().map_err(|e| e.to_string())?;
        let (typed, to_write) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::Builder::new()
            .name("familiar-agent-in".into())
            .spawn(move || {
                // Ends when the terminal is dropped, or the program stops taking input.
                while let Ok(data) = to_write.recv() {
                    if writer.write_all(&data).and_then(|()| writer.flush()).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        let output = Arc::new(Mutex::new(TtyOutput::default()));
        let (out, woken) = (output.clone(), wake.clone());
        std::thread::Builder::new()
            .name("familiar-agent-out".into())
            .spawn(move || {
                let mut buf = [0u8; 16 * 1024];
                // Ends when the terminal is closed (on Windows ConPTY only closes when we drop it).
                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    {
                        let mut lock = out.lock().unwrap_or_else(|e| e.into_inner());
                        let room = MAX_TTY_BYTES.saturating_sub(lock.bytes.len());
                        if room > 0 {
                            lock.bytes.extend_from_slice(&buf[..n.min(room)]);
                        }
                    }
                    woken();
                }
            })
            .map_err(|e| e.to_string())?;
        let wait_out = output.clone();
        std::thread::Builder::new()
            .name("familiar-agent-wait".into())
            .spawn(move || {
                let _ = child.wait();
                wait_out.lock().unwrap_or_else(|e| e.into_inner()).exited = true;
                wake();
            })
            .map_err(|e| e.to_string())?;
        let killer = guard.0.take().unwrap();
        if let Some(text) = launch.initial_input.clone() {
            let tx = typed.clone();
            let delay = std::time::Duration::from_millis(launch.initial_input_delay_ms);
            let bytes = format!("{text}\r").into_bytes();
            let _ = std::thread::Builder::new().name("familiar-agent-init".into()).spawn(move || {
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
                let _ = tx.send(bytes);
            });
        }
        Ok(Self { master: pair.master, typed, killer, output })
    }

    pub fn take_output(&self) -> TtyOutput {
        std::mem::take(&mut *self.output.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Types into the program.
    pub fn write(&mut self, data: &[u8]) {
        let _ = self.typed.send(data.to_vec());
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        let _ = self.master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
    }
}

impl Drop for Tty {
    /// Stops the program, if it's still running, and closes its terminal.
    fn drop(&mut self) {
        let _ = self.killer.kill();
    }
}

/// Bytes as base64, for JSON.
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_as_the_browser_reads_it() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0x00]), "//4A");
    }

    #[cfg(unix)]
    #[test]
    fn a_program_runs_in_a_terminal() {
        let launch = Launch {
            name: "test".into(),
            token: String::new(),
            url: String::new(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "read line; echo \"got $line in $FAMILIAR_WORLD\"; stty size".into()],
            dir: std::env::temp_dir(),
            env: vec![("FAMILIAR_WORLD".into(), "Vale".into())],
            initial_input: None,
            initial_input_delay_ms: 0,
            warnings: Vec::new(),
        };
        let mut tty = Tty::spawn(&launch, 100, 30, || {}).unwrap();
        tty.write(b"hello\r");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut text = String::new();
        let mut exited = false;
        loop {
            let chunk = tty.take_output();
            text.push_str(&String::from_utf8_lossy(&chunk.bytes));
            exited |= chunk.exited;
            if text.contains("30 100") && exited {
                assert!(text.contains("got hello in Vale"), "{text}");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{text}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[test]
    fn initial_input_is_delivered_to_agent_pty() {
        let launch = Launch {
            name: "test".into(),
            token: String::new(),
            url: String::new(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "read line; echo \"INIT:$line\"".into()],
            dir: std::env::temp_dir(),
            env: Vec::new(),
            initial_input: Some("Loading MCP tools, say anything".into()),
            initial_input_delay_ms: 50,
            warnings: Vec::new(),
        };
        let tty = Tty::spawn(&launch, 80, 24, || {}).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut text = String::new();
        loop {
            let chunk = tty.take_output();
            text.push_str(&String::from_utf8_lossy(&chunk.bytes));
            if chunk.exited {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "timed out; got {text:?}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(text.contains("INIT:Loading MCP tools, say anything"), "{text:?}");
    }
}
