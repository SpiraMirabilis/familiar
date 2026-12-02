//! A puppet's tab: its own output and input, sharing the character's connection.

use std::rc::Rc;

use gtk::prelude::*;
use familiar_ansi::Palette;

use crate::find_bar::FindBar;
use crate::input::InputView;
use crate::output::OutputView;

pub struct PuppetView {
    pub root: gtk::Box,
    pub output: Rc<OutputView>,
    pub input: Rc<InputView>,
    /// Finding text in the puppet's output (Ctrl+F).
    find_bar: Rc<FindBar>,
}

impl PuppetView {
    /// `on_submit` gets what the user typed; `on_link` gets clicked links.
    pub fn new(
        settings: &familiar_config::Settings,
        on_submit: impl Fn(String) + 'static,
        on_link: impl Fn(&str) + 'static,
    ) -> Rc<Self> {
        let output = OutputView::new(Palette::default(), settings.scrollback_lines);
        let input = InputView::new(settings.input_history_size, settings.spellcheck, settings.history_completion, None);
        let find_bar = FindBar::new(output.clone());
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&find_bar.bar);
        root.append(&output.scrolled);
        root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        root.append(&input.root);

        input.connect_submit(move |text, _secret| on_submit(text));
        let pager = Rc::downgrade(&output);
        input.connect_page(move |up| {
            if let Some(output) = pager.upgrade() {
                output.scroll_page(up);
            }
        });
        output.connect_link(on_link);
        // Closing the find bar goes back to the live output.
        let (live, typing) = (Rc::downgrade(&output), Rc::downgrade(&input));
        find_bar.connect_close(move || {
            if let (Some(output), Some(input)) = (live.upgrade(), typing.upgrade()) {
                output.scroll_to_end();
                input.grab_focus();
            }
        });
        Rc::new(Self { root, output, input, find_bar })
    }

    /// Opens the find bar over the output.
    pub fn find(&self) {
        self.find_bar.open();
    }

    /// The previous (`backward`) or next match in the output.
    pub fn find_again(&self, backward: bool) {
        self.find_bar.find(backward);
    }
}
