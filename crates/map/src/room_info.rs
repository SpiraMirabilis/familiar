//! GMCP `Room.Info` in its common shapes:
//!
//! - IRE (Achaea etc.): `{"num": 1234, "name": "...", "area": "...", "coords": "45,5,4,0",
//!   "exits": {"n": 1235}}`. The coordinates are "area,x,y,z" with y growing northwards.
//! - Aardwolf: `{"num": 1234, "name": "...", "zone": "...", "coord": {"id": 0, "x": 3, "y": 7,
//!   "cont": 0}, "exits": {"n": 1235}}`. `coord` places the room only on a continent
//!   (`cont` 1); otherwise it is where the whole zone is on its continent, the same for every
//!   room of it.
//! - BeipMU: `{"area": "...", "name": "...", "coords": {"x": 100, "y": 40},
//!   "size": {"x": 96, "y": 32}}`, with rooms identified by name and placed in map units.

use serde_json::Value;

use crate::{GRID_X, GRID_Y};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RoomInfo {
    /// The server's room id.
    pub id: Option<String>,
    pub name: Option<String>,
    pub area: Option<String>,
    /// Exit commands, with the server's id for where they lead when it says.
    pub exits_reported: bool,
    pub exits: Vec<(String, Option<String>)>,
    /// Position in map units.
    pub position: Option<(f64, f64)>,
    /// Floor / elevation (e.g. IRE's 4th coordinate), when reported.
    pub z: Option<i32>,
    pub size: Option<(f64, f64)>,
    /// Terrain / environment name, when reported.
    pub environment: Option<String>,
}

fn id_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn pair(v: &Value) -> Option<(f64, f64)> {
    let num = |k: &str, alt: &str| v.get(k).or_else(|| v.get(alt)).and_then(Value::as_f64).filter(|n| n.is_finite());
    Some((num("x", "w")?, num("y", "h")?))
}

/// Scaling a huge but finite coordinate can overflow to infinity.
fn finite((x, y): &(f64, f64)) -> bool {
    x.is_finite() && y.is_finite()
}

impl RoomInfo {
    pub fn parse(json: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(json).ok()?;
        let obj = v.as_object()?;
        let s = |k: &str| obj.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
        let id = ["num", "id", "vnum"].iter().find_map(|k| obj.get(*k).and_then(id_string));
        let size = obj.get("size").and_then(pair);
        let position = match (obj.get("coords"), obj.get("coord")) {
            // BeipMU: map units already.
            (Some(c @ Value::Object(_)), _) => pair(c),
            // IRE: "area,x,y,z" in grid cells. Area may be non-numeric, so keep field indices intact.
            (Some(Value::String(c)), _) => {
                let parts: Vec<&str> = c.split(',').collect();
                let x = parts.get(1).and_then(|p| p.trim().parse::<f64>().ok()).filter(|n| n.is_finite());
                let y = parts.get(2).and_then(|p| p.trim().parse::<f64>().ok()).filter(|n| n.is_finite());
                // North is up on the map, which is towards smaller y here.
                x.zip(y).map(|(x, y)| (x * GRID_X, -y * GRID_Y)).filter(finite)
            }
            // Aardwolf: grid cells, for a room on a continent. In a zone it's the zone's place
            // on the continent, which says nothing about the room, so the map places it by how
            // the player got there.
            (_, Some(c)) if c.get("cont").is_some_and(|cont| cont.as_i64() != Some(1) && cont.as_bool() != Some(true)) => None,
            (_, Some(c)) => pair(c).map(|(x, y)| (x * GRID_X, y * GRID_Y)).filter(finite),
            _ => None,
        };
        let z = match obj.get("coords") {
            Some(Value::String(c)) => c.split(',').nth(3).and_then(|p| p.trim().parse::<i32>().ok()),
            Some(Value::Object(c)) => c.get("z").and_then(Value::as_i64).and_then(|z| i32::try_from(z).ok()),
            _ => obj.get("z").and_then(Value::as_i64).and_then(|z| i32::try_from(z).ok()),
        };
        let environment = s("environment").or_else(|| s("env"));
        let exits_reported = matches!(obj.get("exits"), Some(Value::Object(_) | Value::Array(_)));
        let exits = match obj.get("exits") {
            Some(Value::Object(exits)) => exits.iter().map(|(dir, to)| (dir.clone(), id_string(to))).collect(),
            Some(Value::Array(exits)) => exits.iter().filter_map(Value::as_str).map(|d| (d.to_string(), None)).collect(),
            _ => Vec::new(),
        };
        Some(Self { id, name: s("name"), area: s("area").or_else(|| s("zone")), exits_reported, exits, position, z, size, environment })
    }
}
