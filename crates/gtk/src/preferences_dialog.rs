//! The Preferences dialog: the default font and the other settings in the config file's
//! `[settings]` table, and a page for the keyboard shortcuts. Changes apply (and are saved) as
//! they're made.

use std::rc::Rc;

use adw::prelude::*;
use familiar_config::Settings;

use crate::app::AppState;
use crate::font_row::FontRow;

/// Opens the dialog, on the page called `page` ("general" or "keyboard") if given.
/// `on_change` runs after each saved change, so open sessions can reload.
pub fn show(parent: &impl IsA<gtk::Widget>, state: Rc<AppState>, page: Option<&str>, on_change: impl Fn() + 'static) {
    let on_change: Rc<dyn Fn()> = Rc::new(on_change);
    let settings = state.config.borrow().settings.clone();
    let defaults = Settings::default();

    let font = Rc::new(FontRow::new("Font", &settings.font, &defaults.font, false));
    font.row.set_subtitle("For output and input. A world can have its own, in its settings.");

    let switch = |title: &str, subtitle: &str, on: bool| adw::SwitchRow::builder().title(title).subtitle(subtitle).active(on).build();
    let spin = |title: &str, subtitle: &str, min: f64, max: f64, step: f64, value: f64| {
        let row = adw::SpinRow::with_range(min, max, step);
        row.set_title(title);
        row.set_subtitle(subtitle);
        row.set_value(value);
        row
    };
    let local_echo = switch("Show what you send", "Echo commands in the output", settings.local_echo);
    let inline_images = switch(
        "Show linked images and avatars",
        "A thumbnail under lines that link to an image, and the pictures a world puts beside lines. Fetching them tells those sites your IP address.",
        settings.inline_images,
    );
    let scrollback = spin("Scrollback lines", "Applies to tabs opened from now on", 100.0, 1_000_000.0, 1000.0, settings.scrollback_lines as f64);
    let prompt_timeout = spin(
        "Prompt delay (ms)",
        "How long an unfinished line waits before it's shown as a prompt",
        0.0,
        5000.0,
        50.0,
        settings.prompt_timeout_ms as f64,
    );
    let spellcheck = switch("Check spelling", "Underline misspellings in the input", settings.spellcheck);
    let show_timestamps = switch("Show line timestamps", "Prefix each displayed line with [HH:MM:SS]", settings.show_timestamps);
    let history = spin("Input history", "Commands remembered per tab. Applies to tabs opened from now on.", 10.0, 100_000.0, 100.0, settings.input_history_size as f64);
    let history_completion = switch(
        "History completion",
        "Suggest matching commands in grey (Tab to complete), filter Up/Down by what you typed, and remember history across sessions.",
        settings.history_completion,
    );
    let speak = switch("Speak output", "Read every line that arrives aloud", settings.speak_output);
    let timestamps = switch("Timestamps in logs", "Start each logged line with the time", settings.log_timestamps);
    let auto_reconnect = switch(
        "Auto-reconnect",
        "Reconnect automatically with backoff when a connection drops unexpectedly",
        settings.auto_reconnect,
    );
    let keepalive = spin(
        "Keepalive (seconds)",
        "Send a keepalive after this much silence (0 disables)",
        0.0,
        3600.0,
        15.0,
        settings.keepalive_secs as f64,
    );

    let appearance = adw::PreferencesGroup::builder().title("Output").build();
    for row in [font.row.upcast_ref::<gtk::Widget>(), local_echo.upcast_ref(), show_timestamps.upcast_ref(), inline_images.upcast_ref(), scrollback.upcast_ref(), prompt_timeout.upcast_ref()] {
        appearance.add(row);
    }
    let input = adw::PreferencesGroup::builder().title("Input").build();
    if cfg!(feature = "spelling") {
        input.add(&spellcheck);
    }
    input.add(&history);
    input.add(&history_completion);
    let connection = adw::PreferencesGroup::builder().title("Connection").build();
    connection.add(&auto_reconnect);
    connection.add(&keepalive);
    let other = adw::PreferencesGroup::builder().title("Speech and Logs").build();
    other.add(&speak);
    other.add(&timestamps);

    let general = adw::PreferencesPage::builder().name("general").title("General").icon_name("preferences-system-symbolic").build();
    general.add(&appearance);
    general.add(&input);
    general.add(&connection);
    general.add(&other);
    let dialog = adw::PreferencesDialog::builder().title("Preferences").content_width(560).content_height(680).build();
    dialog.add(&general);
    dialog.add(&crate::keyboard_page::page(&dialog, state.clone(), on_change.clone()));
    if let Some(page) = page {
        dialog.set_visible_page_name(page);
    }

    let apply: Rc<dyn Fn()> = {
        let dialog = dialog.downgrade();
        // Weak references to the rows: their handlers hold this, so holding them back would
        // keep every row alive after the dialog had gone.
        let (font, local_echo, show_timestamps, inline_images, scrollback, prompt_timeout, spellcheck, history, history_completion, speak, timestamps, auto_reconnect, keepalive) = (
            Rc::downgrade(&font),
            local_echo.downgrade(),
            show_timestamps.downgrade(),
            inline_images.downgrade(),
            scrollback.downgrade(),
            prompt_timeout.downgrade(),
            spellcheck.downgrade(),
            history.downgrade(),
            history_completion.downgrade(),
            speak.downgrade(),
            timestamps.downgrade(),
            auto_reconnect.downgrade(),
            keepalive.downgrade(),
        );
        Rc::new(move || {
            let (Some(font), Some(local_echo), Some(show_timestamps), Some(inline_images), Some(scrollback), Some(prompt_timeout)) =
                (font.upgrade(), local_echo.upgrade(), show_timestamps.upgrade(), inline_images.upgrade(), scrollback.upgrade(), prompt_timeout.upgrade())
            else {
                return;
            };
            let (Some(spellcheck), Some(history), Some(history_completion), Some(speak), Some(timestamps), Some(auto_reconnect), Some(keepalive)) = (
                spellcheck.upgrade(),
                history.upgrade(),
                history_completion.upgrade(),
                speak.upgrade(),
                timestamps.upgrade(),
                auto_reconnect.upgrade(),
                keepalive.upgrade(),
            ) else {
                return;
            };
            let chosen = font.font();
            let new = Settings {
                font: if chosen.is_empty() { Settings::default().font } else { chosen },
                scrollback_lines: scrollback.value() as usize,
                local_echo: local_echo.is_active(),
                input_history_size: history.value() as usize,
                log_timestamps: timestamps.is_active(),
                show_timestamps: show_timestamps.is_active(),
                prompt_timeout_ms: prompt_timeout.value() as u64,
                keepalive_secs: keepalive.value() as u64,
                auto_reconnect: auto_reconnect.is_active(),
                inline_images: inline_images.is_active(),
                speak_output: speak.is_active(),
                spellcheck: spellcheck.is_active(),
                history_completion: history_completion.is_active(),
                // The shortcuts are on their own page; the rest only concerns the terminal client.
                ..state.config.borrow().settings.clone()
            };
            if state.config.borrow().settings == new {
                return;
            }
            state.config.borrow_mut().settings = new;
            match state.save() {
                Ok(()) => on_change(),
                Err(e) => {
                    if let Some(dialog) = dialog.upgrade() {
                        dialog.add_toast(adw::Toast::new(&e));
                    }
                }
            }
        })
    };
    {
        let apply = apply.clone();
        font.connect_changed(move || apply());
    }
    for row in [&local_echo, &show_timestamps, &inline_images, &spellcheck, &history_completion, &speak, &timestamps, &auto_reconnect] {
        let apply = apply.clone();
        row.connect_active_notify(move |_| apply());
    }
    for row in [&scrollback, &prompt_timeout, &history, &keepalive] {
        let apply = apply.clone();
        row.connect_value_notify(move |_| apply());
    }
    // The font row's own state lives as long as the dialog does.
    dialog.connect_closed(move |_| {
        let _ = &font;
    });
    dialog.present(Some(parent));
}
