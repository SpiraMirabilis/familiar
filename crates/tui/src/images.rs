//! Pictures in world output. Only visible entries request work. A redraw replaces the
//! waiting list, so scrolling past a hundred links doesn't download them all.
use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, Seek};

use familiar_engine::Avatar;
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};
use ratatui::layout::Size;
use ratatui_image::picker::{Picker, cap_parser::QueryStdioOptions};
use ratatui_image::sliced::SlicedProtocol;
use tokio::sync::mpsc;

const MAX_ACTIVE: usize = 4;
const MAX_WAITING: usize = 64;
const MAX_CACHED: usize = 128;
const MAX_FAILED: usize = 512;
const MAX_PIXELS: u64 = 40_000_000;
pub const AVATAR: Size = Size::new(4, 2);

pub fn thumbnail(width: u16) -> Size {
    Size::new(width.min(40), 10)
}

#[derive(Default)]
pub struct Pictures {
    pub avatar: Option<Avatar>,
    pub avatar_visible: bool,
    pub links: Vec<(String, u16)>, // URL and last rendered height in rows
}

impl Pictures {
    pub fn prepare(&mut self, images: &mut Images, width: u16) {
        if let Some(url) = self.avatar.as_ref().and_then(|a| a.url.as_deref())
            && width > AVATAR.width + 2
        {
            self.avatar_visible = images.request(url, AVATAR).is_some();
        }
        for (url, height) in &mut self.links {
            if let Some(size) = images.request(url, thumbnail(width)) {
                *height = size.height;
            } else if images.failed.contains(url) {
                *height = 0;
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    url: String,
    bounds: Size,
}

struct Finished {
    key: Key,
    generation: u64,
    protocol: Option<SlicedProtocol>,
}

pub struct Images {
    picker: Picker,
    generation: u64,
    active: HashSet<Key>,
    waiting: VecDeque<Key>,
    visible: HashSet<Key>,
    cached: VecDeque<(Key, SlicedProtocol)>,
    failed: HashSet<String>,
    tx: mpsc::UnboundedSender<Finished>,
    rx: mpsc::UnboundedReceiver<Finished>,
}

impl Default for Images {
    fn default() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            picker: Picker::halfblocks(),
            generation: 0,
            active: HashSet::new(),
            waiting: VecDeque::new(),
            visible: HashSet::new(),
            cached: VecDeque::new(),
            failed: HashSet::new(),
            tx,
            rx,
        }
    }
}

impl Images {
    /// Must have exclusive access to terminal input while the query is running.
    pub fn detect(&mut self) {
        // ratatui-image 12 enables tmux passthrough itself. Respect panes with it disabled.
        if (std::env::var("TERM").is_ok_and(|t| t.starts_with("tmux"))
            || std::env::var("TERM_PROGRAM").as_deref() == Ok("tmux"))
            && !std::process::Command::new("tmux")
                .args(["show-options", "-Apqv", "allow-passthrough"])
                .output()
                .is_ok_and(|o| o.status.success() && o.stdout == b"on\n")
        {
            return;
        }
        let ssh = std::env::var_os("SSH_CONNECTION").is_some();
        let options = QueryStdioOptions {
            kitty_compression: ssh,
            timeout_ms: if ssh { 1500 } else { 500 },
            ..Default::default()
        };
        if let Ok(picker) = Picker::from_query_stdio_with_options(options) {
            let font = picker.font_size();
            if (1..=64).contains(&font.width) && (1..=128).contains(&font.height) {
                self.picker = picker;
            }
        }
    }

    pub fn clear(&mut self) {
        self.generation += 1;
        self.begin_frame();
        self.cached.clear();
        self.failed.clear();
    }

    pub fn begin_frame(&mut self) {
        self.visible.clear();
        self.waiting.clear();
    }

    pub fn get(&self, url: &str, bounds: Size) -> Option<&SlicedProtocol> {
        self.cached.iter().find(|(k, _)| k.bounds == bounds && k.url == url).map(|(_, p)| p)
    }

    fn request(&mut self, url: &str, bounds: Size) -> Option<Size> {
        // On a very tall terminal, avoid an endless cycle of evicting and
        // reloading visible images when more than a cacheful would fit.
        let key = Key { url: url.to_owned(), bounds };
        if self.visible.len() >= MAX_CACHED && !self.visible.contains(&key) {
            return None;
        }
        self.visible.insert(key.clone());
        if let Some(i) = self.cached.iter().position(|(k, _)| *k == key) {
            let item = self.cached.remove(i).unwrap();
            let size = item.1.size();
            self.cached.push_back(item);
            return Some(size);
        }
        if !self.failed.contains(url)
            && self.waiting.len() < MAX_WAITING
            && !self.active.iter().any(|k| k.url == url)
            && !self.waiting.iter().any(|k| k.url == url)
        {
            self.waiting.push_back(key);
        }
        None
    }

