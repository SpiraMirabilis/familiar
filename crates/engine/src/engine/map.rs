//! The map: tracking the current room, walking, and the `/map` command.

use super::*;

use std::sync::{Arc, Mutex, Weak};

#[derive(Default)]
struct Revision {
    number: u64,
    atlas: Option<Atlas>,
    store_number: u64,
    store: BTreeMap<String, serde_json::Value>,
}
pub(super) struct Subscription {
    seen: u64,
    store_seen: u64,
    pub next_sync: Instant,
    world: Arc<Mutex<Revision>>,
}
static WORLDS: Mutex<BTreeMap<String, Weak<Mutex<Revision>>>> = Mutex::new(BTreeMap::new());

impl Engine {
    pub(super) fn join_world(&mut self, id: &str) {
        let mut worlds = WORLDS.lock().unwrap();
        worlds.retain(|_, w| w.strong_count() != 0);
        let world = worlds.get(id).and_then(Weak::upgrade).unwrap_or_default();
        worlds.insert(id.into(), Arc::downgrade(&world));
        self.shared = Some(Subscription { seen: 0, store_seen: 0, next_sync: Instant::now() + Duration::from_secs(2), world });
    }

    pub(super) fn publish_store(&mut self) {
        let Some(sub) = &mut self.shared else { return };
        let mut revision = sub.world.lock().unwrap();
        revision.store_number += 1;
        sub.store_seen = revision.store_number;
        revision.store.clone_from(&self.script_store);
    }

    pub(super) fn sync_world(&mut self, out: &mut Vec<Output>) {
        let Some(sub) = &mut self.shared else { return };
        sub.next_sync = Instant::now() + Duration::from_secs(2);
        if self.pending_store.is_empty() {
            let revision = sub.world.lock().unwrap();
            if sub.store_seen != revision.store_number {
                sub.store_seen = revision.store_number;
                self.script_store.clone_from(&revision.store);
                drop(revision);
                self.push_script_store();
            }
        }
        let Some(sub) = &mut self.shared else { return };
        if self.map.is_dirty() || self.map.on_recovery_path() { return; }
        let revision = sub.world.lock().unwrap();
        if sub.seen == revision.number { return; }
        sub.seen = revision.number;
        if let Some(map) = &revision.atlas {
            self.map = map.clone();
            drop(revision);
            self.map_undo.clear();
            self.map_redo.clear();
            self.current_room = self.current_room.filter(|id| self.map.room(*id).is_some());
            out.push(self.map_changed());
        }
    }

    /// Uses an in-memory map that's never saved (for tests and throwaway sessions).
    pub fn detach_map(&mut self) {
        self.map = Atlas::default();
        self.map_path = None;
        self.shared = None;
        self.travel = Default::default();
    }

    pub fn map(&self) -> &Atlas {
        &self.map
    }

    pub fn current_room(&self) -> Option<RoomId> {
        self.current_room
    }

    /// Saves the map if it changed. The UI calls this now and then, and when the tab closes.
    pub fn save_map(&mut self) -> Result<(), String> {
        match &self.map_path {
            Some(path) => {
                let changed = self.map.is_dirty();
                self.map.save(path)?;
                if changed && !self.map.on_recovery_path() && let Some(sub) = &mut self.shared {
                    let mut revision = sub.world.lock().unwrap();
                    revision.number += 1;
                    sub.seen = revision.number;
                    revision.atlas = Some(self.map.clone());
                }
                Ok(())
            }
            None => Ok(()),
        }
    }

    pub(super) fn map_changed(&mut self) -> Output {
        self.sync_script_context();
        Output::MapChanged
    }

    pub fn map_set_current(&mut self, room: Option<RoomId>) -> Vec<Output> {
        self.current_room = room;
        self.travel.candidates.clear();
        vec![self.map_changed()]
    }

    fn push_map_undo(&mut self) {
        self.remember_map(self.map.clone());
    }

    fn remember_map(&mut self, before: Atlas) {
        const MAX_UNDO: usize = 30;
        if self.map_undo.len() >= MAX_UNDO {
            self.map_undo.remove(0);
        }
        self.map_undo.push(before);
        self.map_redo.clear();
    }

