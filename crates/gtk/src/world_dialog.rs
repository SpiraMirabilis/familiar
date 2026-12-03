//! Dialog for adding or editing a world and its characters.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use familiar_config::{Character, Puppet, World};

const ENCODINGS: [&str; 4] = ["Auto", "UTF-8", "Windows-1252", "CP437"];
/// Language ids for the code editor, and their names.
const PROGRAM_LANGUAGES: [(&str, &str); 3] = [("moo", "MOO (Stunt)"), ("muf", "MUF"), ("lua", "Lua")];

struct CharacterRows {
    /// Kept so fields the dialog doesn't edit (like rules) survive a save.
    original: Character,
    expander: adw::ExpanderRow,
    name: adw::EntryRow,
    login: adw::PasswordEntryRow,
    log_file: adw::EntryRow,
    log_date: adw::SwitchRow,
    restore_log: adw::SwitchRow,
    puppets: Rc<RefCell<Vec<PuppetRows>>>,
}

struct PuppetRows {
    expander: adw::ExpanderRow,
    name: adw::EntryRow,
    receive_prefix: adw::EntryRow,
    regex: adw::SwitchRow,
    hide_prefix: adw::SwitchRow,
    send_prefix: adw::EntryRow,
    auto_open: adw::SwitchRow,
    open_on_connect: adw::SwitchRow,
    remove_accidental_prefix: adw::SwitchRow,
}

impl PuppetRows {
    fn puppet(&self) -> Puppet {
        Puppet {
            name: self.name.text().trim().to_string(),
            receive_prefix: self.receive_prefix.text().to_string(),
            regex: self.regex.is_active(),
            hide_prefix: self.hide_prefix.is_active(),
            send_prefix: self.send_prefix.text().to_string(),
            auto_open: self.auto_open.is_active(),
            open_on_connect: self.open_on_connect.is_active(),
            remove_accidental_prefix: self.remove_accidental_prefix.is_active(),
        }
    }
}

/// Adds a puppet's rows under its character.
fn add_puppet(parent: &adw::ExpanderRow, list: &Rc<RefCell<Vec<PuppetRows>>>, p: &Puppet) {
    let entry = |title: &str, text: &str| adw::EntryRow::builder().title(title).text(text).build();
    let switch = |title: &str, subtitle: &str, on: bool| adw::SwitchRow::builder().title(title).subtitle(subtitle).active(on).build();
    let name = entry("Puppet name", &p.name);
    let receive_prefix = entry("Receive prefix (lines starting with this are the puppet's)", &p.receive_prefix);
    let regex = switch("Receive prefix is a regular expression", "With a group, the group is what's hidden", p.regex);
    let hide_prefix = switch("Hide the prefix", "", p.hide_prefix);
    let send_prefix = entry("Send prefix (put before what you type, e.g. \"z1 \")", &p.send_prefix);
    let auto_open = switch("Open its tab when it hears something", "Otherwise its lines stay in the main window", p.auto_open);
    let open_on_connect = switch("Open its tab when the character connects", "", p.open_on_connect);
    let remove_accidental_prefix = switch("Don't double the send prefix", "If you type it anyway", p.remove_accidental_prefix);
    let remove = gtk::Button::builder()
        .icon_name("user-trash-symbolic")
        .tooltip_text("Remove puppet")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    let expander = adw::ExpanderRow::builder()
        .title(if p.name.is_empty() { "New puppet" } else { &p.name })
        .subtitle("Puppet")
        .expanded(p.name.is_empty())
        .use_markup(false)
        .build();
    expander.add_suffix(&remove);
    for row in [name.upcast_ref::<gtk::Widget>(), receive_prefix.upcast_ref(), regex.upcast_ref(), hide_prefix.upcast_ref(), send_prefix.upcast_ref(), auto_open.upcast_ref(), open_on_connect.upcast_ref(), remove_accidental_prefix.upcast_ref()] {
        expander.add_row(row);
    }
    name.bind_property("text", &expander, "title")
        .transform_to(|_, text: String| Some(if text.is_empty() { "New puppet".to_string() } else { text }))
        .build();
    parent.add_row(&expander);
    let weak_list = Rc::downgrade(list);
    // Weak: the rows hold the button.
    let (parent_row, row) = (parent.downgrade(), expander.downgrade());
    remove.connect_clicked(move |_| {
        let (Some(parent_row), Some(row)) = (parent_row.upgrade(), row.upgrade()) else { return };
        parent_row.remove(&row);
        if let Some(list) = weak_list.upgrade() {
            list.borrow_mut().retain(|p| p.expander != row);
        }
    });
    list.borrow_mut().push(PuppetRows { expander, name, receive_prefix, regex, hide_prefix, send_prefix, auto_open, open_on_connect, remove_accidental_prefix });
}