    pub fn start_jobs(&mut self) {
        while self.active.len() < MAX_ACTIVE {
            let Some(key) = self.waiting.pop_front() else { break };
            let (tx, picker, generation) = (self.tx.clone(), self.picker.clone(), self.generation);
            self.active.insert(key.clone());
            std::thread::spawn(move || {
                let protocol = std::panic::catch_unwind(|| load(&key, &picker)).ok().flatten();
                let _ = tx.send(Finished { key, generation, protocol });
            });
        }
    }

    pub async fn completed(&mut self) {
        if let Some(result) = self.rx.recv().await {
            self.finish(result);
        }
        while let Ok(result) = self.rx.try_recv() {
            self.finish(result);
        }
    }

    fn finish(&mut self, result: Finished) {
        self.active.remove(&result.key);
        if result.generation != self.generation {
            return;
        }
        if let Some(protocol) = result.protocol {
            if self.cached.len() == MAX_CACHED {
                self.cached.pop_front();
            }
            self.cached.push_back((result.key, protocol));
        } else {
            if self.failed.len() >= MAX_FAILED {
                self.failed.clear();
            }
            self.failed.insert(result.key.url);
        }
    }
}

fn load(key: &Key, picker: &Picker) -> Option<SlicedProtocol> {
    let path = familiar_engine::media::fetch(&key.url).ok()?;
    let file = std::fs::File::open(path).ok()?;
    let image = decode(std::io::BufReader::new(file))?;
    let protocol = SlicedProtocol::new(picker, image, Some(key.bounds)).ok()?;
    let size = protocol.size();
    (size.width > 0 && size.width <= key.bounds.width && size.height > 0 && size.height <= key.bounds.height)
        .then_some(protocol)
}

fn decode(input: impl BufRead + Seek) -> Option<DynamicImage> {
    let mut reader = ImageReader::new(input).with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(160_000_000);
    limits.max_image_width = Some(32_768);
    limits.max_image_height = Some(32_768);
    reader.limits(limits);
    let decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS || decoder.total_bytes() > 160_000_000 {
        return None;
    }
    let image = DynamicImage::from_decoder(decoder).ok()?;
    Some(if w.max(h) > 640 { image.thumbnail(640, 640) } else { image })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, Tab};
    use crate::buffer::{Buffer, Kind, Selection};
    use crate::session::Session;
    use familiar_ansi::StyledLine;
    use familiar_config::{Config, World};
    use familiar_engine::{Output, Target};
    use ratatui::{Terminal, backend::TestBackend};
    use ratatui_image::picker::ProtocolType;
    use std::io::Cursor;

    fn picture(picker: &Picker, bounds: Size) -> SlicedProtocol {
        let image =
            image::RgbImage::from_pixel(if bounds == AVATAR { 200 } else { 400 }, 200, image::Rgb([200, 50, 10]));
        SlicedProtocol::new(picker, image.into(), Some(bounds)).unwrap()
    }

    fn cache(images: &mut Images, url: &str, bounds: Size) {
        images.finish(Finished {
            key: Key { url: url.into(), bounds },
            generation: images.generation,
            protocol: Some(picture(&images.picker, bounds)),
        });
    }

    #[test]
    fn decoding_is_content_based_and_bounded() {
        assert!(decode(Cursor::new(b"not an image")).is_none());
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(800, 400).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        bytes.set_position(0);
        let image = decode(bytes).unwrap();
        assert_eq!((image.width(), image.height()), (640, 320));
        // GIF logical screen dimensions come before any frame or pixel allocation.
        assert!(decode(Cursor::new(b"GIF89a\xff\x7f\xff\x7f\0\0\0;")).is_none());
    }

    #[test]
    fn requests_are_bounded_deduplicated_and_invalidated_on_disable() {
        let mut images = Images::default();
        for _ in 0..10 {
            images.request("one", AVATAR);
        }
        assert_eq!(images.waiting.len(), 1);
        let key = images.waiting.pop_front().unwrap();
        images.active.insert(key.clone());
        images.request("one", thumbnail(80));
        assert!(images.waiting.is_empty());
        for n in 0..100 {
            images.request(&n.to_string(), AVATAR);
        }
        assert_eq!(images.waiting.len(), MAX_WAITING);
        images.clear();
        images.finish(Finished { key, generation: 0, protocol: Some(picture(&images.picker, AVATAR)) });
        assert!(images.active.is_empty() && images.waiting.is_empty() && images.cached.is_empty());
        images.finish(Finished {
            key: Key { url: "broken".into(), bounds: AVATAR },
            generation: images.generation,
            protocol: None,
        });
        images.request("broken", AVATAR);
        assert!(images.waiting.is_empty());
        for n in 0..=MAX_CACHED {
            cache(&mut images, &n.to_string(), AVATAR);
        }
        assert_eq!(images.cached.len(), MAX_CACHED);
        assert!(images.get("0", AVATAR).is_none());
    }

