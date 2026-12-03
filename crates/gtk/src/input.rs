//! The command input: a multi-line TextView with history, plus a password entry that replaces
//! it while the server has echo turned on.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use familiar_engine::{History, KeyChord};

pub struct InputView {
    pub root: gtk::Stack,
    /// A GtkSourceView (with no source features on) so libspelling can check it.
    pub view: sourceview5::View,
    /// Inline grey ghost text for history autosuggestions, overlaid on `view`.
    ghost: gtk::Label,
    /// Keeps spellchecking running for as long as the input exists.
    #[cfg(feature = "spelling")]
    spelling: RefCell<Option<libspelling::TextBufferAdapter>>,
    password: gtk::PasswordEntry,
    history: RefCell<History>,
    history_path: RefCell<Option<PathBuf>>,
    history_completion: Cell<bool>,
    /// True while the buffer holds a recalled history entry not edited since.
    recalled: Cell<bool>,
    /// True while updating the buffer programmatically (Up/Down recall).
    updating: Cell<bool>,
    /// True while an input method is composing text (its preedit is shown in the view).
    composing: Rc<Cell<bool>>,
    on_submit: RefCell<Option<Box<dyn Fn(String, bool)>>>,
    on_page: RefCell<Option<Box<dyn Fn(bool)>>>,
    on_key: RefCell<Option<Box<dyn Fn(&KeyChord) -> bool>>>,
    on_changed: RefCell<Option<Box<dyn Fn(&str)>>>,
    on_complete: RefCell<Option<Box<dyn Fn(&str) -> Vec<String>>>>,
    tab_cycle: RefCell<Option<(String, Vec<String>, usize)>>,
}

impl InputView {
    pub fn new(history_size: usize, spellcheck: bool, history_completion: bool, history_path: Option<PathBuf>) -> Rc<Self> {
        let buffer = sourceview5::Buffer::new(None);
        crate::code_editor::follow_dark_mode(&buffer);
        // Underline misspellings; right-click a word for suggestions.
        #[cfg(not(feature = "spelling"))]
        let _ = spellcheck;
        #[cfg(feature = "spelling")]
        let spelling = spellcheck.then(|| {
            let adapter = libspelling::TextBufferAdapter::new(&buffer, &libspelling::Checker::default());
            adapter.set_enabled(true);
            adapter
        });
        let view = sourceview5::View::builder()
            .buffer(&buffer)
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .left_margin(8)
            .right_margin(8)
            .top_margin(6)
            .bottom_margin(6)
            .monospace(true)
            .css_classes(["mu-input"])
            .build();
        let ghost = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .can_target(false)
            .focusable(false)
            .selectable(false)
            .visible(false)
            .css_classes(["mu-ghost"])
            .build();
        view.add_overlay(&ghost, 0, 0);
        let scrolled = gtk::ScrolledWindow::builder()
            .child(&view)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(160)
            .build();
        let password = gtk::PasswordEntry::builder()
            .show_peek_icon(true)
            .placeholder_text("Password (the server turned off echo)")
            .margin_start(6)
            .margin_end(6)
            .margin_top(6)
            .margin_bottom(6)
            .build();

        #[cfg(feature = "spelling")]
        if let Some(adapter) = &spelling {
            view.set_extra_menu(Some(&adapter.menu_model()));
            view.insert_action_group("spelling", Some(adapter));
        }
        let root = gtk::Stack::new();
        root.add_named(&scrolled, Some("text"));
        root.add_named(&password, Some("password"));

        let history = match (&history_path, history_completion) {
            (Some(path), true) => History::load(path, history_size),
            _ => History::new(history_size),
        };
        let this = Rc::new(Self {
            root,
            view,
            ghost,
            #[cfg(feature = "spelling")]
            spelling: RefCell::new(spelling),
            password,
            history: RefCell::new(history),
            history_path: RefCell::new(history_path),
            history_completion: Cell::new(history_completion),
            recalled: Cell::new(false),
            updating: Cell::new(false),
            composing: Rc::default(),
            on_submit: RefCell::default(),
            on_page: RefCell::default(),
            on_key: RefCell::default(),
            on_changed: RefCell::default(),
            on_complete: RefCell::default(),
            tab_cycle: RefCell::default(),
        });
        this.setup_keys();
        this.setup_ghost();

        let weak = Rc::downgrade(&this);
        this.password.connect_activate(move |entry| {
            let Some(this) = weak.upgrade() else { return };
            let text = entry.text().to_string();
            entry.set_text("");
            if let Some(f) = this.on_submit.borrow().as_ref() {
                f(text, true);
            }
        });
        this
    }