pub struct WorldDialog {
    /// Kept so fields the dialog doesn't edit (like rules) survive a save.
    original: World,
    dialog: adw::Dialog,
    name: adw::EntryRow,
    host: adw::EntryRow,
    port: adw::SpinRow,
    tls: adw::SwitchRow,
    verify: adw::SwitchRow,
    bouncer: adw::SwitchRow,
    mccp: adw::SwitchRow,
    gmcp: adw::SwitchRow,
    force_ipv4: adw::SwitchRow,
    reconnect_command: adw::EntryRow,
    reconnect_command_mode: adw::ComboRow,
    allow_webviews: adw::ComboRow,
    encoding: adw::ComboRow,
    script: adw::EntryRow,
    program_language: adw::ComboRow,
    font: crate::font_row::FontRow,
    characters_group: adw::PreferencesGroup,
    characters: RefCell<Vec<CharacterRows>>,
    save: gtk::Button,
}

/// What the dialog made of a world.
pub struct Edited {
    world: World,
    /// For each of the world's characters, the name it had when the dialog opened ("" if new).
    was: Vec<String>,
}

impl Edited {
    pub fn name(&self) -> &str {
        &self.world.name
    }

    /// The world to save in place of `live`, which is the world as the config has it now. What
    /// the dialog doesn't edit (rules with their variables, the web view answer) is taken from
    /// there, not from when the dialog opened: triggers and scripts set variables meanwhile.
    pub fn onto(self, live: Option<&World>) -> World {
        let mut world = self.world;
        let Some(live) = live else { return world };
        world.rules = live.rules.clone();
        world.mcp = live.mcp;
        world.auto_reconnect = live.auto_reconnect;
        world.gmcp_supports = live.gmcp_supports.clone();
        for (character, was) in world.characters.iter_mut().zip(&self.was) {
            if let Some(now) = live.characters.iter().find(|c| !was.is_empty() && c.name == *was) {
                character.rules = now.rules.clone();
            }
        }
        world
    }
}

/// Whether a world other than the one at `except` has this name. Names are what rules, maps,
/// history and logs go by (and `familiar WORLD` ignores case), so two worlds can't share one.
pub fn name_taken(worlds: &[World], name: &str, except: Option<usize>) -> bool {
    worlds.iter().enumerate().any(|(i, w)| Some(i) != except && w.name.eq_ignore_ascii_case(name))
}

/// What to tell the user when [`name_taken`].
pub fn name_taken_message(name: &str) -> String {
    format!("There's already a world called {name}. Give this one another name.")
}