    #[test]
    fn scrolling_search_and_selection_follow_the_text() {
        let mut buffer = Buffer::new(100);
        let mut images = Images::default();
        for _ in 0..30 {
            buffer.notice("before");
        }
        let pics = Pictures { links: vec![("image".into(), 0)], ..Default::default() };
        buffer.push_with_pictures(StyledLine::plain("look here"), Kind::Server, Some(Box::new(pics)));
        buffer.scroll = 6;
        buffer.prepare_pictures(&mut images, 80, 20);
        assert_eq!(images.waiting.len(), 1);
        cache(&mut images, "image", thumbnail(80));
        buffer.prepare_pictures(&mut images, 80, 20);
        assert_eq!(buffer.scroll, 16);
        assert_eq!(buffer.total_rows(80), 41);
        assert_eq!(buffer.rows_below(30, 0, 80), Some(10));
        assert_eq!(buffer.rows_below(29, 0, 80), Some(11));
        let e = buffer.entry(30).unwrap();
        let s = Selection { buffer: buffer.id, anchor: e.cell_at(80, 0, 0), head: e.cell_at(80, 7, 0) };
        assert_eq!(buffer.selected_text(&s), "look here");
        buffer.scroll_to_bottom();
        cache(&mut images, "image", thumbnail(20));
        buffer.prepare_pictures(&mut images, 20, 20);
        assert_eq!(buffer.total_rows(20), 36);
        buffer.clear_pictures();
        assert_eq!(buffer.total_rows(20), 31);
    }

    fn line() -> Vec<Output> {
        vec![
            Output::LineAvatar(Avatar { id: Some("cat".into()), ..Default::default() }),
            Output::Line { line: StyledLine::plain("hello"), target: Target::Main },
            Output::InlineImage { url: "https://example.org/view.png".into() },
        ]
    }

    #[test]
    fn world_output_handles_opt_in_delayed_avatars_and_each_renderer() {
        let mut app = App::new(mpsc::unbounded_channel().0, mpsc::unbounded_channel().0, mpsc::unbounded_channel().0);
        app.overlay = None;
        app.toasts.clear();
        app.config = Config::default();
        let (mut session, _) = Session::new(1, &app.config, World::default(), None);
        session.apply(line(), true);
        assert!(session.output.entry(0).unwrap().pictures.is_none());
        app.config.settings.inline_images = true;
        session.engine.update_display_settings(&app.config.settings);
        session.apply(line(), true);
        let avatar = Avatar {
            id: Some("cat".into()),
            url: Some("https://example.org/cat.png".into()),
            click_url: Some("https://example.org/cat".into()),
            ..Default::default()
        };
        session.apply(vec![Output::AvatarUpdated(avatar)], true);
        app.sessions.push(session);
        app.tabs.push(Tab::Main(1));
        for kind in [ProtocolType::Halfblocks, ProtocolType::Iterm2, ProtocolType::Kitty, ProtocolType::Sixel] {
            app.images.clear();
            app.images.picker.set_protocol_type(kind);
            cache(&mut app.images, "https://example.org/cat.png", AVATAR);
            cache(&mut app.images, "https://example.org/view.png", thumbnail(80));
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
            let links = &app.hits.links;
            assert_eq!(links.iter().filter(|l| l.3.ends_with("/cat")).count(), 2, "{kind:?}");
            assert_eq!(links.iter().filter(|l| l.3.ends_with("view.png")).count(), 10, "{kind:?}");
            let row = links.iter().find(|l| l.3.ends_with("/cat")).unwrap().0;
            let cell = &terminal.backend().buffer()[(1, row)];
            assert!(cell.symbol() != " " || cell.bg != ratatui::style::Color::Reset, "{kind:?}");
            assert_eq!(terminal.backend().buffer()[(6, row)].symbol(), "h");
            assert_eq!(app.sessions[0].output.entry(1).unwrap().cell_at(78, 0, 5).start, 0);
            if kind == ProtocolType::Kitty {
                assert!(cell.symbol().contains("a=T"));
                terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
                assert!(!terminal.backend().buffer()[(1, row)].symbol().contains("a=T"));
            }
            // A short, scrolled pane clips the top and bottom of the thumbnail.
            app.sessions[0].output.scroll = 2;
            let mut short = Terminal::new(TestBackend::new(80, 10)).unwrap();
            short.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
            assert!(!app.hits.links.is_empty());
            assert!(app.hits.links.iter().all(|l| l.3.ends_with("view.png")));
            let mut split = Terminal::new(TestBackend::new(80, 19)).unwrap();
            split.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
            let divider = app.hits.scrolling.unwrap().1.bottom();
            assert!(app.hits.links.iter().any(|l| l.0 < divider && l.3.ends_with("view.png")));
            assert!(app.hits.links.iter().any(|l| l.0 > divider && l.3.ends_with("view.png")));
            assert!(!app.hits.links.iter().any(|l| l.0 == divider));
            app.sessions[0].output.scroll_to_bottom();
        }
    }
}
