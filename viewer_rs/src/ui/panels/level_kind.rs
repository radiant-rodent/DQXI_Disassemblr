//! Level category ("Town", "Dungeon", "Field", "Camp" ...) read from the game's own tables.
//!
//! * `syscmn/level_map.bxon`: 28-byte rows (name pointer at +0); the byte at **+6** is the map type.
//! * `gamecmn/level_mapType.bxon` (`MapTypeCommonParam`): one 38-byte row per map type. Its byte **+23** is set
//!   exactly on the dungeon, field and world-map types and clear on towns, interiors, camps and event maps, so it is
//!   read as "monsters can appear here". That flag is a data inference (it fits every level group), not an
//!   emulator-proven field.
//!
//! The type names are ours: the game stores only numbers. They were chosen from what the levels of each type are
//! (type 0 = every town's outdoor map, 3 = d### dungeons, 6 = f### field areas, 8 = the f###_3xx camps, ...).

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use eframe::egui::Color32;

#[derive(Clone, Copy, Debug)]
pub struct LevelKind {
    /// map type number (row of level_mapType)
    pub map_type: u8,
    pub name: &'static str,
    pub color: Color32,
    /// the map type allows monsters (random / roaming encounters); towns, interiors and camps are safe zones
    pub monsters: bool,
}

static KINDS: OnceLock<HashMap<String, LevelKind>> = OnceLock::new();

pub fn type_name(t: u8) -> (&'static str, Color32) {
    match t {
        0 => ("Town", Color32::from_rgb(232, 184, 75)),
        1 | 2 => ("Interior", Color32::from_rgb(196, 160, 120)),
        3 | 4 => ("Dungeon", Color32::from_rgb(228, 104, 96)),
        5 => ("Dungeon (open air)", Color32::from_rgb(228, 128, 96)),
        6 | 7 => ("Field", Color32::from_rgb(94, 201, 138)),
        8 => ("Camp", Color32::from_rgb(108, 178, 245)),
        9 | 10 => ("Event map", Color32::from_rgb(170, 150, 230)),
        11 => ("World map", Color32::from_rgb(80, 200, 220)),
        _ => ("Special", Color32::from_rgb(150, 150, 160)),
    }
}

