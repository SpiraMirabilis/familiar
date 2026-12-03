//! The map: tracking the current room, walking, and the `/map` command.

use super::*;

impl Engine {
    /// Uses an in-memory map that's never saved (for tests and throwaway sessions).
    pub fn detach_map(&mut self) {
        self.map = Atlas::default();
        self.map_path = None;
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
            Some(path) => self.map.save(path),
            None => Ok(()),
        }
    }

    pub fn map_set_current(&mut self, room: Option<RoomId>) -> Vec<Output> {
        self.current_room = room;
        self.sync_script_context();
        vec![Output::MapChanged]
    }

    fn push_map_undo(&mut self) {
        const MAX_UNDO: usize = 30;
        if self.map_undo.len() >= MAX_UNDO {
            self.map_undo.remove(0);
        }
        self.map_undo.push(self.map.clone());
        self.map_redo.clear();
    }

    pub fn map_undo(&mut self) -> Vec<Output> {
        let Some(prev) = self.map_undo.pop() else {
            return vec![Output::Notice("Nothing to undo on the map".into())];
        };
        self.map_redo.push(self.map.clone());
        self.map = prev;
        if self.current_room.is_some_and(|id| self.map.room(id).is_none()) {
            self.current_room = None;
        }
        vec![Output::MapChanged, Output::Notice("Undid last map change".into())]
    }

    pub fn map_redo(&mut self) -> Vec<Output> {
        let Some(next) = self.map_redo.pop() else {
            return vec![Output::Notice("Nothing to redo on the map".into())];
        };
        self.map_undo.push(self.map.clone());
        self.map = next;
        if self.current_room.is_some_and(|id| self.map.room(id).is_none()) {
            self.current_room = None;
        }
        vec![Output::MapChanged, Output::Notice("Redid map change".into())]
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
        let Some(steps) = self.map.walk_steps(from, room) else {
            out.push(Output::Notice("No known way there from here".into()));
            return out;
        };
        if steps.is_empty() {
            return out;
        }
        self.clear_send_queue();
        let wait_arrival = self.room_info_seen;
        let queued: Vec<QueuedSend> = steps
            .into_iter()
            .map(|(command, moves)| QueuedSend {
                command,
                wait_for_room: wait_arrival && moves,
                delay: Duration::from_millis(120),
            })
            .collect();
        self.enqueue_commands(queued, &mut out);
        // Without Room.Info nothing will report each step, so assume the walk worked.
        if !self.room_info_seen {
            self.current_room = Some(room);
        }
        if !wait_arrival {
            self.last_move = None;
        }
        out.push(Output::MapChanged);
        out
    }

    pub fn map_move_room(&mut self, room: RoomId, x: f64, y: f64) -> Vec<Output> {
        self.push_map_undo();
        self.map.move_room(room, x, y);
        vec![Output::MapChanged]
    }

    pub fn map_rename_room(&mut self, room: RoomId, name: &str) -> Vec<Output> {
        self.push_map_undo();
        self.map.rename_room(room, name);
        vec![Output::MapChanged]
    }

    pub fn map_delete_room(&mut self, room: RoomId) -> Vec<Output> {
        self.push_map_undo();
        self.map.delete_room(room);
        if self.current_room == Some(room) {
            self.current_room = None;
        }
        vec![Output::MapChanged]
    }

    /// Adds an unconnected room at a position, e.g. from the map's right-click menu.
    pub fn map_add_room_at(&mut self, name: &str, area: &str, x: f64, y: f64) -> (RoomId, Vec<Output>) {
        self.push_map_undo();
        let id = self.map.add_room(name, area, Some((x, y)));
        (id, vec![Output::MapChanged])
    }

    /// Adds a room reached from the current one (or a first room when there's none).
    pub fn map_add_room(&mut self, name: &str, there: Option<&str>, back: Option<&str>) -> Vec<Output> {
        self.push_map_undo();
        let id = match (self.current_room, there) {
            (Some(from), Some(there)) => self.map.add_room_from(from, name, there, back),
            _ => Some(self.map.add_room(name, "", None)),
        };
        self.current_room = id.or(self.current_room);
        vec![Output::MapChanged]
    }

    /// Adds the rooms in a BeipMU `.atlas` file to this world's map.
    pub fn map_import(&mut self, path: &std::path::Path) -> Vec<Output> {
        let result = std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| familiar_import::atlas::import_atlas(&bytes, &mut self.map));
        match result {
            Ok(report) => {
                let mut out = vec![Output::Notice(report.describe()), Output::MapChanged, Output::ShowMap];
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
            "go" | "walk" if !rest.is_empty() => {
                let matches = find(&self.map, rest);
                match matches.first().copied() {
                    Some(room) => {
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
                out.push(Output::MapChanged);
                out.push(Output::Notice(format!("Linked {dir} → #{to}")));
            }
            "unlink" if !rest.is_empty() => {
                let Some(from) = self.current_room else {
                    out.push(Output::Notice("There's no current room".into()));
                    return;
                };
                self.push_map_undo();
                if self.map.remove_exit(from, rest) {
                    out.push(Output::MapChanged);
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
                    out.push(Output::MapChanged);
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
                    out.push(Output::MapChanged);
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
                    out.push(Output::MapChanged);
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
                out.push(Output::MapChanged);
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
                    out.push(Output::MapChanged);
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
                            out.push(Output::MapChanged);
                            out.push(Output::Notice(format!("Removed tag \"{tag}\" from room #{room}")));
                        } else {
                            self.map_undo.pop();
                            out.push(Output::Notice(format!("Room #{room} has no tag \"{tag}\"")));
                        }
                    }
                    "add" => {
                        self.map.add_room_tag(room, tag);
                        out.push(Output::MapChanged);
                        out.push(Output::Notice(format!("Tagged room #{room} with \"{tag}\"")));
                    }
                    _ => {
                        self.map.add_room_tag(room, rest);
                        out.push(Output::MapChanged);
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
                out.push(Output::MapChanged);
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
                out.push(Output::MapChanged);
                out.push(Output::Notice("Map cleared (use /map undo to restore)".into()));
            }
            "clear" => out.push(Output::Notice("This deletes every room on this world's map. Type /map clear yes to do it.".into())),
            "import" if !rest.is_empty() => {
                let path = familiar_config::paths::expand(rest.trim_matches('"'));
                out.extend(self.map_import(&path));
            }
            _ => out.push(Output::Notice(
                "Map commands: /map, /map go name|#id, /map find query, /map here name, /map addroom \"name\" there [back], /map link dir room, /map unlink dir, /map lock|unlock dir, /map weight dir cost, /map door dir [cmd], /map avoid, /map note [text], /map tag [add|rm] tag, /map color #rrggbb|none, /map rename name, /map delete, /map undo|redo, /map track on|off, /map import file.atlas, /map export file.json, /map clear".into(),
            )),
        }
    }
}