/// Opens the dialog. `on_save` gets the edited world, and says why if it can't be saved (the
/// dialog then stays open). `on_delete` is only offered when editing an existing world.
pub fn show(
    parent: &impl IsA<gtk::Widget>,
    world: Option<&World>,
    default_font: &str,
    on_save: impl Fn(Edited) -> Result<(), String> + 'static,
    on_delete: Option<Box<dyn Fn()>>,
) {
    let editing = world.is_some();
    let world = world.cloned().unwrap_or_default();

    let name = adw::EntryRow::builder().title("Name").text(&world.name).build();
    let host = adw::EntryRow::builder().title("Host").text(&world.host).build();
    let port = adw::SpinRow::with_range(1.0, 65535.0, 1.0);
    port.set_title("Port");
    port.set_value(world.port as f64);
    let tls = adw::SwitchRow::builder().title("Use TLS").active(world.tls).build();
    let verify = adw::SwitchRow::builder()
        .title("Verify certificate")
        .subtitle("Turn off for servers with self-signed certificates")
        .active(world.verify_certificate)
        .build();
    tls.bind_property("active", &verify, "sensitive").sync_create().build();
    let bouncer = adw::SwitchRow::builder()
        .title("Connect through the bouncer")
        .subtitle("The bouncer set up in config.toml keeps the character connected while you're away")
        .active(world.bouncer)
        .build();
    let mccp = adw::SwitchRow::builder().title("Use MCCP compression").active(world.mccp).build();
    let gmcp = adw::SwitchRow::builder().title("Use GMCP").active(world.gmcp).build();
    let force_ipv4 = adw::SwitchRow::builder().title("Force IPv4").active(world.force_ipv4).build();
    let reconnect_command = adw::EntryRow::builder()
        .title("Reconnect command (optional)")
        .text(&world.reconnect_command)
        .tooltip_text("Sent after reconnecting, e.g. to renegotiate MCP (supports /delay)")
        .build();
    let reconnect_command_mode = adw::ComboRow::builder()
        .title("Send reconnect command")
        .model(&gtk::StringList::new(&["Only when resuming via bouncer", "Always"]))
        .selected(match world.reconnect_command_mode {
            familiar_config::ReconnectCommandMode::Bouncer => 0,
            familiar_config::ReconnectCommandMode::Always => 1,
        })
        .sensitive(!world.reconnect_command.trim().is_empty())
        .build();
    {
        let mode = reconnect_command_mode.downgrade();
        reconnect_command.connect_changed(move |entry| {
            if let Some(mode) = mode.upgrade() {
                mode.set_sensitive(!entry.text().trim().is_empty());
            }
        });
    }
    let allow_webviews = adw::ComboRow::builder()
        .title("Server web views")
        .subtitle("Control whether this world may open embedded web views")
        .model(&gtk::StringList::new(&["Ask each time", "Always allow", "Always block"]))
        .selected(match world.allow_webviews {
            None => 0,
            Some(true) => 1,
            Some(false) => 2,
        })
        .build();
    let encoding = adw::ComboRow::builder()
        .title("Encoding")
        .subtitle("Auto reads UTF-8 and falls back to Windows-1252")
        .model(&gtk::StringList::new(&ENCODINGS))
        .selected(
            familiar_net::Encoding::from_name(&world.encoding)
                .and_then(|e| ENCODINGS.iter().position(|n| *n == e.name()))
                .unwrap_or(0) as u32,
        )
        .build();

    let names: Vec<&str> = PROGRAM_LANGUAGES.iter().map(|(_, n)| *n).collect();
    let program_language = adw::ComboRow::builder()
        .title("Program language")
        .subtitle("For the code editor (MCP simpleedit and /edit)")
        .model(&gtk::StringList::new(&names))
        .selected(PROGRAM_LANGUAGES.iter().position(|(id, _)| *id == world.program_language).unwrap_or(0) as u32)
        .build();
    let script = adw::EntryRow::builder().title("Script file (optional)").text(&world.script).build();
    let browse = gtk::Button::builder()
        .icon_name("document-open-symbolic")
        .tooltip_text("Choose a script file")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    script.add_suffix(&browse);
    {
        // Weak: the row holds the button.
        let script = script.downgrade();
        browse.connect_clicked(move |button| {
            let window = button.root().and_downcast::<gtk::Window>();
            let Some(script) = script.upgrade() else { return };
            gtk::FileDialog::builder().title("Choose a Script").build().open(
                window.as_ref(),
                None::<&gtk::gio::Cancellable>,
                move |result| {
                    if let Ok(file) = result
                        && let Some(path) = file.path()
                    {
                        script.set_text(&path.to_string_lossy());
                    }
                },
            );
        });
    }

    let font = crate::font_row::FontRow::new("Font", &world.font, default_font, true);
    let appearance = adw::PreferencesGroup::builder().title("Appearance").build();
    appearance.add(&font.row);

    let server = adw::PreferencesGroup::builder().title("Server").build();
    for row in [
        name.upcast_ref::<gtk::Widget>(),
        host.upcast_ref(),
        port.upcast_ref(),
        tls.upcast_ref(),
        verify.upcast_ref(),
        bouncer.upcast_ref(),
        mccp.upcast_ref(),
        gmcp.upcast_ref(),
        force_ipv4.upcast_ref(),
        reconnect_command.upcast_ref(),
        reconnect_command_mode.upcast_ref(),
        allow_webviews.upcast_ref(),
        encoding.upcast_ref(),
        program_language.upcast_ref(),
        script.upcast_ref(),
    ] {
        server.add(row);
    }

    let add_character = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("Add character")
        .css_classes(["flat"])
        .build();
    let characters_group = adw::PreferencesGroup::builder()
        .title("Characters")
        .description("The login command is sent after connecting, e.g. \"connect name password\". It is stored in plain text.")
        .header_suffix(&add_character)
        .build();

    let page = adw::PreferencesPage::new();
    page.add(&server);
    page.add(&appearance);
    page.add(&characters_group);

    let cancel = gtk::Button::with_label("Cancel");
    let save = gtk::Button::builder().label("Save").css_classes(["suggested-action"]).build();
    let header = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
    header.pack_start(&cancel);
    header.pack_end(&save);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&page));

    let dialog = adw::Dialog::builder()
        .title(if editing { "Edit World" } else { "Add World" })
        .content_width(480)
        .content_height(640)
        .child(&toolbar)
        .build();

    let this = Rc::new(WorldDialog {
        original: world.clone(),
        dialog,
        name,
        host,
        port,
        tls,
        verify,
        bouncer,
        mccp,
        gmcp,
        force_ipv4,
        reconnect_command,
        reconnect_command_mode,
        allow_webviews,
        encoding,
        script,
        program_language,
        font,
        characters_group,
        characters: RefCell::default(),
        save,
    });
    for character in &world.characters {
        this.add_character(character);
    }

    if let Some(on_delete) = on_delete {
        let delete = adw::ButtonRow::builder().title("Delete World").css_classes(["destructive-action"]).build();
        let group = adw::PreferencesGroup::new();
        group.add(&delete);
        page.add(&group);
        let dialog = this.dialog.clone();
        delete.connect_activated(move |_| {
            on_delete();
            dialog.close();
        });
    }

    let weak = Rc::downgrade(&this);
    add_character.connect_clicked(move |_| {
        if let Some(this) = weak.upgrade() {
            this.add_character(&Character::default());
        }
    });

    let dialog = this.dialog.clone();
    cancel.connect_clicked(move |_| {
        dialog.close();
    });

    // A world needs a host. The name falls back to the host if left empty.
    this.save.set_sensitive(!this.host.text().trim().is_empty());
    let weak = Rc::downgrade(&this);
    this.host.connect_changed(move |host| {
        if let Some(this) = weak.upgrade() {
            this.save.set_sensitive(!host.text().trim().is_empty());
        }
    });

    let weak = Rc::downgrade(&this);
    this.save.connect_clicked(move |_| {
        let Some(this) = weak.upgrade() else { return };
        match on_save(this.edited()) {
            Ok(()) => {
                this.dialog.close();
            }
            Err(e) => {
                let alert = adw::AlertDialog::new(Some("Can’t Save the World"), Some(&e));
                alert.add_response("ok", "OK");
                alert.present(Some(&this.dialog));
            }
        }
    });

    // The closures only hold weak references, so keep `this` alive until the dialog closes.
    let keep = RefCell::new(Some(this.clone()));
    this.dialog.connect_closed(move |_| {
        keep.borrow_mut().take();
    });
    this.dialog.present(Some(parent));
    // Without this the header's Cancel button gets focus, so a Space that opened the dialog
    // from the keyboard would close it again on release.
    this.dialog.set_focus(Some(if editing { &this.host } else { &this.name }));
}

