//! World maps for MU* clients: rooms and exits, an automapper fed by GMCP `Room.Info`, shortest
//! paths for walking, and live tracking from room names. Nothing here depends on a UI.
//!
//! Positions are in map units, roughly pixels at 100% zoom. Rooms sit on a grid of
//! [`GRID_X`] by [`GRID_Y`] when they're placed automatically.

mod directions;
mod room_info;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::path::Path;

use serde::{Deserialize, Serialize};

pub use directions::{canonical, offset, reverse};
pub use room_info::RoomInfo;

pub const ROOM_W: f64 = 96.0;
pub const ROOM_H: f64 = 32.0;
pub const GRID_X: f64 = 144.0;
pub const GRID_Y: f64 = 72.0;

pub type RoomId = u64;

fn default_weight() -> u32 {
    1
}

fn is_default_weight(w: &u32) -> bool {
    *w <= 1
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(n: &i32) -> bool {
    *n == 0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Exit {
    /// What to type to take the exit, e.g. "north" or "enter portal".
    pub command: String,
    /// The room it leads to, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<RoomId>,
    /// The server's id for the destination, waiting for that room to be mapped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_server_id: Option<String>,
    /// Traversal cost for pathfinding (default 1). Higher weights are avoided when shorter paths exist.
    #[serde(default = "default_weight", skip_serializing_if = "is_default_weight")]
    pub weight: u32,
    /// Locked exits are skipped by automatic pathfinding.
    #[serde(default, skip_serializing_if = "is_false")]
    pub locked: bool,
    /// True if reported by server `Room.Info` (pruned when the server stops reporting it).
    /// Manual and walk-discovered hidden exits leave this false so they are preserved.
    #[serde(default, skip_serializing_if = "is_false")]
    pub from_server: bool,
    /// Optional command sent before taking this exit (e.g. `"open north"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub door_cmd: Option<String>,
    /// Player condition, independent of server reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<String>,
    /// The server stopped reporting an annotated exit. Keep it for future reports.
    #[serde(default, skip_serializing_if = "is_false")]
    pub unavailable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Room {
    pub id: RoomId,
    pub name: String,
    #[serde(default)]
    pub area: String,
    #[serde(deserialize_with = "lenient_coord")]
    pub x: f64,
    #[serde(deserialize_with = "lenient_coord")]
    pub y: f64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub z: i32,
    #[serde(default = "default_w", deserialize_with = "lenient_coord")]
    pub w: f64,
    #[serde(default = "default_h", deserialize_with = "lenient_coord")]
    pub h: f64,
    /// The server's id for the room (GMCP Room.Info "num"), when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exits: Vec<Exit>,
    /// "#rrggbb", or None for the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Pathfinding avoids routing through this room (unless it is the destination).
    #[serde(default, skip_serializing_if = "is_false")]
    pub avoid: bool,
    /// Free-form player notes about the room.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    /// User tags (e.g. `"shop"`, `"trainer"`, `"recall"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Terrain / environment reported by `Room.Info`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub environment: String,
}

fn default_w() -> f64 {
    ROOM_W
}

fn default_h() -> f64 {
    ROOM_H
}

/// The furthest from the origin a room can be. Far beyond any real map, but small enough that
/// arithmetic on positions stays finite.
const COORD_LIMIT: f64 = 1e9;

/// A position or size that's safe to keep: finite (JSON can't hold anything else, so one
/// infinity would make the saved map unreadable) and within [`COORD_LIMIT`].
fn coord(v: f64) -> f64 {
    if v.is_finite() { v.clamp(-COORD_LIMIT, COORD_LIMIT) } else { 0.0 }
}

/// Reads a number, taking `null` (what an infinity was saved as before they were refused) as 0.
fn lenient_coord<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    Ok(coord(Option::<f64>::deserialize(d)?.unwrap_or(0.0)))
}

impl Room {
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + self.h
    }

    pub fn exit(&self, command: &str) -> Option<&Exit> {
        let wanted = canonical(command);
        self.exits.iter().find(|e| canonical(&e.command) == wanted)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Atlas {
    #[serde(default)]
    rooms: BTreeMap<RoomId, Room>,
    #[serde(default)]
    next_id: RoomId,
    /// Index of server room ids for O(1) lookup during automapping.
    #[serde(skip)]
    server_ids: HashMap<String, RoomId>,
    /// Changed since the last save.
    #[serde(skip)]
    dirty: bool,
    // Shared by undo snapshots. The revision on disk belongs to the live
    // atlas and must not roll back when the user undoes an edit.
    #[serde(skip)]
    saved: Option<std::sync::Arc<str>>,
    /// Keep later autosaves on the same recovery branch after a conflict.
    #[serde(skip)]
    recovery: Option<std::path::PathBuf>,
}

impl Atlas {
    fn rebuild_index(&mut self) {
        self.server_ids.clear();
        for (&id, room) in &mut self.rooms {
            // The key is what everything looks rooms up by, so a file that disagrees loses.
            room.id = id;
            room.w = room.w.max(8.0);
            room.h = room.h.max(8.0);
            if let Some(sid) = &room.server_id {
                self.server_ids.insert(sid.clone(), id);
            }
        }
        if let Some(&max_id) = self.rooms.keys().next_back() {
            self.next_id = self.next_id.max(max_id);
        }
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let mut atlas: Self = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
                atlas.saved = Some(text.into());
                atlas.rebuild_index();
                Ok(atlas)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Saves if anything changed, writing a temporary file and renaming it into place.
    pub fn save(&mut self, path: &Path) -> Result<(), String> {
        if !self.dirty {
            return Ok(());
        }
        let text = serde_json::to_string(self).map_err(|e| e.to_string())?;
        let path = self.recovery.as_deref().unwrap_or(path);
        let _lock = familiar_config::lock_for_update(path).map_err(|e| e.to_string())?;
        let disk = match std::fs::read_to_string(path) {
            Ok(s) => Some(s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.to_string()),
        };
        if disk.as_deref() != self.saved.as_deref() && disk.as_deref() != Some(&text) {
            // Two maps can allocate the same local room IDs. Keep both graphs
            // intact rather than guessing which links should be remapped.
            let dir = path.with_file_name("conflicts");
            familiar_config::paths::ensure_private_dir(&dir).map_err(|e| e.to_string())?;
            let name = path.file_name().ok_or("missing map filename")?;
            let mut n = 1u64;
            let recovery = loop {
                let candidate = dir.join(name).with_extension(format!("{n}.json"));
                if !candidate.try_exists().map_err(|e| e.to_string())? {
                    break candidate;
                }
                n += 1;
            };
            familiar_config::paths::write_atomic_private(&recovery, text.as_bytes()).map_err(|e| e.to_string())?;
            let message = format!("{} changed elsewhere. This tab now saves to {}", path.display(), recovery.display());
            self.recovery = Some(recovery);
            self.saved = Some(text.into());
            self.dirty = false;
            return Err(message);
        }
        familiar_config::paths::write_atomic_private(path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        self.saved = Some(text.into());
        self.dirty = false;
        Ok(())
    }

    /// Replace edited content without restoring an obsolete disk revision.
    pub fn restore_snapshot(&mut self, mut snapshot: Self) {
        snapshot.saved = self.saved.take();
        snapshot.recovery = self.recovery.take();
        snapshot.dirty = true;
        *self = snapshot;
    }

    pub fn on_recovery_path(&self) -> bool { self.recovery.is_some() }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn room(&self, id: RoomId) -> Option<&Room> {
        self.rooms.get(&id)
    }

    pub fn rooms(&self) -> impl Iterator<Item = &Room> {
        self.rooms.values()
    }

    pub fn len(&self) -> usize {
        self.rooms.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rooms.is_empty()
    }

    /// Area names, sorted, with "" for rooms without one.
    pub fn areas(&self) -> Vec<String> {
        let mut areas: Vec<String> = self.rooms.values().map(|r| r.area.clone()).collect();
        areas.sort();
        areas.dedup();
        areas
    }

    pub fn room_at(&self, area: &str, x: f64, y: f64) -> Option<RoomId> {
        // Later rooms are drawn on top, so search from the end.
        self.rooms.values().rev().find(|r| r.area == area && r.contains(x, y)).map(|r| r.id)
    }

    pub fn find_by_server_id(&self, server_id: &str) -> Option<RoomId> {
        self.server_ids
            .get(server_id)
            .copied()
            .or_else(|| self.rooms.values().find(|r| r.server_id.as_deref() == Some(server_id)).map(|r| r.id))
    }

    /// Rooms matching `query` by `#id`, name, tag, area, or notes (case-insensitive).
    /// Exact name matches come first, then name substrings, then tags/area/notes.
    pub fn find_rooms(&self, query: &str) -> Vec<RoomId> {
        let q = query.trim();
        if let Some(id_str) = q.strip_prefix('#')
            && let Ok(id) = id_str.parse::<RoomId>()
            && self.rooms.contains_key(&id)
        {
            return vec![id];
        }
        let wanted = q.to_lowercase();
        let mut found: Vec<(u8, usize, &Room)> = self
            .rooms
            .values()
            .filter_map(|r| {
                let name = r.name.to_lowercase();
                let rank = if name == wanted {
                    0
                } else if name.contains(&wanted) {
                    1
                } else if r.tags.iter().any(|t| t.to_lowercase() == wanted) {
                    2
                } else if r.tags.iter().any(|t| t.to_lowercase().contains(&wanted))
                    || r.area.to_lowercase().contains(&wanted)
                    || r.notes.to_lowercase().contains(&wanted)
                {
                    3
                } else {
                    return None;
                };
                Some((rank, r.name.len(), r))
            })
            .collect();
        found.sort_by_key(|(rank, len, r)| (*rank, *len, r.id));
        found.into_iter().map(|(_, _, r)| r.id).collect()
    }

    /// Exports the atlas as pretty-printed JSON.
    pub fn export_json(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| e.to_string())
    }

    /// Rooms whose names contain `text`, ignoring case. Exact matches come first.
    pub fn search(&self, text: &str) -> Vec<RoomId> {
        let wanted = text.to_lowercase();
        let mut found: Vec<&Room> = self.rooms.values().filter(|r| r.name.to_lowercase().contains(&wanted)).collect();
        found.sort_by_key(|r| (r.name.to_lowercase() != wanted, r.name.len()));
        found.into_iter().map(|r| r.id).collect()
    }

    fn is_free(&self, area: &str, x: f64, y: f64, w: f64, h: f64, ignore: Option<RoomId>) -> bool {
        !self.rooms.values().any(|r| {
            Some(r.id) != ignore && r.area == area && x < r.x + r.w && x + w > r.x && y < r.y + r.h && y + h > r.y
        })
    }

    /// The nearest free grid position to (x, y), searching outwards.
    /// Whether a room of `area` other than `except` is at exactly `pos`.
    fn spot_taken(&self, area: &str, pos: (f64, f64), except: Option<RoomId>) -> bool {
        let (x, y) = (coord(pos.0), coord(pos.1));
        self.rooms.values().any(|r| Some(r.id) != except && r.area == area && r.x == x && r.y == y)
    }

    fn free_spot(&self, area: &str, x: f64, y: f64) -> (f64, f64) {
        for ring in 0i32..20 {
            for dy in -ring..=ring {
                for dx in -ring..=ring {
                    if dx.abs() != ring && dy.abs() != ring {
                        continue;
                    }
                    let (cx, cy) = (x + dx as f64 * GRID_X, y + dy as f64 * GRID_Y);
                    if self.is_free(area, cx, cy, ROOM_W, ROOM_H, None) {
                        return (cx, cy);
                    }
                }
            }
        }
        (x, y)
    }

    /// Adds a room. Unless `at` is given, it goes in the nearest free spot to the origin.
    pub fn add_room(&mut self, name: &str, area: &str, at: Option<(f64, f64)>) -> RoomId {
        let (x, y) = at.unwrap_or_else(|| self.free_spot(area, 0.0, 0.0));
        let (x, y) = (coord(x), coord(y));
        // Wraps rather than overflows (a file can hold any `next_id`), and never reuses an id.
        self.next_id = self.next_id.wrapping_add(1);
        while self.next_id == 0 || self.rooms.contains_key(&self.next_id) {
            self.next_id = self.next_id.wrapping_add(1);
        }
        let id = self.next_id;
        self.rooms.insert(
            id,
            Room {
                id,
                name: name.into(),
                area: area.into(),
                x,
                y,
                z: 0,
                w: ROOM_W,
                h: ROOM_H,
                server_id: None,
                exits: Vec::new(),
                color: None,
                avoid: false,
                notes: String::new(),
                tags: Vec::new(),
                environment: String::new(),
            },
        );
        self.dirty = true;
        id
    }

    /// Adds a room with a given position, size and colour (for imported maps).
    pub fn insert_room(&mut self, name: &str, area: &str, (x, y, w, h): (f64, f64, f64, f64), color: Option<String>) -> RoomId {
        let id = self.add_room(name, area, Some((x, y)));
        if let Some(room) = self.rooms.get_mut(&id) {
            room.w = coord(w).max(8.0);
            room.h = coord(h).max(8.0);
            room.color = color;
        }
        id
    }

    /// Adds (or retargets) an exit from `from`.
    pub fn set_exit(&mut self, from: RoomId, command: &str, to: Option<RoomId>, to_server_id: Option<String>) {
        self.set_exit_inner(from, command, to, to_server_id, false);
    }

    fn set_exit_inner(&mut self, from: RoomId, command: &str, to: Option<RoomId>, to_server_id: Option<String>, from_server: bool) -> bool {
        let Some(room) = self.rooms.get_mut(&from) else { return false };
        let wanted = canonical(command);
        let mut changed = false;
        match room.exits.iter_mut().find(|e| canonical(&e.command) == wanted) {
            Some(exit) => {
                if to.is_some() && exit.to != to {
                    exit.to = to;
                    changed = true;
                }
                if to_server_id.is_some() && exit.to_server_id != to_server_id {
                    if to.is_none() && exit.to.is_some() {
                        exit.to = None;
                    }
                    exit.to_server_id = to_server_id;
                    changed = true;
                }
                if exit.unavailable { exit.unavailable = false; changed = true; }
                if from_server && !exit.from_server {
                    exit.from_server = true;
                    changed = true;
                }
            }
            None => {
                room.exits.push(Exit {
                    command: command.to_string(),
                    to,
                    to_server_id,
                    weight: default_weight(),
                    locked: false,
                    from_server,
                    door_cmd: None,
                    requires: None,
                    unavailable: false,
                });
                changed = true;
            }
        }
        if changed {
            self.dirty = true;
        }
        changed
    }

    /// Removes an exit from `from` matching `command` (canonicalized). Returns true if removed.
    pub fn remove_exit(&mut self, from: RoomId, command: &str) -> bool {
        let Some(room) = self.rooms.get_mut(&from) else { return false };
        let wanted = canonical(command);
        let before = room.exits.len();
        room.exits.retain(|e| canonical(&e.command) != wanted);
        let removed = room.exits.len() != before;
        if removed {
            self.dirty = true;
        }
        removed
    }

    pub fn set_exit_requirement(&mut self, from: RoomId, command: &str, requirement: Option<String>) -> bool {
        let Some(room) = self.rooms.get_mut(&from) else { return false };
        let wanted = canonical(command);
        let Some(exit) = room.exits.iter_mut().find(|e| canonical(&e.command) == wanted) else { return false };
        exit.requires = requirement;
        self.dirty = true;
        true
    }

    pub fn set_exit_locked(&mut self, from: RoomId, command: &str, locked: bool) -> bool {
        let Some(room) = self.rooms.get_mut(&from) else { return false };
        let wanted = canonical(command);
        let Some(exit) = room.exits.iter_mut().find(|e| canonical(&e.command) == wanted) else { return false };
        if exit.locked != locked {
            exit.locked = locked;
            self.dirty = true;
        }
        true
    }

    pub fn set_exit_weight(&mut self, from: RoomId, command: &str, weight: u32) -> bool {
        let Some(room) = self.rooms.get_mut(&from) else { return false };
        let wanted = canonical(command);
        let Some(exit) = room.exits.iter_mut().find(|e| canonical(&e.command) == wanted) else { return false };
        let weight = weight.max(1);
        if exit.weight != weight {
            exit.weight = weight;
            self.dirty = true;
        }
        true
    }

    pub fn set_exit_door(&mut self, from: RoomId, command: &str, door_cmd: Option<String>) -> bool {
        let Some(room) = self.rooms.get_mut(&from) else { return false };
        let wanted = canonical(command);
        let Some(exit) = room.exits.iter_mut().find(|e| canonical(&e.command) == wanted) else { return false };
        let door_cmd = door_cmd.filter(|s| !s.trim().is_empty());
        if exit.door_cmd != door_cmd {
            exit.door_cmd = door_cmd;
            self.dirty = true;
        }
        true
    }

    pub fn set_room_avoid(&mut self, id: RoomId, avoid: bool) -> bool {
        let Some(room) = self.rooms.get_mut(&id) else { return false };
        if room.avoid != avoid {
            room.avoid = avoid;
            self.dirty = true;
        }
        true
    }

    pub fn set_room_notes(&mut self, id: RoomId, notes: &str) -> bool {
        let Some(room) = self.rooms.get_mut(&id) else { return false };
        if room.notes != notes {
            room.notes = notes.to_string();
            self.dirty = true;
        }
        true
    }

    pub fn add_room_tag(&mut self, id: RoomId, tag: &str) -> bool {
        let tag = tag.trim();
        let Some(room) = self.rooms.get_mut(&id) else { return false };
        if tag.is_empty() {
            return false;
        }
        if !room.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
            room.tags.push(tag.to_string());
            self.dirty = true;
        }
        true
    }

    pub fn remove_room_tag(&mut self, id: RoomId, tag: &str) -> bool {
        let Some(room) = self.rooms.get_mut(&id) else { return false };
        let before = room.tags.len();
        room.tags.retain(|t| !t.eq_ignore_ascii_case(tag.trim()));
        let removed = room.tags.len() != before;
        if removed {
            self.dirty = true;
        }
        removed
    }

    pub fn set_room_color(&mut self, id: RoomId, color: Option<String>) -> bool {
        let Some(room) = self.rooms.get_mut(&id) else { return false };
        if room.color != color {
            room.color = color;
            self.dirty = true;
        }
        true
    }

    pub fn set_room_area(&mut self, id: RoomId, area: &str) -> bool {
        let Some(room) = self.rooms.get_mut(&id) else { return false };
        if room.area != area {
            room.area = area.to_string();
            self.dirty = true;
        }
        true
    }

    /// Creates a room reached from `from` by `there`, with `back` leading back. The new room is
    /// placed in that direction when `there` is a compass direction.
    pub fn add_room_from(&mut self, from: RoomId, name: &str, there: &str, back: Option<&str>) -> Option<RoomId> {
        let origin = self.rooms.get(&from)?.clone();
        let (dx, dy) = offset(there).unwrap_or((1.0, 0.0));
        let (x, y) = self.free_spot(&origin.area, origin.x + dx * GRID_X, origin.y + dy * GRID_Y);
        let id = self.add_room(name, &origin.area, Some((x, y)));
        self.set_exit(from, there, Some(id), None);
        if let Some(back) = back.map(str::to_string).or_else(|| reverse(there).map(str::to_string)) {
            self.set_exit(id, &back, Some(from), None);
        }
        Some(id)
    }

    pub fn move_room(&mut self, id: RoomId, x: f64, y: f64) {
        if let Some(room) = self.rooms.get_mut(&id) {
            room.x = coord(x);
            room.y = coord(y);
            self.dirty = true;
        }
    }

    pub fn rename_room(&mut self, id: RoomId, name: &str) {
        if let Some(room) = self.rooms.get_mut(&id) {
            room.name = name.to_string();
            self.dirty = true;
        }
    }

    /// Deletes a room and every exit into it.
    pub fn delete_room(&mut self, id: RoomId) {
        let Some(removed) = self.rooms.remove(&id) else {
            return;
        };
        if let Some(sid) = removed.server_id
            && self.server_ids.get(&sid) == Some(&id)
        {
            self.server_ids.remove(&sid);
        }
        for room in self.rooms.values_mut() {
            room.exits.retain(|e| e.to != Some(id));
        }
        self.dirty = true;
    }

    pub fn clear(&mut self) {
        self.rooms.clear();
        self.server_ids.clear();
        self.dirty = true;
    }

    /// The commands for the lowest-cost walk from `from` to `to` (Dijkstra over unlocked exits,
    /// avoiding rooms marked `avoid` unless they are the destination). Includes any `door_cmd`
    /// before its exit command.
    pub fn path(&self, from: RoomId, to: RoomId) -> Option<Vec<String>> {
        self.walk_steps(from, to).map(|steps| steps.into_iter().map(|(cmd, _)| cmd).collect())
    }

    /// Like [`Atlas::path`], pairing each command with whether it moves to a new room (`true`) or
    /// is a pre-command like opening a door (`false`).
    pub fn walk_steps(&self, from: RoomId, to: RoomId) -> Option<Vec<(String, bool)>> {
        self.route(from, to).map(|steps| steps.into_iter().map(|(cmd, room)| (cmd, room.is_some())).collect())
    }

    /// The expected destination of each movement, or None for a door command.
    pub fn route(&self, from: RoomId, to: RoomId) -> Option<Vec<(String, Option<RoomId>)>> {
        self.route_with(from, to, |_| false)
    }

    pub fn route_with(&self, from: RoomId, to: RoomId, allowed: impl Fn(&str) -> bool) -> Option<Vec<(String, Option<RoomId>)>> {
        if from == to {
            return Some(Vec::new());
        }
        let mut dist: HashMap<RoomId, u64> = HashMap::from([(from, 0)]);
        let mut came_from: HashMap<RoomId, (RoomId, &Exit)> = HashMap::new();
        let mut heap: BinaryHeap<Reverse<(u64, RoomId)>> = BinaryHeap::from([Reverse((0, from))]);
        while let Some(Reverse((cost, current))) = heap.pop() {
            if current == to {
                let mut steps = Vec::new();
                let mut at = to;
                while at != from {
                    let (prev, exit) = came_from[&at];
                    steps.push((exit.command.clone(), Some(at)));
                    if let Some(door) = exit.door_cmd.as_deref().filter(|d| !d.trim().is_empty()) {
                        steps.push((door.to_string(), None));
                    }
                    at = prev;
                }
                steps.reverse();
                return Some(steps);
            }
            if cost > dist.get(&current).copied().unwrap_or(u64::MAX) {
                continue;
            }
            for exit in self.rooms.get(&current).map(|r| r.exits.as_slice()).unwrap_or_default() {
                if exit.locked || exit.unavailable || exit.requires.as_deref().is_some_and(|s| !allowed(s)) {
                    continue;
                }
                let Some(next) = exit.to else { continue };
                if next != to && self.rooms.get(&next).is_some_and(|r| r.avoid) {
                    continue;
                }
                let next_cost = cost.saturating_add(u64::from(exit.weight.max(1)));
                if next_cost < dist.get(&next).copied().unwrap_or(u64::MAX) {
                    dist.insert(next, next_cost);
                    came_from.insert(next, (current, exit));
                    heap.push(Reverse((next_cost, next)));
                }
            }
        }
        None
    }

    /// Updates the map from GMCP Room.Info and returns the room the player is in.
    /// `previous` is the room they were in, and `last_move` the command that took them here,
    /// used to place new rooms and add exits the server didn't mention.
    pub fn apply_room_info(&mut self, info: &RoomInfo, previous: Option<RoomId>, last_move: Option<&str>) -> Option<RoomId> {
        self.observe_room(info, previous, last_move).0
    }

    /// Report changes to the graph separately from visits to known rooms.
    pub fn observe_room(&mut self, info: &RoomInfo, previous: Option<RoomId>, last_move: Option<&str>) -> (Option<RoomId>, bool) {
        let dirty = std::mem::take(&mut self.dirty);
        let id = self.update_room(info, previous, last_move);
        let changed = self.dirty;
        self.dirty |= dirty;
        (id, changed)
    }

    fn update_room(&mut self, info: &RoomInfo, previous: Option<RoomId>, last_move: Option<&str>) -> Option<RoomId> {
        let name = info.name.clone().unwrap_or_default();
        let area = info.area.clone().unwrap_or_else(|| previous.and_then(|p| self.rooms.get(&p)).map(|r| r.area.clone()).unwrap_or_default());
        if name.is_empty() && info.id.is_none() {
            return None;
        }
        let existing = match &info.id {
            Some(id) => self.find_by_server_id(id),
            // Without ids (BeipMU style): prefer the destination of `last_move` if its area+name
            // match, then the closest room by coordinates if given, before falling back to name.
            None => {
                let via_move = previous
                    .and_then(|p| self.rooms.get(&p))
                    .and_then(|prev| last_move.and_then(|m| prev.exit(m)))
                    .and_then(|e| e.to)
                    .filter(|&to| self.rooms.get(&to).is_some_and(|r| r.area == area && r.name == name));
                let via_pos = info.position.and_then(|(px, py)| {
                    self.rooms
                        .values()
                        .filter(|r| r.area == area && r.name == name)
                        .min_by(|a, b| {
                            let da = (a.x - px).hypot(a.y - py);
                            let db = (b.x - px).hypot(b.y - py);
                            da.total_cmp(&db)
                        })
                        .map(|r| r.id)
                });
                via_move
                    .or(via_pos)
                    .or_else(|| self.rooms.values().find(|r| r.area == area && r.name == name).map(|r| r.id))
            }
        };
        let id = match existing {
            Some(id) => id,
            None => {
                let at = match (info.position, previous.and_then(|p| self.rooms.get(&p)), last_move.and_then(offset)) {
                    // Where the server says, unless another room is exactly there already (a
                    // server that gives every room of a zone one position): then beside it.
                    (Some(pos), _, _) if self.spot_taken(&area, pos, None) => self.free_spot(&area, pos.0, pos.1),
                    (Some(pos), _, _) => pos,
                    (None, Some(prev), Some((dx, dy))) if prev.area == area => self.free_spot(&area, prev.x + dx * GRID_X, prev.y + dy * GRID_Y),
                    _ => self.free_spot(&area, 0.0, 0.0),
                };
                let id = self.add_room(&name, &area, Some(at));
                if let Some(server_id) = &info.id {
                    self.rooms.get_mut(&id).unwrap().server_id = Some(server_id.clone());
                    self.server_ids.insert(server_id.clone(), id);
                    // Exits elsewhere that were waiting for this room.
                    for room in self.rooms.values_mut() {
                        for exit in &mut room.exits {
                            if exit.to.is_none() && exit.to_server_id.as_deref() == Some(server_id) {
                                exit.to = Some(id);
                            }
                        }
                    }
                }
                id
            }
        };
        let mut changed = false;
        // A room isn't moved onto another one.
        let position = info.position.map(|(x, y)| (coord(x), coord(y))).filter(|pos| !self.spot_taken(&area, *pos, Some(id)));
        let room = self.rooms.get_mut(&id).unwrap();
        if !name.is_empty() && room.name != name {
            room.name = name;
            changed = true;
        }
        if let Some(area) = &info.area
            && &room.area != area
        {
            room.area = area.clone();
            changed = true;
        }
        if let Some((x, y)) = position
            && (room.x != x || room.y != y)
        {
            room.x = x;
            room.y = y;
            changed = true;
        }
        if let Some(z) = info.z
            && room.z != z
        {
            room.z = z;
            changed = true;
        }
        if let Some(env) = &info.environment
            && &room.environment != env
        {
            room.environment = env.clone();
            changed = true;
        }
        if let Some((w, h)) = info.size
            && w.is_finite()
            && h.is_finite()
        {
            let (w, h) = (coord(w).max(8.0), coord(h).max(8.0));
            if room.w != w || room.h != h {
                room.w = w;
                room.h = h;
                changed = true;
            }
        }
        if changed {
            self.dirty = true;
        }
        for (command, target) in &info.exits {
            let to = target.as_deref().and_then(|t| self.find_by_server_id(t));
            self.set_exit_inner(id, command, to, target.clone(), true);
        }
        // Prune server-reported exits the server stopped reporting, while keeping manual and
        // walk-discovered hidden exits (`from_server == false`).
        if info.exits_reported || !info.exits.is_empty() {
            let reported: Vec<String> = info.exits.iter().map(|(c, _)| canonical(c)).collect();
            if let Some(room) = self.rooms.get_mut(&id) {
                let before = room.exits.len();
                room.exits.retain_mut(|e| {
                    if !e.from_server || reported.iter().any(|r| *r == canonical(&e.command)) { return true; }
                    if e.locked || e.weight != 1 || e.requires.is_some() || e.door_cmd.is_some() {
                        self.dirty |= !e.unavailable;
                        e.unavailable = true;
                        return true;
                    }
                    false
                });
                if room.exits.len() != before {
                    self.dirty = true;
                }
            }
        }
        if let (Some(prev), Some(command)) = (previous, last_move)
            && prev != id
            && self.rooms.get(&prev).and_then(|r| r.exit(command)).is_none_or(|e| e.to.is_none())
        {
            self.set_exit_inner(prev, command, Some(id), None, false);
        }
        Some(id)
    }

    /// For live tracking without GMCP: if `line` is the name of a room next to `current`,
    /// returns it. `command`, the last movement command, breaks ties between neighbours with
    /// the same name.
    pub fn track(&self, current: RoomId, line: &str, command: Option<&str>) -> Option<RoomId> {
        let line = line.trim();
        let room = self.rooms.get(&current)?;
        if let Some(command) = command
            && let Some(to) = room.exit(command).and_then(|e| e.to)
            && self.rooms.get(&to).is_some_and(|r| r.name == line)
        {
            return Some(to);
        }
        room.exits.iter().filter_map(|e| e.to).find(|to| self.rooms.get(to).is_some_and(|r| r.name == line))
    }
}

#[cfg(test)]
mod tests;
