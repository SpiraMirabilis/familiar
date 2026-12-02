//! Plays Client.Media (MCMP) sounds: downloads them to the cache off the UI thread, then plays
//! them with GTK's media support.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;
use familiar_engine::media::{MediaCommand, fetch};

/// A one-line explanation of a playback error. GStreamer's own messages are long and technical.
pub fn describe_error(name: &str, error: &glib::Error) -> String {
    let message = error.message();
    if message.contains("missing a plug-in") || message.contains("No suitable plugins") {
        format!("Couldn't play {name}: GStreamer has no decoder or audio output for it. Installing gst-plugins-good (WAV, MP3 and audio output) usually fixes this.")
    } else {
        format!("Couldn't play {name}: {}", message.lines().next().unwrap_or(message))
    }
}

#[derive(Default)]
pub struct MediaPlayer {
    playing: RefCell<HashMap<String, Clip>>,
    /// The latest play request per name. A download that finishes after a newer request (or a
    /// stop) is dropped.
    requests: RefCell<HashMap<String, u64>>,
    /// Names with a download under way.
    downloading: RefCell<std::collections::HashSet<String>>,
    next_request: Cell<u64>,
}

/// The most sounds playing at once: each is a decoder and an audio stream.
const MAX_PLAYING: usize = 32;

impl MediaPlayer {
    /// Runs a command. `notice` reports problems to the user.
    pub fn run(self: &Rc<Self>, command: MediaCommand, notice: Rc<dyn Fn(String)>) {
        match command {
            MediaCommand::Preload { url } => {
                let job = crate::runtime().spawn_blocking(move || fetch(&url));
                glib::spawn_future_local(async move {
                    if let Ok(Err(e)) = job.await {
                        notice(format!("Couldn't download a sound: {e}"));
                    }
                });
            }
            MediaCommand::Stop { name: Some(name) } => {
                self.requests.borrow_mut().remove(&name);
                self.downloading.borrow_mut().remove(&name);
                if let Some(clip) = self.playing.borrow_mut().remove(&name) {
                    clip.stop();
                }
            }
            MediaCommand::Stop { name: None } => {
                self.requests.borrow_mut().clear();
                self.downloading.borrow_mut().clear();
                for (_, clip) in self.playing.borrow_mut().drain() {
                    clip.stop();
                }
            }
            MediaCommand::Play { name, url, volume, loops, restart } => {
                if !restart && self.playing.borrow().get(&name).is_some_and(|m| m.is_playing()) {
                    return;
                }
                let id = self.next_request.get() + 1;
                self.next_request.set(id);
                self.requests.borrow_mut().insert(name.clone(), id);
                self.downloading.borrow_mut().insert(name.clone());
                let job = crate::runtime().spawn_blocking(move || fetch(&url));
                let this = Rc::downgrade(self);
                glib::spawn_future_local(async move {
                    let result = match job.await {
                        Ok(result) => result,
                        Err(e) => Err(e.to_string()),
                    };
                    let Some(this) = this.upgrade() else { return };
                    if this.requests.borrow().get(&name) != Some(&id) {
                        return; // Stopped or replaced while downloading.
                    }
                    let path = match result {
                        Ok(path) => path,
                        Err(e) => {
                            this.downloading.borrow_mut().remove(&name);
                            this.requests.borrow_mut().remove(&name);
                            return notice(format!("Couldn't play a sound: {e}"));
                        }
                    };
                    this.start(&name, &path, volume, loops, notice);
                });
            }
        }
    }

    fn start(&self, name: &str, path: &std::path::Path, volume: f64, loops: i32, notice: Rc<dyn Fn(String)>) {
        if let Some(old) = self.playing.borrow_mut().remove(name) {
            old.stop();
        }
        // Clips that have played out would otherwise stay (each with its pipeline) for as long
        // as the tab does.
        self.playing.borrow_mut().retain(|_, clip| !clip.is_finished());
        self.requests.borrow_mut().retain(|other, _| other == name || self.playing.borrow().contains_key(other) || self.downloading.borrow().contains(other));
        self.downloading.borrow_mut().remove(name);
        if self.playing.borrow().len() >= MAX_PLAYING {
            return notice(format!("Not playing {name}: {MAX_PLAYING} sounds are playing already"));
        }
        if let Some(clip) = Clip::play(name, path, volume, loops, notice) {
            self.playing.borrow_mut().insert(name.to_string(), clip);
        }
    }
}

/// One playing sound, played by GTK's media support (GStreamer).
pub struct Clip(gtk::MediaFile);

impl Clip {
    /// Starts playing. `loops` below zero repeats until stopped. `notice` reports problems.
    pub fn play(name: &str, path: &std::path::Path, volume: f64, loops: i32, notice: Rc<dyn Fn(String)>) -> Option<Self> {
        let media = gtk::MediaFile::for_filename(path);
        media.set_volume(volume);
        if loops < 0 {
            media.set_loop(true);
        } else if loops > 1 {
            let remaining = Cell::new(loops - 1);
            media.connect_ended_notify(move |media| {
                if media.is_ended() && remaining.get() > 0 {
                    remaining.set(remaining.get() - 1);
                    media.seek(0);
                    media.play();
                }
            });
        }
        let label = name.to_string();
        media.connect_error_notify(move |media| {
            if let Some(e) = media.error() {
                notice(describe_error(&label, &e));
            }
        });
        media.play();
        Some(Self(media))
    }

    pub fn stop(&self) {
        self.0.set_playing(false);
    }

    pub fn is_playing(&self) -> bool {
        self.0.is_playing()
    }

    pub fn is_finished(&self) -> bool {
        self.0.is_ended() || self.0.error().is_some()
    }
}