    pub fn map_undo(&mut self) -> Vec<Output> {
        let Some(prev) = self.map_undo.pop() else {
            return vec![Output::Notice("Nothing to undo on the map".into())];
        };
        self.map_redo.push(self.map.clone());
        self.map.restore_snapshot(prev);
        if self.current_room.is_some_and(|id| self.map.room(id).is_none()) {
            self.current_room = None;
        }
        vec![self.map_changed(), Output::Notice("Undid last map change".into())]
    }

    pub fn map_redo(&mut self) -> Vec<Output> {
        let Some(next) = self.map_redo.pop() else {
            return vec![Output::Notice("Nothing to redo on the map".into())];
        };
        self.map_undo.push(self.map.clone());
        self.map.restore_snapshot(next);
        if self.current_room.is_some_and(|id| self.map.room(id).is_none()) {
            self.current_room = None;
        }
        vec![self.map_changed(), Output::Notice("Redid map change".into())]
    }

    /// Sends the commands to walk to `room` by the shortest known path, pacing steps via the
    /// send queue (waiting for `Room.Info` when the server sends it).
    pub fn map_walk_to(&mut self, room: RoomId) -> Vec<Output> {
        let mut out = Vec::new();
        if !self.is_connected() {
            out.push(Output::Notice(format!("Not connected. {}", self.reconnect_hint())));
            return out;
        }
        let Some(from) = self.current_room else {
            out.push(Output::Notice("Set your current room first: right-click it on the map, or use /map here name".into()));
            return out;
        };
        let Some(steps) = self.map.route_with(from, room, |s| self.meets(s)) else {
            out.push(Output::Notice("No known way there from here".into()));
            return out;
        };
        if steps.is_empty() {
            return out;
        }
        self.travel.goal = Some(room);
        self.clear_send_queue();
        let queued = steps.into_iter().map(|(command, destination)| QueuedSend {
            command,
            kind: QueuedKind::Walk(destination),
            delay: Duration::from_millis(120),
        }).collect();
        self.enqueue_commands(queued, &mut out);
        out
    }

    pub fn map_move_room(&mut self, room: RoomId, x: f64, y: f64) -> Vec<Output> {
        self.push_map_undo();
        self.map.move_room(room, x, y);
        vec![self.map_changed()]
    }

    pub fn map_rename_room(&mut self, room: RoomId, name: &str) -> Vec<Output> {
        self.push_map_undo();
        self.map.rename_room(room, name);
        vec![self.map_changed()]
    }

    pub fn map_delete_room(&mut self, room: RoomId) -> Vec<Output> {
        self.push_map_undo();
        self.map.delete_room(room);
        if self.current_room == Some(room) {
            self.current_room = None;
        }
        vec![self.map_changed()]
    }

    /// Adds an unconnected room at a position, e.g. from the map's right-click menu.
    pub fn map_add_room_at(&mut self, name: &str, area: &str, x: f64, y: f64) -> (RoomId, Vec<Output>) {
        self.push_map_undo();
        let id = self.map.add_room(name, area, Some((x, y)));
        (id, vec![self.map_changed()])
    }

    /// Adds a room reached from the current one (or a first room when there's none).
    pub fn map_add_room(&mut self, name: &str, there: Option<&str>, back: Option<&str>) -> Vec<Output> {
        self.push_map_undo();
        let id = match (self.current_room, there) {
            (Some(from), Some(there)) => self.map.add_room_from(from, name, there, back),
            _ => Some(self.map.add_room(name, "", None)),
        };
        self.current_room = id.or(self.current_room);
        vec![self.map_changed()]
    }