    pub fn set_history_completion(self: &Rc<Self>, enabled: bool) {
        if self.history_completion.get() == enabled {
            return;
        }
        self.history_completion.set(enabled);
        self.history.borrow_mut().reset();
        self.recalled.set(false);
        if enabled
            && self.history.borrow().entries().is_empty()
            && let Some(path) = self.history_path.borrow().as_ref()
        {
            let max = self.history.borrow().max_entries();
            *self.history.borrow_mut() = History::load(path, max);
        }
        self.update_ghost();
    }

    pub fn set_history_path(&self, path: PathBuf) {
        *self.history_path.borrow_mut() = Some(path);
    }

    pub fn set_spellcheck(&self, enabled: bool) {
        #[cfg(not(feature = "spelling"))]
        let _ = enabled;
        #[cfg(feature = "spelling")]
        {
            let mut slot = self.spelling.borrow_mut();
            if let Some(adapter) = slot.as_ref() {
                adapter.set_enabled(enabled);
            } else if enabled && let Some(buffer) = self.view.buffer().downcast_ref::<sourceview5::Buffer>() {
                let adapter = libspelling::TextBufferAdapter::new(buffer, &libspelling::Checker::default());
                adapter.set_enabled(true);
                self.view.set_extra_menu(Some(&adapter.menu_model()));
                self.view.insert_action_group("spelling", Some(&adapter));
                *slot = Some(adapter);
            }
        }
    }

