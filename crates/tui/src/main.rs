//! A terminal MU* client on the same engine as the GTK one.

mod app;
mod buffer;
mod clipboard;
mod editor;
mod form;
mod images;
mod input;
mod keyboard;
mod keys;
mod rules;
mod session;
mod syntax;
mod term;
mod theme;
mod ui;

use std::io::{Stdout, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use clap::Parser;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste, EnableFocusChange, EnableMouseCapture, Event,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::crossterm::{execute, queue};
use tokio::sync::mpsc;

use crate::app::{App, External};

#[derive(Parser)]
#[command(name = "familiar-tui", version, about = "Familiar: a terminal client for MUDs, MUSHes, MUCKs and MOOs")]
struct Args {
    /// A saved world to connect to (or host:port).
    world: Option<String>,
    /// Which of the world's characters to log in as.
    character: Option<String>,
}

type Term = Terminal<CrosstermBackend<Stdout>>;

/// Reads terminal events on a thread, so it can be paused while an external editor owns the
/// terminal (crossterm would otherwise read the editor's keystrokes).
struct InputThread {
    paused: Arc<AtomicBool>,
    idle: Arc<AtomicBool>,
}

impl InputThread {
    fn start(tx: mpsc::UnboundedSender<Event>) -> Self {
        let paused = Arc::new(AtomicBool::new(false));
        let idle = Arc::new(AtomicBool::new(false));
        let (p, i) = (paused.clone(), idle.clone());
        std::thread::spawn(move || {
            // Ensure pause() can never deadlock if this thread exits early on an I/O error.
            struct MarkIdle(Arc<AtomicBool>);
            impl Drop for MarkIdle {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::SeqCst);
                }
            }
            let _mark_idle = MarkIdle(i.clone());
            loop {
                if p.load(Ordering::SeqCst) {
                    i.store(true, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                i.store(false, Ordering::SeqCst);
                match event::poll(Duration::from_millis(50)) {
                    Ok(true) => {
                        let Ok(first) = event::read() else { return };
                        let mut events = vec![first];
                        if cfg!(windows) {
                            // Read everything that's waiting, to tell a paste from typing.
                            while events.len() < 100_000 && matches!(event::poll(Duration::ZERO), Ok(true)) {
                                let Ok(ev) = event::read() else { return };
                                events.push(ev);
                            }
                            events = keys::coalesce_paste(events);
                        }
                        for ev in events {
                            if tx.send(ev).is_err() {
                                return;
                            }
                        }
                    }
                    Ok(false) => {}
                    Err(_) => return,
                }
            }
        });
        Self { paused, idle }
    }

    fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
        while !self.idle.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
    }
}

/// Set once in `enter()` before `InputThread` begins reading stdin, so `leave()` never probes
/// stdin (which would race with `InputThread` or deadlock inside the panic hook).
static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);

fn enter(stdout: &mut Stdout) -> std::io::Result<()> {
    terminal::enable_raw_mode()?;
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture, EnableFocusChange)?;
    // Older Windows consoles can't do this one; pastes are recognised another way there.
    let _ = execute!(stdout, EnableBracketedPaste);
    // Lets terminals that support it report Shift+Enter and keypad keys distinctly.
    let enhanced = terminal::supports_keyboard_enhancement().unwrap_or(false);
    KEYBOARD_ENHANCED.store(enhanced, Ordering::SeqCst);
    if enhanced {
        queue!(stdout, PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES))?;
    }
    stdout.flush()
}

fn leave(stdout: &mut Stdout) {
    if KEYBOARD_ENHANCED.swap(false, Ordering::SeqCst) {
        let _ = queue!(stdout, PopKeyboardEnhancementFlags);
    }
    let _ = execute!(stdout, DisableBracketedPaste);
    let _ = execute!(stdout, DisableFocusChange, DisableMouseCapture, LeaveAlternateScreen);
    let _ = terminal::disable_raw_mode();
}

struct TerminalGuard;
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        leave(&mut std::io::stdout());
    }
}