    /// Adds the rooms in a BeipMU `.atlas` file to this world's map.
    pub fn map_import(&mut self, path: &std::path::Path) -> Vec<Output> {
        let before = self.map.clone();
        let result = std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| familiar_import::atlas::import_atlas(&bytes, &mut self.map));
        match result {
            Ok(report) => {
                self.remember_map(before);
                let mut out = vec![Output::Notice(report.describe()), self.map_changed(), Output::ShowMap];
                if let Err(e) = self.save_map() {
                    out.push(Output::Notice(format!("Couldn't save the map: {e}")));
                }
                out
            }
            Err(e) => vec![Output::Notice(format!("Couldn't import {}: {e}", path.display()))],
        }
    }

    pub(super) fn map_command(&mut self, args: &str, out: &mut Vec<Output>) {
        let (sub, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
        let rest = rest.trim();
        let find = |map: &Atlas, name: &str| map.find_rooms(name);
        match sub.to_ascii_lowercase().as_str() {
            "" | "show" => out.push(Output::ShowMap),
            "position" => out.push(Output::Notice(self.position())),
            "recognize" => self.recognizer_command(rest, out),
            "replan" => match self.travel.goal {
                Some(goal) => self.preview(goal, out),
                None => out.push(Output::Notice("No previous destination".into())),
            },
            "require" if !rest.is_empty() => {
                let (dir, requirement) = rest.split_once(' ').unwrap_or((rest, ""));
                self.push_map_undo();
                if self.current_room.is_some_and(|id| self.map.set_exit_requirement(id, dir, (!requirement.is_empty()).then(|| requirement.into()))) {
                    out.push(self.map_changed());
                    out.push(Output::Notice(format!("Updated requirement for {dir}")));
                } else {
                    self.map_undo.pop();
                    out.push(Output::Notice("Unknown exit".into()));
                }
            }
            "preview" | "go" | "walk" if !rest.is_empty() => {
                let matches = find(&self.map, rest);
                match matches.first().copied() {
                    Some(room) => {
                        if sub.eq_ignore_ascii_case("preview") { self.preview(room, out); return; }
                        if matches.len() > 1 && !rest.starts_with('#') {
                            let alts: Vec<String> = matches
                                .iter()
                                .skip(1)
                                .take(4)
                                .filter_map(|&id| self.map.room(id).map(|r| format!("#{id} {}", r.name)))
                                .collect();
                            if !alts.is_empty() {
                                out.push(Output::Notice(format!("Walking to #{room}; also matched: {} (use /map go #id)", alts.join(", "))));
                            }
                        }
                        out.extend(self.map_walk_to(room));
                    }
                    None => out.push(Output::Notice(format!("No room on the map matches \"{rest}\""))),
                }
            }
            "here" if !rest.is_empty() => match find(&self.map, rest).first().copied() {
                Some(room) => out.extend(self.map_set_current(Some(room))),
                None => out.push(Output::Notice(format!("No room on the map matches \"{rest}\""))),
            },
            "find" if !rest.is_empty() => {
                let matches = find(&self.map, rest);
                if matches.is_empty() {
                    out.push(Output::Notice(format!("No room on the map matches \"{rest}\"")));
                } else {
                    for id in matches.iter().take(15) {
                        if let Some(r) = self.map.room(*id) {
                            let area = if r.area.is_empty() { String::new() } else { format!(" [{}]", r.area) };
                            let tags = if r.tags.is_empty() { String::new() } else { format!(" ({})", r.tags.join(", ")) };
                            out.push(Output::Notice(format!("#{id} {}{area}{tags}", r.name)));
                        }
                    }
                    if matches.len() > 15 {
                        out.push(Output::Notice(format!("... and {} more", matches.len() - 15)));
                    }
                }
            }
            "addroom" if !rest.is_empty() => {
                // /map addroom "Room name" there [back], as in BeipMU.
                let (name, rest) = match rest.strip_prefix('"').and_then(|r| r.split_once('"')) {
                    Some((name, rest)) => (name.to_string(), rest.trim()),
                    None => {
                        let (name, rest) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                        (name.to_string(), rest.trim())
                    }
                };
                let mut words = rest.split_whitespace();
                out.extend(self.map_add_room(&name, words.next(), words.next()));
            }
            "link" if !rest.is_empty() => {
                let Some(from) = self.current_room else {
                    out.push(Output::Notice("There's no current room to link from".into()));
                    return;
                };
                let Some((dir, target)) = rest.split_once(char::is_whitespace) else {
                    out.push(Output::Notice("Usage: /map link <dir> <room name or #id>".into()));
                    return;
                };
                let Some(to) = find(&self.map, target.trim()).first().copied() else {
                    out.push(Output::Notice(format!("No room on the map matches \"{}\"", target.trim())));
                    return;
                };
                self.push_map_undo();
                self.map.set_exit(from, dir, Some(to), None);
                out.push(self.map_changed());
                out.push(Output::Notice(format!("Linked {dir} → #{to}")));
            }
            "unlink" if !rest.is_empty() => {
                let Some(from) = self.current_room else {
                    out.push(Output::Notice("There's no current room".into()));
                    return;
                };
                self.push_map_undo();
                if self.map.remove_exit(from, rest) {
                    out.push(self.map_changed());
                    out.push(Output::Notice(format!("Removed exit {rest}")));
                } else {
                    self.map_undo.pop();
                    out.push(Output::Notice(format!("No exit \"{rest}\" in the current room")));
                }
            }
            "lock" | "unlock" if !rest.is_empty() => {
                let Some(from) = self.current_room else {
                    out.push(Output::Notice("There's no current room".into()));
                    return;
                };
                let lock = sub.eq_ignore_ascii_case("lock");
                self.push_map_undo();
                if self.map.set_exit_locked(from, rest, lock) {
                    out.push(self.map_changed());
                    out.push(Output::Notice(format!("Exit {rest} {}", if lock { "locked" } else { "unlocked" })));
                } else {
                    self.map_undo.pop();
                    out.push(Output::Notice(format!("No exit \"{rest}\" in the current room")));
                }
            }
            "weight" if !rest.is_empty() => {
                let Some(from) = self.current_room else {
                    out.push(Output::Notice("There's no current room".into()));
                    return;
                };
                let Some((dir, w)) = rest.split_once(char::is_whitespace) else {
                    out.push(Output::Notice("Usage: /map weight <dir> <cost>".into()));
                    return;
                };
                let Ok(weight) = w.trim().parse::<u32>() else {
                    out.push(Output::Notice("Weight must be a positive number".into()));
                    return;
                };
                self.push_map_undo();
                if self.map.set_exit_weight(from, dir, weight) {
                    out.push(self.map_changed());
                    out.push(Output::Notice(format!("Set exit {dir} weight to {}", weight.max(1))));
                } else {
                    self.map_undo.pop();
                    out.push(Output::Notice(format!("No exit \"{dir}\" in the current room")));
                }
            }
            "door" if !rest.is_empty() => {
                let Some(from) = self.current_room else {
                    out.push(Output::Notice("There's no current room".into()));
                    return;
                };
                let (dir, cmd) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                let door_cmd = (!cmd.trim().is_empty()).then(|| cmd.trim().to_string());
                self.push_map_undo();
                if self.map.set_exit_door(from, dir, door_cmd.clone()) {
                    out.push(self.map_changed());
                    out.push(Output::Notice(match door_cmd {
                        Some(c) => format!("Exit {dir} will run \"{c}\" first"),
                        None => format!("Cleared door command on exit {dir}"),
                    }));
                } else {
                    self.map_undo.pop();
                    out.push(Output::Notice(format!("No exit \"{dir}\" in the current room")));
                }
            }
            "avoid" => {
                let Some(room) = self.current_room else {
                    out.push(Output::Notice("There's no current room".into()));
                    return;
                };
                let next = !self.map.room(room).is_some_and(|r| r.avoid);
                self.push_map_undo();
                self.map.set_room_avoid(room, next);
                out.push(self.map_changed());
                out.push(Output::Notice(format!("Room #{room} avoid is {}", if next { "on" } else { "off" })));
            }
            "note" => {
                let Some(room) = self.current_room else {
                    out.push(Output::Notice("There's no current room".into()));
                    return;
                };
                if rest.is_empty() {
                    let note = self.map.room(room).map(|r| r.notes.as_str()).unwrap_or("");
                    out.push(Output::Notice(if note.is_empty() {
                        format!("Room #{room} has no note. Set one with /map note <text>")
                    } else {
                        format!("Room #{room} note: {note}")
                    }));
                } else {
                    self.push_map_undo();
                    let text = if rest == "-" { "" } else { rest };
                    self.map.set_room_notes(room, text);
                    out.push(self.map_changed());
                    out.push(Output::Notice(if text.is_empty() { format!("Cleared note on room #{room}") } else { format!("Saved note on room #{room}") }));
                }
            }
            "tag" if !rest.is_empty() => {
                let Some(room) = self.current_room else {
                    out.push(Output::Notice("There's no current room".into()));
                    return;
                };
                let (op, tag) = rest.split_once(char::is_whitespace).unwrap_or(("add", rest));
                let tag = tag.trim();
                self.push_map_undo();
                match op.to_ascii_lowercase().as_str() {
                    "rm" | "remove" | "del" => {
                        if self.map.remove_room_tag(room, tag) {
                            out.push(self.map_changed());
                            out.push(Output::Notice(format!("Removed tag \"{tag}\" from room #{room}")));
                        } else {
                            self.map_undo.pop();
                            out.push(Output::Notice(format!("Room #{room} has no tag \"{tag}\"")));
                        }
                    }
                    "add" => {
                        self.map.add_room_tag(room, tag);
                        out.push(self.map_changed());
                        out.push(Output::Notice(format!("Tagged room #{room} with \"{tag}\"")));
                    }
                    _ => {
                        self.map.add_room_tag(room, rest);
                        out.push(self.map_changed());
                        out.push(Output::Notice(format!("Tagged room #{room} with \"{rest}\"")));
                    }
                }
            }
            "color" if !rest.is_empty() => {
                let Some(room) = self.current_room else {
                    out.push(Output::Notice("There's no current room".into()));
                    return;
                };
                let color = if rest.eq_ignore_ascii_case("none") {
                    None
                } else if incoming::parse_hex(rest).is_some() {
                    Some(rest.to_string())
                } else {
                    out.push(Output::Notice("Color must be #rrggbb or none".into()));
                    return;
                };
                self.push_map_undo();
                self.map.set_room_color(room, color);
                out.push(self.map_changed());
                out.push(Output::Notice(format!("Updated color on room #{room}")));
            }
            "undo" => out.extend(self.map_undo()),
            "redo" => out.extend(self.map_redo()),
            "export" if !rest.is_empty() => {
                let path = familiar_config::paths::expand(rest.trim_matches('"'));
                match self.map.export_json().and_then(|json| familiar_config::paths::write_atomic_private(&path, json.as_bytes()).map_err(|e| e.to_string())) {
                    Ok(()) => out.push(Output::Notice(format!("Exported map to {}", path.display()))),
                    Err(e) => out.push(Output::Notice(format!("Couldn't export map: {e}"))),
                }
            }
            "rename" if !rest.is_empty() => match self.current_room {
                Some(room) => out.extend(self.map_rename_room(room, rest)),
                None => out.push(Output::Notice("There's no current room to rename".into())),
            },
            "delete" => match self.current_room {
                Some(room) => out.extend(self.map_delete_room(room)),
                None => out.push(Output::Notice("There's no current room to delete".into())),
            },
            "track" => {
                match rest.to_ascii_lowercase().as_str() {
                    "" => {}
                    "on" => self.map_tracking = true,
                    "off" => self.map_tracking = false,
                    _ => {
                        out.push(Output::Notice("Usage: /map track [on|off]".into()));
                        return;
                    }
                }
                out.push(Output::Notice(format!("Tracking by room name is {}", if self.map_tracking { "on" } else { "off" })));
            }
            "clear" if rest == "yes" => {
                self.push_map_undo();
                self.map.clear();
                self.current_room = None;
                out.push(self.map_changed());
                out.push(Output::Notice("Map cleared (use /map undo to restore)".into()));
            }
            "clear" => out.push(Output::Notice("This deletes every room on this world's map. Type /map clear yes to do it.".into())),
            "import" if !rest.is_empty() => {
                let path = familiar_config::paths::expand(rest.trim_matches('"'));
                out.extend(self.map_import(&path));
            }
            _ => out.push(Output::Notice(
                "Map commands: /map position, /map preview name, /map replan, /map require dir [var=value], /map recognize, /map, /map go name|#id, /map find query, /map here name, /map addroom \"name\" there [back], /map link dir room, /map unlink dir, /map lock|unlock dir, /map weight dir cost, /map door dir [cmd], /map avoid, /map note [text], /map tag [add|rm] tag, /map color #rrggbb|none, /map rename name, /map delete, /map undo|redo, /map track on|off, /map import file.atlas, /map export file.json, /map clear".into(),
            )),
        }
    }
}
