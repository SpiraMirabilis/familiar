//! Downloads images (avatars, inline images) off the UI thread and shares them by URL.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::rc::Rc;

use gtk::gdk_pixbuf::Pixbuf;
use gtk::{gdk, glib};

type Waiting = Vec<Box<dyn FnOnce(&gdk::Texture)>>;

const MAX_CACHED_IMAGES: usize = 128;
const MAX_FAILED_IMAGES: usize = 512;
/// Images are shown small (an avatar, a thumbnail), so they're kept no larger than this on a
/// side: the cache then holds megabytes rather than whatever the server sent.
const MAX_CACHED_SIDE: i32 = 640;
/// The most pixels an image may have to be decoded at all. The download's size is capped, but a
/// small file can describe an enormous picture.
pub const MAX_DECODE_PIXELS: i64 = 40_000_000;
/// Downloads (and decodes) running at once, and waiting for their turn. A server can name a new
/// image on every line; past this, the newest are skipped.
const MAX_ACTIVE: usize = 4;
const MAX_QUEUED: usize = 64;

/// An image's pixels, decoded on another thread. (Pixbufs and textures stay on the one they
/// were made on.)
pub struct Decoded {
    pub width: i32,
    pub height: i32,
    pub rowstride: i32,
    pub has_alpha: bool,
    pub pixels: glib::Bytes,
}

impl Decoded {
    pub fn texture(&self) -> gdk::Texture {
        let format = if self.has_alpha { gdk::MemoryFormat::R8g8b8a8 } else { gdk::MemoryFormat::R8g8b8 };
        gdk::MemoryTexture::new(self.width, self.height, format, &self.pixels, self.rowstride as usize).into()
    }

    pub fn pixbuf(&self) -> Pixbuf {
        Pixbuf::from_bytes(&self.pixels, gtk::gdk_pixbuf::Colorspace::Rgb, self.has_alpha, 8, self.width, self.height, self.rowstride)
    }
}

/// Reads the image at `path`, scaled down to fit `max_side` if given. Refuses one too large to
/// decode safely. Meant for a worker thread.
pub fn decode(path: &Path, max_side: Option<i32>) -> Result<Decoded, String> {
    let (_, width, height) = Pixbuf::file_info(path).ok_or("it isn't an image this can read")?;
    if width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > MAX_DECODE_PIXELS {
        return Err(format!("it's too large ({width} by {height})"));
    }
    let pixbuf = match max_side {
        // Only to shrink: this would enlarge a small image to fit.
        Some(side) if width > side || height > side => Pixbuf::from_file_at_scale(path, side, side, true),
        _ => Pixbuf::from_file(path),
    }
    .map_err(|e| e.to_string())?;
    if pixbuf.bits_per_sample() != 8 || !matches!(pixbuf.n_channels(), 3 | 4) {
        return Err("it's in a pixel format this can't show".into());
    }
    Ok(Decoded {
        width: pixbuf.width(),
        height: pixbuf.height(),
        rowstride: pixbuf.rowstride(),
        has_alpha: pixbuf.has_alpha(),
        pixels: pixbuf.read_pixel_bytes(),
    })
}

#[derive(Default)]
pub struct ImageCache {
    loaded: RefCell<HashMap<String, gdk::Texture>>,
    order: RefCell<VecDeque<String>>,
    /// Downloads wanted (running or queued), with what to do when each finishes.
    pending: RefCell<HashMap<String, Waiting>>,
    /// URLs waiting for one of the running downloads to finish.
    queue: RefCell<VecDeque<String>>,
    active: Cell<usize>,
    /// URLs that failed, so they aren't fetched again every time.
    failed: RefCell<HashSet<String>>,
}

impl ImageCache {
    /// Calls `ready` with the image, now if it's cached or later once downloaded. Images that
    /// can't be fetched or decoded are skipped quietly: a broken avatar shouldn't fill the
    /// output with errors.
    pub fn get(self: &Rc<Self>, url: &str, ready: impl FnOnce(&gdk::Texture) + 'static) {
        if let Some(texture) = self.loaded.borrow().get(url) {
            return ready(texture);
        }
        if self.failed.borrow().contains(url) {
            return;
        }
        let mut pending = self.pending.borrow_mut();
        if let Some(waiting) = pending.get_mut(url) {
            waiting.push(Box::new(ready));
            return;
        }
        if self.active.get() >= MAX_ACTIVE {
            let mut queue = self.queue.borrow_mut();
            if queue.len() >= MAX_QUEUED {
                return;
            }
            queue.push_back(url.to_string());
            pending.insert(url.to_string(), vec![Box::new(ready)]);
            return;
        }
        pending.insert(url.to_string(), vec![Box::new(ready)]);
        drop(pending);
        self.start(url.to_string());
    }

    fn start(self: &Rc<Self>, url: String) {
        self.active.set(self.active.get() + 1);
        let fetch_url = url.clone();
        let job = crate::runtime().spawn_blocking(move || {
            let path = familiar_engine::media::fetch(&fetch_url)?;
            decode(&path, Some(MAX_CACHED_SIDE))
        });
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let texture = match job.await {
                Ok(Ok(decoded)) => Some(decoded.texture()),
                _ => None,
            };
            let Some(this) = this.upgrade() else { return };
            this.active.set(this.active.get().saturating_sub(1));
            this.finished(url, texture);
            let next = this.queue.borrow_mut().pop_front();
            if let Some(next) = next {
                this.start(next);
            }
        });
    }

    fn finished(&self, url: String, texture: Option<gdk::Texture>) {
        let waiting = self.pending.borrow_mut().remove(&url).unwrap_or_default();
        match texture {
            Some(texture) => {
                let mut loaded = self.loaded.borrow_mut();
                let mut order = self.order.borrow_mut();
                if !loaded.contains_key(&url) {
                    order.push_back(url.clone());
                    while loaded.len() >= MAX_CACHED_IMAGES {
                        if let Some(oldest) = order.pop_front() {
                            loaded.remove(&oldest);
                        } else {
                            break;
                        }
                    }
                }
                loaded.insert(url, texture.clone());
                drop(order);
                drop(loaded);
                for ready in waiting {
                    ready(&texture);
                }
            }
            None => {
                let mut failed = self.failed.borrow_mut();
                if failed.len() >= MAX_FAILED_IMAGES {
                    failed.clear();
                }
                failed.insert(url);
            }
        }
    }
}