/// A panic on the main thread put the terminal back. If the app is still running after it (the
/// panic was in a task, which tokio survives), the main loop takes the terminal again.
static LEFT_ON_PANIC: AtomicBool = AtomicBool::new(false);
/// What a panic on another thread said, for the main loop to show: printing it from there would
/// land in the middle of the screen.
static BACKGROUND_PANIC: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// The signals that end the app from outside: `kill`, and the terminal's window closing.
struct Terminated {
    #[cfg(unix)]
    signals: Option<(tokio::signal::unix::Signal, tokio::signal::unix::Signal)>,
}

impl Terminated {
    fn new() -> Self {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Self { signals: signal(SignalKind::terminate()).ok().zip(signal(SignalKind::hangup()).ok()) }
        }
        #[cfg(not(unix))]
        Self {}
    }

    /// Returns when one of them arrives.
    async fn wait(&mut self) {
        #[cfg(unix)]
        if let Some((terminate, hangup)) = &mut self.signals {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = hangup.recv() => {}
            }
            return;
        }
        std::future::pending::<()>().await
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let args = Args::parse();
    // Restore the terminal if the main thread panics, so the shell stays usable. A panic on
    // another thread (reading input, a download) doesn't end the app, so the screen stays.
    let default_hook = std::panic::take_hook();
    let main_thread = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == main_thread {
            leave(&mut std::io::stdout());
            LEFT_ON_PANIC.store(true, Ordering::SeqCst);
            default_hook(info);
        } else if let Ok(mut said) = BACKGROUND_PANIC.lock() {
            *said = Some(info.to_string());
        }
    }));

    enter(&mut std::io::stdout())?;
    let _guard = TerminalGuard;
    let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;
    run(&mut terminal, args).await
}

async fn run(terminal: &mut Term, args: Args) -> std::io::Result<()> {
    let (net_tx, mut net_rx) = mpsc::unbounded_channel();
    let (key_tx, mut key_rx) = mpsc::unbounded_channel();
    let (pty_tx, mut pty_rx) = mpsc::unbounded_channel();
    let (agent_tx, mut agent_rx) = mpsc::unbounded_channel();
    let migrated = familiar_config::migrate_old_dirs();
    let mut app = App::new(net_tx, pty_tx, agent_tx);
    let mut detected = app.config.settings.inline_images;
    if detected {
        app.images.detect();
    }
    let input = InputThread::start(key_tx);
    for message in migrated {
        app.toast(&message);
    }
    if let Some(world) = &args.world {
        app.overlay = None;
        app.connect_command(&format!("{world} {}", args.character.as_deref().unwrap_or("")));
        if app.tabs.is_empty() {
            app.open_connect_picker();
        }
    }

    let mut terminated = Terminated::new();
    let mut last_title = String::new();
    loop {
        if LEFT_ON_PANIC.swap(false, Ordering::SeqCst) {
            // A task panicked and the app went on: take the terminal back.
            input.pause();
            enter(&mut std::io::stdout())?;
            input.resume();
            // Leaving the alternate screen can discard transmitted Kitty images.
            app.images.clear();
            terminal.clear()?;
            app.toast("Something went wrong in the background (a bug): its report is on the terminal's main screen");
        }
        if let Some(said) = BACKGROUND_PANIC.lock().ok().and_then(|mut said| said.take()) {
            app.toast(&format!("Something went wrong in the background (a bug): {said}"));
        }
        app.housekeeping();
        if !detected && app.config.settings.inline_images {
            input.pause();
            app.images.detect();
            input.resume();
            detected = true;
        }
        if std::mem::take(&mut app.redraw) {
            terminal.clear()?;
            app.unchanged = false;
        }
        let title = app.terminal_title();
        if title != last_title {
            let safe: String = title.chars().filter(|c| !c.is_control()).collect();
            let _ = write!(std::io::stdout(), "\x1b]0;{safe}\x07");
            last_title = title;
        }
        // Not for the mouse only moving: nothing on screen follows it.
        if !std::mem::take(&mut app.unchanged) {
            // Mode 2026 synchronized output prevents mid-frame tearing on terminals that support it.
            let _ = write!(std::io::stdout(), "\x1b[?2026h");
            app.images.begin_frame();
            let draw_res = terminal.draw(|f| ui::draw(f, &mut app));
            let _ = write!(std::io::stdout(), "\x1b[?2026l");
            let _ = std::io::stdout().flush();
            draw_res?;
            if app.config.settings.inline_images {
                app.images.start_jobs();
            }
        }
        let wake = app.next_wake();
        tokio::select! {
            _ = app.images.completed() => {},
            _ = terminated.wait() => app.quit = true,
            Some(ev) = key_rx.recv() => {
                let moved = |ev: &Event| matches!(ev, Event::Mouse(m) if m.kind == event::MouseEventKind::Moved);
                let mut idle = moved(&ev);
                app.on_event(ev);
                // Take everything already typed (e.g. a paste without bracketed paste) at once.
                while let Ok(ev) = key_rx.try_recv() {
                    idle &= moved(&ev);
                    app.on_event(ev);
                }
                app.unchanged = idle && !app.animating();
            }
            Some(ev) = net_rx.recv() => {
                app.on_net(ev);
                // Drain a burst of lines before redrawing.
                for _ in 0..500 {
                    match net_rx.try_recv() {
                        Ok(ev) => app.on_net(ev),
                        Err(_) => break,
                    }
                }
            }
            Some(ev) = pty_rx.recv() => {
                app.on_pty(ev);
                for _ in 0..128 {
                    match pty_rx.try_recv() {
                        Ok(ev) => app.on_pty(ev),
                        Err(_) => break,
                    }
                }
            }
            Some(request) = agent_rx.recv() => app.on_agent(request),
            _ = tokio::time::sleep_until(wake.into()) => app.on_tick(),
        }
        if let Some(text) = app.clipboard.take() {
            clipboard::copy(&text);
        }
        if let Some(job) = app.external.take() {
            input.pause();
            leave(&mut std::io::stdout());
            run_external(&mut app, job, &mut net_rx, &mut pty_rx, &mut agent_rx).await;
            enter(&mut std::io::stdout())?;
            input.resume();
            // Leaving the alternate screen can discard transmitted Kitty images.
            app.images.clear();
            terminal.clear()?;
        }
        if app.quit {
            break;
        }
    }
    app.shutdown();
    Ok(())
}

