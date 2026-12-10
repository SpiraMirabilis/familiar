//! The scrollback view: a read-only TextView that shows styled lines.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gtk::glib::translate::IntoGlib;
use gtk::prelude::*;
use gtk::{gdk, glib, pango};
use familiar_ansi::{Palette, Rgb, Style, StyledLine};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TagKey {
    fg: Option<Rgb>,
    bg: Option<Rgb>,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    link: Option<Arc<str>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prompt {
    None,
    /// A prompt ended by GA/EOR. It stays, and the next line starts below it.
    Terminated,
    /// An unterminated line shown after a timeout. The next output replaces it.
    Partial,
}

/// Style tags kept before unused ones are dropped (see `drop_unused_tags`).
const MIN_TAG_LIMIT: usize = 512;

fn rgba(c: Rgb) -> gdk::RGBA {
    gdk::RGBA::new(c.0 as f32 / 255.0, c.1 as f32 / 255.0, c.2 as f32 / 255.0, 1.0)
}

pub struct OutputView {
    pub root: gtk::Overlay,
    pub scrolled: gtk::ScrolledWindow,
    pub view: gtk::TextView,
    buffer: gtk::TextBuffer,
    palette: Palette,
    max_lines: Cell<usize>,
    show_timestamps: Cell<bool>,
    unread_while_scrolled: Rc<Cell<usize>>,
    jump_btn: gtk::Button,
    tags: RefCell<HashMap<TagKey, gtk::TextTag>>,
    links: RefCell<HashMap<gtk::TextTag, Arc<str>>>,
    /// How many style tags there may be before the ones no text uses are looked for.
    tag_limit: Cell<usize>,
    notice_tag: gtk::TextTag,
    /// Unstyled marker applied only to client notices (unlike `notice_tag`, which also styles timestamps).
    notice_line_tag: gtk::TextTag,
    echo_tag: gtk::TextTag,
    /// Start of the current prompt, including the newline before it.
    prompt_mark: gtk::TextMark,
    prompt: Cell<Prompt>,
    /// Keep the view scrolled to the bottom as text arrives.
    follow: Rc<Cell<bool>>,
    on_link: RefCell<Option<Box<dyn Fn(&str)>>>,
    /// A widget (an avatar) to put at the start of the next line.
    next_prefix: RefCell<Option<gtk::Widget>>,
    /// Character cell size, with the Pango context serial it was measured at.
    cell: Cell<Option<(u32, f64, f64)>>,
}

impl OutputView {
    pub fn new(palette: Palette, max_lines: usize) -> Rc<Self> {
        let buffer = gtk::TextBuffer::new(None);
        let view = gtk::TextView::builder()
            .buffer(&buffer)
            .editable(false)
            .cursor_visible(false)
            .wrap_mode(gtk::WrapMode::WordChar)
            .left_margin(8)
            .right_margin(8)
            .top_margin(6)
            .bottom_margin(6)
            .monospace(true)
            .css_classes(["mu-output"])
            .build();
        let scrolled = gtk::ScrolledWindow::builder()
            .child(&view)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();
        let jump_btn = gtk::Button::builder()
            .label("Jump to bottom ↓")
            .halign(gtk::Align::End)
            .valign(gtk::Align::End)
            .visible(false)
            .css_classes(["suggested-action", "mu-jump-bottom"])
            .build();
        let root = gtk::Overlay::builder().child(&scrolled).vexpand(true).build();
        root.add_overlay(&jump_btn);

        let notice_tag = gtk::TextTag::builder()
            .foreground_rgba(&rgba(palette.foreground.blend(palette.background, 0.45)))
            .style(pango::Style::Italic)
            .build();
        let notice_line_tag = gtk::TextTag::builder().build();
        let echo_tag = gtk::TextTag::builder().foreground_rgba(&rgba(palette.ansi[3])).build();
        buffer.tag_table().add(&notice_tag);
        buffer.tag_table().add(&notice_line_tag);
        buffer.tag_table().add(&echo_tag);
        let prompt_mark = buffer.create_mark(None, &buffer.end_iter(), true);

        let this = Rc::new(Self {
            root,
            scrolled,
            view,
            buffer,
            palette,
            max_lines: Cell::new(max_lines.max(100)),
            show_timestamps: Cell::new(false),
            unread_while_scrolled: Rc::new(Cell::new(0)),
            jump_btn,
            tags: RefCell::default(),
            links: RefCell::default(),
            tag_limit: Cell::new(MIN_TAG_LIMIT),
            notice_tag,
            notice_line_tag,
            echo_tag,
            prompt_mark,
            prompt: Cell::new(Prompt::None),
            follow: Rc::new(Cell::new(true)),
            on_link: RefCell::default(),
            next_prefix: RefCell::default(),
            cell: Cell::new(None),
        });
        {
            let weak = Rc::downgrade(&this);
            this.jump_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.scroll_to_bottom();
                }
            });
        }
        this.setup_scrolling();
        this.setup_links();
        this
    }

    pub fn set_max_lines(&self, max_lines: usize) {
        self.max_lines.set(max_lines.max(100));
        self.trim();
    }

    pub fn set_show_timestamps(&self, show: bool) {
        self.show_timestamps.set(show);
    }

    /// Jumps back to the bottom of scrollback and resumes auto-follow.
    pub fn scroll_to_bottom(&self) {
        self.follow.set(true);
        self.unread_while_scrolled.set(0);
        self.jump_btn.set_visible(false);
        let adj = self.scrolled.vadjustment();
        if adj.page_size() > 0.0 {
            adj.set_value(adj.upper() - adj.page_size());
        }
    }

    /// Unique words from recent output matching `prefix` (case-insensitive), newest first.
    pub fn words_matching(&self, prefix: &str) -> Vec<String> {
        if prefix.is_empty() {
            return Vec::new();
        }
        let needle = prefix.to_lowercase();
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for line in self.last_lines(200, true).into_iter().rev() {
            for word in line.split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '\''))) {
                if word.len() > prefix.len() && word.to_lowercase().starts_with(&needle) {
                    let key = word.to_lowercase();
                    if seen.insert(key) {
                        out.push(word.to_string());
                        if out.len() >= 32 {
                            return out;
                        }
                    }
                }
            }
        }
        out
    }

    pub fn connect_link<F: Fn(&str) + 'static>(&self, f: F) {
        *self.on_link.borrow_mut() = Some(Box::new(f));
    }

    /// Keeps the view pinned to the bottom while `follow` is set.
    ///
    /// `follow` only changes in response to user input (wheel, scrollbar, selection drags, Page
    /// Up/Down). The adjustment's value can't be used to decide it: GtkTextView measures wrapped
    /// lines lazily and moves the adjustment itself as it does, which would look like the user
    /// scrolling up.
    fn setup_scrolling(&self) {
        let adj = self.scrolled.vadjustment();
        let follow = self.follow.clone();
        let pointer_down = Rc::new(Cell::new(false));
        // A key that scrolls (Page Up, the arrows) is being handled.
        let key_scroll = Rc::new(Cell::new(false));

        let at_bottom = |adj: &gtk::Adjustment| adj.value() >= adj.upper() - adj.page_size() - 4.0;
        // Not before the view has a size: scrolling a view with no height makes GtkTextView put
        // the line that's last at that moment at the top for good, hiding everything before it
        // (the "Connecting" notices, and a fast server's first lines).
        let to_bottom = |adj: &gtk::Adjustment| {
            if adj.page_size() > 0.0 {
                adj.set_value(adj.upper() - adj.page_size());
            }
        };

        {
            let follow = follow.clone();
            let pointer_down = pointer_down.clone();
            let key_scroll = key_scroll.clone();
            let unread = self.unread_while_scrolled.clone();
            let jump_btn = self.jump_btn.clone();
            adj.connect_value_changed(move |adj| {
                if pointer_down.get() || key_scroll.get() {
                    // Dragging the scrollbar, or a selection that auto-scrolls.
                    let bottom = at_bottom(adj);
                    follow.set(bottom);
                    if bottom {
                        unread.set(0);
                        jump_btn.set_visible(false);
                    }
                } else if follow.get() && !at_bottom(adj) {
                    to_bottom(adj);
                }
            });
        }
        for notify in ["upper", "page-size"] {
            let follow = follow.clone();
            adj.connect_notify_local(Some(notify), move |adj, _| {
                if follow.get() {
                    to_bottom(adj);
                }
            });
        }

        // Wheel and touchpad. This runs before the scrolled window moves, so scrolling up stops
        // following before the value changes.
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let follow = follow.clone();
            let adj = adj.clone();
            scroll.connect_scroll(move |_, _, dy| {
                if dy < 0.0 {
                    // Only if there's somewhere to scroll to: otherwise nothing moves, and
                    // nothing would show that later output isn't being followed.
                    if adj.upper() - adj.page_size() > adj.lower() + 1.0 {
                        follow.set(false);
                    }
                } else {
                    let follow = follow.clone();
                    let adj = adj.clone();
                    glib::idle_add_local_once(move || follow.set(at_bottom(&adj)));
                }
                glib::Propagation::Proceed
            });
        }
        self.scrolled.add_controller(scroll);

        // Mouse button held on the scrollbar or the text (selecting). While it's down, the user
        // is in control; on release, follow again if they left the view at the bottom.
        let legacy = gtk::EventControllerLegacy::new();
        legacy.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let adj = adj.clone();
            let follow = follow.clone();
            legacy.connect_event(move |_, event| {
                match event.event_type() {
                    // Not the button that opens the context menu: the menu takes its release,
                    // which would leave this set.
                    gdk::EventType::ButtonPress => {
                        let secondary = event.downcast_ref::<gdk::ButtonEvent>().is_some_and(|e| e.button() == gdk::BUTTON_SECONDARY);
                        pointer_down.set(!secondary);
                    }
                    // Dragging on a touchscreen scrolls too.
                    gdk::EventType::TouchBegin => pointer_down.set(true),
                    gdk::EventType::ButtonRelease | gdk::EventType::TouchEnd | gdk::EventType::TouchCancel => {
                        pointer_down.set(false);
                        follow.set(at_bottom(&adj));
                    }
                    // Keys that scroll the output when it has the focus. Follow again afterwards
                    // only if they left the view at the bottom.
                    gdk::EventType::KeyPress => {
                        let key = event.downcast_ref::<gdk::KeyEvent>().map(|e| e.keyval());
                        use gdk::Key;
                        let up = key.is_some_and(|key| [Key::Page_Up, Key::Up, Key::Home, Key::KP_Page_Up, Key::KP_Up, Key::KP_Home].contains(&key));
                        let down = key.is_some_and(|key| [Key::Page_Down, Key::Down, Key::End, Key::KP_Page_Down, Key::KP_Down, Key::KP_End].contains(&key));
                        // As for the wheel: only if there's somewhere to scroll up to.
                        if up && adj.upper() - adj.page_size() > adj.lower() + 1.0 {
                            follow.set(false);
                        }
                        if (up || down) && !key_scroll.replace(true) {
                            let (follow, adj, key_scroll) = (follow.clone(), adj.clone(), key_scroll.clone());
                            glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || {
                                key_scroll.set(false);
                                follow.set(at_bottom(&adj));
                            });
                        }
                    }
                    _ => {}
                }
                glib::Propagation::Proceed
            });
        }
        self.scrolled.add_controller(legacy);

        // A flick on a touchscreen keeps scrolling after the finger lifts; follow again when it
        // comes to rest at the bottom.
        self.scrolled.connect_edge_reached(move |_, edge| {
            if edge == gtk::PositionType::Bottom {
                follow.set(true);
            }
        });
    }

    fn link_at(&self, x: f64, y: f64) -> Option<Arc<str>> {
        let (bx, by) = self.view.window_to_buffer_coords(gtk::TextWindowType::Widget, x as i32, y as i32);
        let iter = self.view.iter_at_location(bx, by)?;
        // The nearest character is given for a place with no text (below the last line, past a
        // line's end, in the margin), so check that this one is under the pointer.
        let at = self.view.iter_location(&iter);
        if bx < at.x() || bx >= at.x() + at.width() || by < at.y() || by >= at.y() + at.height() {
            return None;
        }
        let links = self.links.borrow();
        iter.tags().iter().find_map(|tag| links.get(tag).cloned())
    }

    fn setup_links(self: &Rc<Self>) {
        let click = gtk::GestureClick::builder().button(gdk::BUTTON_PRIMARY).build();
        let weak = Rc::downgrade(self);
        click.connect_released(move |gesture, _, x, y| {
            let Some(this) = weak.upgrade() else { return };
            // Don't follow the link when the user finished selecting text.
            if this.buffer.has_selection() {
                return;
            }
            if let Some(link) = this.link_at(x, y) {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                if let Some(f) = this.on_link.borrow().as_ref() {
                    f(&link);
                }
            }
        });
        self.view.add_controller(click);

        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_motion(move |_, x, y| {
            let Some(this) = weak.upgrade() else { return };
            let link = this.link_at(x, y);
            this.view.set_cursor_from_name(Some(if link.is_some() { "pointer" } else { "text" }));
            this.view.set_tooltip_text(link.as_deref());
        });
        self.view.add_controller(motion);
    }

    fn tag_for(&self, style: &Style) -> Option<gtk::TextTag> {
        let (fg, bg) = self.palette.resolve(style);
        let key = TagKey {
            fg: (fg != self.palette.foreground).then_some(fg),
            bg: (bg != self.palette.background).then_some(bg),
            bold: style.bold,
            italic: style.italic,
            underline: style.underline || style.link.is_some(),
            strike: style.strike,
            link: style.link.clone(),
        };
        if key == (TagKey { fg: None, bg: None, bold: false, italic: false, underline: false, strike: false, link: None })
        {
            return None;
        }
        let mut tags = self.tags.borrow_mut();
        if let Some(tag) = tags.get(&key) {
            return Some(tag.clone());
        }
        let tag = gtk::TextTag::new(None);
        if let Some(fg) = key.fg {
            tag.set_foreground_rgba(Some(&rgba(fg)));
        }
        if let Some(bg) = key.bg {
            tag.set_background_rgba(Some(&rgba(bg)));
        }
        if key.bold {
            tag.set_weight(pango::Weight::Bold.into_glib());
        }
        if key.italic {
            tag.set_style(pango::Style::Italic);
        }
        if key.underline {
            tag.set_underline(pango::Underline::Single);
        }
        if key.strike {
            tag.set_strikethrough(true);
        }
        self.buffer.tag_table().add(&tag);
        if let Some(link) = &key.link {
            self.links.borrow_mut().insert(tag.clone(), link.clone());
        }
        tags.insert(key, tag.clone());
        Some(tag)
    }

    /// Removes a partial-line prompt, if one is shown.
    fn clear_partial(&self) {
        if self.prompt.get() == Prompt::Partial {
            let mut start = self.buffer.iter_at_mark(&self.prompt_mark);
            let mut end = self.buffer.end_iter();
            self.buffer.delete(&mut start, &mut end);
        }
        self.prompt.set(Prompt::None);
    }

    /// Inserts a newline if the buffer isn't empty, so every line after the first starts on its
    /// own row without leaving a blank row at the bottom.
    fn start_line(&self) -> gtk::TextIter {
        let mut iter = self.buffer.end_iter();
        if self.buffer.char_count() > 0 {
            self.buffer.insert(&mut iter, "\n");
        }
        iter
    }

    fn insert_styled(&self, iter: &mut gtk::TextIter, line: &StyledLine) {
        for span in &line.spans {
            let text = line.span_text(span);
            match self.tag_for(&span.style) {
                Some(tag) => self.buffer.insert_with_tags(iter, text, &[&tag]),
                None => self.buffer.insert(iter, text),
            }
        }
    }

    pub fn append_line(&self, line: &StyledLine) {
        self.clear_partial();
        let mut iter = self.start_line();
        if self.show_timestamps.get() {
            let stamp = format!("[{}] ", current_hms());
            self.buffer.insert_with_tags(&mut iter, &stamp, &[&self.notice_tag]);
        }
        if let Some(widget) = self.next_prefix.borrow_mut().take() {
            self.insert_widget(&mut iter, &widget);
            self.buffer.insert(&mut iter, " ");
        }
        self.insert_styled(&mut iter, line);
        self.trim();
        if !self.follow.get() {
            let n = self.unread_while_scrolled.get() + 1;
            self.unread_while_scrolled.set(n);
            let label = if n == 1 { "1 new line ↓".into() } else { format!("{n} new lines ↓") };
            self.jump_btn.set_label(&label);
            self.jump_btn.set_visible(true);
        }
    }

    fn insert_widget(&self, iter: &mut gtk::TextIter, widget: &impl IsA<gtk::Widget>) {
        let anchor = self.buffer.create_child_anchor(iter);
        self.view.add_child_at_anchor(widget, &anchor);
    }

    /// Puts `widget` (an avatar) at the start of the next line.
    pub fn set_next_prefix(&self, widget: &impl IsA<gtk::Widget>) {
        *self.next_prefix.borrow_mut() = Some(widget.clone().upcast());
    }

    /// Adds a line holding just `widget` (an inline image).
    pub fn append_widget(&self, widget: &impl IsA<gtk::Widget>) {
        self.clear_partial();
        let mut iter = self.start_line();
        self.insert_widget(&mut iter, widget);
        self.trim();
    }

    pub fn set_prompt(&self, line: &StyledLine, terminated: bool) {
        self.clear_partial();
        self.buffer.move_mark(&self.prompt_mark, &self.buffer.end_iter());
        let mut iter = self.start_line();
        self.insert_styled(&mut iter, line);
        self.prompt.set(if terminated { Prompt::Terminated } else { Prompt::Partial });
    }

    fn append_tagged(&self, text: &str, tag: &gtk::TextTag) {
        self.clear_partial();
        let mut iter = self.start_line();
        self.buffer.insert_with_tags(&mut iter, text, &[tag]);
        self.trim();
    }

    /// A client message, shown dimmed.
    pub fn notice(&self, text: &str) {
        self.clear_partial();
        let mut iter = self.start_line();
        self.buffer.insert_with_tags(&mut iter, text, &[&self.notice_tag, &self.notice_line_tag]);
        self.trim();
    }

    /// A command the user sent. It goes on the prompt's line, if there is a prompt.
    pub fn echo(&self, text: &str) {
        if self.prompt.get() == Prompt::None {
            self.append_tagged(text, &self.echo_tag);
        } else {
            self.prompt.set(Prompt::None);
            let mut iter = self.buffer.end_iter();
            self.buffer.insert_with_tags(&mut iter, text, &[&self.echo_tag]);
        }
    }

    /// The last `n` lines, as plain text, oldest first.
    /// Client notices are excluded unless `include_notices` is true.
    #[cfg_attr(not(feature = "agents"), allow(dead_code))]
    pub fn last_lines(&self, n: usize, include_notices: bool) -> Vec<String> {
        if n == 0 || self.buffer.char_count() == 0 {
            return Vec::new();
        }
        let line_count = self.buffer.line_count();
        let mut out = Vec::with_capacity(n.min(line_count.max(0) as usize));
        for idx in (0..line_count).rev() {
            let Some(start) = self.buffer.iter_at_line(idx) else { continue };
            let end = if idx + 1 < line_count {
                self.buffer.iter_at_line(idx + 1).unwrap_or_else(|| self.buffer.end_iter())
            } else {
                self.buffer.end_iter()
            };
            if idx + 1 == line_count && start == end {
                continue;
            }
            if !include_notices && start.has_tag(&self.notice_line_tag) {
                continue;
            }
            let raw = self.buffer.text(&start, &end, false);
            let line = raw.trim_end_matches('\n');
            // Without the placeholders that stand for pictures (avatars, inline images).
            out.push(line.replace("\u{fffc} ", "").replace('\u{fffc}', ""));
            if out.len() == n {
                break;
            }
        }
        out.reverse();
        out
    }

    pub fn clear(&self) {
        self.buffer.set_text("");
        self.prompt.set(Prompt::None);
        self.drop_unused_links();
    }

    /// Every link has a tag of its own, so on a busy world they'd pile up for ever. Drops the
    /// ones whose text has scrolled out of the buffer.
    fn drop_unused_links(&self) {
        let start = self.buffer.start_iter();
        let table = self.buffer.tag_table();
        let mut dead = HashSet::new();
        self.links.borrow_mut().retain(|tag, _| {
            let mut iter = start;
            let used = iter.has_tag(tag) || iter.forward_to_tag_toggle(Some(tag));
            if !used {
                table.remove(tag);
                dead.insert(tag.clone());
            }
            used
        });
        if !dead.is_empty() {
            self.tags.borrow_mut().retain(|_, tag| !dead.contains(tag));
        }
        self.drop_unused_tags();
    }

    /// Every colour and attribute combination has a tag too, and truecolor gradients make
    /// thousands. Once there are many, drops the ones whose text has scrolled out.
    fn drop_unused_tags(&self) {
        let mut tags = self.tags.borrow_mut();
        if tags.len() <= self.tag_limit.get() {
            return;
        }
        let start = self.buffer.start_iter();
        let table = self.buffer.tag_table();
        tags.retain(|_, tag| {
            let mut iter = start;
            let used = iter.has_tag(tag) || iter.forward_to_tag_toggle(Some(tag));
            if !used {
                table.remove(tag);
            }
            used
        });
        // Not again until there are as many more, so a buffer that really uses this many isn't
        // searched on every trim.
        self.tag_limit.set((tags.len() * 2).max(MIN_TAG_LIMIT));
    }

    fn trim(&self) {
        // Trim in chunks so we aren't deleting a line for every line added.
        let lines = self.buffer.line_count() as usize;
        let max = self.max_lines.get();
        if lines > max + 200 {
            let mut start = self.buffer.start_iter();
            if let Some(mut end) = self.buffer.iter_at_line((lines - max) as i32) {
                self.buffer.delete(&mut start, &mut end);
                self.drop_unused_links();
            }
        }
    }

    pub fn scroll_page(&self, up: bool) {
        let adj = self.scrolled.vadjustment();
        let step = adj.page_size() * 0.9;
        let bottom = adj.upper() - adj.page_size();
        let value = (if up { adj.value() - step } else { adj.value() + step }).clamp(adj.lower(), bottom);
        // Set follow first, so the value-changed handler doesn't snap back to the bottom.
        let at_end = value >= bottom - 4.0;
        self.follow.set(at_end);
        if at_end {
            self.unread_while_scrolled.set(0);
            self.jump_btn.set_visible(false);
        }
        adj.set_value(value);
    }

    pub fn buffer(&self) -> &gtk::TextBuffer {
        &self.buffer
    }

    /// Scrolls to a mark (a find match) and stops following new output, so it stays in view.
    pub fn show_mark(&self, mark: &gtk::TextMark) {
        self.follow.set(false);
        self.view.scroll_to_mark(mark, 0.0, true, 0.0, 0.4);
    }

    pub fn scroll_to_end(&self) {
        self.scroll_to_bottom();
    }

    /// The visible size in character cells, for NAWS.
    pub fn grid_size(&self) -> Option<(u16, u16)> {
        let width = self.view.width() - self.view.left_margin() - self.view.right_margin();
        let height = self.scrolled.height() - self.view.top_margin() - self.view.bottom_margin();
        if width <= 0 || height <= 0 {
            return None;
        }
        // This runs every frame, and measuring a font isn't free: only do it when the font (or
        // anything else in the Pango context) has changed.
        let context = self.view.pango_context();
        let serial = context.serial();
        let (char_width, line_height) = match self.cell.get() {
            Some((at, w, h)) if at == serial => (w, h),
            _ => {
                let metrics = context.metrics(None, None);
                let w = metrics.approximate_char_width() as f64 / pango::SCALE as f64;
                let h = metrics.height() as f64 / pango::SCALE as f64;
                self.cell.set(Some((serial, w, h)));
                (w, h)
            }
        };
        if char_width <= 0.0 || line_height <= 0.0 {
            return None;
        }
        let cols = (width as f64 / char_width).floor().clamp(1.0, u16::MAX as f64) as u16;
        let rows = (height as f64 / line_height).floor().clamp(1.0, u16::MAX as f64) as u16;
        Some((cols, rows))
    }
}

fn current_hms() -> String {
    glib::DateTime::now_local()
        .ok()
        .and_then(|dt| dt.format("%H:%M:%S").ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}