impl WorldDialog {
    fn add_character(self: &Rc<Self>, character: &Character) {
        let name = adw::EntryRow::builder().title("Name").text(&character.name).build();
        let login = adw::PasswordEntryRow::builder().title("Login command").text(&character.login).build();
        let remove = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Remove character")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let expander = adw::ExpanderRow::builder()
            .title(if character.name.is_empty() { "New character" } else { &character.name })
            .expanded(character.name.is_empty())
            .use_markup(false)
            .build();
        expander.add_suffix(&remove);
        let log_file = adw::EntryRow::builder().title("Log file (empty for none)").text(&character.log_file).build();
        log_file.set_tooltip_text(Some("Logs to this file whenever the character connects. A name without a folder goes in the logs folder."));
        let browse = gtk::Button::builder()
            .icon_name("document-open-symbolic")
            .tooltip_text("Choose a log file")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        log_file.add_suffix(&browse);
        {
            // Weak: the row holds the button.
            let log_file = log_file.downgrade();
            browse.connect_clicked(move |button| {
                let window = button.root().and_downcast::<gtk::Window>();
                let Some(log_file) = log_file.upgrade() else { return };
                let initial = familiar_config::log_path(&log_file.text());
                let dialog = gtk::FileDialog::builder().title("Log File").build();
                if log_file.text().trim().is_empty() {
                    dialog.set_initial_folder(Some(&gtk::gio::File::for_path(familiar_config::log_dir())));
                } else {
                    dialog.set_initial_file(Some(&gtk::gio::File::for_path(initial)));
                }
                dialog.save(window.as_ref(), None::<&gtk::gio::Cancellable>, move |result| {
                    if let Ok(file) = result
                        && let Some(path) = file.path()
                    {
                        log_file.set_text(&path.to_string_lossy());
                    }
                });
            });
        }
        let log_date = adw::SwitchRow::builder()
            .title("Put the date in the log’s name")
            .subtitle("A new file each day, like Name-2024-12-09.log")
            .active(character.log_date)
            .build();
        let restore_log = adw::SwitchRow::builder()
            .title("Restore the log")
            .subtitle("Show the end of the last session when the character’s tab opens")
            .active(character.restore_log)
            .build();
        expander.add_row(&name);
        expander.add_row(&login);
        expander.add_row(&log_file);
        expander.add_row(&log_date);
        expander.add_row(&restore_log);
        let add_puppet_row = adw::ButtonRow::builder().title("Add Puppet").start_icon_name("list-add-symbolic").build();
        expander.add_row(&add_puppet_row);
        let puppets: Rc<RefCell<Vec<PuppetRows>>> = Rc::default();
        for p in &character.puppets {
            add_puppet(&expander, &puppets, p);
        }
        {
            // Weak: the expander holds this row.
            let (expander, puppets) = (expander.downgrade(), puppets.clone());
            add_puppet_row.connect_activated(move |_| {
                if let Some(expander) = expander.upgrade() {
                    add_puppet(&expander, &puppets, &Puppet::default());
                }
            });
        }
        name.bind_property("text", &expander, "title")
            .transform_to(|_, text: String| Some(if text.is_empty() { "New character".to_string() } else { text }))
            .build();
        self.characters_group.add(&expander);

        let weak = Rc::downgrade(self);
        // Weak: the expander holds the button.
        let row = expander.downgrade();
        remove.connect_clicked(move |_| {
            let (Some(this), Some(row)) = (weak.upgrade(), row.upgrade()) else { return };
            this.characters_group.remove(&row);
            this.characters.borrow_mut().retain(|c| c.expander != row);
        });
        self.characters.borrow_mut().push(CharacterRows { original: character.clone(), expander, name, login, log_file, log_date, restore_log, puppets });
    }