/// Runs an edit with the terminal handed over to the editor. The worlds stay connected and
/// their triggers keep working meanwhile; what arrives is on screen when the editor closes.
async fn run_external(
    app: &mut App,
    job: External,
    net_rx: &mut mpsc::UnboundedReceiver<app::NetEvent>,
    pty_rx: &mut mpsc::UnboundedReceiver<(u64, term::PtyEvent)>,
    agent_rx: &mut mpsc::UnboundedReceiver<familiar_agent::AgentRequest>,
) {
    let result = match app.document(&job) {
        Ok((document, _, line)) => {
            let (mut command, name) = editor::command(&document.path, line);
            // On a thread of its own: waiting for it here would stop everything else.
            let mut running = tokio::task::spawn_blocking(move || command.status());
            let status = loop {
                let wake = app.next_wake();
                tokio::select! {
                    status = &mut running => break status,
                    Some(ev) = net_rx.recv() => app.on_net(ev),
                    Some(ev) = pty_rx.recv() => app.on_pty(ev),
                    Some(request) = agent_rx.recv() => app.on_agent(request),
                    _ = tokio::time::sleep_until(wake.into()) => app.on_tick(),
                }
            };
            let ran = match status {
                Ok(Ok(status)) if status.success() => Ok(()),
                Ok(Ok(status)) => Err(format!("{name} exited with {status}")),
                Ok(Err(e)) => Err(format!("couldn't run {name}: {e}")),
                Err(e) => Err(format!("couldn't run {name}: {e}")),
            };
            match ran {
                Ok(()) => document.finish(),
                Err(e) => {
                    document.discard();
                    Err(e)
                }
            }
        }
        Err(e) => Err(e),
    };
    app.finish_edit(job, result);
}