fn u32_at(raw: &[u8], at: usize) -> Option<u32> {
    raw.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn load(root: &Path) -> HashMap<String, LevelKind> {
    let mut out = HashMap::new();
    let packs = root.join("game_data").join("packs");
    let Ok(lm) = std::fs::read(packs.join("syscmn").join("level_map.bxon")) else { return out };
    let mt = std::fs::read(packs.join("gamecmn").join("level_mapType.bxon")).unwrap_or_default();
    const BASE: usize = 0x2C;
    let type_rows = mt.len().saturating_sub(BASE) / 38;
    let monsters = |t: u8| -> bool {
        let t = t as usize;
        t < type_rows && mt.get(BASE + t * 38 + 23).copied().unwrap_or(0) != 0
    };
    // 1,454 real rows; what follows is the string pool (docs/LEVEL_FORMAT.md)
    for i in 0..1454usize {
        let b = BASE + i * 28;
        let Some(rel) = u32_at(&lm, b) else { break };
        let at = (b as u32).wrapping_add(rel) as usize;
        let Some(bytes) = lm.get(at..(at + 24).min(lm.len())) else { continue };
        let end = bytes.iter().position(|&c| c == 0).unwrap_or(bytes.len());
        let Ok(name) = std::str::from_utf8(&bytes[..end]) else { continue };
        if name.is_empty() || !name.is_ascii() {
            continue;
        }
        let t = lm[b + 6];
        let (n, color) = type_name(t);
        out.insert(name.to_string(), LevelKind { map_type: t, name: n, color, monsters: t != 255 && monsters(t) });
    }
    out
}

pub fn ensure_loaded(root: &Path) {
    KINDS.get_or_init(|| load(root));
    if OVERRIDES.get().is_none() {
        reload_overrides(root);
    }
}

/// Level slots whose `level_map` row the mod changed (Clone level into slot copies the source's row): map type and region
/// by level name, from `editor_projects/level_map_overrides.json` (written by tools/new_map.py).
static OVERRIDES: OnceLock<std::sync::RwLock<HashMap<String, (u8, i32)>>> = OnceLock::new();

/// Re-reads the overrides file (call after a clone so the slot shows its new type and characters at once).
pub fn reload_overrides(root: &Path) {
    let map: HashMap<String, (u8, i32)> = std::fs::read_to_string(root.join("editor_projects").join("level_map_overrides.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .map(|o| {
            o.into_iter()
                .filter_map(|(k, v)| Some((k, (v["map_type"].as_u64()? as u8, v["region"].as_i64()? as i32))))
                .collect()
        })
        .unwrap_or_default();
    let lock = OVERRIDES.get_or_init(|| std::sync::RwLock::new(HashMap::new()));
    if let Ok(mut w) = lock.write() {
        *w = map;
    }
}

fn override_of(map: &str) -> Option<(u8, i32)> {
    OVERRIDES.get()?.read().ok()?.get(map).copied()
}

/// The region the mod gives a level slot (low byte of its level_map word at +4), if the mod changed it.
pub fn region_override(map: &str) -> Option<i32> {
    override_of(map).map(|o| o.1)
}

pub fn level_kind(map: &str) -> Option<LevelKind> {
    if let Some((t, _)) = override_of(map) {
        let (name, color) = type_name(t);
        // the monsters flag comes from the map type's row, so take it from any retail level of that type
        let monsters = KINDS.get().and_then(|k| k.values().find(|v| v.map_type == t)).map(|v| v.monsters).unwrap_or(false);
        return Some(LevelKind { map_type: t, name, color, monsters });
    }
    KINDS.get()?.get(map).copied()
}

/// One line for tooltips: "Dungeon (map type 3) · monsters can appear".
pub fn describe(k: &LevelKind) -> String {
    format!(
        "{} (map type {}) \u{b7} {}",
        k.name,
        k.map_type,
        if k.monsters { "monsters can appear (dungeon / field type)" } else { "safe zone: no monster encounters" }
    )
}

/// Readable room name from the level code: "Outdoors 1", "Interior 5", "Campsite", "Area 3" (+ "(version B)").
pub fn room_name(code: &str, kind: Option<LevelKind>) -> String {
    let n: u32 = code.get(5..8).and_then(|x| x.parse().ok()).unwrap_or(0);
    let is_town = code.starts_with('b');
    let mut name = if kind.is_some_and(|k| k.name == "Camp") || ((300..400).contains(&n) && !code.starts_with('d')) {
        if n % 100 > 1 { format!("Campsite {}", n % 100) } else { "Campsite".to_string() }
    } else if is_town && n < 100 {
        format!("Outdoors {n}")
    } else if is_town && n < 200 {
        format!("Interior {}", n - 100)
    } else {
        format!("Area {n}")
    };
    if let Some(v) = code.get(8..).filter(|v| !v.is_empty() && *v != "a") {
        name.push_str(&format!(" (version {})", v.to_uppercase()));
    }
    name
}

/// "The Sultan's Palace \u{b7} Interior 2" (or just "Interior 2" with `room_only`), for any level code.
pub fn readable_level(code: &str, room_only: bool) -> String {
    // a level added with its own map id (Level > New level): the title the user gave it
    if let Some(m) = crate::data::new_ids::current().map_by_name(code) {
        return m.title.clone();
    }
    let room = room_name(code, level_kind(code));
    if room_only {
        return room;
    }
    let place = super::editor::level_label(code)
        .and_then(|l| l.group.split_once(" \u{b7} ").map(|x| x.1.to_string()))
        .unwrap_or_else(|| code.chars().take(4).collect());
    format!("{place} \u{b7} {room}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_levels_get_their_category() {
        let root = crate::utils::Dirs::detect().root;
        if !root.join("game_data/packs/syscmn/level_map.bxon").is_file() {
            return;
        }
        let k = load(&root);
        let get = |m: &str| k.get(m).copied().unwrap_or_else(|| panic!("{m} missing"));
        assert_eq!(get("b002_001a").name, "Town");
        assert!(!get("b002_001a").monsters);
        assert_eq!(get("b002_101a").name, "Interior");
        assert_eq!(get("d001_001a").name, "Dungeon");
        assert!(get("d001_001a").monsters);
        assert_eq!(get("f001_001a").name, "Field");
        assert!(get("f001_001a").monsters);
        assert_eq!(get("f001_301a").name, "Camp");
        assert!(!get("f001_301a").monsters);
    }
}