    pub fn connect_changed<F: Fn(&str) + 'static>(&self, f: F) {
        *self.on_changed.borrow_mut() = Some(Box::new(f));
    }

    pub fn connect_complete<F: Fn(&str) -> Vec<String> + 'static>(&self, f: F) {
        *self.on_complete.borrow_mut() = Some(Box::new(f));
    }

    /// `f(text, secret)` is called when the user presses Enter. `secret` is true for password
    /// entry, which must not be echoed or logged.
    pub fn connect_submit<F: Fn(String, bool) + 'static>(&self, f: F) {
        *self.on_submit.borrow_mut() = Some(Box::new(f));
    }

    /// `f(chord)` sees every key press first (after the window's shortcuts), for keyboard
    /// macros. Returning true consumes the key.
    pub fn connect_key<F: Fn(&KeyChord) -> bool + 'static>(&self, f: F) {
        *self.on_key.borrow_mut() = Some(Box::new(f));
    }

    /// `f(up)` is called for Page Up / Page Down, to scroll the output.
    pub fn connect_page<F: Fn(bool) + 'static>(&self, f: F) {
        *self.on_page.borrow_mut() = Some(Box::new(f));
    }

    pub fn set_password_mode(&self, on: bool) {
        let focused = self.has_focus();
        self.root.set_visible_child_name(if on { "password" } else { "text" });
        if focused {
            self.grab_focus();
        }
    }

    pub fn has_focus(&self) -> bool {
        self.view.has_focus() || self.password.has_focus() || self.password.focus_child().is_some()
    }

    pub fn grab_focus(&self) {
        if self.root.visible_child_name().as_deref() == Some("password") {
            self.password.grab_focus();
        } else {
            self.view.grab_focus();
        }
    }

    /// Types text at the cursor. Used when the user starts typing while the output has focus.
    pub fn insert(&self, text: &str) {
        self.grab_focus();
        if self.root.visible_child_name().as_deref() == Some("password") {
            let mut pos = self.password.position();
            self.password.insert_text(text, &mut pos);
            self.password.set_position(pos);
        } else {
            self.view.buffer().insert_at_cursor(text);
        }
    }

    pub fn set_text(&self, text: &str) {
        let buffer = self.view.buffer();
        buffer.set_text(text);
        buffer.place_cursor(&buffer.end_iter());
    }

    fn set_recalled_text(self: &Rc<Self>, text: &str, browsing: bool) {
        self.updating.set(true);
        self.set_text(text);
        self.updating.set(false);
        self.recalled.set(browsing);
        self.update_ghost();
    }

    /// What was sent, oldest first.
    pub fn history(&self) -> Vec<String> {
        self.history.borrow().entries().to_vec()
    }

    fn text(&self) -> String {
        let buffer = self.view.buffer();
        buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string()
    }

    fn on_first_visual_row(&self) -> bool {
        let buffer = self.view.buffer();
        let mut iter = buffer.iter_at_mark(&buffer.get_insert());
        !self.view.backward_display_line(&mut iter)
    }

    fn on_last_visual_row(&self) -> bool {
        let buffer = self.view.buffer();
        let mut iter = buffer.iter_at_mark(&buffer.get_insert());
        !self.view.forward_display_line(&mut iter)
    }

    fn complete_word(self: &Rc<Self>) -> bool {
        let buffer = self.view.buffer();
        if buffer.has_selection() {
            return false;
        }
        let cursor = buffer.iter_at_mark(&buffer.get_insert());
        let before = buffer.text(&buffer.start_iter(), &cursor, false);
        let word_start_byte = before
            .rfind(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '\'' | '/')))
            .map_or(0, |i| i + before[i..].chars().next().map_or(1, char::len_utf8));
        let current_word = &before[word_start_byte..];
        if current_word.is_empty() {
            return false;
        }
        let replacement = {
            let mut cycle = self.tab_cycle.borrow_mut();
            if let Some((_prefix, list, idx)) = cycle.as_mut()
                && !list.is_empty()
                && list[*idx] == current_word
            {
                *idx = (*idx + 1) % list.len();
                list[*idx].clone()
            } else {
                let cb = self.on_complete.borrow();
                let Some(f) = cb.as_ref() else { return false };
                let list = f(current_word);
                if list.is_empty() {
                    return false;
                }
                let first = list[0].clone();
                *cycle = Some((current_word.to_string(), list, 0));
                first
            }
        };
        let char_start = before[..word_start_byte].chars().count() as i32;
        let mut start = buffer.iter_at_offset(char_start);
        let mut end = buffer.iter_at_mark(&buffer.get_insert());
        self.updating.set(true);
        buffer.delete(&mut start, &mut end);
        buffer.insert(&mut start, &replacement);
        self.updating.set(false);
        self.update_ghost();
        if let Some(f) = self.on_changed.borrow().as_ref() {
            f(&self.text());
        }
        true
    }

    fn history_suggestion(&self) -> Option<String> {
        if !self.history_completion.get() || self.recalled.get() {
            return None;
        }
        let buffer = self.view.buffer();
        if buffer.has_selection() {
            return None;
        }
        let end = buffer.end_iter();
        if buffer.iter_at_mark(&buffer.get_insert()) != end {
            return None;
        }
        let text = self.text();
        if text.is_empty() || text.ends_with('\n') {
            return None;
        }
        self.history.borrow().suggest(&text).map(str::to_string)
    }

    fn accept_history_suggestion(self: &Rc<Self>) -> bool {
        let Some(suffix) = self.history_suggestion() else { return false };
        let full = format!("{}{}", self.text(), suffix);
        self.set_text(&full);
        true
    }

    fn setup_ghost(self: &Rc<Self>) {
        let buffer = self.view.buffer();
        let weak = Rc::downgrade(self);
        buffer.connect_changed(move |_| {
            let Some(this) = weak.upgrade() else { return };
            if !this.updating.get() {
                this.history.borrow_mut().reset();
                this.recalled.set(false);
                *this.tab_cycle.borrow_mut() = None;
            }
            this.update_ghost();
            if let Some(f) = this.on_changed.borrow().as_ref() {
                f(&this.text());
            }
        });
        let weak = Rc::downgrade(self);
        buffer.connect_cursor_position_notify(move |_| {
            let Some(this) = weak.upgrade() else { return };
            this.update_ghost();
        });
        let weak = Rc::downgrade(self);
        buffer.connect_has_selection_notify(move |_| {
            let Some(this) = weak.upgrade() else { return };
            this.update_ghost();
        });
    }

    fn update_ghost(self: &Rc<Self>) {
        let Some(suggestion) = self.history_suggestion() else {
            self.ghost.set_visible(false);
            return;
        };
        let display = match suggestion.split_once('\n') {
            Some((first, _)) => format!("{first}…"),
            None => suggestion,
        };
        self.ghost.set_text(&display);
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(this) = weak.upgrade() else { return };
            this.position_ghost();
        });
    }

    fn position_ghost(&self) {
        if self.history_suggestion().is_none() {
            self.ghost.set_visible(false);
            return;
        }
        let buffer = self.view.buffer();
        let end = buffer.end_iter();
        let loc = self.view.iter_location(&end);
        let (wx, _) = self.view.buffer_to_window_coords(gtk::TextWindowType::Widget, loc.x(), loc.y());
        let avail = (self.view.width() - self.view.right_margin() - wx).max(0);
        if avail <= 0 {
            self.ghost.set_visible(false);
            return;
        }
        self.ghost.set_size_request(avail, loc.height());
        self.view.move_overlay(&self.ghost, loc.x(), loc.y());
        self.ghost.set_visible(true);
    }

    fn submit(&self) {
        let text = self.text();
        self.ghost.set_visible(false);
        self.view.buffer().set_text("");
        // A login typed by hand has a password in it: it isn't kept, so it's neither written to
        // the history file nor offered back as a suggestion.
        if !familiar_engine::looks_like_login(&text) {
            let mut history = self.history.borrow_mut();
            history.push(&text);
            if self.history_completion.get()
                && let Some(path) = self.history_path.borrow().as_ref()
            {
                let _ = history.save(path);
            }
        }
        if let Some(f) = self.on_submit.borrow().as_ref() {
            f(text, false);
        }
    }

    fn setup_keys(self: &Rc<Self>) {
        let composing = self.composing.clone();
        self.view.connect_preedit_changed(move |_, preedit| composing.set(!preedit.is_empty()));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |controller, key, keycode, state| {
            let Some(this) = weak.upgrade() else { return glib::Propagation::Proceed };
            // This runs before the view's input method, which needs Enter, the arrows, Tab and
            // Escape for itself while it's composing (choosing a CJK candidate, say).
            if this.composing.get() {
                return glib::Propagation::Proceed;
            }
            let chord = crate::keys::chord(controller, key, keycode, state);
            if let Some(chord) = chord
                && this.on_key.borrow().as_ref().is_some_and(|f| f(&chord))
            {
                return glib::Propagation::Stop;
            }
            let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
            let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
            let alt = state.contains(gdk::ModifierType::ALT_MASK);
            match key {
                gdk::Key::Return | gdk::Key::KP_Enter if !shift => {
                    this.submit();
                    glib::Propagation::Stop
                }
                gdk::Key::Tab if !shift && !ctrl && !alt => {
                    if this.accept_history_suggestion() || this.complete_word() {
                        glib::Propagation::Stop
                    } else {
                        glib::Propagation::Proceed
                    }
                }
                gdk::Key::Up if ctrl || this.on_first_visual_row() => {
                    let current = this.text();
                    let next = {
                        let mut h = this.history.borrow_mut();
                        if this.history_completion.get() { h.older_matching(&current) } else { h.older(&current) }
                    };
                    if let Some(text) = next {
                        let browsing = this.history.borrow().is_browsing();
                        this.set_recalled_text(&text, browsing);
                    }
                    glib::Propagation::Stop
                }
                gdk::Key::Down if ctrl || this.on_last_visual_row() => {
                    let next = {
                        let mut h = this.history.borrow_mut();
                        if this.history_completion.get() { h.newer_matching() } else { h.newer() }
                    };
                    if let Some(text) = next {
                        let browsing = this.history.borrow().is_browsing();
                        this.set_recalled_text(&text, browsing);
                    }
                    glib::Propagation::Stop
                }
                gdk::Key::Page_Up | gdk::Key::Page_Down => {
                    if let Some(f) = this.on_page.borrow().as_ref() {
                        f(key == gdk::Key::Page_Up);
                    }
                    glib::Propagation::Stop
                }
                gdk::Key::Escape => {
                    this.history.borrow_mut().reset();
                    this.recalled.set(false);
                    this.view.buffer().set_text("");
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        self.view.add_controller(keys);
    }
}

#[cfg(test)]
mod tests {
    use familiar_engine::looks_like_login;

    #[test]
    fn logins_are_recognised() {
        assert!(looks_like_login("connect Bob hunter2"));
        assert!(looks_like_login("  CO bob hunter2"));
        assert!(looks_like_login("create Bob hunter2"));
        assert!(!looks_like_login("connect guest"));
        assert!(!looks_like_login("c bob hunter2"));
        assert!(!looks_like_login("say connect the red wire"));
        assert!(!looks_like_login(""));
    }
}