    fn edited(&self) -> Edited {
        let host = self.host.text().trim().to_string();
        let name = self.name.text().trim().to_string();
        let (characters, was): (Vec<Character>, Vec<String>) = self
            .characters
            .borrow()
            .iter()
            .map(|c| {
                let character = Character {
                    name: c.name.text().trim().to_string(),
                    login: c.login.text().to_string(),
                    log_file: c.log_file.text().trim().to_string(),
                    log_date: c.log_date.is_active(),
                    restore_log: c.restore_log.is_active(),
                    puppets: c.puppets.borrow().iter().map(PuppetRows::puppet).filter(|p| !p.name.is_empty()).collect(),
                    ..c.original.clone()
                };
                (character, c.original.name.clone())
            })
            .filter(|(c, _)| !c.name.is_empty() || !c.login.is_empty())
            .unzip();
        let world = World {
            name: if name.is_empty() { host.clone() } else { name },
            host,
            port: self.port.value() as u16,
            tls: self.tls.is_active(),
            verify_certificate: self.verify.is_active(),
            bouncer: self.bouncer.is_active(),
            mccp: self.mccp.is_active(),
            gmcp: self.gmcp.is_active(),
            force_ipv4: self.force_ipv4.is_active(),
            reconnect_command: self.reconnect_command.text().trim().to_string(),
            reconnect_command_mode: if self.reconnect_command_mode.selected() == 1 {
                familiar_config::ReconnectCommandMode::Always
            } else {
                familiar_config::ReconnectCommandMode::Bouncer
            },
            allow_webviews: match self.allow_webviews.selected() {
                1 => Some(true),
                2 => Some(false),
                _ => None,
            },
            encoding: ENCODINGS[(self.encoding.selected() as usize).min(ENCODINGS.len() - 1)].to_string(),
            script: self.script.text().trim().to_string(),
            font: self.font.font(),
            program_language: PROGRAM_LANGUAGES[(self.program_language.selected() as usize).min(PROGRAM_LANGUAGES.len() - 1)].0.to_string(),
            characters,
            ..self.original.clone()
        };
        Edited { world, was }
    }
}
