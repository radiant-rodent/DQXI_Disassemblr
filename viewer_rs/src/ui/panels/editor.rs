//! Level editor MVP: load a decoded map, view its environment mesh, inspect
//! placement records, edit transforms, undo/redo, and export a patched BXON.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::app::{paint_mesh_viewport_scene, Instances, ViewerApp};
use crate::math::{Mat4, Vec3};
use crate::render::camera::Camera;
use crate::render::gpu::RenderOptions;
use crate::render::mesh::Mesh;
use crate::theme;
use crate::utils::{human_count, human_size};

#[path = "level_tools.rs"]
pub(crate) mod level_tools;
#[path = "level_map.rs"]
pub(crate) mod level_map;
#[path = "level_events.rs"]
pub(crate) mod level_events;
#[path = "level_card.rs"]
pub(crate) mod level_card;

#[derive(Clone, Debug, Deserialize, Serialize, Default)]
pub struct FieldOffsets {
    #[serde(default)]
    pub position: [String; 3],
    #[serde(default)]
    pub position_shadow: [String; 3],
    #[serde(default)]
    pub scale: [String; 3],
    #[serde(default)]
    pub rotation: [String; 3],
}

/// The level an exit leads to, by its destination map id.
fn exit_dest(obj: &SceneObject) -> Option<String> {
    map_name(obj.props.iter().find(|p| p.name == "destination map")?.value)
}

/// Level name of every map id: the game's rows, then the levels added with their own id (data/new_ids.rs).
fn all_maps() -> Vec<String> {
    let mut list = MAPS.get().cloned().unwrap_or_default();
    for m in &crate::data::new_ids::current().maps {
        let i = m.id as usize;
        if list.len() <= i {
            list.resize(i + 1, String::new());
        }
        list[i] = m.name.clone();
    }
    list
}

/// Moves, deleted flags and added boxes of the collision editor (one undo step).
type CollisionState = (Vec<[f32; 3]>, Vec<bool>, Vec<([f32; 3], [f32; 3])>);

/// A model drawn at the actors that use it, loaded in the background.
enum ModelState {
    Loading,
    Ready(Arc<Mesh>),
    Failed,
}

/// What an actor's entity id means, from `game_assets/maps/entity_models.json` (tools/entity_table.py).
#[derive(Clone, Debug, Default)]
pub struct Entity {
    pub model: String,
    pub name: String,
    pub jp: String,
}

static ENTITIES: std::sync::OnceLock<Vec<Entity>> = std::sync::OnceLock::new();
/// Region of every level (low byte of its level_map row) and each region's actor id -> model table
/// (param/region/r<region+1>/npc_list: id = row, word 7 = index into res_model3d's name list).
static LEVEL_REGIONS: std::sync::OnceLock<std::collections::HashMap<String, i32>> = std::sync::OnceLock::new();
static NPC_TABLES: std::sync::OnceLock<std::collections::HashMap<i32, Vec<Entity>>> = std::sync::OnceLock::new();
/// Rows of fieldcmn/fixed_drop_param: (item id, count). A gimmick record's drop row points here (docs/GIMMICK_DECOMP.md).
static FIXED_DROPS: std::sync::OnceLock<Vec<(u32, u32)>> = std::sync::OnceLock::new();
static ITEM_NAMES: std::sync::RwLock<Option<std::collections::HashMap<u32, String>>> = std::sync::RwLock::new(None);
/// Region of the open level (-1 = unknown), set every frame.
static CUR_REGION: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
thread_local! {
    /// level open in the editor; object labels look up character names through it
    static CUR_LEVEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}
/// `game_assets/maps/npc_talks.json` (tools/npc_talk.py): what every region character says, and the events
/// the area scripts start for them.
static NPC_TALKS: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
/// Level name of every map id (row of syscmn/level_map.json), from the same file.
static MAPS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// Readable name of a level (`game_assets/maps/level_labels.json`, tools/level_labels.py).
#[derive(Clone, Debug, Default)]
pub struct LevelLabel {
    /// "Cobblestone · interior 5 · door from outdoors 1"
    pub title: String,
    /// Project dock folder, "b011 · Cobblestone"
    pub group: String,
    /// "3D room, 5 talking NPCs, 1 exit"
    pub summary: String,
    pub details: Vec<String>,
    /// level whose background mesh this level shows (itself, a sibling variant, or none)
    pub geometry: Option<String>,
    /// no objects and no 3D room: nothing to see or edit
    pub empty: bool,
    /// actor entity id -> the character's name (speaker of its talk), from tools/level_labels.py
    pub actor_names: std::collections::HashMap<u32, String>,
}

static LEVEL_LABELS: std::sync::OnceLock<std::collections::HashMap<String, LevelLabel>> = std::sync::OnceLock::new();

fn load_labels(root: &Path) -> &'static std::collections::HashMap<String, LevelLabel> {
    LEVEL_LABELS.get_or_init(|| {
        let doc = std::fs::read_to_string(root.join("game_assets/maps/level_labels.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
        let Some(levels) = doc.as_ref().and_then(|d| d.get("levels")).and_then(|v| v.as_object()) else {
            return Default::default();
        };
        let s = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        levels
            .iter()
            .map(|(id, v)| {
                (
                    id.clone(),
                    LevelLabel {
                        title: s(v, "title"),
                        group: s(v, "group"),
                        summary: s(v, "summary"),
                        details: v
                            .get("details")
                            .and_then(|d| d.as_array())
                            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
                            .unwrap_or_default(),
                        geometry: v.get("geometry").and_then(|g| g.as_str()).map(str::to_owned),
                        empty: v.get("empty").and_then(|e| e.as_bool()).unwrap_or(false),
                        actor_names: v
                            .get("actor_names")
                            .and_then(|a| a.as_object())
                            .map(|o| {
                                o.iter()
                                    .filter_map(|(k, n)| Some((k.parse().ok()?, n.as_str()?.to_string())))
                                    .collect()
                            })
                            .unwrap_or_default(),
                    },
                )
            })
            .collect()
    })
}

/// Other records of the same character standing at (about) the same spot. The game keeps one record per story
/// state, each in its own level group (top byte of key 60) that the area script switches on and off
/// (SetLevelGroupEnable, docs/CUSTOM_ROOM.md), so moving one copy reveals the others.
fn copies_section(app: &mut ViewerApp, ui: &mut egui::Ui) {
    let panel = &app.panels.editor;
    let (Some(sel), Some(scene)) = (panel.selected_object, panel.scene.as_ref()) else { return };
    let Some(obj) = scene.objects.get(sel) else { return };
    let prop = |o: &SceneObject, n: &str| o.props.iter().find(|p| p.name == n).map(|p| p.value);
    let Some(id) = prop(obj, "entity id") else { return };
    let group = |o: &SceneObject| prop(o, "key 60").map(|v| (v >> 24) & 0xFF);
    let near = |o: &SceneObject| (o.position[0] - obj.position[0]).hypot(o.position[2] - obj.position[2]) < 1.0;
    let copies: Vec<(usize, Option<i64>)> = scene
        .objects
        .iter()
        .enumerate()
        .filter(|(i, o)| *i != sel && !o.deleted && o.kind == "actor" && prop(o, "entity id") == Some(id) && near(o))
        .map(|(i, o)| (i, group(o)))
        .collect();
    if copies.is_empty() {
        return;
    }
    let own_group = group(obj).map(|g| g.to_string()).unwrap_or_else(|| "?".into());
    let all_selected = copies.iter().all(|(i, _)| panel.multi.contains(i));
    egui::Frame::new().fill(theme::BG_RAISED).inner_margin(egui::Margin::same(6)).corner_radius(4.0).show(ui, |ui| {
        let groups: Vec<String> = copies.iter().map(|(_, g)| g.map(|g| g.to_string()).unwrap_or_else(|| "?".into())).collect();
        ui.label(egui::RichText::new(format!(
            "{} other cop{} of this character here (level group {})",
            copies.len(),
            if copies.len() == 1 { "y" } else { "ies" },
            groups.join(", ")
        )).color(theme::WARN));
        ui.label(theme::faint_label(format!(
            "One record per story state; the area script enables one level group at a time. This one is group {own_group}."
        )));
        let mut select: Option<usize> = None;
        let mut together = false;
        ui.horizontal_wrapped(|ui| {
            for (i, g) in &copies {
                if ui.small_button(format!("Select g{}", g.map(|g| g.to_string()).unwrap_or_default())).clicked() {
                    select = Some(*i);
                }
            }
            if ui
                .add_enabled(!all_selected, egui::Button::new("Move all copies together"))
                .on_hover_text("Adds the copies to the selection, so a Move drag moves every story state of this character")
                .clicked()
            {
                together = true;
            }
        });
        let panel = &mut app.panels.editor;
        if let Some(i) = select {
            panel.selected_object = Some(i);
            panel.multi.clear();
        }
        if together {
            for (i, _) in &copies {
                if !panel.multi.contains(i) {
                    panel.multi.push(*i);
                }
            }
            if !panel.multi.contains(&sel) {
                panel.multi.push(sel);
            }
        }
    });
    ui.add_space(4.0);
}

/// Level name of a map id (row of syscmn/level_map).
pub fn map_name(id: i64) -> Option<String> {
    let i = usize::try_from(id).ok()?;
    MAPS.get()
        .and_then(|m| m.get(i))
        .filter(|n| !n.is_empty())
        .cloned()
        .or_else(|| crate::data::new_ids::current().map_by_id(i as u32).map(|m| m.name.clone()))
}

/// Label of a level, once `ensure_maps` / the editor has loaded the table.
pub fn level_label(map: &str) -> Option<&'static LevelLabel> {
    LEVEL_LABELS.get()?.get(map)
}

impl LevelLabel {
    /// "Faris, Abu": the named characters standing in the level ("" when none).
    pub fn characters_line(&self) -> String {
        let mut names: Vec<&str> = self.actor_names.values().map(|s| s.as_str()).collect();
        names.sort();
        names.dedup();
        match names.len() {
            0..=4 => names.join(", "),
            n => format!("{} +{}", names[..3].join(", "), n - 3),
        }
    }
}

fn load_entities(root: &Path) {
    super::loot_ui::ensure_loaded(root);
    super::encounters_ui::ensure_loaded(root);
    if ENTITIES.get().is_some() {
        return;
    }
    let doc = std::fs::read_to_string(root.join("game_assets/maps/entity_models.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
    let maps: Vec<String> = doc
        .as_ref()
        .and_then(|v| v.get("maps"))
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(|m| m.as_str().unwrap_or("").to_string()).collect())
        .unwrap_or_default();
    // the list is sized from the file, so it ends in empty names: trim them, its length is then the map count
    let mut maps = maps;
    while maps.last().is_some_and(|m| m.is_empty()) {
        maps.pop();
    }
    let _ = MAPS.set(maps);
    crate::data::new_ids::set_root(root);
    let regions: std::collections::HashMap<String, i32> = doc
        .as_ref()
        .and_then(|v| v.get("level_regions"))
        .and_then(|v| v.as_object())
        .map(|o| o.iter().filter_map(|(k, v)| v.as_i64().map(|n| (k.clone(), n as i32))).collect())
        .unwrap_or_default();
    let _ = LEVEL_REGIONS.set(regions);
    let tables: std::collections::HashMap<i32, Vec<Entity>> = doc
        .as_ref()
        .and_then(|v| v.get("npc_tables"))
        .and_then(|v| v.as_object())
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| {
                    let rows = v
                        .as_array()?
                        .iter()
                        .map(|m| {
                            let model = m.as_str().unwrap_or("").to_string();
                            Entity { name: model.clone(), model, jp: String::new() }
                        })
                        .collect();
                    Some((k.parse().ok()?, rows))
                })
                .collect()
        })
        .unwrap_or_default();
    let _ = NPC_TABLES.set(tables);
    let drops: Vec<(u32, u32)> = doc
        .as_ref()
        .and_then(|v| v.get("fixed_drops"))
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .map(|r| {
                    let r = r.as_array();
                    let get = |i: usize| r.and_then(|r| r.get(i)).and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    (get(0), get(1))
                })
                .collect()
        })
        .unwrap_or_default();
    let _ = FIXED_DROPS.set(drops);
    let talks = std::fs::read_to_string(root.join("game_assets/maps/npc_talks.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .unwrap_or(serde_json::Value::Null);
    let _ = NPC_TALKS.set(talks);
    let items: std::collections::HashMap<u32, String> = std::fs::read_to_string(root.join("game_assets/maps/item_names.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .map(|o| o.into_iter().filter_map(|(k, v)| Some((k.parse().ok()?, v.as_str()?.to_string()))).collect())
        .unwrap_or_default();
    if let Ok(mut g) = ITEM_NAMES.write() {
        if g.is_none() {
            *g = Some(items);
        }
    }
    let list = doc
        .and_then(|v| v.get("monsters").cloned())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    let list = list
        .iter()
        .map(|m| {
            let raw_jp = m.get("jp").and_then(|v| v.as_str()).unwrap_or("");
            let cleaned_jp = clean_entity_name(raw_jp);
            let fallback_name = m.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let name = if !cleaned_jp.is_empty() && !has_cjk(&cleaned_jp) {
                cleaned_jp
            } else {
                fallback_name
            };
            Entity {
                model: m.get("model").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                name,
                jp: raw_jp.to_string(),
            }
        })
        .collect();
    let _ = ENTITIES.set(list);
}

fn clean_entity_name(raw: &str) -> String {
    raw.trim_start_matches('\u{e008}')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{3000}'..='\u{9FFF}').contains(&c) || ('\u{FF00}'..='\u{FFEF}').contains(&c))
}

/// Every gamecmn/enemy_base row (index = row), for monster pickers.
pub fn monster_list() -> &'static [Entity] {
    ENTITIES.get().map(|v| v.as_slice()).unwrap_or(&[])
}

/// Name of a gamecmn/enemy_base row ("Slime"); "monster N" when the row has no name.
pub fn monster_name(row: u32) -> String {
    ENTITIES
        .get()
        .and_then(|l| l.get(row as usize))
        .filter(|e| !e.name.is_empty())
        .map(|e| e.name.clone())
        .unwrap_or_else(|| format!("monster {row}"))
}

pub fn item_name(item: u32) -> String {
    ITEM_NAMES.read().ok().and_then(|g| g.as_ref().and_then(|m| m.get(&item)).cloned()).unwrap_or_else(|| format!("item {item}"))
}

/// Re-read game_assets/maps/item_names.json (after the Items panel saved renamed or new items; tools/item_catalog.py).
pub fn reload_item_names(root: &std::path::Path) {
    let items: std::collections::HashMap<u32, String> = std::fs::read_to_string(root.join("game_assets/maps/item_names.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .map(|o| o.into_iter().filter_map(|(k, v)| Some((k.parse().ok()?, v.as_str()?.to_string()))).collect())
        .unwrap_or_default();
    if let Ok(mut g) = ITEM_NAMES.write() {
        *g = Some(items);
    }
}

/// What a drop row gives: fixed_drop_param row -> live item/gold/coins summary.
pub fn drop_contents(row: i64) -> Option<String> {
    if let Some(s) = super::loot_ui::describe_fixed_row(row) {
        return Some(s);
    }
    if row == 0xFFFF {
        return Some("nothing".into());
    }
    let (item, count) = *FIXED_DROPS.get()?.get(usize::try_from(row).ok()?)?;
    if item == 0xFFFF {
        return Some("no item (gold or empty row)".into());
    }
    Some(format!("{} x{count}", item_name(item)))
}

/// What a gimmick (chest / pot / drawer / dresser / sparkly spot / bookshelf) gives.
fn gimmick_contents(obj: &SceneObject) -> Option<String> {
    if let Some(row) = obj.props.iter().find(|p| p.name == "spirit row") {
        return Some(format!("a Tockle appears here (spirit row {})", row.value));
    }
    if let Some(row) = obj.props.iter().find(|p| p.name == "glitter row") {
        if let Some(s) = super::loot_ui::describe_glitter_row(row.value) {
            return Some(s);
        }
        return Some(match obj.props.iter().find(|p| p.name == "glitter item").map(|p| p.value).filter(|v| *v != 0xFFFF) {
            Some(item) => format!("{} (glitter row {})", item_name(item as u32), row.value),
            None => format!("random materials of the area (glitter row {})", row.value),
        });
    }
    if let Some(book) = obj.props.iter().find(|p| p.name == "book item") {
        return Some(super::loot_ui::describe_book_item(book.value));
    }
    drop_contents(obj.props.iter().find(|p| p.name == "drop row")?.value)
}

/// The model an actor shows in the game: its id is a row of the level's region table (see `NPC_TABLES`).
fn monster_of(obj: &SceneObject) -> Option<&'static Entity> {
    let id = obj.props.iter().find(|p| p.name == "entity id")?.value;
    let region = CUR_REGION.load(std::sync::atomic::Ordering::Relaxed);
    let e = NPC_TABLES.get()?.get(&region)?.get(id as usize)?;
    if e.model.is_empty() {
        None
    } else {
        Some(e)
    }
}

/// A tagged game string the way the player reads it: ruby kept as the base text, line breaks and pages as breaks.
fn readable(tagged: &str) -> String {
    use crate::data::dialogues::{pieces, Piece};
    let Ok(list) = pieces(tagged) else { return tagged.to_string() };
    let mut out = String::new();
    for piece in list {
        match piece {
            Piece::Text(c) => out.push(c),
            Piece::Var(_) => out.push('\u{ff0a}'),
            Piece::Cr | Piece::Newline => {
                // `{CR}` is usually followed by a real newline: one break, not two
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            Piece::Page => out.push_str("\n\u{2500}\u{2500} next page \u{2500}\u{2500}\n"),
        }
    }
    out.trim().to_string()
}

fn time_names(mask: u64) -> String {
    if mask & 0xF == 0xF || mask == 0 {
        return "any time of day".into();
    }
    let names = ["morning", "daytime", "evening", "night"];
    let list: Vec<&str> = (0..4).filter(|b| mask & (1 << b) != 0).map(|b| names[b]).collect();
    list.join(" / ")
}

/// The Dialogue group of an NPC: every conversation the character can have, with the story condition that
/// selects it, the variants played in turn, and the lines (editable). Also lists events the area script starts
/// for this character instead (docs/DIALOGUE_FORMAT.md).
/// Short name of a story chapter: a conversation's condition group is the chapter's scenario flag
/// (`syscmn/scenario_id_list`, tools/npc_talk.py `scenarios`).
pub(crate) fn chapter_name(talks: &serde_json::Value, group: u64) -> String {
    let c = &talks["scenarios"][group as usize];
    match c["title_en"].as_str().filter(|t| !t.is_empty()) {
        Some(en) => en.to_string(),
        None => c["title"].as_str().filter(|t| !t.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("story flag {group}")),
    }
}

/// Stages a chapter's flag takes, in order, each with the game's own summary of what has just happened.
pub(crate) fn chapter_stages(talks: &serde_json::Value, group: u64) -> Vec<(u64, String)> {
    let mut out: Vec<(u64, String)> = talks["scenarios"][group as usize]["stages"]
        .as_object()
        .map(|o| o.iter().filter_map(|(k, v)| Some((k.parse().ok()?, v["text"].as_str().unwrap_or("").to_string()))).collect())
        .unwrap_or_default();
    out.sort();
    out
}

pub(crate) fn stage_label(stage: u64) -> String {
    match stage {
        0 => "the chapter has begun".to_string(),
        34 => "the chapter is over".to_string(),
        n => format!("stage {n}"),
    }
}

/// The conversation line open in the level view's dialogue window.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TalkFocus {
    /// (region, character id) the lines belong to
    pub(crate) actor: (i32, i64),
    pub(crate) title: String,
    /// (text entry, speaker entry, what follows: 3 = a Yes / No question) of every line of the block
    pub(crate) lines: Vec<(usize, Option<usize>, u64)>,
    pub(crate) index: usize,
    pub(crate) page: usize,
}

/// Page buttons under a talk window preview.
fn page_nav(ui: &mut egui::Ui, page: &mut usize, pages: usize) {
    if pages > 1 {
        *page = (*page).min(pages - 1);
        ui.horizontal(|ui| {
            if ui.add_enabled(*page > 0, egui::Button::new("\u{25c0}").small()).clicked() {
                *page -= 1;
            }
            ui.label(theme::faint_label(format!("box {} of {pages}", *page + 1)));
            if ui.add_enabled(*page + 1 < pages, egui::Button::new("\u{25b6}").small()).clicked() {
                *page += 1;
            }
        });
    } else {
        *page = 0;
    }
}

/// The dialogue window over the level view: the focused line in the game's talk window at a readable size, with
/// the text editable right under it.
fn talk_window(app: &mut ViewerApp, ctx: &egui::Context) {
    let Some(mut focus) = app.panels.editor.talk_focus.clone() else { return };
    if !app.panels.editor.talk_overlay || focus.lines.is_empty() {
        return;
    }
    focus.index = focus.index.min(focus.lines.len() - 1);
    let (entry, speaker, kind) = focus.lines[focus.index];
    let Some(mut text) = app.panels.dialogues.line_text(entry) else { return };
    let name = speaker.and_then(|s| app.panels.dialogues.line_text(s)).unwrap_or_default();
    let mut mode2d = app.panels.editor.talk_mode.unwrap_or(app.panels.editor.view2d.on);
    let mut open = true;
    let screen = ctx.content_rect();
    egui::Window::new("Dialogue")
        .id(egui::Id::unique("level_talk_window"))
        .open(&mut open)
        .collapsible(true)
        .resizable(false)
        .default_pos([screen.center().x - 380.0, screen.bottom() - 330.0])
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&focus.title).color(theme::TEXT_DIM));
                ui.separator();
                if ui.add_enabled(focus.index > 0, egui::Button::new("\u{25c0} line").small()).clicked() {
                    focus.index -= 1;
                    focus.page = 0;
                }
                ui.label(theme::faint_label(format!("line {} of {}", focus.index + 1, focus.lines.len())));
                if ui.add_enabled(focus.index + 1 < focus.lines.len(), egui::Button::new("line \u{25b6}").small()).clicked() {
                    focus.index += 1;
                    focus.page = 0;
                }
                ui.separator();
                ui.label(theme::faint_label("window of"));
                if ui.selectable_label(!mode2d, "3D mode").clicked() {
                    mode2d = false;
                }
                if ui.selectable_label(mode2d, "2D mode").clicked() {
                    mode2d = true;
                }
            });
            let shown = crate::ui::talk_preview::show(app, ui, mode2d, &name, &text, focus.page, 720.0, kind == 3);
            page_nav(ui, &mut focus.page, shown.pages);
            if kind == 3 {
                ui.label(egui::RichText::new("This line asks Yes / No. The answer picks the block that plays next (see the Inspector).").color(theme::INFO).size(11.5));
            }
            for note in &shown.notes {
                ui.label(egui::RichText::new(note).color(theme::WARN).size(11.5));
            }
            let before = text.clone();
            ui.add(egui::TextEdit::multiline(&mut text).id_salt("level_talk_edit").desired_rows(3).desired_width(720.0).font(egui::TextStyle::Monospace));
            if text != before {
                app.panels.dialogues.set_line_text(entry, text.clone());
            }
            ui.horizontal(|ui| {
                let original = app.panels.dialogues.original_text(entry);
                if ui.add_enabled(original.as_deref().is_some_and(|o| o != text), egui::Button::new("Revert line")).clicked() {
                    if let Some(o) = original {
                        app.panels.dialogues.set_line_text(entry, o);
                    }
                }
                let dirty = app.panels.dialogues.dirty_count();
                if ui.add_enabled(dirty > 0, egui::Button::new(format!("Save dialogue to mod ({dirty})"))).clicked() {
                    let mut panel = std::mem::take(&mut app.panels.dialogues);
                    panel.save_now(app);
                    app.panels.dialogues = panel;
                }
                ui.label(theme::faint_label("a new line = a line break \u{b7} {PAGE} starts a new box \u{b7} {ruby:base|reading} \u{b7} {PLAYER}"));
            });
        });
    // the 3D / 2D switch here only changes which window is previewed while the view itself stays as it is
    app.panels.editor.talk_mode = (mode2d != app.panels.editor.view2d.on).then_some(mode2d);
    if !open {
        app.panels.editor.talk_overlay = false;
    }
    if app.panels.editor.talk_focus.is_some() {
        app.panels.editor.talk_focus = Some(focus);
    }
}

/// A character whose area script starts a shop event uses a shared `ui/common_3d|2d/*_msg` bank (the same
/// text for every shop of that kind), not lines of its own. Only the hat shop is tied to an event so far.
/// Removed 2026-11-21: reading bytes 4..7 of the `npc_list` row as shop / inn / bank / StreetPass flags.
/// Byte 4 is set on 32 of ~6,300 characters, mostly the church priest model `cha03411a`, so it is not a shop flag
/// (priests showed the whole shop bank).
fn npc_service_bank(_root: &Path, _region: i32, _id: i64, events: &[(String, bool)]) -> Option<(&'static str, &'static str, &'static str)> {
    if events.iter().any(|(e, _)| e.starts_with("IE_Y01_020")) {
        return Some(("Hat Shop", "ui/common_3d/boushi_msg", "ui/common_2d/boushi_msg"));
    }
    None
}

/// Inline editor for a service NPC's UI text bank (`shop_msg`, `inn_msg`, `bank_msg`, `stpass_navi_msg`, `boushi_msg`)
/// directly inside the Level Editor Inspector.
fn service_dialogue_section(
    app: &mut ViewerApp,
    ui: &mut egui::Ui,
    region: i32,
    id: i64,
    label: &str,
    bank3d: &str,
    bank2d: &str,
    default_open: bool,
) {
    let header = egui::RichText::new(format!("Shared {label} text (the same bank for every {label})")).color(theme::INFO).strong();
    egui::CollapsingHeader::new(header)
        .id_salt(("svc_dialogue", region, id, bank3d))
        .default_open(default_open)
        .show(ui, |ui| {
            crate::ui::panels::dialogues::DialoguesPanel::prepare(app, ui.ctx());
            if !app.panels.dialogues.ready() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(theme::faint_label("loading text banks\u{2026}"));
                });
                return;
            }
            let mode_id = ui.make_persistent_id(("svc_bank_2d", region, id));
            let mut use_2d: bool = ui.data(|d| d.get_temp(mode_id).unwrap_or(app.panels.editor.view2d.on));
            ui.horizontal(|ui| {
                ui.label(theme::faint_label("Bank:"));
                if ui.selectable_label(!use_2d, "3D").clicked() {
                    use_2d = false;
                }
                if ui.selectable_label(use_2d, "2D").clicked() {
                    use_2d = true;
                }
                let bank_key = if use_2d { bank2d } else { bank3d };
                ui.label(theme::faint_label(bank_key));
            });
            ui.data_mut(|d| d.insert_temp(mode_id, use_2d));
            let bank_key = if use_2d { bank2d } else { bank3d };

            match app.panels.dialogues.open_bank_key(bank_key) {
                Ok(true) => {}
                Ok(false) => {
                    ui.label(theme::faint_label(format!("Text bank {bank_key} not found.")));
                    return;
                }
                Err(other) => {
                    ui.label(egui::RichText::new(format!("{other} has unsaved dialogue edits. Save them first to edit {bank_key}.")).color(theme::WARN));
                    if ui.button("Save those edits to the mod").clicked() {
                        let mut panel = std::mem::take(&mut app.panels.dialogues);
                        panel.save_now(app);
                        app.panels.dialogues = panel;
                    }
                    return;
                }
            }

            let filter_id = ui.make_persistent_id(("svc_filter", region, id));
            let mut filter: String = ui.data(|d| d.get_temp(filter_id).unwrap_or_default());
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut filter).hint_text("Filter service lines\u{2026}").desired_width(170.0));
                let dirty = app.panels.dialogues.dirty_count();
                if dirty > 0 && ui.small_button(format!("Save {dirty} edit(s) to mod")).clicked() {
                    let mut panel = std::mem::take(&mut app.panels.dialogues);
                    panel.save_now(app);
                    app.panels.dialogues = panel;
                }
            });
            ui.data_mut(|d| d.insert_temp(filter_id, filter.clone()));

            let total = app.panels.dialogues.entry_count();
            let needle = filter.trim().to_lowercase();
            let matches: Vec<usize> = (0..total)
                .filter(|&i| {
                    let Some(t) = app.panels.dialogues.line_text(i) else { return false };
                    if t.trim().is_empty() {
                        return false;
                    }
                    needle.is_empty() || t.to_lowercase().contains(&needle) || i.to_string().contains(&needle)
                })
                .collect();
            let all_focus_lines: Vec<(usize, Option<usize>, u64)> = matches.iter().map(|&e| (e, None, 0)).collect();
            ui.horizontal_wrapped(|ui| {
                ui.label(theme::faint_label(format!("{} line(s) in {bank_key}", matches.len())));
                if !all_focus_lines.is_empty()
                    && ui
                        .small_button("Open all in Dialogue window")
                        .on_hover_text("Open all lines of this service bank in the Dialogue window so you can step through them with < line / line >")
                        .clicked()
                {
                    app.panels.editor.talk_focus = Some(TalkFocus {
                        actor: (region, id),
                        title: format!("{label} ({})", matches.len()),
                        lines: all_focus_lines.clone(),
                        index: 0,
                        page: 0,
                    });
                    app.panels.editor.talk_overlay = true;
                }
            });

            // Auto-open in the Dialogue window when selecting a service NPC with no npc_ie lines
            if default_open && !all_focus_lines.is_empty() && app.panels.editor.talk_focus.as_ref().map(|f| f.actor) != Some((region, id)) {
                app.panels.editor.talk_focus = Some(TalkFocus {
                    actor: (region, id),
                    title: format!("{label} ({})", matches.len()),
                    lines: all_focus_lines.clone(),
                    index: 0,
                    page: 0,
                });
            }

            let show_all_id = ui.make_persistent_id(("svc_show_all", region, id));
            let mut show_all: bool = ui.data(|d| d.get_temp(show_all_id).unwrap_or(false));
            let limit = if show_all { matches.len() } else { 20.min(matches.len()) };

            for (pos, &e) in matches.iter().enumerate().take(limit) {
                let Some(mut text) = app.panels.dialogues.line_text(e) else { continue };
                let original = app.panels.dialogues.original_text(e);
                let modified = original.as_deref().is_some_and(|o| o != text);
                egui::Frame::new()
                    .fill(theme::BG_INPUT)
                    .corner_radius(4.0)
                    .inner_margin(egui::Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(theme::faint_label(format!("#{e}")));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if modified {
                                    if ui.small_button("Revert").clicked() {
                                        if let Some(o) = original.clone() {
                                            app.panels.dialogues.set_line_text(e, o.clone());
                                            text = o;
                                        }
                                    }
                                    ui.label(egui::RichText::new("\u{25cf}").color(theme::ACCENT).size(10.0));
                                }
                                let focused = app.panels.editor.talk_focus.as_ref().is_some_and(|f| f.lines.get(f.index).map(|l| l.0) == Some(e));
                                if ui
                                    .add(egui::Button::new("Level view").small().selected(focused))
                                    .on_hover_text("Show and edit this line (and step through all others) in the Dialogue window")
                                    .clicked()
                                {
                                    app.panels.editor.talk_focus = Some(TalkFocus {
                                        actor: (region, id),
                                        title: format!("{label} ({})", matches.len()),
                                        lines: all_focus_lines.clone(),
                                        index: pos,
                                        page: 0,
                                    });
                                    app.panels.editor.talk_overlay = true;
                                }
                            });
                        });
                        let resp = ui.add(
                            egui::TextEdit::multiline(&mut text)
                                .id_salt(("svc_line", region, id, e))
                                .desired_rows(3)
                                .desired_width(f32::INFINITY)
                                .font(egui::TextStyle::Monospace),
                        );
                        if resp.changed() {
                            app.panels.dialogues.set_line_text(e, text);
                        }
                    });
                ui.add_space(4.0);
            }
            if matches.len() > limit {
                if ui.small_button(format!("Show all {} lines\u{2026}", matches.len())).clicked() {
                    show_all = true;
                }
            }
            ui.data_mut(|d| d.insert_temp(show_all_id, show_all));
        });
}

fn dialogue_section(app: &mut ViewerApp, ui: &mut egui::Ui, obj: &SceneObject, level: &str) {
    let class = obj.props.iter().find(|p| p.name == "entity class").map(|p| p.value).unwrap_or(0);
    let Some(id) = obj.props.iter().find(|p| p.name == "entity id").map(|p| p.value) else { return };
    let region = CUR_REGION.load(std::sync::atomic::Ordering::Relaxed);
    // every NPC class is a row of the region character table: the high byte is only the display-mode mask
    // (0x100 3D, 0x200 2D mode, 0x300 both, docs/CUSTOM_ROOM.md). Gating on 0x200 hid the dialogue of all 3D NPCs.
    if class & 0x300 == 0 || region < 0 {
        return;
    }
    let Some(talks) = NPC_TALKS.get().filter(|v| !v.is_null()) else {
        egui::CollapsingHeader::new(egui::RichText::new("Dialogue").strong()).default_open(true).show(ui, |ui| {
            ui.label(theme::faint_label("Run python tools/npc_talk.py to export what NPCs say."));
        });
        return;
    };
    let region_key = (region + 1).to_string();
    let bank = talks["regions"][&region_key]["bank"].as_str().unwrap_or("").to_string();
    let character = &talks["regions"][&region_key]["characters"][id.to_string()];
    // events the area script starts for this character
    let area = level.rsplit_once('_').map(|(a, _)| a).unwrap_or(level).to_string();
    let events: Vec<(String, bool)> = talks["area_events"][&area]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|e| e["rg_id"].as_i64() == Some(id) && (e["region"].is_null() || e["region"].as_i64() == Some(region as i64)))
                .map(|e| (e["event"].as_str().unwrap_or("").to_string(), true))
                .collect()
        })
        .unwrap_or_default();
    egui::CollapsingHeader::new(egui::RichText::new("Dialogue").strong()).default_open(true).id_salt("dialogue_group").show(ui, |ui| {
        ui.label(theme::faint_label(format!("character #{id} of region {} \u{b7} {bank}", region + 1)));
        for (event, _) in &events {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("Triggers an event:").color(theme::WARN));
                ui.label(theme::mono(event.clone()));
                if ui.small_button("Open script").on_hover_text("Open the area script at this event function").clicked() {
                    let line = talks["event_info"][&area][event]["line"].as_u64().unwrap_or(0) as usize;
                    app.open_script_at(&area, line, event);
                }
            });
            // Pre-open the region text bank (when ready) so `say block <label>` previews show live English text
            crate::ui::panels::dialogues::DialoguesPanel::prepare(app, ui.ctx());
            if app.panels.dialogues.ready() {
                let _ = app.panels.dialogues.open_bank_key(&bank);
            }
            let named_blocks: Vec<(String, String, Vec<(usize, Option<usize>, u64)>, usize)> = character["talks"]
                .as_array()
                .map(|talks_arr| {
                    let mut out = Vec::new();
                    for (ci, talk) in talks_arr.iter().enumerate() {
                        let Some(variants) = talk["variants"].as_array() else { continue };
                        for (vi, variant) in variants.iter().enumerate() {
                            let Some(lbl) = talk["labels"][vi].as_str() else { continue };
                            let vlines: Vec<(usize, Option<usize>, u64)> = variant
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|l| {
                                            Some((
                                                l["e"].as_u64()? as usize,
                                                l["s"].as_u64().map(|s| s as usize),
                                                l["k"].as_u64().unwrap_or(0),
                                            ))
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            let preview = vlines
                                .first()
                                .and_then(|(e, _, _)| app.panels.dialogues.line_text(*e))
                                .map(|t| {
                                    let clean = readable(&t).replace('\n', " ");
                                    let chars: Vec<char> = clean.chars().collect();
                                    if chars.len() > 54 {
                                        format!("{}\u{2026}", chars[..54].iter().collect::<String>())
                                    } else {
                                        clean
                                    }
                                })
                                .unwrap_or_default();
                            out.push((lbl.to_string(), preview, vlines, ci));
                        }
                    }
                    out
                })
                .unwrap_or_default();

            // what the event does, read from the decompiled script (tools/npc_talk.py event_info)
            let info = &talks["event_info"][&area][event];
            let editing = app.panels.editor.event_edit.as_ref().is_some_and(|e| e.area == area && e.event == *event);
            if editing {
                egui::Frame::new().fill(theme::BG_RAISED).corner_radius(4.0).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    crate::ui::panels::talk_edit::event_editor(app, ui, &area, event, region, id, &named_blocks);
                });
            } else if info.is_object() {
                let list = |key: &str| -> Vec<String> { info[key].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default() };
                let mut open_block: Option<(String, Vec<(usize, Option<usize>, u64)>)> = None;
                egui::Frame::new().fill(theme::BG_RAISED).corner_radius(4.0).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let rows: Vec<(&str, Vec<String>)> = if info["asks"].as_bool() == Some(true) {
                        vec![("If Yes", list("yes")), ("If No", list("no")), ("Either way", list("always"))]
                    } else {
                        vec![("Does", list("always"))]
                    };
                    for (title, steps) in rows {
                        if steps.is_empty() {
                            continue;
                        }
                        ui.label(egui::RichText::new(title).color(theme::INFO).strong().size(11.5));
                        for step in steps.iter().take(12) {
                            if let Some(blk_lbl) = step.strip_prefix("say block ") {
                                let trimmed = blk_lbl.trim();
                                if let Some((lbl, prev, vlines, ci)) = named_blocks.iter().find(|(l, _, _, _)| l == trimmed) {
                                    ui.horizontal_wrapped(|ui| {
                                        let shown = if prev.is_empty() {
                                            format!("  \u{2022} say block {lbl}")
                                        } else {
                                            format!("  \u{2022} say: \"{prev}\"")
                                        };
                                        ui.label(egui::RichText::new(shown).size(11.5).color(theme::TEXT))
                                            .on_hover_text(format!("Script block ID: {lbl} (Conversation {ci})"));
                                        if ui.small_button("Edit text").on_hover_text("Open this block in the Dialogue editor window").clicked() {
                                            open_block = Some((format!("Conversation {ci} \u{b7} {lbl}"), vlines.clone()));
                                        }
                                    });
                                    continue;
                                }
                            }
                            ui.label(egui::RichText::new(format!("  \u{2022} {step}")).size(11.5).color(theme::TEXT_DIM));
                        }
                        if steps.len() > 12 {
                            ui.label(theme::faint_label(format!("  \u{2026} {} more steps in the script", steps.len() - 12)));
                        }
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.label(theme::faint_label(format!("script line {}", info["line"].as_u64().unwrap_or(0))));
                        let btn_label = if info["asks"].as_bool() == Some(true) {
                            "Edit answers, conditions & blocks"
                        } else {
                            "Edit conditions & blocks"
                        };
                        if ui.small_button(btn_label).on_hover_text("Edit if-conditions, switch which dialogue blocks play, or add/remove Yes/No steps").clicked() {
                            crate::ui::panels::talk_edit::open_event(app, &area, event);
                        }
                    });
                });
                if let Some((title, lines)) = open_block {
                    app.panels.editor.talk_focus = Some(TalkFocus {
                        actor: (region, id),
                        title,
                        lines,
                        index: 0,
                        page: 0,
                    });
                    app.panels.editor.talk_overlay = true;
                }
            }
        }
        // a character whose structure is being rewritten shows the structure editor instead of the game's list
        crate::ui::panels::talk_edit::ensure_loaded(app, region + 1);
        if app.panels.editor.talk_custom.contains_key(&(region + 1, id)) {
            crate::ui::panels::talk_edit::section(app, ui, talks, region, id);
            return;
        }
        let restructure = |app: &mut ViewerApp, ui: &mut egui::Ui, label: &str| {
            if ui.button(label).on_hover_text("Add, remove and reorder conversations, blocks and lines, or add a Yes / No question. The character's whole dialogue is then rewritten when you save.").clicked() {
                if let Err(e) = crate::ui::panels::talk_edit::start(app, region + 1, id, character) {
                    app.status = format!("could not read the dialogue structure: {e}");
                }
            }
        };
        let service = npc_service_bank(&app.dirs.root.clone(), region, id, &events);
        if let Some((svc_label, bank3d, bank2d)) = service {
            service_dialogue_section(app, ui, region, id, svc_label, bank3d, bank2d, false);
        }
        let Some(talks_list) = character["talks"].as_array().filter(|t| !t.is_empty()) else {
            ui.label(theme::faint_label("This character has no talk lines of its own (silent, or handled entirely by script)."));
            restructure(app, ui, "Add dialogue...");
            return;
        };
        restructure(app, ui, "Restructure (add / remove conversations, blocks, lines)...");
        crate::ui::panels::dialogues::DialoguesPanel::prepare(app, ui.ctx());
        if !app.panels.dialogues.ready() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(theme::faint_label("loading text banks\u{2026}"));
            });
            return;
        }
        match app.panels.dialogues.open_bank_key(&bank) {
            Ok(true) => {}
            Ok(false) => {
                ui.label(theme::faint_label("text bank not found"));
                return;
            }
            Err(other) => {
                ui.label(egui::RichText::new(format!("{other} has unsaved dialogue edits. Save them before editing another region's NPCs.")).color(theme::WARN));
                if ui.button("Save those edits to the mod").clicked() {
                    let mut panel = std::mem::take(&mut app.panels.dialogues);
                    panel.save_now(app);
                    app.panels.dialogues = panel;
                }
                return;
            }
        }
        ui.label(theme::faint_label("The game plays the last conversation whose story condition and time of day match. A conversation with several variants plays them one after another when you talk again."));
        ui.checkbox(&mut app.panels.editor.talk_overlay, "Dialogue window in the level view")
            .on_hover_text("Shows the selected line in the game's own talk window over the level view, where you can edit it");
        if app.panels.editor.talk_overlay && app.panels.editor.talk_focus.as_ref().map_or(true, |f| f.lines.is_empty()) {
            ui.label(theme::faint_label("Nothing to preview yet: this character has no lines of their own. Press \"Level view\" on a line, or add lines with Restructure."));
        } else if !app.panels.editor.talk_overlay {
            ui.label(theme::faint_label("The window is off (closing it with the cross turns this off). Tick the box to bring it back."));
        }
        // a newly selected character: its first conversation with lines opens in the level view
        if app.panels.editor.talk_focus.as_ref().map(|f| f.actor) != Some((region, id)) {
            app.panels.editor.talk_focus = talks_list.iter().find_map(|talk| {
                let t = talk["t"].as_u64().unwrap_or(0);
                talk["variants"].as_array()?.iter().find_map(|variant| {
                    let lines: Vec<(usize, Option<usize>, u64)> = variant
                        .as_array()?
                        .iter()
                        .filter_map(|l| Some((l["e"].as_u64()? as usize, l["s"].as_u64().map(|s| s as usize), l["k"].as_u64().unwrap_or(0))))
                        .collect();
                    (!lines.is_empty()).then(|| TalkFocus { actor: (region, id), title: format!("Conversation {t}"), lines, index: 0, page: 0 })
                })
            });
        }
        let mode2d = app.panels.editor.view2d.on;
        // conditions saved to the mod earlier (tools/npc_talk.py set-cond) show up as edits again
        if app.panels.editor.talk_loaded.insert(region + 1) {
            let file = app.dirs.root.join("build").join("npc_conditions").join(format!("param_region_r{:03}_npc_ie.json", region + 1));
            if let Some(rows) = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<Vec<serde_json::Value>>(&b).ok()) {
                for r in rows {
                    let (Some(c), Some(t)) = (r["char"].as_i64(), r["talk"].as_u64()) else { continue };
                    let v = ["group", "min", "time", "first"].map(|k| r[k].as_u64().unwrap_or(0) as u8);
                    app.panels.editor.talk_edits.insert((region + 1, c, t), v);
                    app.panels.editor.talk_saved.insert((region + 1, c, t), v);
                }
            }
        }
        let mut service_opened = false;
        for talk in talks_list {
            let t = talk["t"].as_u64().unwrap_or(0);
            let orig = [
                talk["group"].as_u64().unwrap_or(0) as u8,
                talk["min"].as_u64().unwrap_or(0) as u8,
                talk["time"].as_u64().unwrap_or(15) as u8,
                talk["first"].as_u64().unwrap_or(0) as u8,
            ];
            let edit_key = (region + 1, id, t);
            let mut cond = app.panels.editor.talk_edits.get(&edit_key).copied().unwrap_or(orig);
            let (group, min, time) = (cond[0] as u64, cond[1] as u64, cond[2] as u64);
            let variants = talk["variants"].as_array().cloned().unwrap_or_default();
            let when = if group == 0 && min == 0 {
                "always".to_string()
            } else if min == 0 {
                format!("from \u{201c}{}\u{201d}", chapter_name(talks, group))
            } else {
                format!("\u{201c}{}\u{201d}, {}", chapter_name(talks, group), stage_label(min))
            };
            let lines_total: usize = variants.iter().map(|v| v.as_array().map(|a| a.len()).unwrap_or(0)).sum();
            // a conversation that ends in a service menu (church, shop ...) says so, and the first one starts open
            let service = variants
                .iter()
                .flat_map(|v| v.as_array().cloned().unwrap_or_default())
                .find_map(|l| l["m"].as_u64().and_then(crate::ui::panels::service_talk::marker_name));
            let open_service = service.is_some() && !std::mem::replace(&mut service_opened, true);
            let title = format!(
                "{}Conversation {t}  \u{b7}  {when}  \u{b7}  {}{}",
                if cond != orig { "\u{25cf} " } else { "" },
                time_names(time),
                service.map(|(what, _)| format!("  \u{b7}  opens {what}")).unwrap_or_default()
            );
            egui::CollapsingHeader::new(egui::RichText::new(title).color(theme::TEXT_DIM))
                .id_salt(("talk", id, t))
                .default_open(open_service)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(theme::faint_label("Plays once the chapter"));
                        let chapters = talks["scenarios"].as_array().map(|a| a.len()).unwrap_or(0);
                        egui::ComboBox::from_id_salt(("talk_chapter", id, t)).selected_text(chapter_name(talks, cond[0] as u64)).width(210.0).show_ui(ui, |ui| {
                            for g in 0..chapters {
                                let jp = talks["scenarios"][g]["title"].as_str().unwrap_or("");
                                ui.selectable_value(&mut cond[0], g as u8, format!("{g}  {}  {jp}", chapter_name(talks, g as u64)));
                            }
                        });
                        ui.label(theme::faint_label("has reached"));
                        let stages = chapter_stages(talks, cond[0] as u64);
                        egui::ComboBox::from_id_salt(("talk_stage", id, t)).selected_text(stage_label(cond[1] as u64)).width(150.0).show_ui(ui, |ui| {
                            for (stage, text) in &stages {
                                let short: String = text.chars().take(34).collect();
                                ui.selectable_value(&mut cond[1], *stage as u8, format!("{}  {short}", stage_label(*stage))).on_hover_text(text);
                            }
                        });
                        ui.add(egui::DragValue::new(&mut cond[0]).range(0..=255)).on_hover_text("The chapter's number: the id scripts pass to SetScenarioFlag / GetScenarioFlag");
                        ui.label(theme::faint_label("\u{2265}"));
                        ui.add(egui::DragValue::new(&mut cond[1]).range(0..=255)).on_hover_text("The stage number inside the chapter");
                        for (bit, name) in [(1u8, "morning"), (2, "day"), (4, "evening"), (8, "night")] {
                            let mut on = cond[2] & bit != 0;
                            if ui.checkbox(&mut on, name).changed() {
                                cond[2] = if on { cond[2] | bit } else { cond[2] & !bit };
                            }
                        }
                        if cond != orig && ui.small_button("Reset").clicked() {
                            cond = orig;
                        }
                    });
                    // what that condition means: the chapter and what has just happened at that stage
                    if cond[0] != 0 || cond[1] != 0 {
                        let (g, v) = (cond[0] as u64, cond[1] as u64);
                        let chapter = &talks["scenarios"][g as usize];
                        let stage = &chapter["stages"][v.to_string()];
                        egui::Frame::new().fill(theme::BG_RAISED).corner_radius(4.0).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let stages = chapter_stages(talks, g);
                            let nth = stages.iter().position(|(s, _)| *s == v).map(|i| format!(" ({} of {})", i + 1, stages.len())).unwrap_or_default();
                            ui.label(egui::RichText::new(format!(
                                "Chapter {g}: {}  {}  \u{b7}  {}{nth}",
                                chapter_name(talks, g),
                                chapter["title"].as_str().unwrap_or(""),
                                stage_label(v)
                            )).color(theme::INFO).size(11.5));
                            match stage["text"].as_str().filter(|t| !t.is_empty()) {
                                Some(text) => {
                                    ui.label(egui::RichText::new(format!("By then: {text}")).size(12.0).color(theme::TEXT));
                                }
                                None if v == 0 => {
                                    ui.label(theme::faint_label("From the start of this chapter."));
                                }
                                None => {
                                    ui.label(theme::faint_label("The game has no story summary for this stage."));
                                }
                            }
                            if let Some(area) = stage["set_by"]["area"].as_str() {
                                let function = stage["set_by"]["function"].as_str().unwrap_or("");
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(theme::faint_label(format!(
                                        "Reached in script {area} \u{b7} {function} (line {}){}",
                                        stage["set_by"]["line"].as_u64().unwrap_or(0),
                                        if function == "OnCutSceneEnd" { ": when a cutscene of the chapter ends" } else { "" }
                                    )));
                                    if function.starts_with("IE_") && ui.small_button("Open script").clicked() {
                                        let line = talks["event_info"][&area][function]["line"].as_u64().unwrap_or(0) as usize;
                                        app.open_script_at(&area, line, function);
                                    }
                                });
                            }
                        });
                    }
                    if let Some(r) = talk.get("redirect") {
                        ui.label(theme::faint_label(format!(
                            "Says the same as the conversation for story flag {} \u{2265} {}.",
                            r["group"].as_u64().unwrap_or(0),
                            r["index"].as_u64().unwrap_or(0)
                        )));
                    }
                    if lines_total == 0 {
                        ui.label(theme::faint_label("No lines of its own."));
                    }
                    let labels: Vec<Option<String>> = (0..variants.len()).map(|i| talk["labels"][i].as_str().map(str::to_owned)).collect();
                    let unlabelled = labels.iter().filter(|l| l.is_none()).count();
                    for (vi, variant) in variants.iter().enumerate() {
                        match &labels[vi] {
                            // a named block: the script switches to it (IEChangeBlock), e.g. after a Yes / No answer
                            Some(label) => {
                                let role = if label.contains("\u{3044}\u{3044}\u{3048}\u{306e}\u{5834}\u{5408}") {
                                    "  \u{b7}  plays after No"
                                } else if label.contains("\u{306f}\u{3044}\u{306e}\u{5834}\u{5408}") {
                                    "  \u{b7}  plays after Yes"
                                } else {
                                    "  \u{b7}  the script picks this block by name"
                                };
                                ui.label(egui::RichText::new(format!("Block {label}{role}")).color(theme::ACCENT).size(11.5));
                            }
                            None if unlabelled > 1 => {
                                ui.label(egui::RichText::new(format!("Variant {} of {unlabelled} (played in turn when you talk again)", labels[..vi].iter().filter(|l| l.is_none()).count() + 1)).color(theme::ACCENT).size(11.5));
                            }
                            None => {}
                        }
                        for (li, line) in variant.as_array().cloned().unwrap_or_default().iter().enumerate() {
                            if let Some(m) = line["m"].as_u64() {
                                // a step with no text: the game opens a service menu here
                                match crate::ui::panels::service_talk::marker_name(m) {
                                    Some((what, bank)) => {
                                        ui.label(egui::RichText::new(format!("\u{2192} opens {what}")).color(theme::INFO).strong());
                                        if m == 8 {
                                            crate::ui::panels::service_talk::church_section(app, ui, (region, id), mode2d);
                                        } else {
                                            ui.label(theme::faint_label(format!("Its lines are the shared bank ui/common_3d|2d/{bank} (Dialogues section).")));
                                        }
                                    }
                                    None => {
                                        ui.label(theme::faint_label(format!("\u{2192} command step {m} (not decoded: quests, gifts ...)")));
                                    }
                                }
                            }
                            let (Some(e), speaker) = (line["e"].as_u64(), line["s"].as_u64()) else { continue };
                            let name = speaker.and_then(|s| app.panels.dialogues.line_text(s as usize)).unwrap_or_default();
                            let Some(mut text) = app.panels.dialogues.line_text(e as usize) else { continue };
                            let page_id = ui.make_persistent_id(("talkline_page", id, t, vi, li));
                            let mut page: usize = ui.data(|d| d.get_temp(page_id).unwrap_or(0));
                            let variant_lines: Vec<(usize, Option<usize>, u64)> = variant
                                .as_array()
                                .map(|a| a.iter().filter_map(|l| Some((l["e"].as_u64()? as usize, l["s"].as_u64().map(|s| s as usize), l["k"].as_u64().unwrap_or(0)))).collect())
                                .unwrap_or_default();
                            let asks = line["k"].as_u64() == Some(3);
                            egui::Frame::new()
                                .fill(theme::BG_INPUT)
                                .corner_radius(4.0)
                                .inner_margin(egui::Margin::symmetric(8, 6))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        if !name.is_empty() {
                                            ui.label(egui::RichText::new(readable(&name)).color(theme::ACCENT).strong().size(12.0));
                                        }
                                        let original = app.panels.dialogues.original_text(e as usize);
                                        let modified = original.as_deref().is_some_and(|o| o != text);
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            if modified {
                                                if ui.small_button("Revert").on_hover_text("Back to the text of the game file").clicked() {
                                                    if let Some(o) = original.clone() {
                                                        app.panels.dialogues.set_line_text(e as usize, o.clone());
                                                        text = o;
                                                    }
                                                }
                                                ui.label(egui::RichText::new("\u{25cf}").color(theme::ACCENT).size(10.0));
                                            }
                                            let focused = app.panels.editor.talk_focus.as_ref().is_some_and(|f| f.lines.get(f.index).map(|l| l.0) == Some(e as usize));
                                            if ui.add(egui::Button::new("Level view").small().selected(focused)).on_hover_text("Show and edit this line in the dialogue window over the level view").clicked() {
                                                let index = variant_lines.iter().position(|l| l.0 == e as usize).unwrap_or(0);
                                                app.panels.editor.talk_focus = Some(TalkFocus {
                                                    actor: (region, id),
                                                    title: match &labels[vi] {
                                                        Some(label) => format!("Conversation {t} \u{b7} {label}"),
                                                        None if variants.len() > 1 => format!("Conversation {t}, variant {}", vi + 1),
                                                        None => format!("Conversation {t}"),
                                                    },
                                                    lines: variant_lines.clone(),
                                                    index,
                                                    page: 0,
                                                });
                                                app.panels.editor.talk_overlay = true;
                                            }
                                        });
                                    });
                                    // the line as the game shows it: its talk window, fonts and furigana
                                    let width = ui.available_width();
                                    let shown = crate::ui::talk_preview::show(app, ui, mode2d, &name, &text, page, width, asks);
                                    page_nav(ui, &mut page, shown.pages);
                                    if asks {
                                        // where the two answers lead: the blocks of this conversation named after them
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(egui::RichText::new("Asks Yes / No").color(theme::INFO).strong().size(11.5));
                                            for (answer, needle) in [("Yes", "\u{306f}\u{3044}\u{306e}\u{5834}\u{5408}"), ("No", "\u{3044}\u{3044}\u{3048}\u{306e}\u{5834}\u{5408}")] {
                                                let target = labels.iter().position(|l| l.as_deref().is_some_and(|l| l.contains(needle) && (answer == "No" || !l.contains("\u{3044}\u{3044}\u{3048}"))));
                                                match target {
                                                    Some(bi) => {
                                                        let label = labels[bi].clone().unwrap_or_default();
                                                        if ui.small_button(format!("{answer} \u{2192} {label}")).on_hover_text("Open that block in the level view's dialogue window").clicked() {
                                                            let lines: Vec<(usize, Option<usize>, u64)> = variants
                                                                .get(bi)
                                                                .and_then(|v| v.as_array())
                                                                .map(|a| a.iter().filter_map(|l| Some((l["e"].as_u64()? as usize, l["s"].as_u64().map(|s| s as usize), l["k"].as_u64().unwrap_or(0)))).collect())
                                                                .unwrap_or_default();
                                                            if !lines.is_empty() {
                                                                app.panels.editor.talk_focus = Some(TalkFocus { actor: (region, id), title: format!("Conversation {t} \u{b7} {label}"), lines, index: 0, page: 0 });
                                                                app.panels.editor.talk_overlay = true;
                                                            }
                                                        }
                                                    }
                                                    None => {
                                                        ui.label(theme::faint_label(format!("{answer}: no block of its own here (the script decides)")));
                                                    }
                                                }
                                            }
                                        });
                                    }
                                    for note in &shown.notes {
                                        ui.label(egui::RichText::new(note).color(theme::WARN).size(11.0));
                                    }
                                    let before = text.clone();
                                    ui.add(
                                        egui::TextEdit::multiline(&mut text)
                                            .id_salt(("talkline", id, t, vi, li))
                                            .desired_rows(2)
                                            .desired_width(f32::INFINITY)
                                            .font(egui::TextStyle::Monospace),
                                    )
                                    .on_hover_text("The raw text with its tags: a new line is a line break ({CR} before it waits for a button), {PAGE} starts a new box, {ruby:base|reading}, {PLAYER}");
                                    if text != before {
                                        app.panels.dialogues.set_line_text(e as usize, text.clone());
                                    }
                                });
                            ui.data_mut(|d| d.insert_temp(page_id, page));
                            ui.add_space(4.0);
                        }
                    }
                });
            // the widgets above edit a copy: keep it (or drop it when it is back to the game's value)
            if cond != orig {
                app.panels.editor.talk_edits.insert(edit_key, cond);
            } else {
                app.panels.editor.talk_edits.remove(&edit_key);
            }
        }
        let ed = &app.panels.editor;
        let mine = |m: &std::collections::BTreeMap<(i32, i64, u64), [u8; 4]>| -> Vec<((i32, i64, u64), [u8; 4])> {
            m.iter().filter(|(k, _)| k.0 == region + 1).map(|(k, v)| (*k, *v)).collect()
        };
        let (now, saved) = (mine(&ed.talk_edits), mine(&ed.talk_saved));
        let pending = now.iter().filter(|(k, v)| ed.talk_saved.get(k) != Some(v)).count()
            + saved.iter().filter(|(k, _)| !ed.talk_edits.contains_key(k)).count();
        if pending > 0 {
            ui.horizontal(|ui| {
                ui.label(theme::faint_label(format!("{pending} conversation condition(s) changed")));
                if ui.button("Save conditions to mod").on_hover_text("Rewrites this region's npc_ie bank with the new story / time conditions").clicked() {
                    let rows: Vec<serde_json::Value> = app
                        .panels
                        .editor
                        .talk_edits
                        .iter()
                        .filter(|((r, _, _), _)| *r == region + 1)
                        .map(|((_, c, t), v)| serde_json::json!({"char": c, "talk": t, "group": v[0], "min": v[1], "time": v[2], "first": v[3]}))
                        .collect();
                    let file = app.dirs.root.join("build").join("npc_condition_edits.json");
                    let _ = std::fs::create_dir_all(app.dirs.root.join("build"));
                    let _ = std::fs::write(&file, serde_json::to_vec(&rows).unwrap_or_default());
                    let out = std::process::Command::new("python")
                        .arg(app.dirs.root.join("tools").join("npc_talk.py"))
                        .arg("set-cond")
                        .arg("--region")
                        .arg((region + 1).to_string())
                        .arg("--json")
                        .arg(&file)
                        .current_dir(&app.dirs.root)
                        .output();
                    if matches!(&out, Ok(o) if o.status.success()) {
                        let ed = &mut app.panels.editor;
                        ed.talk_saved.retain(|k, _| k.0 != region + 1);
                        for (k, v) in now.iter() {
                            ed.talk_saved.insert(*k, *v);
                        }
                    }
                    app.status = match out {
                        Ok(o) if o.status.success() => "Conversation conditions written to the mod (param/region pack)".to_string(),
                        Ok(o) => format!("conditions not saved: {}", String::from_utf8_lossy(&o.stderr).trim()),
                        Err(e) => format!("could not run python: {e}"),
                    };
                }
            });
        }
        talk_window(app, ui.ctx());
        let dirty = app.panels.dialogues.dirty_count();
        ui.horizontal(|ui| {
            if ui.add_enabled(dirty > 0, egui::Button::new(format!("Save dialogue to mod ({dirty})"))).clicked() {
                let mut panel = std::mem::take(&mut app.panels.dialogues);
                panel.save_now(app);
                app.panels.dialogues = panel;
            }
            if ui.button("Open in Dialogue editor").on_hover_text("Preview with the game's font and box size").clicked() {
                app.go(crate::app::Section::Dialogues);
            }
        });
        if let Some((msg, bad)) = app.panels.dialogues.status_line() {
            ui.label(egui::RichText::new(msg).size(11.0).color(if bad { theme::ERR } else { theme::TEXT_FAINT }));
        }
        if let Some((svc_label, bank3d, bank2d)) = service {
            ui.separator();
            service_dialogue_section(app, ui, region, id, svc_label, bank3d, bank2d, false);
        }
    });
}

/// A typed value of a record that the editor can show and (when `editable`) write back: `ty` is u8 / u16 / u32.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Prop {
    pub name: String,
    pub offset: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub value: i64,
    #[serde(default)]
    pub editable: bool,
    #[serde(default)]
    pub hint: String,
}

impl Prop {
    fn max(&self) -> i64 {
        match self.ty.as_str() {
            "u8" => 0xFF,
            "u16" => 0xFFFF,
            _ => 0xFFFF_FFFF,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SceneObject {
    pub id: String,
    pub kind: String,
    pub position: [f32; 3],
    pub scale: [f32; 3],
    #[serde(default)]
    pub rotation: [f32; 3],
    pub record_offset: String,
    /// what a gimmick is (Treasure chest, Sparkly spot), when the exporter knows
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub field_offsets: FieldOffsets,
    /// record size in bytes (68 placement, 120 transform); needed to place a duplicate
    #[serde(default)]
    pub shape: u32,
    /// removed from the level when the project is exported
    #[serde(default)]
    pub deleted: bool,
    /// a new record: the retail record (offset) it is a copy of
    #[serde(default)]
    pub new_from: Option<String>,
    /// typed record fields beyond the transform (actors: which entity it is, ...)
    #[serde(default)]
    pub props: Vec<Prop>,
    /// level work id (party layouts and their props; an actor's is the top byte of its key 60)
    #[serde(default)]
    pub work: Option<i64>,
    /// party layout slot (level3d +0x1F8): the party member's player id
    #[serde(default)]
    pub party_member: Option<i64>,
    /// party layout prop (level3d +0x200): 4 horse, 2 forge
    #[serde(default)]
    pub camp_prop: Option<i64>,
    /// a record that belongs with this one (an exit's +0x188 trigger volume); an import brings it along
    #[serde(default)]
    pub companion: Option<String>,
}

/// Party layouts are alternatives (a camp picks one at random, script/camp): only the first one is drawn.
fn hidden_layout(scene: &Scene, obj: &SceneObject) -> bool {
    if obj.party_member.is_none() && obj.camp_prop.is_none() {
        return false;
    }
    let first = scene.objects.iter().filter(|o| o.party_member.is_some()).filter_map(|o| o.work).min();
    first.is_some_and(|w| obj.work != Some(w))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Scene {
    pub id: String,
    pub source: String,
    #[serde(default)]
    pub background_bch: Option<String>,
    #[serde(default)]
    pub objects: Vec<SceneObject>,
}

/// A level that is open but not in front: its edits, undo history and camera stay alive.
struct Parked {
    scene: Scene,
    original: Vec<SceneObject>,
    selected_object: Option<usize>,
    camera: Camera,
    mesh: Option<Arc<Mesh>>,
    undo: Vec<Vec<SceneObject>>,
    redo: Vec<Vec<SceneObject>>,
    dirty: bool,
    status: String,
}

struct Loaded {
    scene: Scene,
    mesh: Option<Mesh>,
}

pub struct EditorPanel {
    /// the 2D-mode view of the level (ui/panels/editor2d.rs)
    pub view2d: crate::ui::panels::editor2d::View2D,
    maps: Vec<String>,
    selected_map: Option<String>,
    scene: Option<Scene>,
    original: Vec<SceneObject>,
    selected_object: Option<usize>,
    pub camera: Camera,
    mesh: Option<Arc<Mesh>>,
    mesh_id: u64,
    loading: bool,
    status: String,
    rx: Receiver<Result<Loaded, String>>,
    dirty: bool,
    undo: Vec<Vec<SceneObject>>,
    redo: Vec<Vec<SceneObject>>,
    pub show_objects: bool,
    /// collision overlay (View > Collision)
    pub show_collision: bool,
    /// also draw the monster walls (`_yhit.rcb`, what roaming symbols collide with)
    pub show_monster_walls: bool,
    collision: Arc<Vec<crate::data::collision::Shape>>,
    collision_for: String,
    pub collision_sel: Option<usize>,
    /// how far each collision shape has been moved (same order as `collision`), written by Save to mod
    collision_moves: Vec<[f32; 3]>,
    /// shapes removed from the level (Save to mod drops them from the collision file)
    collision_dropped: Vec<bool>,
    /// new collision boxes (min, max) added in the editor; Save to mod appends them to the collision file
    collision_boxes: Vec<([f32; 3], [f32; 3])>,
    /// level slot the current level is cloned into (Level > Clone into slot)
    clone_target: String,
    /// edited conversation conditions: (region, character, conversation) -> [group, minimum, time mask, first-time byte]
    talk_edits: std::collections::BTreeMap<(i32, i64, u64), [u8; 4]>,
    /// the conditions last written to the mod (build/npc_conditions), to tell saved from pending edits
    talk_saved: std::collections::BTreeMap<(i32, i64, u64), [u8; 4]>,
    /// regions whose saved conditions were read back into talk_edits
    talk_loaded: std::collections::HashSet<i32>,
    /// characters whose dialogue structure is being rewritten (ui/panels/talk_edit.rs): (region, character id)
    pub(crate) talk_custom: std::collections::HashMap<(i32, i64), crate::ui::panels::talk_edit::Custom>,
    pub(crate) talk_custom_loaded: std::collections::HashSet<i32>,
    /// the event whose Yes / No steps are being edited
    pub(crate) event_edit: Option<crate::ui::panels::talk_edit::EventEdit>,
    /// the game's talk window (layout + fonts) for the dialogue previews
    pub talk_preview: crate::ui::talk_preview::TalkPreview,
    /// the line shown in the level view's dialogue window
    pub(crate) talk_focus: Option<TalkFocus>,
    /// show the dialogue window over the level view while an NPC is selected
    pub(crate) talk_overlay: bool,
    /// which mode's talk window the level-view dialogue window shows, when not the view's own
    talk_mode: Option<bool>,
    /// start of a Shift+drag box select in the viewport
    marquee: Option<egui::Pos2>,
    history_open: bool,
    /// nodes selected besides `selected_object` (Shift+click in the viewport); group move / delete act on all of them
    multi: Vec<usize>,
    multi_offset: [f32; 3],
    /// undo steps for collision edits (moves, deletes, added boxes); a drag counts as one step
    collision_undo: Vec<CollisionState>,
    collision_undo_open: bool,
    clone_open: bool,
    /// Level > New level window: a level with its own map id (tools/table_extend.py editor map)
    new_level_open: bool,
    new_level_title: String,
    pub show_bounds: bool,
    pub show_grid: bool,
    pub show_scene_dock: bool,
    /// Scene dock on the right, Inspector on the left
    pub swap_docks: bool,
    /// show the Scene / Inspector dock as a free window instead of a side panel
    pub float_scene: bool,
    pub float_inspector: bool,
    pub show_inspector_dock: bool,
    pub show_axes: bool,
    pub wireframe: bool,
    pub flat: bool,
    pub snap: bool,
    pub snap_step: f32,
    pub tool: Tool,
    pub show_labels: bool,
    tree_filter: String,
    /// show only the actors of this layer key (top byte of `key 60`)
    layer_filter: Option<u32>,
    collapsed: std::collections::HashSet<String>,
    tree_scroll: bool,
    pending_focus: bool,
    gizmo: Option<GizmoDrag>,
    /// node whose inspector fields are currently being edited (one undo step per burst)
    edit_group: Option<usize>,
    /// Export/Save-to-mod workflow state (project JSON -> level3d.bxon -> PACK).
    tools: crate::ui::asset_jobs::AssetTools,
    /// other open levels, by id
    parked: std::collections::HashMap<String, Parked>,
    /// real models drawn at actors (View > Models)
    pub show_models: bool,
    models: std::collections::HashMap<String, ModelState>,
    model_tx: std::sync::mpsc::Sender<(String, Result<Mesh, String>)>,
    model_rx: Receiver<(String, Result<Mesh, String>)>,
    /// walkability check and level actions (level_tools.rs)
    pub(crate) level_tools: level_tools::LevelTools,
    /// bottom-screen map picture (level_map.rs)
    pub(crate) level_map: level_map::LevelMap,
    /// events, conditions, battle stage and music (level_events.rs)
    pub(crate) level_events: level_events::LevelEvents,
    /// the Level card of the inspector and its Save to mod sequence (level_card.rs)
    pub(crate) level_card: level_card::LevelCard,
    pub character_import: super::character_import::CharacterImportDialog,
}

impl Default for EditorPanel {
    fn default() -> Self {
        let model_channel = channel();
        Self {
            view2d: Default::default(),
            maps: Vec::new(),
            selected_map: None,
            scene: None,
            original: Vec::new(),
            selected_object: None,
            camera: Camera::default(),
            mesh: None,
            mesh_id: 0,
            loading: false,
            status: "Choose a map to begin.".into(),
            rx: channel().1,
            dirty: false,
            undo: Vec::new(),
            redo: Vec::new(),
            show_objects: true,
            show_collision: true,
            show_monster_walls: true,
            collision: Arc::new(Vec::new()),
            collision_for: String::new(),
            collision_sel: None,
            collision_moves: Vec::new(),
            collision_dropped: Vec::new(),
            collision_boxes: Vec::new(),
            clone_target: String::new(),
            talk_edits: std::collections::BTreeMap::new(),
            talk_saved: std::collections::BTreeMap::new(),
            talk_loaded: std::collections::HashSet::new(),
            talk_custom: Default::default(),
            talk_custom_loaded: Default::default(),
            event_edit: None,
            talk_preview: Default::default(),
            talk_focus: None,
            talk_overlay: true,
            talk_mode: None,
            marquee: None,
            history_open: false,
            multi: Vec::new(),
            multi_offset: [0.0; 3],
            collision_undo: Vec::new(),
            collision_undo_open: false,
            clone_open: false,
            new_level_open: false,
            new_level_title: String::new(),
            show_bounds: true,
            show_grid: true,
            show_scene_dock: true,
            swap_docks: false,
            float_scene: false,
            float_inspector: false,
            show_inspector_dock: true,
            show_axes: true,
            wireframe: false,
            flat: false,
            snap: true,
            snap_step: 0.25,
            tool: Tool::Move,
            show_labels: false,
            tree_filter: String::new(),
            layer_filter: None,
            collapsed: Default::default(),
            tree_scroll: false,
            pending_focus: false,
            gizmo: None,
            edit_group: None,
            tools: Default::default(),
            parked: Default::default(),
            show_models: true,
            models: Default::default(),
            model_tx: model_channel.0,
            model_rx: model_channel.1,
            level_tools: Default::default(),
            level_map: Default::default(),
            level_events: Default::default(),
            level_card: Default::default(),
            character_import: Default::default(),
        }
    }
}

impl EditorPanel {
    /// The object selected in the level, for the Playtest panel's "start next to it": (level, position, readable label).
    pub fn test_target(&self) -> Option<(String, [f32; 3], String)> {
        let map = self.selected_map.clone()?;
        let o = self.scene.as_ref()?.objects.get(self.selected_object?)?;
        let label = if o.label.is_empty() { o.kind.replace('_', " ") } else { o.label.clone() };
        Some((map, o.position, label))
    }

    pub fn map_count(&self) -> usize {
        self.maps.len()
    }

    pub fn reset(&mut self) {
        self.tree_filter.clear();
        self.layer_filter = None;
    }

    pub fn ensure_maps(&mut self, root: &Path) {
        load_entities(root);
        self.scan_maps(root);
    }

    /// Decoded levels; scanned lazily the first time the editor or project dock needs them.
    pub fn maps(&self) -> &[String] {
        &self.maps
    }

    /// Opens `map` the next time the editor is drawn.
    pub fn request(&mut self, map: &str) {
        if self.selected_map.as_deref() == Some(map) && self.scene.is_some() {
            return;
        }
        self.park_current();
        self.selected_map = Some(map.to_string());
        self.scene = None;
        self.loading = false;
    }

    /// Moves the level in front into the background, keeping its edits.
    fn park_current(&mut self) {
        let (Some(map), Some(scene)) = (self.selected_map.clone(), self.scene.take()) else { return };
        self.parked.insert(
            map,
            Parked {
                scene,
                original: std::mem::take(&mut self.original),
                selected_object: self.selected_object.take(),
                camera: self.camera,
                mesh: self.mesh.take(),
                undo: std::mem::take(&mut self.undo),
                redo: std::mem::take(&mut self.redo),
                dirty: std::mem::replace(&mut self.dirty, false),
                status: std::mem::take(&mut self.status),
            },
        );
        self.gizmo = None;
        self.edit_group = None;
    }

    /// Brings a parked level back; false when it was never opened.
    fn restore(&mut self, map: &str) -> bool {
        let Some(p) = self.parked.remove(map) else { return false };
        self.selected_map = Some(map.to_string());
        self.scene = Some(p.scene);
        self.original = p.original;
        self.selected_object = p.selected_object;
        self.camera = p.camera;
        self.mesh = p.mesh;
        self.mesh_id = self.mesh_id.wrapping_add(1);
        self.undo = p.undo;
        self.redo = p.redo;
        self.dirty = p.dirty;
        self.status = p.status;
        self.loading = false;
        true
    }

    /// Levels with edits that are not on disk yet (the one in front and the parked ones).
    pub fn unsaved_levels(&self) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        if let Some(scene) = &self.scene {
            let n = self.changed_objects().len();
            if self.dirty || n > 0 {
                out.push((scene.id.clone(), n));
            }
        }
        for (id, p) in &self.parked {
            let n = changed_between(&p.scene.objects, &p.original).len();
            if p.dirty || n > 0 {
                out.push((id.clone(), n));
            }
        }
        out.sort();
        out
    }

    /// Writes the project file of every level that has unsaved edits.
    pub fn save_all_levels(&mut self, root: &Path) -> usize {
        let mut saved = 0;
        if self.dirty {
            self.save_project(root);
            saved += 1;
        }
        for p in self.parked.values_mut().filter(|p| p.dirty) {
            match write_project(root, &p.scene, &p.original, &[], &[], &[], &[], None) {
                Ok(_) => {
                    p.dirty = false;
                    saved += 1;
                }
                Err(e) => self.status = e,
            }
        }
        saved
    }

    pub fn revert_all(&mut self) {
        if self.scene.is_some() {
            self.begin_change();
            let original = self.original.clone();
            if let Some(s) = self.scene.as_mut() {
                s.objects = original;
            }
        }
    }

    pub fn set_tool_by_name(&mut self, name: &str) {
        self.tool = match name {
            "select" => Tool::Select,
            "rotate" => Tool::Rotate,
            "scale" => Tool::Scale,
            _ => Tool::Move,
        };
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_action(&mut self) {
        if self.view2d.on {
            self.view2d.undo();
            return;
        }
        if let Some(prev) = self.undo.pop() {
            if let Some(cur) = self.scene.as_mut() {
                self.redo.push(cur.objects.clone());
                cur.objects = prev;
                self.dirty = true;
            }
        }
    }

    /// Jump back to the state *before* undo step `k` (0 = the oldest); the later states move to the redo stack.
    pub fn jump_to_step(&mut self, k: usize) {
        if k >= self.undo.len() {
            return;
        }
        let Some(cur) = self.scene.as_mut() else { return };
        let later: Vec<Vec<SceneObject>> = self.undo.drain(k + 1..).collect();
        let target = self.undo.pop().unwrap_or_default();
        self.redo.push(cur.objects.clone());
        for state in later.into_iter().rev() {
            self.redo.push(state);
        }
        cur.objects = target;
        self.dirty = true;
    }

    /// Short description of what step `k` changed: nodes that differ between the state before it and the state after it.
    fn step_summary(&self, k: usize) -> String {
        let before = &self.undo[k];
        let after: &Vec<SceneObject> = if k + 1 < self.undo.len() { &self.undo[k + 1] } else { match self.scene.as_ref() { Some(s) => &s.objects, None => return String::new() } };
        let mut names = Vec::new();
        for (i, (a, b)) in before.iter().zip(after.iter()).enumerate() {
            if a.position != b.position || a.scale != b.scale || a.rotation != b.rotation || a.deleted != b.deleted || a.props != b.props {
                names.push(object_label(i, b));
            }
        }
        if after.len() > before.len() {
            names.push(format!("{} added", after.len() - before.len()));
        }
        match names.len() {
            0 => "no node change".into(),
            1 => names[0].clone(),
            n => format!("{} and {} more", names[0], n - 1),
        }
    }

    pub fn redo_action(&mut self) {
        if self.view2d.on {
            self.view2d.redo();
            return;
        }
        if let Some(next) = self.redo.pop() {
            if let Some(cur) = self.scene.as_mut() {
                self.undo.push(cur.objects.clone());
                cur.objects = next;
                self.dirty = true;
            }
        }
    }

    /// Ctrl+S: write the project file for the open level.
    pub fn save_current(&mut self, root: &Path) {
        self.save_project(root);
    }

    fn scan_maps(&mut self, root: &Path) {
        if !self.maps.is_empty() {
            return;
        }
        load_labels(root);
        super::level_kind::ensure_loaded(root);
        let dir = root.join("game_assets/maps");
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.join("scene.json").is_file() {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        self.maps.push(name.to_string());
                    }
                }
            }
        }
        self.maps.sort();
        if self.maps.is_empty() {
            self.status = "No decoded maps. Run: python tools/map_tool.py export --all".into();
        }
    }

    fn select(&mut self, root: &Path, pool: &crate::utils::Pool, map: &str) {
        if self.scene.is_some() && self.selected_map.as_deref() != Some(map) {
            self.park_current();
        }
        if self.restore(map) {
            return;
        }
        self.selected_map = Some(map.to_string());
        self.scene = None;
        self.mesh = None;
        self.selected_object = None;
        self.gizmo = None;
        self.edit_group = None;
        self.undo.clear();
        self.redo.clear();
        self.dirty = false;
        self.loading = true;
        self.status = format!("Loading {map}\u{2026}");
        let scene_path = root.join("game_assets/maps").join(map).join("scene.json");
        let root = root.to_path_buf();
        let map_name = map.to_string();
        let (tx, rx) = channel();
        self.rx = rx;
        pool.submit(move || {
            let result = (|| -> Result<Loaded, String> {
                let text = std::fs::read_to_string(&scene_path)
                    .map_err(|e| format!("read {}: {e}", scene_path.display()))?;
                let scene: Scene = serde_json::from_str(&text)
                    .map_err(|e| format!("parse {}: {e}", scene_path.display()))?;
                let mut mesh = scene
                    .background_bch
                    .as_deref()
                    .and_then(|bch| background_obj(&root, &map_name, bch))
                    .and_then(|path| crate::render::mesh::load_obj(&path).ok());
                if mesh.is_none() {
                    // b/c/d variants are overlays of the same room and usually have no background of their own:
                    // show the sibling's room, the way collision::load already does for the wall shapes
                    mesh = sibling_background(&root, &map_name).and_then(|path| crate::render::mesh::load_obj(&path).ok());
                }
                Ok(Loaded { scene, mesh })
            })();
            let _ = tx.send(result);
        });
    }

    fn poll(&mut self) {
        let Ok(result) = self.rx.try_recv() else { return };
        self.loading = false;
        match result {
            Ok(loaded) => {
                let count = loaded.scene.objects.len();
                self.status = match &loaded.mesh {
                    Some(mesh) => format!(
                        "{} objects  \u{b7}  {} tris  \u{b7}  {}",
                        human_count(count),
                        human_count(mesh.triangle_count),
                        human_size(mesh.vertices.len() as u64 * 4 + mesh.indices.len() as u64 * 4)
                    ),
                    None => format!(
                        "{} objects  \u{b7}  no converted background mesh (run convert_assets.py --models)",
                        human_count(count)
                    ),
                };
                if let Some(mesh) = &loaded.mesh {
                    self.camera.frame(&mesh.bounds);
                    self.mesh = Some(Arc::new(mesh.clone()));
                    self.mesh_id = self.mesh_id.wrapping_add(1);
                } else if let Some(bounds) = object_bounds(&loaded.scene.objects) {
                    // no background mesh: frame the markers and show an empty floor
                    self.camera.frame(&bounds);
                    self.mesh = Some(Arc::new(placeholder_mesh(&loaded.scene.id, bounds)));
                    self.mesh_id = self.mesh_id.wrapping_add(1);
                }
                // index or object id (e.g. g_0x88C)
                if let Ok(v) = std::env::var("DQXI_EDITOR_SELECT") {
                    self.selected_object = match v.parse::<usize>() {
                        Ok(i) => Some(i).filter(|i| *i < loaded.scene.objects.len()),
                        Err(_) => loaded.scene.objects.iter().position(|o| o.id == v),
                    };
                }
                self.original = loaded.scene.objects.clone();
                if std::env::var("DQXI_EDITOR_FOCUS").is_ok() {
                    let scene = loaded.scene.clone();
                    self.focus_selection(&scene);
                   
                }
                self.scene = Some(loaded.scene);
            }
            Err(e) => {
                self.status = e;
            }
        }
    }

    fn edits(&self) -> Vec<(String, f32)> {
        match &self.scene {
            Some(scene) => edits_between(&scene.objects, &self.original),
            None => Vec::new(),
        }
    }

    fn save_project(&mut self, root: &Path) {
        let Some(scene) = &self.scene else { return };
        let level2d = self.view2d.project_section(&scene.id);
        match write_project(root, scene, &self.original, &self.collision, &self.collision_moves, &self.collision_dropped, &self.collision_boxes, level2d) {
            Ok(path) => {
                self.dirty = false;
                self.status = format!("Saved project {path}");
            }
            Err(e) => self.status = e,
        }
    }

    fn export_patch(&mut self, root: &Path) {
        let Some(scene) = &self.scene else { return };
        if let Err(e) = validate_objects(&scene.objects) {
            self.status = e;
            return;
        }
        let source = root.join(&scene.source);
        let mut bytes = match std::fs::read(&source) {
            Ok(b) => b,
            Err(e) => {
                self.status = format!("Cannot read {}: {e}", source.display());
                return;
            }
        };
        let edits = self.edits();
        if let Err(e) = apply_float_edits(&mut bytes, &edits) {
            self.status = e;
            return;
        }
        let out = root
            .join("game_assets/maps")
            .join(&scene.id)
            .join("level3d.patched.bxon");
        match std::fs::write(&out, &bytes) {
            Ok(()) => {
                self.dirty = false;
                self.status = format!(
                    "Exported {} float edits to {} (same size: {})",
                    edits.len(),
                    out.display(),
                    bytes.len() == std::fs::metadata(&source).map(|m| m.len() as usize).unwrap_or(0)
                );
            }
            Err(e) => self.status = format!("Export failed: {e}"),
        }
    }
    /// Writes the project and stages `mod/romfs/level3d/<map>.pack` in one go.
    fn save_to_mod(&mut self, root: &Path) {
        let Some(scene) = &self.scene else { return };
        let map = scene.id.clone();
        self.save_project(root);
        if self.status.starts_with("Save failed") {
            return;
        }
        let project = root.join("editor_projects").join(format!("{map}.json"));
        if !project.is_file() {
            self.status = "project file was not written".into();
            return;
        }
        self.tools.import_path = project.to_string_lossy().into_owned();
        // level name, map picture, music, battle place and events go first, then the level file (level_card.rs)
        level_card::flush(self, root, Some(map));
    }
}

fn object_bounds(objects: &[SceneObject]) -> Option<crate::render::mesh::Bounds> {
    let mut it = objects.iter().filter(|o| o.position.iter().all(|v| v.is_finite() && v.abs() < 1e6));
    let first = it.next()?;
    let mut min = Vec3::new(first.position[0], first.position[1], first.position[2]);
    let mut max = min;
    for o in it {
        min = Vec3::new(min.x.min(o.position[0]), min.y.min(o.position[1]), min.z.min(o.position[2]));
        max = Vec3::new(max.x.max(o.position[0]), max.y.max(o.position[1]), max.z.max(o.position[2]));
    }
    // never frame a single point from inside it
    let pad = Vec3::new(2.0, 2.0, 2.0);
    Some(crate::render::mesh::Bounds { min: min.sub(pad), max: max.add(pad) })
}

/// A zero-area triangle that makes the viewport draw its grid and axes for levels
/// that have no converted background mesh.
fn placeholder_mesh(name: &str, bounds: crate::render::mesh::Bounds) -> Mesh {
    use crate::render::mesh::STRIDE;
    let c = bounds.center();
    let mut vertices = vec![0.0f32; 3 * STRIDE];
    for v in 0..3 {
        vertices[v * STRIDE] = c.x;
        vertices[v * STRIDE + 1] = bounds.min.y;
        vertices[v * STRIDE + 2] = c.z;
        vertices[v * STRIDE + 4] = 1.0;
        vertices[v * STRIDE + 10] = 1.0;
        vertices[v * STRIDE + 11] = 1.0;
        vertices[v * STRIDE + 12] = 1.0;
        vertices[v * STRIDE + 13] = 1.0;
    }
    Mesh {
        name: name.to_string(),
        material: String::new(),
        color: [0.5, 0.5, 0.5],
        vertices,
        indices: vec![0, 1, 2],
        groups: Vec::new(),
        vertex_count: 3,
        triangle_count: 0,
        parts: 1,
        bounds,
        raw_bounds: bounds,
        non_finite: 0,
        outliers: 0,
    }
}

fn original_by_id(original: &[SceneObject]) -> std::collections::HashMap<&str, &SceneObject> {
    original.iter().map(|o| (o.id.as_str(), o)).collect()
}

/// Nodes that differ from the retail file: moved, added or deleted.
fn changed_between(objects: &[SceneObject], original: &[SceneObject]) -> Vec<usize> {
    let by_id = original_by_id(original);
    objects
        .iter()
        .enumerate()
        .filter(|(_, o)| match by_id.get(o.id.as_str()) {
            None => !o.deleted,
            Some(orig) => {
                o.deleted != orig.deleted
                    || o.position != orig.position
                    || o.scale != orig.scale
                    || o.rotation != orig.rotation
                    || o.props.iter().zip(orig.props.iter()).any(|(a, b)| a.value != b.value)
            }
        })
        .map(|(i, _)| i)
        .collect()
}

fn edits_between(objects: &[SceneObject], original: &[SceneObject]) -> Vec<(String, f32)> {
    let by_id = original_by_id(original);
    let mut out = Vec::new();
    for obj in objects.iter().filter(|o| !o.deleted && o.new_from.is_none()) {
        let Some(orig) = by_id.get(obj.id.as_str()) else { continue };
        for i in 0..3 {
            if (obj.position[i] - orig.position[i]).abs() > 1e-6 {
                if let Some(off) = obj.field_offsets.position.get(i) {
                    out.push((off.clone(), obj.position[i]));
                }
                if let Some(off) = obj.field_offsets.position_shadow.get(i) {
                    if !off.is_empty() {
                        out.push((off.clone(), obj.position[i]));
                    }
                }
            }
            if (obj.scale[i] - orig.scale[i]).abs() > 1e-6 {
                if let Some(off) = obj.field_offsets.scale.get(i) {
                    out.push((off.clone(), obj.scale[i]));
                }
            }
            if (obj.rotation[i] - orig.rotation[i]).abs() > 1e-6 {
                if let Some(off) = obj.field_offsets.rotation.get(i) {
                    out.push((off.clone(), obj.rotation[i]));
                }
            }
        }
    }
    out
}

/// A spawn point's walk path / fixed spawn position prop ("walk 2 z", "spawn at x"): (point index or None, axis).
fn walk_axis(name: &str) -> Option<(Option<usize>, usize)> {
    let axis = match name.rsplit(' ').next()? {
        "x" => 0,
        "y" => 1,
        "z" => 2,
        _ => return None,
    };
    if name.starts_with("spawn at ") {
        return Some((None, axis));
    }
    let n: usize = name.strip_prefix("walk ")?.split(' ').next()?.parse().ok()?;
    Some((Some(n.checked_sub(1)?), axis))
}

/// Walk path points of a monster spawn point (tools/map_tool.py "walk N x/y/z"), in order.
pub fn walk_points(obj: &SceneObject) -> Vec<[f32; 3]> {
    let mut pts: Vec<[f32; 3]> = Vec::new();
    for p in &obj.props {
        if let Some((Some(i), a)) = walk_axis(&p.name) {
            if pts.len() <= i {
                pts.resize(i + 1, [0.0; 3]);
            }
            pts[i][a] = f32::from_bits(p.value as u32);
        }
    }
    pts
}

/// Fixed spawn position of a monster spawn point ("spawn at x/y/z"), if it has one.
pub fn spawn_at(obj: &SceneObject) -> Option<[f32; 3]> {
    let mut out = [0.0; 3];
    let mut n = 0;
    for p in &obj.props {
        if let Some((None, a)) = walk_axis(&p.name) {
            out[a] = f32::from_bits(p.value as u32);
            n += 1;
        }
    }
    (n == 3).then_some(out)
}

/// Props the Walk path section shows instead of the generic list.
fn is_walk_prop(p: &Prop) -> bool {
    walk_axis(&p.name).is_some() || p.name == "walk mode" || p.name.starts_with("anchor ")
}

const ANCHOR: [&str; 3] = ["anchor x", "anchor y", "anchor z"];

/// Move walk paths and fixed spawn positions along with their spawn point: shift by position - anchor, then anchor =
/// position. The anchor props are never written, so a moved point saves its shifted path (and undo restores both).
pub fn sync_walk_anchors(objects: &mut [SceneObject]) -> bool {
    let mut moved = false;
    for obj in objects.iter_mut().filter(|o| o.kind == "monster_spawn") {
        let mut anchor = [0.0f32; 3];
        let mut n = 0;
        for p in &obj.props {
            if let Some(a) = ANCHOR.iter().position(|k| *k == p.name) {
                anchor[a] = f32::from_bits(p.value as u32);
                n += 1;
            }
        }
        if n != 3 {
            continue;
        }
        let d = [obj.position[0] - anchor[0], obj.position[1] - anchor[1], obj.position[2] - anchor[2]];
        if d.iter().all(|v| v.abs() < 1e-5) {
            continue;
        }
        moved = true;
        let pos = obj.position;
        for p in obj.props.iter_mut() {
            if let Some((_, a)) = walk_axis(&p.name) {
                p.value = (f32::from_bits(p.value as u32) + d[a]).to_bits() as i64;
            } else if let Some(a) = ANCHOR.iter().position(|k| *k == p.name) {
                p.value = pos[a].to_bits() as i64;
            }
        }
    }
    moved
}

/// Edited typed properties of retail records: (offset, type, value).
fn prop_edits_between(objects: &[SceneObject], original: &[SceneObject]) -> Vec<(String, String, i64)> {
    let by_id = original_by_id(original);
    let mut out = Vec::new();
    for obj in objects.iter().filter(|o| !o.deleted && o.new_from.is_none()) {
        let Some(orig) = by_id.get(obj.id.as_str()) else { continue };
        for (p, q) in obj.props.iter().zip(orig.props.iter()) {
            if p.editable && p.value != q.value {
                out.push((p.offset.clone(), p.ty.clone(), p.value));
            }
        }
    }
    out
}

/// One kind of object the Add menu offers: a record of another level (`game_assets/maps/donors.json`).
#[derive(Clone, Debug, Deserialize)]
pub struct Donor {
    pub title: String,
    pub level: String,
    pub object: SceneObject,
}

static DONORS: std::sync::OnceLock<Vec<Donor>> = std::sync::OnceLock::new();

fn donors(root: &Path) -> &'static [Donor] {
    DONORS.get_or_init(|| {
        std::fs::read_to_string(root.join("game_assets/maps/donors.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| serde_json::from_value::<Vec<Donor>>(v["donors"].clone()).ok())
            .unwrap_or_default()
    })
}

/// Structural changes for `tools/level_records.py`: duplicates first, then deletes.
fn ops_between(objects: &[SceneObject], original: &[SceneObject]) -> Vec<serde_json::Value> {
    let by_id = original_by_id(original);
    let mut ops = Vec::new();
    for o in objects.iter().filter(|o| !o.deleted) {
        // a record brought in from another level: "import:<level>:<offset there>:<a record of the target container>"
        if let Some(rest) = o.new_from.as_deref().and_then(|s| s.strip_prefix("import:")) {
            let mut parts = rest.split(':');
            let (level, offset, anchor) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            ops.push(serde_json::json!({
                "op": "import",
                "donor": level,
                "offset": offset,
                "anchor": if anchor.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(anchor.to_string()) },
                "with": o.companion.iter().collect::<Vec<_>>(),
                "shape": o.shape,
                "set": {
                    "position": o.position,
                    "scale": o.scale,
                    "rotation": o.rotation,
                    "props": o.props.iter().filter(|p| p.editable).map(|p| (p.name.clone(), p.value)).collect::<std::collections::BTreeMap<_, _>>(),
                },
            }));
            continue;
        }
        if let Some(src) = &o.new_from {
            ops.push(serde_json::json!({
                "op": "duplicate",
                "offset": src,
                "shape": o.shape,
                "set": {
                    "position": o.position,
                    "scale": o.scale,
                    "rotation": o.rotation,
                    "props": o.props.iter().filter(|p| p.editable).map(|p| (p.name.clone(), p.value)).collect::<std::collections::BTreeMap<_, _>>(),
                },
            }));
        }
    }
    for o in objects.iter().filter(|o| o.deleted && by_id.contains_key(o.id.as_str())) {
        ops.push(serde_json::json!({"op": "delete", "offset": o.record_offset}));
    }
    ops
}

/// Writes `editor_projects/<level>.json` (objects plus the byte edits they imply).
/// `level2d`: the 2D view's section (Some(Null) = no 2D changes); None keeps whatever the file already has.
#[allow(clippy::too_many_arguments)]
fn write_project(
    root: &Path,
    scene: &Scene,
    original: &[SceneObject],
    shapes: &[crate::data::collision::Shape],
    collision: &[[f32; 3]],
    dropped: &[bool],
    boxes: &[([f32; 3], [f32; 3])],
    level2d: Option<serde_json::Value>,
) -> Result<String, String> {
    validate_objects(&scene.objects)?;
    let level2d = level2d.unwrap_or_else(|| {
        std::fs::read_to_string(root.join("editor_projects").join(format!("{}.json", scene.id)))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .map(|v| v["level2d"].clone())
            .unwrap_or(serde_json::Value::Null)
    });
    let mut edits: Vec<serde_json::Value> = edits_between(&scene.objects, original)
        .into_iter()
        .map(|(offset, value)| serde_json::json!({"offset": offset, "value": value}))
        .collect();
    edits.extend(
        prop_edits_between(&scene.objects, original)
            .into_iter()
            .map(|(offset, ty, value)| {
                if ty == "f32" {
                    // float props carry their bits in `value`; the project file takes the float
                    serde_json::json!({"offset": offset, "type": ty, "value": f32::from_bits(value as u32) as f64})
                } else {
                    serde_json::json!({"offset": offset, "type": ty, "value": value})
                }
            }),
    );
    let project = serde_json::json!({
        "format": "DQXI_LEVEL_EDIT",
        "map": scene.id,
        "source": scene.source,
        "objects": scene.objects,
        "edits": edits,
        "ops": ops_between(&scene.objects, original),
        "collision": collision
            .iter()
            .enumerate()
            .filter(|(i, d)| d.iter().any(|v| v.abs() > 1e-6) || dropped.get(*i).copied().unwrap_or(false))
            // "file": chit (hero) or yhit (monsters); "shape": the index inside that file
            .map(|(i, d)| {
                let (file, index) = shapes.get(i).map(|s| (s.layer.file(), s.index)).unwrap_or(("chit", i));
                serde_json::json!({"file": file, "shape": index, "delta": d, "drop": dropped.get(i).copied().unwrap_or(false)})
            })
            .collect::<Vec<_>>(),
        // a solid box stops the hero (chit) and the monster symbols (yhit)
        "collision_boxes": boxes.iter().map(|(lo, hi)| serde_json::json!({"lo": lo, "hi": hi, "files": ["chit", "yhit"]})).collect::<Vec<_>>(),
        "level2d": level2d,
    });
    let dir = root.join("editor_projects");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("{}.json", scene.id));
    serde_json::to_string_pretty(&project)
        .map_err(|e| e.to_string())
        .and_then(|text| std::fs::write(&path, text).map_err(|e| e.to_string()))
        .map_err(|e| format!("Save failed: {e}"))?;
    Ok(path.display().to_string())
}

pub fn validate_objects(objects: &[SceneObject]) -> Result<(), String> {
    for obj in objects {
        if obj.position.iter().chain(obj.scale.iter()).chain(obj.rotation.iter()).any(|v| !v.is_finite()) {
            return Err(format!("{} has a non-finite transform", obj.id));
        }
        if obj.scale.iter().any(|v| v.abs() > 1e7) || obj.position.iter().any(|v| v.abs() > 1e7) {
            return Err(format!("{} has an implausible transform", obj.id));
        }
    }
    Ok(())
}

pub fn apply_float_edits(bytes: &mut [u8], edits: &[(String, f32)]) -> Result<usize, String> {
    for (off, value) in edits {
        let parsed = u32::from_str_radix(off.trim_start_matches("0x"), 16)
            .map_err(|_| format!("invalid offset {off}"))? as usize;
        if parsed + 4 > bytes.len() {
            return Err(format!("offset 0x{parsed:X} outside {} byte buffer", bytes.len()));
        }
        bytes[parsed..parsed + 4].copy_from_slice(&value.to_le_bytes());
    }
    Ok(edits.len())
}

/// Background mesh of the variant this level shares its room with (`level_labels.json` geometry, else the first of
/// the a/b/c/d siblings that has one).
fn sibling_background(root: &Path, map: &str) -> Option<PathBuf> {
    let base = map.get(..map.len().checked_sub(1)?)?;
    let mut names: Vec<String> = level_label(map).and_then(|l| l.geometry.clone()).into_iter().collect();
    names.extend("abcd".chars().map(|c| format!("{base}{c}")));
    for name in names.into_iter().filter(|n| n != map) {
        let text = std::fs::read_to_string(root.join("game_assets/maps").join(&name).join("scene.json")).ok();
        let bch = text
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v.get("background_bch").and_then(|b| b.as_str()).map(str::to_owned));
        if let Some(path) = bch.and_then(|bch| background_obj(root, &name, &bch)) {
            return Some(path);
        }
    }
    None
}

fn background_obj(root: &Path, map: &str, bch: &str) -> Option<PathBuf> {
    let rel = Path::new(bch).strip_prefix("game_data").ok()?;
    let mut dir = root.join("game_assets/models").join(rel);
    dir.set_extension("");
    let stem = Path::new(bch).file_stem()?.to_string_lossy();
    let direct = dir.join(format!("{stem}.obj"));
    if direct.is_file() {
        return Some(direct);
    }
    // Asset conversion may have used a curated directory name; search the map folder.
    for candidate in [
        dir.join(format!("Map_{map}.obj")),
        dir.join(format!("Map_{map}_cs.obj")),
    ] {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Godot-style editor UI: scene tree | viewport with tool gizmos | inspector
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Select,
    Move,
    Rotate,
    Scale,
}

impl Tool {
    fn label(self) -> &'static str {
        match self {
            Tool::Select => "Select",
            Tool::Move => "Move",
            Tool::Rotate => "Rotate",
            Tool::Scale => "Scale",
        }
    }
    fn key(self) -> &'static str {
        match self {
            Tool::Select => "Q",
            Tool::Move => "W",
            Tool::Rotate => "E",
            Tool::Scale => "R",
        }
    }
    fn hint(self) -> &'static str {
        match self {
            Tool::Select => "Click a marker to select it",
            Tool::Move => "Drag an arrow to move along that axis",
            Tool::Rotate => "Drag a ring to rotate around that axis",
            Tool::Scale => "Drag a handle to scale along that axis, or the centre cube to scale evenly",
        }
    }
}

/// A gizmo drag in progress: which handle, the value it started from and where.
#[derive(Clone, Copy)]
pub struct GizmoDrag {
    object: usize,
    tool: Tool,
    /// 0..3 = X/Y/Z, 3 = uniform (scale centre cube)
    axis: usize,
    start: [f32; 3],
    pointer: egui::Pos2,
}

const AXIS_COLORS: [egui::Color32; 3] = [
    egui::Color32::from_rgb(0xe8, 0x5a, 0x4f),
    egui::Color32::from_rgb(0x6b, 0xcb, 0x77),
    egui::Color32::from_rgb(0x4d, 0x8f, 0xf0),
];
const AXES: [Vec3; 3] = [Vec3 { x: 1.0, y: 0.0, z: 0.0 }, Vec3 { x: 0.0, y: 1.0, z: 0.0 }, Vec3 { x: 0.0, y: 0.0, z: 1.0 }];

fn kind_title(kind: &str) -> &'static str {
    match kind {
        "actor" => "Actors",
        "trigger" => "Arrival points",
        "exit" => "Exits",
        "gimmick" => "Gimmicks",
        "symbol" => "Symbols",
        "monster_zone" => "Monster zones",
        "monster_spawn" => "Monster spawn points",
        "encounter_area" => "Encounter areas",
        "placement" => "Placements",
        "transform" => "Transforms",
        _ => "Other",
    }
}

fn variant_suffix(v: u8) -> String {
    if v < 26 {
        ((b'a' + v) as char).to_string()
    } else {
        let hi = (b'a' + (v / 26).saturating_sub(1).min(25)) as char;
        let lo = (b'a' + (v % 26)) as char;
        format!("{hi}{lo}")
    }
}

fn gimmick_model_key(obj: &SceneObject) -> Option<String> {
    if obj.kind != "gimmick" {
        return None;
    }
    let obj_type = obj.props.iter().find(|p| p.name == "object type").map(|p| p.value);
    let variant = obj
        .props
        .iter()
        .find(|p| p.name == "variant" || p.name == "interaction kind")
        .map(|p| p.value)
        .unwrap_or(0)
        .clamp(0, 255) as u8;
    match obj_type {
        Some(715) => Some("g3001a".into()), // Treasure chest
        Some(716) => Some(format!("g3002{}", variant_suffix(variant.min(47)))), // Door (a..av)
        Some(717) => Some(format!("g3003{}", variant_suffix(variant.min(61)))), // Double door (a..bj)
        Some(718) => Some(format!("g3004{}", variant_suffix(variant.min(21)))), // Gate (a..v)
        Some(719) => Some(format!("g3005{}", variant_suffix(variant.min(1)))),  // Barrel (a..b)
        Some(720) => Some(format!("g3006{}", variant_suffix(variant.min(6)))),  // Pot (a..g)
        Some(721) => Some("g3007a".into()), // Wardrobe / Dresser
        Some(722) => Some("g3008a".into()), // Drawer
        Some(726) => Some("g3012a".into()), // Slot machine
        _ if obj.label == "Tockle spot" => Some("ani00001aa_h".into()),
        _ => None,
    }
}

fn object_label(i: usize, obj: &SceneObject) -> String {
    let name = match obj.kind.as_str() {
        "actor" => "Actor",
        "trigger" => "Arrival point",
        "exit" => "Exit",
        "gimmick" => match obj.props.iter().find(|p| p.name == "object type").map(|p| p.value) {
            Some(715) => "Treasure chest",
            Some(716) => "Door",
            Some(717) => "Double door",
            Some(718) => "Gate",
            Some(719) => "Barrel",
            Some(720) => "Pot",
            Some(721) => "Dresser / Wardrobe",
            Some(722) => "Drawer",
            Some(726) => "Slot machine",
            _ if !obj.label.is_empty() => obj.label.as_str(),
            _ => "Gimmick",
        },
        "symbol" => "Symbol",
        "monster_zone" => "Monster zone",
        "monster_spawn" => "Monster spawn",
        "encounter_area" => "Encounter area",
        "placement" => "Placement",
        "transform" => "Transform",
        other => other,
    };
    let tag = if obj.deleted {
        "  (deleted)"
    } else if obj.new_from.is_some() {
        "  (new)"
    } else {
        ""
    };
    let text = match obj.kind.as_str() {
        "actor" if obj.party_member.is_some() => format!("{} (party layout, work {})", obj.label, obj.work.unwrap_or(0)),
        "gimmick" if obj.camp_prop.is_some() => format!("{} (party layout, work {})", obj.label, obj.work.unwrap_or(0)),
        "actor" => {
            let id = obj.props.iter().find(|p| p.name == "entity id").map(|p| p.value as u32);
            let label = CUR_LEVEL.with(|c| level_label(&c.borrow()));
            let named = id.and_then(|id| label.and_then(|l| l.actor_names.get(&id).cloned()));
            // NPC table rows only know a model file name (cha01504a): not a name anyone reads
            let who = named.or_else(|| {
                monster_of(obj).filter(|m| !m.name.is_empty() && m.name != m.model).map(|m| m.name.clone())
            });
            let view = match obj.props.iter().find(|p| p.name == "entity class").map(|p| (p.value >> 8) & 0xFF) {
                Some(1) => "  (3D only)",
                Some(2) => "  (2D mode only)",
                _ => "",
            };
            // no name in the game: numbered like the other nodes
            format!("{}{view}", who.unwrap_or_else(|| format!("Unnamed actor {i:03}")))
        }
        "trigger" => match obj.props.iter().find(|p| p.name == "trigger id") {
            Some(p) => format!("{name} (entry {})", p.value & 0xFF),
            None => name.to_string(),
        },
        "exit" => match exit_dest(obj) {
            Some(d) => {
                let here = CUR_LEVEL.with(|c| c.borrow().chars().take(4).collect::<String>());
                format!("{name} \u{2192} {}", super::level_kind::readable_level(&d, d.starts_with(&here)))
            }
            None => name.to_string(),
        },
        "gimmick" => match gimmick_contents(obj) {
            Some(d) => format!("{name}  \u{b7}  {d}"),
            None => name.to_string(),
        },
        "monster_zone" | "monster_spawn" | "encounter_area" => match super::encounters_ui::node_summary(&obj.props) {
            Some(d) => format!("{name}  \u{b7}  {d}"),
            None => name.to_string(),
        },
        _ => name.to_string(),
    };
    format!("{text}{tag}")
}

pub fn show(app: &mut ViewerApp, ui: &mut egui::Ui) {
    level_tools::poll_job(app, ui.ctx());
    level_map::poll(app, ui.ctx());
    level_events::poll(app, ui.ctx());
    level_card::poll(app, ui.ctx());
    {
        let root = app.dirs.root.clone();
        let pool = &app.pool;
        let panel = &mut app.panels.editor;
        panel.scan_maps(&root);
        if panel.selected_map.is_none() {
            if let Ok(map) = std::env::var("DQXI_EDITOR_MAP") {
                if panel.maps.iter().any(|m| m == &map) {
                    panel.select(&root, pool, &map);
                }
            }
        }
        panel.poll();
    }
    if let Some(map) = app.panels.editor.selected_map.clone() {
        if app.panels.editor.scene.is_none() && !app.panels.editor.loading {
            let root = app.dirs.root.clone();
            app.panels.editor.select(&root, &app.pool, &map);
        }
    }
    if app.panels.editor.loading {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }
    let Some(scene) = app.panels.editor.scene.clone() else {
        start_page(app, ui);
        return;
    };
    // the region decides what an actor id means; recomputed every frame so switching levels is safe
    CUR_REGION.store(
        super::level_kind::region_override(&scene.id)
            .or_else(|| LEVEL_REGIONS.get().and_then(|m| m.get(&scene.id)).copied())
            .unwrap_or(-1),
        std::sync::atomic::Ordering::Relaxed,
    );
    CUR_LEVEL.with(|c| {
        if *c.borrow() != scene.id {
            *c.borrow_mut() = scene.id.clone();
        }
    });
    if app.panels.editor.collision_for != scene.id {
        let shapes = crate::data::collision::load(&app.dirs.root, &scene.id).unwrap_or_default();
        let panel = &mut app.panels.editor;
        panel.collision_moves = vec![[0.0; 3]; shapes.len()];
        panel.collision_dropped = vec![false; shapes.len()];
        panel.collision_boxes.clear();
        panel.collision_undo.clear();
        panel.collision = Arc::new(shapes);
        panel.collision_for = scene.id.clone();
        panel.collision_sel = None;
    }
    let root = app.dirs.root.clone();
    // F2 toggles 3D <-> 2D mode whenever the level has 2D data (or we are already in 2D)
    if !ui.ctx().egui_wants_keyboard_input() && ui.input(|i| !i.modifiers.command && !i.modifiers.alt && i.key_pressed(egui::Key::F2)) {
        let has_2d = crate::ui::panels::editor2d::View2D::has_data(&root, &scene.id);
        if has_2d || app.panels.editor.view2d.on {
            app.panels.editor.view2d.on = !app.panels.editor.view2d.on;
        }
    }
    if app.panels.editor.view2d.on {
        app.panels.editor.view2d.ensure(ui.ctx(), &root, &scene.id);
        // the 2D view handles its own keys; its edits mark the level dirty so Save / Save to mod pick them up
        if app.panels.editor.view2d.take_edited() {
            app.panels.editor.dirty = true;
        }
    } else {
        editor_shortcuts(app, ui.ctx(), &scene);
    }

    let swapped = app.panels.editor.swap_docks;
    let dock_frame = || egui::Frame::new().fill(theme::BG_PANEL).inner_margin(egui::Margin::same(8));
    if app.panels.editor.show_scene_dock && app.panels.editor.float_scene {
        let mut open = true;
        egui::Window::new("Scene").open(&mut open).default_pos([270.0, 150.0]).default_size([260.0, 520.0]).resizable(true).show(ui.ctx(), |ui| scene_dock(app, ui, &scene));
        if !open {
            app.panels.editor.float_scene = false;
        }
    } else if app.panels.editor.show_scene_dock {
        let panel = if swapped { egui::Panel::right("editor_scene_r") } else { egui::Panel::left("editor_scene") };
        panel.resizable(true).default_size(250.0).min_size(180.0).frame(dock_frame()).show(ui, |ui| scene_dock(app, ui, &scene));
    }
    if app.panels.editor.show_inspector_dock && app.panels.editor.float_inspector {
        let mut open = true;
        egui::Window::new("Inspector").open(&mut open).default_pos([ui.ctx().content_rect().right() - 360.0, 150.0]).default_size([340.0, 560.0]).resizable(true).show(ui.ctx(), |ui| inspector_dock(app, ui, &scene, &root));
        if !open {
            app.panels.editor.float_inspector = false;
        }
    } else if app.panels.editor.show_inspector_dock {
        let panel = if swapped { egui::Panel::left("editor_inspector_l") } else { egui::Panel::right("editor_inspector") };
        panel.resizable(true).default_size(340.0).min_size(250.0).frame(dock_frame()).show(ui, |ui| inspector_dock(app, ui, &scene, &root));
    }
    level_events::window(app, ui.ctx(), &scene);
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::same(0)))
        .show(ui, |ui| {
            toolbar(app, ui, &scene, &root);
            if app.panels.editor.view2d.on {
                let region = CUR_REGION.load(std::sync::atomic::Ordering::Relaxed);
                crate::ui::panels::editor2d::show(app, ui, &scene.id, region);
            } else {
                editor_viewport(app, ui, &scene);
            }
        });
    app.panels.editor.character_import.poll(ui.ctx());
    if let Some(msg) = app.panels.editor.character_import.completed_msg.take() {
        app.panels.editor.status = msg;
        app.panels.editor.models.clear();
    }
    super::character_import::show_dialog(ui, &root, &mut app.panels.editor.character_import);
}

fn start_page(app: &mut ViewerApp, ui: &mut egui::Ui) {
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(theme::BG_PANEL).inner_margin(egui::Margin::same(8)))
        .show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.3);
                if app.panels.editor.loading {
                    ui.label(theme::heading(format!("Loading {}\u{2026}", app.panels.editor.selected_map.clone().unwrap_or_default())));
                    return;
                }
                ui.label(theme::heading("Level Editor"));
                ui.add_space(4.0);
                ui.label(theme::dim_label(format!("{} decoded levels", human_count(app.panels.editor.maps.len()))));
                ui.add_space(10.0);
                ui.label(theme::faint_label("Open a level from the Project dock (Levels), or press Ctrl+P and type its id."));
                ui.add_space(10.0);
                if ui.button("Quick Open\u{2026}").clicked() {
                    app.shell.palette_open = true;
                }
                ui.add_space(14.0);
                ui.label(theme::faint_label("3D: Q/W/E/R tools \u{b7} X snap \u{b7} G grid \u{b7} F focus \u{b7} F2 2D/3D \u{b7} Ctrl+Z undo \u{b7} Ctrl+S save"));
            });
        });
}

/// Godot-style editor keys: Q/W/E/R tools, X snap, G grid, F focus, Esc deselect, Delete, Ctrl+D.
fn editor_shortcuts(app: &mut ViewerApp, ctx: &egui::Context, scene: &Scene) {
    if ctx.egui_wants_keyboard_input() {
        return;
    }
    let (q, w, e, r, x, g, f, esc, del, dup) = ctx.input(|i| {
        let plain = !i.modifiers.command && !i.modifiers.alt;
        (
            plain && i.key_pressed(egui::Key::Q),
            plain && i.key_pressed(egui::Key::W),
            plain && i.key_pressed(egui::Key::E),
            plain && i.key_pressed(egui::Key::R),
            plain && i.key_pressed(egui::Key::X),
            plain && i.key_pressed(egui::Key::G),
            plain && i.key_pressed(egui::Key::F),
            i.key_pressed(egui::Key::Escape),
            i.key_pressed(egui::Key::Delete),
            i.modifiers.command && i.key_pressed(egui::Key::D),
        )
    });
    let panel = &mut app.panels.editor;
    if q {
        panel.tool = Tool::Select;
    }
    if w {
        panel.tool = Tool::Move;
    }
    if e {
        panel.tool = Tool::Rotate;
    }
    if r {
        panel.tool = Tool::Scale;
    }
    if x {
        panel.snap = !panel.snap;
    }
    if g {
        panel.show_grid = !panel.show_grid;
    }
    if esc {
        panel.selected_object = None;
    }
    if f {
        panel.focus_selection(scene);
    }
    if dup {
        if let Err(e) = panel.duplicate_selected() {
            app.status = e;
        }
    }
    if del {
        if let Err(e) = panel.delete_selected() {
            app.status = e;
        }
    }
}

/// Give an added/duplicated `monster_spawn` a low u16 key (record +0x84) no other live spawn point in the level uses,
/// preserving the high u16 (level group id / flags).
pub(super) fn assign_unique_spawn_key(objects: &[SceneObject], obj: &mut SceneObject) {
    if obj.kind != "monster_spawn" {
        return;
    }
    let used: std::collections::HashSet<u16> = objects
        .iter()
        .filter(|o| !o.deleted && o.kind == "monster_spawn")
        .filter_map(|o| o.props.iter().find(|p| p.name == "key"))
        .map(|p| (p.value as u32 & 0xFFFF) as u16)
        .collect();
    let Some(prop) = obj.props.iter_mut().find(|p| p.name == "key") else {
        return;
    };
    let full = prop.value as u32;
    let cur = (full & 0xFFFF) as u16;
    if !used.contains(&cur) {
        return;
    }
    let mut cand = 0xA12Bu16;
    let mut chosen = None;
    for _ in 0..0x1000 {
        if !used.contains(&cand) {
            chosen = Some(cand);
            break;
        }
        cand = cand.wrapping_add(0x10);
    }
    let new_low = chosen.unwrap_or_else(|| (0..=u16::MAX).find(|k| !used.contains(k)).unwrap_or(cur));
    prop.value = ((full & 0xFFFF_0000) | new_low as u32) as i64;
}

impl EditorPanel {
    fn focus_selection(&mut self, scene: &Scene) {
        if let Some(obj) = self.selected_object.and_then(|i| scene.objects.get(i)) {
            self.camera.target = Vec3::new(obj.position[0], obj.position[1], obj.position[2]);
            let radius = obj.scale.iter().fold(1.0f32, |a, b| a.max(b.abs()));
            self.camera.distance = (radius * 4.0).clamp(4.0, 60.0);
        }
    }

    /// Ctrl+D: a copy of the selected node, placed beside it.
    /// Adds an object of a kind this level may not have at all: a copy of another level's record. It goes into the
    /// layer container of the selected node (else the level's first one), next to the selected node.
    pub fn add_from_donor(&mut self, donor: &Donor) -> Result<(), String> {
        self.begin_change();
        let selected = self.selected_object;
        let scene = self.scene.as_mut().ok_or("No level open")?;
        let near = selected.and_then(|i| scene.objects.get(i)).cloned();
        // the container is found through a record of the game file: the selected one, else any actor
        let anchor = near
            .iter()
            .chain(scene.objects.iter().filter(|o| o.kind == "actor"))
            .find(|o| o.new_from.is_none() && !o.record_offset.is_empty() && o.shape != 24)
            .map(|o| o.record_offset.clone())
            .unwrap_or_default();
        let next = scene.objects.iter().filter_map(|o| o.id.strip_prefix("new_").and_then(|n| n.parse::<usize>().ok())).max().map(|n| n + 1).unwrap_or(1);
        let mut obj = donor.object.clone();
        obj.id = format!("new_{next}");
        obj.new_from = Some(format!("import:{}:{}:{anchor}", donor.level, donor.object.record_offset));
        obj.field_offsets = FieldOffsets::default();
        obj.deleted = false;
        obj.position = match &near {
            Some(n) if n.shape != 24 => [n.position[0] + 1.0, n.position[1], n.position[2]],
            _ => [0.0, 0.0, 0.0],
        };
        let mut note = String::new();
        if obj.kind == "actor" {
            // The donor's entity id means another character here (ids are per region: emulator run 2026-11-16, the
            // donor's 224 came out as a sitting Erik in the Heliodor church). Start from a character of this level.
            let local = scene
                .objects
                .iter()
                .filter(|o| o.kind == "actor" && o.new_from.is_none())
                .find_map(|o| o.props.iter().find(|p| p.name == "entity id").map(|p| p.value.clone()));
            if let (Some(v), Some(p)) = (local, obj.props.iter_mut().find(|p| p.name == "entity id")) {
                p.value = v;
                note = " It starts as a copy of a character of this level: pick who it is with \"entity id\" in the Inspector.".into();
            } else {
                note = " Its \"entity id\" comes from another region and will be some other character here: set it in the Inspector.".into();
            }
            // created in both the 3D and the 2D view
            if let Some(p) = obj.props.iter_mut().find(|p| p.name == "entity class") {
                p.value = 0x300;
            }
            // standing: a donor that sits (pose 1, the old seated-Erik donor) made every added character sit down
            if let Some(p) = obj.props.iter_mut().find(|p| p.name == "pose") {
                p.value = 0;
            }
        }
        assign_unique_spawn_key(&scene.objects, &mut obj);
        scene.objects.push(obj);
        self.selected_object = Some(scene.objects.len() - 1);
        self.tree_scroll = true;
        self.status = format!("Added a {} (a copy of {}'s record). Save to mod writes it into the level.{note}", donor.title, donor.level);
        Ok(())
    }

    pub fn duplicate_selected(&mut self) -> Result<(), String> {
        let i = self.selected_object.ok_or("Select a node first")?;
        let src = self
            .scene
            .as_ref()
            .and_then(|s| s.objects.get(i))
            .cloned()
            .ok_or("Select a node first")?;
        if src.deleted {
            return Err("That node is deleted; restore it first".into());
        }
        if src.shape == 0 && src.new_from.is_none() {
            return Err("This level's records carry no size information; re-export it with python tools/map_tool.py export".into());
        }
        self.begin_change();
        let scene = self.scene.as_mut().ok_or("No level open")?;
        let next = scene
            .objects
            .iter()
            .filter_map(|o| o.id.strip_prefix("new_").and_then(|n| n.parse::<usize>().ok()))
            .max()
            .map(|n| n + 1)
            .unwrap_or(1);
        let mut copy = src.clone();
        copy.id = format!("new_{next}");
        copy.new_from = Some(src.new_from.clone().unwrap_or_else(|| src.record_offset.clone()));
        copy.field_offsets = FieldOffsets::default();
        copy.position[0] += src.scale[0].abs().max(1.0);
        // an actor whose class mask excludes the normal 3D view would never appear: the copy is created in both views
        let mut widened = false;
        if copy.kind == "actor" {
            if let Some(p) = copy.props.iter_mut().find(|p| p.name == "entity class") {
                if (p.value >> 8) & 0xFF != 3 {
                    p.value = 0x300;
                    widened = true;
                }
            }
        }
        assign_unique_spawn_key(&scene.objects, &mut copy);
        scene.objects.insert(i + 1, copy);
        self.selected_object = Some(i + 1);
        self.tree_scroll = true;
        self.status = if widened {
            "Duplicated; the copy's class was set to 0x300 so it is created in both the 3D view and the 2D mode (its level group stays: a disabled group hides it)".into()
        } else {
            "Duplicated. The copy is added to the level when you save to the mod (appending actor records is proven in the emulator; other kinds are not yet)".into()
        };
        Ok(())
    }

    /// Delete: new copies vanish, retail records are marked and removed on export.
    pub fn delete_selected(&mut self) -> Result<(), String> {
        let i = self.selected_object.ok_or("Select a node first")?;
        let obj = self
            .scene
            .as_ref()
            .and_then(|s| s.objects.get(i))
            .cloned()
            .ok_or("Select a node first")?;
        self.begin_change();
        let scene = self.scene.as_mut().ok_or("No level open")?;
        if obj.new_from.is_some() {
            scene.objects.remove(i);
            self.selected_object = None;
            self.status = "Removed the copy".into();
        } else {
            scene.objects[i].deleted = true;
            self.status = "Deleted (actor deletes are emulator-proven, see docs/LEVEL_FORMAT.md; other kinds are not)".into();
        }
        Ok(())
    }

    /// Viewport preferences as JSON (written to `editor_prefs.json` when they change).
    pub fn prefs_json(&self) -> String {
        serde_json::json!({
            "snap": self.snap,
            "snap_step": self.snap_step,
            "show_objects": self.show_objects,
            "show_collision": self.show_collision,
            "show_monster_walls": self.show_monster_walls,
            "show_bounds": self.show_bounds,
            "show_grid": self.show_grid,
            "show_scene_dock": self.show_scene_dock,
            "swap_docks": self.swap_docks,
            "float_scene": self.float_scene,
            "float_inspector": self.float_inspector,
            "show_inspector_dock": self.show_inspector_dock,
            "show_axes": self.show_axes,
            "show_labels": self.show_labels,
        })
        .to_string()
    }

    pub fn apply_prefs(&mut self, text: &str) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else { return };
        let b = |k: &str, d: bool| v[k].as_bool().unwrap_or(d);
        self.snap = b("snap", self.snap);
        self.snap_step = v["snap_step"].as_f64().map(|x| x as f32).filter(|x| *x > 0.0).unwrap_or(self.snap_step);
        self.show_objects = b("show_objects", self.show_objects);
        self.show_collision = b("show_collision", self.show_collision);
        self.show_monster_walls = b("show_monster_walls", self.show_monster_walls);
        self.show_bounds = b("show_bounds", self.show_bounds);
        self.show_grid = b("show_grid", self.show_grid);
        self.show_scene_dock = b("show_scene_dock", true);
        self.swap_docks = b("swap_docks", false);
        self.float_scene = b("float_scene", false);
        self.float_inspector = b("float_inspector", false);
        self.show_inspector_dock = b("show_inspector_dock", true);
        self.show_axes = b("show_axes", self.show_axes);
        self.show_labels = b("show_labels", self.show_labels);
    }

    /// Every selected node: the primary one and the Shift+click extras.
    fn selection(&self) -> Vec<usize> {
        let mut all: Vec<usize> = self.selected_object.into_iter().collect();
        for i in &self.multi {
            if !all.contains(i) {
                all.push(*i);
            }
        }
        all
    }

    /// Moves every selected node by `delta` (one undo step).
    fn move_selection(&mut self, delta: [f32; 3]) {
        let ids = self.selection();
        if ids.is_empty() {
            return;
        }
        self.begin_change();
        if let Some(scene) = self.scene.as_mut() {
            for i in ids {
                if let Some(o) = scene.objects.get_mut(i) {
                    for a in 0..3 {
                        o.position[a] += delta[a];
                    }
                }
            }
        }
        self.status = format!("Moved {} node(s)", self.selection().len());
    }

    /// Deletes every selected node (copies are removed, retail records flagged), one undo step.
    fn delete_all_selected(&mut self) {
        let mut ids = self.selection();
        if ids.is_empty() {
            return;
        }
        ids.sort_unstable_by(|a, b| b.cmp(a));
        self.begin_change();
        let n = ids.len();
        if let Some(scene) = self.scene.as_mut() {
            for i in ids {
                if i >= scene.objects.len() {
                    continue;
                }
                if scene.objects[i].new_from.is_some() {
                    scene.objects.remove(i);
                } else {
                    scene.objects[i].deleted = true;
                }
            }
        }
        self.selected_object = None;
        self.multi.clear();
        self.status = format!("Deleted {n} node(s)");
    }

    /// Records an undo step before the first change of a drag or edit.
    fn begin_change(&mut self) {
        if let Some(scene) = &self.scene {
            self.undo.push(scene.objects.clone());
            self.redo.clear();
            self.dirty = true;
        }
    }

    fn changed_objects(&self) -> Vec<usize> {
        let Some(scene) = &self.scene else { return Vec::new() };
        changed_between(&scene.objects, &self.original)
    }
}

#[derive(Clone, Copy, Default)]
struct BarLayout {
    two_rows: bool,
    needed_w: f32,
    compact: bool,
    mode_key: u8,
}

fn toolbar_left(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene, root: &Path, compact: bool) {
    use crate::ui::icons::{self, Icon};
    // -- Far left: unified [ 3D | 2D ] workspace switch -----------------------
    let is_2d = app.panels.editor.view2d.on;
    let has_2d = crate::ui::panels::editor2d::View2D::has_data(root, &scene.id);
    let tip_2d = if has_2d {
        "2D mode  (F2)\n16-bit tile map, 2D actors with sprites, walk grid"
    } else {
        "No 2D data for this level (python tools/map2d.py export)"
    };
    if let Some(i) = icons::segmented(
        ui,
        &[
            ("3D", !is_2d, true, "3D mode  (F2)\n3D room geometry, actors, triggers, collision"),
            ("2D", is_2d, has_2d || is_2d, tip_2d),
        ],
    ) {
        app.panels.editor.view2d.on = i == 1;
    }
    icons::vsep(ui);

    // -- Center-left: strictly mode-specific tools ----------------------------
    if app.panels.editor.view2d.on {
        crate::ui::panels::editor2d::toolbar_center(app, ui, compact);
    } else {
        let panel = &mut app.panels.editor;
        for (tool, icon) in [
            (Tool::Select, Icon::Select),
            (Tool::Move, Icon::Move),
            (Tool::Rotate, Icon::Rotate),
            (Tool::Scale, Icon::Scale),
        ] {
            let tip = format!("{}  ({})\n{}", tool.label(), tool.key(), tool.hint());
            if icons::icon_button(ui, icon, panel.tool == tool, true, &tip).clicked() {
                panel.tool = tool;
            }
        }
        icons::vsep(ui);
        if icons::icon_button(ui, Icon::Snap, panel.snap, true, "Snap  (X)\nRound moves to the step, rotations to 15\u{b0}").clicked() {
            panel.snap = !panel.snap;
        }
        ui.add_enabled(
            panel.snap,
            egui::DragValue::new(&mut panel.snap_step)
                .range(0.01..=16.0)
                .speed(0.05)
                .max_decimals(2),
        )
        .on_hover_text("Snap step in world units");
        icons::vsep(ui);

        let mut add: Option<Donor> = None;
        icons::icon_menu_button(
            ui,
            "add_donor_menu",
            Icon::Add,
            if compact { None } else { Some("Add") },
            "Add an object: character, chest, pot, sparkly spot, door, trigger\u{2026}",
            |ui| {
                let list = donors(root);
                if list.is_empty() {
                    ui.label(theme::faint_label("Run: python tools/map_tool.py donors"));
                }
                for d in list {
                    if ui
                        .button(&d.title)
                        .on_hover_text(format!("A copy of a record of {}; works even when this level has none of the kind", d.level))
                        .clicked()
                    {
                        add = Some(d.clone());
                        ui.close();
                    }
                }
            },
        );
        if let Some(d) = add {
            if let Err(e) = panel.add_from_donor(&d) {
                panel.status = e;
            }
        }
        let has_sel = panel.selected_object.is_some();
        if icons::icon_button(ui, Icon::Duplicate, false, has_sel, "Duplicate selected  (Ctrl+D)").clicked() {
            if let Err(e) = panel.duplicate_selected() {
                panel.status = e;
            }
        }
        if icons::icon_button(ui, Icon::Delete, false, has_sel, "Delete selected  (Delete)").clicked() {
            if let Err(e) = panel.delete_selected() {
                panel.status = e;
            }
        }
        if icons::icon_button(ui, Icon::Focus, false, has_sel, "Focus camera on selection  (F)").clicked() {
            panel.focus_selection(scene);
        }
    }
}

fn toolbar_view_menu(app: &mut ViewerApp, ui: &mut egui::Ui, compact: bool) {
    use crate::ui::icons::{self, Icon};
    if app.panels.editor.view2d.on {
        crate::ui::panels::editor2d::toolbar_right(app, ui, compact);
    } else {
        let panel = &mut app.panels.editor;
        icons::icon_menu_button(
            ui,
            "view3d_menu",
            Icon::Eye,
            if compact { None } else { Some("View") },
            "3D overlays, shading & docks",
            |ui| {
                ui.label(theme::faint_label("OVERLAYS"));
                ui.checkbox(&mut panel.show_objects, "Markers");
                ui.checkbox(&mut panel.show_collision, "Collision")
                    .on_hover_text("Draw the hero's collision (3d/bg/<level>_chit.rcb: walls red, floor teal). Ticks show the side a wall blocks from; walls seen from their back side are drawn yellow");
                ui.add_enabled(panel.show_collision, egui::Checkbox::new(&mut panel.show_monster_walls, "Monster walls"))
                    .on_hover_text("Also draw the monster walls (3d/bg/<level>_yhit.rcb, purple): roaming monster symbols collide with these, not with the hero's walls");
                ui.checkbox(&mut panel.show_bounds, "Bounding boxes");
                ui.checkbox(&mut panel.show_labels, "Labels");
                ui.checkbox(&mut panel.show_models, "Models at actors")
                    .on_hover_text("Draw each monster's real model at its marker");
                ui.separator();
                ui.label(theme::faint_label("VIEWPORT"));
                ui.checkbox(&mut panel.show_grid, "Grid  (G)");
                ui.checkbox(&mut panel.show_axes, "Axes");
                ui.checkbox(&mut panel.wireframe, "Wireframe");
                ui.checkbox(&mut panel.flat, "Flat shading");
                ui.separator();
                ui.label(theme::faint_label("DOCKS"));
                ui.checkbox(&mut panel.show_scene_dock, "Scene dock");
                ui.checkbox(&mut panel.show_inspector_dock, "Inspector dock");
                ui.checkbox(&mut panel.swap_docks, "Swap dock sides");
                ui.checkbox(&mut panel.float_scene, "Float Scene");
                ui.checkbox(&mut panel.float_inspector, "Float Inspector");
                ui.separator();
                if ui.button("Reset camera").clicked() {
                    panel.camera = Camera::default();
                    if let Some(mesh) = panel.mesh.clone() {
                        panel.camera.frame(&mesh.bounds);
                    }
                    ui.close();
                }
            },
        );
    }
}

fn toolbar_overflow_menu(app: &mut ViewerApp, ui: &mut egui::Ui, root: &Path) {
    use crate::ui::icons::{self, Icon};
    icons::icon_menu_button(ui, "editor_more_menu", Icon::More, None, "Level & export actions", |ui| {
        let panel = &mut app.panels.editor;
        if ui
            .add_enabled(panel.dirty, egui::Button::new("Save project  (Ctrl+S)").frame(false))
            .on_hover_text("Write the editor project file")
            .clicked()
        {
            panel.save_project(root);
            ui.close();
        }
        if ui
            .add(egui::Button::new("Export BXON").frame(false))
            .on_hover_text("Write level3d.patched.bxon next to the source")
            .clicked()
        {
            panel.export_patch(root);
            ui.close();
        }
        ui.separator();
        if ui
            .add(egui::Button::new("New level from this one\u{2026}").frame(false))
            .on_hover_text("Make a new level with its own map number, starting as a copy of this one. No game level is replaced.")
            .clicked()
        {
            panel.new_level_open = !panel.new_level_open;
            ui.close();
        }
        if ui
            .add(egui::Button::new("Clone level into slot\u{2026}").frame(false))
            .on_hover_text("Clone this level into an unused slot (new map)")
            .clicked()
        {
            panel.clone_open = !panel.clone_open;
            ui.close();
        }
        if !panel.view2d.on {
            if ui
                .add(egui::Button::new("Edit history\u{2026}").frame(false))
                .on_hover_text("List every edit step and jump back to any of them")
                .clicked()
            {
                panel.history_open = !panel.history_open;
                ui.close();
            }
            ui.separator();
            if ui.add(egui::Button::new("Reset camera").frame(false)).clicked() {
                panel.camera = Camera::default();
                if let Some(mesh) = panel.mesh.clone() {
                    panel.camera.frame(&mesh.bounds);
                }
                ui.close();
            }
        }
    });
}

fn toolbar_save_to_mod(app: &mut ViewerApp, ui: &mut egui::Ui, root: &Path, compact: bool) {
    let dirty = app.panels.editor.dirty || app.panels.editor.view2d.change_count() > 0 || !level_card::pending(&app.panels.editor).is_empty();
    let label = if compact { "Mod" } else { "Save to mod" };
    let mod_btn = if dirty {
        theme::filled_button(label, theme::ACCENT)
    } else {
        egui::Button::new(egui::RichText::new(label).color(theme::TEXT_DIM)).fill(theme::BG_HOVER)
    };
    if ui
        .add(mod_btn)
        .on_hover_text("Save to mod: patch level3d.bxon (and level2d.bxon when 2D has changes) and stage mod/romfs for Luma LayeredFS")
        .clicked()
    {
        app.panels.editor.save_to_mod(root);
    }
}

fn toolbar_right(app: &mut ViewerApp, ui: &mut egui::Ui, root: &Path, compact: bool, rtl: bool) {
    use crate::ui::icons::{self, Icon};
    let is_2d = app.panels.editor.view2d.on;
    let dirty = app.panels.editor.dirty || app.panels.editor.view2d.change_count() > 0 || !level_card::pending(&app.panels.editor).is_empty();
    let (can_undo, can_redo) = if is_2d {
        (app.panels.editor.view2d.can_undo(), app.panels.editor.view2d.can_redo())
    } else {
        (!app.panels.editor.undo.is_empty(), !app.panels.editor.redo.is_empty())
    };
    let save_dot = dirty.then_some(theme::ACCENT);

    if rtl {
        toolbar_save_to_mod(app, ui, root, compact);
        toolbar_overflow_menu(app, ui, root);
        if icons::icon_button_dot(ui, Icon::Save, false, dirty, save_dot, "Save project  (Ctrl+S)").clicked() {
            app.panels.editor.save_project(root);
        }
        icons::vsep(ui);
        if !is_2d {
            let open = app.panels.editor.history_open;
            if icons::icon_button(ui, Icon::History, open, true, "Edit history\nList every edit step and jump back").clicked() {
                app.panels.editor.history_open = !open;
            }
        }
        if icons::icon_button(ui, Icon::Redo, false, can_redo, "Redo  (Ctrl+Y)").clicked() {
            app.panels.editor.redo_action();
        }
        if icons::icon_button(ui, Icon::Undo, false, can_undo, "Undo  (Ctrl+Z)").clicked() {
            app.panels.editor.undo_action();
        }
        icons::vsep(ui);
        toolbar_view_menu(app, ui, compact);
    } else {
        toolbar_view_menu(app, ui, compact);
        icons::vsep(ui);
        if icons::icon_button(ui, Icon::Undo, false, can_undo, "Undo  (Ctrl+Z)").clicked() {
            app.panels.editor.undo_action();
        }
        if icons::icon_button(ui, Icon::Redo, false, can_redo, "Redo  (Ctrl+Y)").clicked() {
            app.panels.editor.redo_action();
        }
        if !is_2d {
            let open = app.panels.editor.history_open;
            if icons::icon_button(ui, Icon::History, open, true, "Edit history\nList every edit step and jump back").clicked() {
                app.panels.editor.history_open = !open;
            }
        }
        icons::vsep(ui);
        if icons::icon_button_dot(ui, Icon::Save, false, dirty, save_dot, "Save project  (Ctrl+S)").clicked() {
            app.panels.editor.save_project(root);
        }
        toolbar_overflow_menu(app, ui, root);
        toolbar_save_to_mod(app, ui, root, compact);
    }
}

/// Level > New level from this one: a copy of the open level under a new name and its OWN map id
/// (`python -m tools.table_extend editor map`, docs/NEW_IDS.md). Nothing in the game is replaced.
fn new_level_window(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene, root: &Path) {
    let mut open = true;
    let current = scene.id.clone();
    let readable = super::level_kind::readable_level(&current, false);
    let next_id = MAPS.get().map(|m| m.len()).unwrap_or(1454) + crate::data::new_ids::current().maps.len();
    let mut created: Option<(String, String)> = None;
    egui::Window::new("New level")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .default_width(380.0)
        .anchor(egui::Align2::RIGHT_TOP, [-360.0, 120.0])
        .show(ui.ctx(), |ui| {
            let panel = &mut app.panels.editor;
            ui.label(egui::RichText::new(format!("Starts as a copy of {readable}")).strong()).on_hover_text(current.as_str());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Name");
                ui.add(egui::TextEdit::singleline(&mut panel.new_level_title).hint_text("e.g. Secret cellar").desired_width(260.0));
            });
            ui.label(theme::faint_label("Only used in this editor (level list, exit destinations). In the game the bottom-screen map still shows the original level's name."));
            ui.add_space(6.0);
            ui.label(egui::RichText::new("Create level will").color(theme::TEXT_DIM));
            for line in [
                format!("copy this level's layout, background model and collision into new files ({}_9xx)", &current[..current.len().min(4)]),
                format!("give it its own map number ({next_id}); no existing level is replaced"),
                "add a row for it to the game's 11 per-level tables and raise the level count in code.bin".to_string(),
                "open it here, ready to edit like any other level".to_string(),
            ] {
                ui.label(theme::dim_label(format!("\u{2022}  {line}")));
            }
            ui.add_space(4.0);
            ui.label(theme::faint_label("The copy starts from the game's version of this level; edits you made to this level stay here."));
            ui.label(theme::faint_label("To get there: select an exit in any level, Destination \u{2192} pick the new level (listed first)."));
            ui.label(theme::faint_label("Plays in Azahar (Playtest). On a 3DS install the .3ds / .cia export: a Luma folder cannot add new files yet."));
            ui.add_space(6.0);
            let name = panel.new_level_title.trim().to_string();
            let button = ui
                .add_enabled(!name.is_empty(), theme::filled_button("Create level", theme::ACCENT))
                .on_disabled_hover_text("Give the level a name first")
                .on_hover_text("Runs python -m tools.table_extend editor map: writes mod/romfs and mod/code/code.bin, lists the level in editor_projects/new_ids.json");
            if button.clicked() {
                let out = std::process::Command::new("python")
                    .args(["-m", "tools.table_extend", "editor", "map", &current, &name])
                    .current_dir(root)
                    .output();
                match out {
                    Ok(o) if o.status.success() => {
                        let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap_or_default();
                        let new_name = v.get("name").and_then(|x| x.as_str()).unwrap_or_default().to_string();
                        let id = v.get("map_id").and_then(|x| x.as_u64()).unwrap_or(0);
                        crate::data::new_ids::invalidate();
                        panel.status = format!("Created \u{201c}{name}\u{201d} (map {id}). Point an exit at it: select the exit, Destination \u{2192} {name}.");
                        panel.new_level_title.clear();
                        created = Some((new_name, name.clone()));
                    }
                    Ok(o) => {
                        let err = String::from_utf8_lossy(&o.stderr);
                        panel.status = format!("New level failed: {}", err.lines().last().unwrap_or("").trim_start_matches("error: "));
                    }
                    Err(e) => panel.status = format!("New level failed: {e}"),
                }
            }
        });
    let panel = &mut app.panels.editor;
    if let Some((new_name, _title)) = created {
        if !new_name.is_empty() {
            if !panel.maps.contains(&new_name) {
                panel.maps.push(new_name.clone());
                panel.maps.sort();
            }
            panel.request(&new_name);
        }
        open = false;
    }
    panel.new_level_open = open;
}

fn toolbar(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene, root: &Path) {
    let avail = (ui.available_width() - 16.0).max(1.0);
    let compact = avail < 760.0;
    let mode_key: u8 = if !app.panels.editor.view2d.on {
        0
    } else {
        let base = match app.panels.editor.view2d.tool {
            crate::ui::panels::editor2d::Tool2D::Objects => 1,
            crate::ui::panels::editor2d::Tool2D::Tiles => 2,
            crate::ui::panels::editor2d::Tool2D::Collision => 3,
        };
        let sel_bit = u8::from(app.panels.editor.view2d.has_tile_selection()) << 3;
        let chg_bit = u8::from(app.panels.editor.view2d.change_count() > 0) << 4;
        base | sel_bit | chg_bit
    };
    let state_id = egui::Id::unique("editor_toolbar_layout");
    let mut layout: BarLayout = ui.ctx().data_mut(|d| d.get_temp(state_id).unwrap_or_default());
    if layout.mode_key != mode_key || layout.compact != compact {
        layout.mode_key = mode_key;
        layout.compact = compact;
        layout.two_rows = false;
        layout.needed_w = 0.0;
    }
    if layout.two_rows {
        if layout.needed_w > 0.0 && avail >= layout.needed_w + 16.0 {
            layout.two_rows = false;
        }
    } else if layout.needed_w > 0.0 && avail < layout.needed_w {
        layout.two_rows = true;
    }

    let bar = egui::Frame::new()
        .fill(theme::BG_RAISED)
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if !layout.two_rows {
                ui.horizontal(|ui| {
                    let left_resp = ui.horizontal(|ui| {
                        toolbar_left(app, ui, scene, root, compact);
                    });
                    let left_w = left_resp.response.rect.width();
                    let right_resp = ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let start_x = ui.cursor().right();
                        toolbar_right(app, ui, root, compact, true);
                        (start_x - ui.cursor().right()).max(0.0)
                    });
                    let right_w = right_resp.inner;
                    layout.needed_w = left_w + right_w + 14.0;
                    if layout.needed_w > avail {
                        layout.two_rows = true;
                        ui.ctx().request_repaint();
                    }
                });
            } else {
                ui.horizontal_wrapped(|ui| {
                    toolbar_left(app, ui, scene, root, compact);
                });
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    toolbar_right(app, ui, root, compact, false);
                });
            }
        });
    ui.ctx().data_mut(|d| d.insert_temp(state_id, layout));

    // Crisp hairline separating the toolbar from the viewport canvas
    let r = bar.response.rect;
    ui.painter().line_segment(
        [egui::pos2(r.left(), r.bottom()), egui::pos2(r.right(), r.bottom())],
        egui::Stroke::new(1.0, theme::BORDER),
    );
    if app.panels.editor.history_open {
        let mut open = true;
        let mut jump: Option<usize> = None;
        egui::Window::new("History").open(&mut open).collapsible(false).default_width(320.0).anchor(egui::Align2::RIGHT_TOP, [-360.0, 120.0]).show(ui.ctx(), |ui| {
            let panel = &app.panels.editor;
            if panel.undo.is_empty() {
                ui.label(theme::faint_label("No edits yet. Every move, delete, duplicate or property change becomes a step here."));
            }
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                ui.label(egui::RichText::new("Now").color(theme::ACCENT).strong());
                for k in (0..panel.undo.len()).rev() {
                    let text = format!("{:02}  {}", k + 1, panel.step_summary(k));
                    if ui.selectable_label(false, text).on_hover_text("Go back to the state before this step").clicked() {
                        jump = Some(k);
                    }
                }
                ui.label(theme::faint_label("Original"));
            });
            if !panel.redo.is_empty() {
                ui.label(theme::faint_label(format!("{} step(s) can be redone (Ctrl+Y)", panel.redo.len())));
            }
        });
        if let Some(k) = jump {
            app.panels.editor.jump_to_step(k);
        }
        app.panels.editor.history_open = open;
    }
    if app.panels.editor.new_level_open {
        new_level_window(app, ui, scene, root);
    }
    if app.panels.editor.clone_open {
        let mut open = true;
        let current = scene.id.clone();
        egui::Window::new("Clone level into slot").open(&mut open).collapsible(false).resizable(false).anchor(egui::Align2::RIGHT_TOP, [-360.0, 120.0]).show(ui.ctx(), |ui| {
            let panel = &mut app.panels.editor;
            ui.label(theme::faint_label("Writes a copy of this level over the chosen level slot in mod/romfs (that level is replaced in the mod). Then point an exit at the slot's map id."));
            let maps = panel.maps.clone();
            // free slots first (own background, no exit leads in, no script checks it, not taken by the mod: tools/slot_info.py)
            let info = level_tools::slot_info(root);
            let mut slots: Vec<(String, u8, String)> = maps
                .iter()
                .filter(|m| **m != current && m.len() == current.len())
                .map(|m| {
                    let (rank, why) = level_tools::slot_rank(info.get(m.as_str()));
                    (m.clone(), rank, why)
                })
                .collect();
            slots.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
            let chosen_why = slots.iter().find(|s| s.0 == panel.clone_target).map(|s| (s.1, s.2.clone()));
            egui::ComboBox::from_id_salt("clone_slot")
                .selected_text(if panel.clone_target.is_empty() { "choose slot\u{2026}".to_string() } else { panel.clone_target.clone() })
                .width(320.0)
                .show_ui(ui, |ui| {
                    for (m, rank, why) in &slots {
                        let name = super::level_kind::readable_level(m, false);
                        let text = egui::RichText::new(format!("{m}  \u{b7}  {name}  \u{b7}  {why}")).color(match rank {
                            0 => theme::OK,
                            1 => theme::TEXT_DIM,
                            _ => theme::WARN,
                        });
                        if ui.selectable_label(panel.clone_target == *m, text).clicked() {
                            panel.clone_target = m.clone();
                        }
                    }
                });
            if let Some((rank, why)) = chosen_why {
                ui.label(egui::RichText::new(why).color(if rank == 0 { theme::OK } else { theme::WARN }).small());
            }
            let model_id = ui.make_persistent_id("clone_model_path");
            let mut model: String = ui.data_mut(|d| d.get_temp(model_id).unwrap_or_default());
            if let Some(built) = panel.level_tools.model_bch.take() {
                model = built;
            }
            ui.add(egui::TextEdit::singleline(&mut model).hint_text("optional: background model .bch (e.g. from Import OBJ)").desired_width(300.0));
            ui.data_mut(|d| d.insert_temp(model_id, model.clone()));
            level_tools::model_import_row(panel, ui, root);
            if ui
                .add_enabled(!panel.clone_target.is_empty(), egui::Button::new("Clone into slot"))
                .on_hover_text("Writes the level3d, level2d and background packs of this level under the slot's name into mod/romfs, and gives the slot this level's syscmn/level_map row (map type: dungeon / town ..., and region: which characters its entity ids mean), keeping the slot's name (tools/new_map.py). Point an exit's destination at the slot's map id to enter it.")
                .clicked()
            {
                let mut cmd = std::process::Command::new("python");
                cmd.args(["tools/new_map.py", &current, &panel.clone_target]).arg(root.join("mod"));
                if !model.trim().is_empty() {
                    cmd.arg("--bch").arg(model.trim());
                }
                let result = cmd.current_dir(root).output();
                panel.status = match result {
                    Ok(o) if o.status.success() => {
                        super::level_kind::reload_overrides(root);
                        // the slot is now taken: refresh the slot list's hints
                        let _ = std::process::Command::new("python").args(["-m", "tools.slot_info"]).current_dir(root).output();
                        format!(
                            "Cloned {current} into {} (mod/romfs), with {current}'s level type and region (syscmn level_map); aim an exit at that map",
                            panel.clone_target
                        )
                    }
                    Ok(o) => format!("Clone failed: {}", String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("")),
                    Err(e) => format!("Clone failed: {e}"),
                };
            }
            ui.separator();
            ui.label(egui::RichText::new("Demo").strong());
            ui.label(theme::faint_label("Builds the demo \"custom room\" into mod/romfs: the church door leads into a new room with an NPC who says a new line (tools/custom_room.py, docs/CUSTOM_ROOM.md). Overwrites those files in mod/."));
            if ui.button("Build demo room into mod/").clicked() {
                let result = std::process::Command::new("python")
                    .args(["tools/custom_room.py", "build", "--mod"])
                    .arg(root.join("mod"))
                    .env("CR_DONOR", "church")
                    .env("CR_PLAIN", "coll")
                    .env("CR_SKIP", "monster")
                    .env("PYTHONUTF8", "1")
                    .current_dir(root)
                    .output();
                app.panels.editor.status = match result {
                    Ok(o) if o.status.success() => "Demo room written to mod/romfs: export the mod and walk out of the Heliodor church".to_string(),
                    Ok(o) => format!("Demo build failed: {}", String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("")),
                    Err(e) => format!("Demo build failed: {e}"),
                };
            }
            ui.label(theme::faint_label(app.panels.editor.status.clone()));
        });
        app.panels.editor.clone_open = open;
    }
    let fresh = {
        let panel = &mut app.panels.editor;
        panel.tools.show_status(ui, root)
    };
    if fresh {
        let panel = &mut app.panels.editor;
        app.status = match panel.tools.error.clone() {
            Some(error) => format!("map save failed: {error}"),
            None => panel.tools.message.clone(),
        };
    }
}

// -- scene dock ---------------------------------------------------------------

enum TreeRow {
    Root,
    Group(&'static str, usize),
    /// actors of one level group (top byte of key 60) under the Actors group
    SubGroup(u32, usize),
    Object(usize),
}

fn scene_dock(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene) {
    let is_2d = app.panels.editor.view2d.on;
    ui.horizontal(|ui| {
        ui.label(theme::heading(if is_2d { "Scene (2D)" } else { "Scene (3D)" }));
        if app.panels.editor.dirty {
            ui.label(egui::RichText::new("\u{25cf} unsaved").color(theme::ACCENT).size(11.0));
        }
    });
    if let Some(label) = level_label(&scene.id) {
        let kind = super::level_kind::level_kind(&scene.id);
        ui.label(egui::RichText::new(super::level_kind::readable_level(&scene.id, false)).strong())
            .on_hover_text(format!("file {}\n{}\n{}", scene.id, label.summary, label.details.join("\n")));
        let mut line = Vec::new();
        if let Some(k) = kind {
            line.push(format!("{}{}", k.name, if k.monsters { ", monsters appear" } else { ", safe zone" }));
        }
        let who = label.characters_line();
        if !who.is_empty() {
            line.push(who);
        }
        ui.label(theme::faint_label(line.join("  \u{b7}  ")));
        if !is_2d && label.geometry.as_deref().is_some_and(|g| g != scene.id) {
            ui.label(theme::faint_label(format!(
                "Shows the room of {}: this level has no background of its own and the game uses that one.",
                {
                    let g = label.geometry.as_deref().unwrap_or("");
                    super::level_kind::readable_level(g, g.get(..4) == scene.id.get(..4))
                }
            )));
        }
    }
    ui.add(
        egui::TextEdit::singleline(&mut app.panels.editor.tree_filter)
            .hint_text("Filter nodes\u{2026}")
            .desired_width(f32::INFINITY),
    );
    if is_2d {
        ui.separator();
        let panel = &mut app.panels.editor;
        super::editor2d::scene_tree(&mut panel.view2d, ui, &mut panel.tree_filter, &mut panel.collapsed);
        return;
    }
    let changed = app.panels.editor.changed_objects();
    // an actor's class word (+0x5E) is a display-mode mask: the level loader keeps a record only when
    // (mask & mode) != 0 with mode 1 = normal 3D, 2 = 2D mode (Event_Sequence_DispatchCommands)
    let layer_of = |o: &SceneObject| o.props.iter().find(|p| p.name == "entity class").map(|p| ((p.value >> 8) & 0xFF) as u32);
    let mixed = scene.objects.iter().filter(|o| o.kind == "actor").filter_map(layer_of).any(|m| m != 3);
    if mixed {
        let current = app.panels.editor.layer_filter;
        egui::ComboBox::from_id_salt("layer_filter")
            .selected_text(match current {
                Some(1) => "Actors in 3D mode",
                Some(2) => "Actors in 2D mode",
                _ => "All actors",
            })
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                if ui.selectable_label(current.is_none(), "All actors").clicked() {
                    app.panels.editor.layer_filter = None;
                }
                if ui.selectable_label(current == Some(1), "Actors in 3D mode").on_hover_text("what the game creates in the normal 3D view").clicked() {
                    app.panels.editor.layer_filter = Some(1);
                }
                if ui.selectable_label(current == Some(2), "Actors in 2D mode").on_hover_text("what the game creates when the 2D mode is on").clicked() {
                    app.panels.editor.layer_filter = Some(2);
                }
            });
    } else {
        app.panels.editor.layer_filter = None;
    }
    ui.separator();

    let layer_filter = app.panels.editor.layer_filter;
    let filter = app.panels.editor.tree_filter.to_lowercase();
    let mut rows: Vec<TreeRow> = vec![TreeRow::Root];
    let mut visible_objects: Vec<usize> = Vec::new();
    for kind in ["actor", "monster_zone", "monster_spawn", "encounter_area", "symbol", "exit", "gimmick", "trigger", "placement", "transform"] {
        let members: Vec<usize> = scene
            .objects
            .iter()
            .enumerate()
            .filter(|(i, o)| {
                o.kind == kind
                    && (kind != "actor" || layer_filter.is_none() || layer_of(o).map_or(true, |m| m & layer_filter.unwrap_or(3) != 0))
                    && (filter.is_empty()
                        || object_label(*i, o).to_lowercase().contains(&filter)
                        || o.id.to_lowercase().contains(&filter))
            })
            .map(|(i, _)| i)
            .collect();
        if members.is_empty() {
            continue;
        }
        rows.push(TreeRow::Group(kind_title(kind), members.len()));
        if !app.panels.editor.collapsed.contains(kind) || !filter.is_empty() {
            let group_of = |i: usize| -> u32 {
                scene.objects[i]
                    .props
                    .iter()
                    .find(|p| p.name == "key 60")
                    .map(|p| ((p.value >> 24) & 0xFF) as u32)
                    .or(scene.objects[i].work.map(|w| w as u32))
                    .unwrap_or(0)
            };
            let mut groups: Vec<u32> = if kind == "actor" { members.iter().map(|i| group_of(*i)).collect() } else { Vec::new() };
            groups.sort_unstable();
            groups.dedup();
            if groups.len() > 1 {
                for g in groups {
                    let of_group: Vec<usize> = members.iter().copied().filter(|i| group_of(*i) == g).collect();
                    rows.push(TreeRow::SubGroup(g, of_group.len()));
                    if !app.panels.editor.collapsed.contains(&format!("actor_g{g}")) || !filter.is_empty() {
                        visible_objects.extend(of_group.iter().copied());
                        rows.extend(of_group.into_iter().map(TreeRow::Object));
                    }
                }
            } else {
                visible_objects.extend(members.iter().copied());
                rows.extend(members.into_iter().map(TreeRow::Object));
            }
        }
    }
    let selected = app.panels.editor.selected_object;
    let mut pick: Option<usize> = None;
    let mut toggle: Option<&'static str> = None;
    let mut sub_toggle: Option<String> = None;
    if let Some((i, _)) = crate::ui::list_nav(ui.ctx(), &visible_objects, selected.as_ref()) {
        pick = Some(i);
        app.panels.editor.tree_scroll = true;
    }
    let scroll_row = if std::mem::take(&mut app.panels.editor.tree_scroll) {
        rows.iter()
            .position(|r| matches!(r, TreeRow::Object(i) if Some(*i) == pick.or(selected)))
    } else {
        None
    };
    crate::ui::show_rows_scrolled(ui, "editor_scene_tree", 19.0, 2.0, rows.len(), scroll_row, |ui, range| {
        for at in range {
            let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 19.0), egui::Sense::click());
            let painter = ui.painter_at(rect);
            let mid = rect.center().y;
            match &rows[at] {
                TreeRow::Root => {
                    painter.text(
                        egui::pos2(rect.left() + 4.0, mid),
                        egui::Align2::LEFT_CENTER,
                        super::level_kind::readable_level(&scene.id, true),
                        egui::FontId::proportional(12.5),
                        theme::TEXT,
                    );
                    painter.text(
                        egui::pos2(rect.right() - 4.0, mid),
                        egui::Align2::RIGHT_CENTER,
                        format!("{} nodes", human_count(scene.objects.len())),
                        egui::FontId::proportional(10.5),
                        theme::TEXT_FAINT,
                    );
                }
                TreeRow::Group(title, count) => {
                    let kind = match *title {
                        "Actors" => "actor",
                        "Arrival points" => "trigger",
                        "Exits" => "exit",
                        "Gimmicks" => "gimmick",
                        "Symbols" => "symbol",
                        "Monster zones" => "monster_zone",
                        "Monster spawn points" => "monster_spawn",
                        "Encounter areas" => "encounter_area",
                        "Placements" => "placement",
                        _ => "transform",
                    };
                    let open = !app.panels.editor.collapsed.contains(kind) || !filter.is_empty();
                    let x = rect.left() + 10.0;
                    let pts = if open {
                        vec![egui::pos2(x, mid - 2.0), egui::pos2(x + 8.0, mid - 2.0), egui::pos2(x + 4.0, mid + 3.0)]
                    } else {
                        vec![egui::pos2(x + 1.0, mid - 4.0), egui::pos2(x + 1.0, mid + 4.0), egui::pos2(x + 6.0, mid)]
                    };
                    painter.add(egui::Shape::convex_polygon(pts, theme::TEXT_DIM, egui::Stroke::NONE));
                    painter.text(egui::pos2(x + 14.0, mid), egui::Align2::LEFT_CENTER, *title, egui::FontId::proportional(12.0), theme::TEXT_DIM);
                    painter.text(
                        egui::pos2(rect.right() - 4.0, mid),
                        egui::Align2::RIGHT_CENTER,
                        human_count(*count),
                        egui::FontId::proportional(10.5),
                        theme::TEXT_FAINT,
                    );
                    if response.clicked() {
                        toggle = Some(kind_static(kind));
                    }
                }
                TreeRow::SubGroup(g, count) => {
                    let key = format!("actor_g{g}");
                    let open = !app.panels.editor.collapsed.contains(&key) || !filter.is_empty();
                    let x = rect.left() + 22.0;
                    let pts = if open {
                        vec![egui::pos2(x, mid - 2.0), egui::pos2(x + 7.0, mid - 2.0), egui::pos2(x + 3.5, mid + 2.5)]
                    } else {
                        vec![egui::pos2(x + 1.0, mid - 3.5), egui::pos2(x + 1.0, mid + 3.5), egui::pos2(x + 5.0, mid)]
                    };
                    painter.add(egui::Shape::convex_polygon(pts, theme::TEXT_DIM, egui::Stroke::NONE));
                    painter.text(egui::pos2(x + 12.0, mid), egui::Align2::LEFT_CENTER, format!("Level group {g}"), egui::FontId::proportional(11.5), theme::TEXT_DIM);
                    painter.text(egui::pos2(rect.right() - 4.0, mid), egui::Align2::RIGHT_CENTER, human_count(*count), egui::FontId::proportional(10.5), theme::TEXT_FAINT);
                    if response.clicked() {
                        sub_toggle = Some(key);
                    }
                }
                TreeRow::Object(i) => {
                    let is_sel = selected == Some(*i) || app.panels.editor.multi.contains(i);
                    if is_sel {
                        painter.rect_filled(rect, 2.0, theme::BG_SELECT);
                    } else if response.hovered() {
                        painter.rect_filled(rect, 2.0, theme::BG_HOVER);
                    }
                    let obj = &scene.objects[*i];
                    let dot = kind_color(&obj.kind);
                    painter.circle_filled(egui::pos2(rect.left() + 24.0, mid), 3.5, dot);
                    let modified = changed.contains(i);
                    painter.text(
                        egui::pos2(rect.left() + 34.0, mid),
                        egui::Align2::LEFT_CENTER,
                        object_label(*i, obj),
                        egui::FontId::proportional(12.0),
                        if obj.deleted { theme::ERR } else if is_sel { theme::TEXT } else { theme::TEXT_DIM },
                    );
                    if modified {
                        painter.text(
                            egui::pos2(rect.right() - 6.0, mid),
                            egui::Align2::RIGHT_CENTER,
                            "\u{25cf}",
                            egui::FontId::proportional(10.0),
                            theme::ACCENT,
                        );
                    }
                    if response.clicked() {
                        pick = Some(*i);
                    }
                    if response.double_clicked() {
                        pick = Some(*i);
                        let has_pos = scene.objects.get(*i).is_some_and(|o| o.kind != "exit" || o.position != [0.0, 0.0, 0.0]);
                        if has_pos {
                            app.panels.editor.pending_focus = true;
                        }
                    }
                    if response.secondary_clicked() && app.panels.editor.selected_object != Some(*i) && !app.panels.editor.multi.contains(i) {
                        app.panels.editor.multi.clear();
                        app.panels.editor.selected_object = Some(*i);
                    }
                    response.context_menu(|ui| {
                        if ui.button("Focus   F").clicked() {
                            app.panels.editor.selected_object = Some(*i);
                            app.panels.editor.focus_selection(scene);
                            ui.close();
                        }
                        if ui.button("Duplicate   Ctrl+D").clicked() {
                            if let Err(e) = app.panels.editor.duplicate_selected() {
                                app.status = e;
                            }
                            ui.close();
                        }
                        if ui.button("Delete   Del").clicked() {
                            if app.panels.editor.multi.is_empty() {
                                if let Err(e) = app.panels.editor.delete_selected() {
                                    app.status = e;
                                }
                            } else {
                                app.panels.editor.delete_all_selected();
                            }
                            ui.close();
                        }
                        if !app.panels.editor.multi.is_empty() && ui.button("Clear selection   Esc").clicked() {
                            app.panels.editor.multi.clear();
                            ui.close();
                        }
                    });
                }
            }
        }
    });
    if let Some(key) = sub_toggle {
        let panel = &mut app.panels.editor;
        if !panel.collapsed.remove(&key) {
            panel.collapsed.insert(key);
        }
    }
    if let Some(kind) = toggle {
        let panel = &mut app.panels.editor;
        if !panel.collapsed.remove(kind) {
            panel.collapsed.insert(kind.to_string());
        }
    }
    if let Some(i) = pick {
        if ui.input(|inp| inp.modifiers.shift) && app.panels.editor.selected_object.is_some() && app.panels.editor.selected_object != Some(i) {
            // Shift+click in the tree adds / removes a node from the group selection
            let p = &mut app.panels.editor;
            if let Some(at) = p.multi.iter().position(|m| *m == i) {
                p.multi.remove(at);
            } else {
                p.multi.push(i);
            }
            return;
        }
        app.panels.editor.multi.clear();
        app.panels.editor.selected_object = Some(i);
        if std::mem::take(&mut app.panels.editor.pending_focus) {
            app.panels.editor.focus_selection(scene);
        }
    }
}

fn kind_static(kind: &str) -> &'static str {
    match kind {
        "actor" => "actor",
        "trigger" => "trigger",
        "exit" => "exit",
        "gimmick" => "gimmick",
        "symbol" => "symbol",
        "monster_zone" => "monster_zone",
        "monster_spawn" => "monster_spawn",
        "encounter_area" => "encounter_area",
        "placement" => "placement",
        _ => "transform",
    }
}

fn kind_color(kind: &str) -> egui::Color32 {
    match kind {
        "actor" => egui::Color32::from_rgb(0xf0, 0x9a, 0x4b),
        "trigger" => egui::Color32::from_rgb(0x4d, 0xd0, 0xb8),
        "exit" => egui::Color32::from_rgb(0xf2, 0xc9, 0x4c),
        "gimmick" => egui::Color32::from_rgb(0xd9, 0x8c, 0xff),
        "symbol" => egui::Color32::from_rgb(0xe5, 0x5b, 0x5b),
        "monster_zone" => egui::Color32::from_rgb(0xff, 0x6b, 0x6b),
        "monster_spawn" => egui::Color32::from_rgb(0xff, 0x45, 0x8a),
        "encounter_area" => egui::Color32::from_rgb(0xb3, 0x5f, 0x5f),
        "placement" => egui::Color32::from_rgb(0x6a, 0xb8, 0xd8),
        _ => egui::Color32::from_rgb(0xc7, 0x92, 0xea),
    }
}

// -- inspector ------------------------------------------------------------------

/// One labelled X/Y/Z row with coloured axis tags and a reset button.
fn vec3_row(ui: &mut egui::Ui, label: &str, values: &mut [f32; 3], original: [f32; 3], speed: f64, scale: f32, suffix: &str) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.add_sized([62.0, 18.0], egui::Label::new(theme::dim_label(label)));
        for (i, tag) in ["X", "Y", "Z"].iter().enumerate() {
            ui.label(egui::RichText::new(*tag).color(AXIS_COLORS[i]).strong().size(11.0));
            let mut shown = values[i] * scale;
            let response = ui.add(
                egui::DragValue::new(&mut shown)
                    .speed(speed)
                    .max_decimals(3)
                    .suffix(suffix),
            );
            if response.changed() {
                values[i] = shown / scale;
                changed = true;
            }
        }
        let differs = values.iter().zip(original.iter()).any(|(a, b)| (a - b).abs() > 1e-6);
        if ui
            .add_enabled(differs, egui::Button::new("reset").small())
            .on_hover_text("Revert to the value in the retail file")
            .clicked()
        {
            *values = original;
            changed = true;
        }
    });
    changed
}

/// The level's collision shapes: pick one to highlight it in the viewport.
/// Wraps the collision group with undo: every change pushes the state before it (a drag is one step).
fn collision_section(app: &mut ViewerApp, ui: &mut egui::Ui) {
    let snapshot = |p: &EditorPanel| -> CollisionState { (p.collision_moves.clone(), p.collision_dropped.clone(), p.collision_boxes.clone()) };
    let before = snapshot(&app.panels.editor);
    let can_undo = !app.panels.editor.collision_undo.is_empty();
    if can_undo && ui.small_button("Undo collision edit").on_hover_text("Revert the last move, delete or added box").clicked() {
        if let Some((moves, dropped, boxes)) = app.panels.editor.collision_undo.pop() {
            let p = &mut app.panels.editor;
            p.collision_moves = moves;
            p.collision_dropped = dropped;
            p.collision_boxes = boxes;
            p.dirty = true;
        }
    }
    let before = if can_undo { snapshot(&app.panels.editor) } else { before };
    collision_section_inner(app, ui);
    let after = snapshot(&app.panels.editor);
    let down = ui.input(|i| i.pointer.any_down());
    let p = &mut app.panels.editor;
    if after != before {
        if !(down && p.collision_undo_open) {
            p.collision_undo.push(before);
            if p.collision_undo.len() > 100 {
                p.collision_undo.remove(0);
            }
        }
        p.collision_undo_open = down;
    } else if !down {
        p.collision_undo_open = false;
    }
}

fn collision_section_inner(app: &mut ViewerApp, ui: &mut egui::Ui) {
    let shapes = app.panels.editor.collision.clone();
    if shapes.is_empty() && app.panels.editor.collision_boxes.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(egui::RichText::new(format!("Collision ({} shapes)", shapes.len())).strong())
        .id_salt("collision_section")
        .default_open(false)
        .show(ui, |ui| {
            ui.checkbox(&mut app.panels.editor.show_collision, "Show in viewport");
            ui.label(theme::faint_label("Hero = _chit.rcb (red walls, teal floor), Monster = _yhit.rcb (purple): roaming monster symbols only collide with the Monster shapes, so move or delete both when you change a wall. A wall blocks only from the side its ticks point to. Save to mod writes both files."));
            egui::ScrollArea::vertical().max_height(190.0).id_salt("collision_list").show(ui, |ui| {
                for (i, s) in shapes.iter().enumerate() {
                    let (min, max) = s.bounds();
                    let label = format!(
                        "{} {:02}  {}  \u{b7}  {} tris  \u{b7}  x {:.1}..{:.1}",
                        s.layer.label(),
                        s.index,
                        if s.name.is_empty() { "(unnamed)" } else { s.name.as_str() },
                        s.triangles.len(),
                        min[0],
                        max[0]
                    );
                    let label = if app.panels.editor.collision_dropped.get(i).copied().unwrap_or(false) {
                        format!("{label}  (deleted)")
                    } else {
                        label
                    };
                    let on = app.panels.editor.collision_sel == Some(i);
                    if ui.selectable_label(on, label).clicked() {
                        app.panels.editor.collision_sel = if on { None } else { Some(i) };
                    }
                }
            });
            ui.horizontal(|ui| {
                if ui.button("Add box").on_hover_text("Add a new solid box at the camera target (emulator-proven: it blocks the player); it is written to both the hero and the monster collision").clicked() {
                    let t = app.panels.editor.camera.target;
                    app.panels.editor.collision_boxes.push(([t.x - 1.0, t.y, t.z - 1.0], [t.x + 1.0, t.y + 2.0, t.z + 1.0]));
                    app.panels.editor.dirty = true;
                }
            });
            let mut remove: Option<usize> = None;
            let mut touched = false;
            for (bi, (lo, hi)) in app.panels.editor.collision_boxes.iter_mut().enumerate() {
                ui.label(egui::RichText::new(format!("New box {bi}")).color(egui::Color32::from_rgb(0x9b, 0xe5, 0x6a)));
                ui.horizontal(|ui| {
                    for (axis, name) in ["x", "y", "z"].iter().enumerate() {
                        ui.label(format!("min {name}"));
                        touched |= ui.add(egui::DragValue::new(&mut lo[axis]).speed(0.05)).changed();
                    }
                });
                ui.horizontal(|ui| {
                    for (axis, name) in ["x", "y", "z"].iter().enumerate() {
                        ui.label(format!("max {name}"));
                        touched |= ui.add(egui::DragValue::new(&mut hi[axis]).speed(0.05)).changed();
                    }
                    if ui.button("remove").clicked() {
                        remove = Some(bi);
                    }
                });
            }
            if let Some(bi) = remove {
                app.panels.editor.collision_boxes.remove(bi);
                touched = true;
            }
            if touched {
                app.panels.editor.dirty = true;
            }
            if let Some(si) = app.panels.editor.collision_sel.filter(|i| *i < shapes.len()) {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(format!("{} shape {} offset", shapes[si].layer.label(), shapes[si].index)).strong());
                let mut d = app.panels.editor.collision_moves.get(si).copied().unwrap_or([0.0; 3]);
                let before = d;
                ui.horizontal(|ui| {
                    for (axis, name) in ["X", "Y", "Z"].iter().enumerate() {
                        ui.label(*name);
                        ui.add(egui::DragValue::new(&mut d[axis]).speed(0.05).suffix(" m"));
                    }
                    if ui.button("reset").clicked() {
                        d = [0.0; 3];
                    }
                });
                let gone = app.panels.editor.collision_dropped.get(si).copied().unwrap_or(false);
                if ui
                    .button(if gone { "Restore shape" } else { "Delete shape" })
                    .on_hover_text("Remove this shape from the level's collision (emulator-proven: the player walks through it)")
                    .clicked()
                {
                    if let Some(slot) = app.panels.editor.collision_dropped.get_mut(si) {
                        *slot = !gone;
                    }
                    app.panels.editor.dirty = true;
                }
                if d != before {
                    if let Some(slot) = app.panels.editor.collision_moves.get_mut(si) {
                        *slot = d;
                    }
                    app.panels.editor.dirty = true;
                }
            }
        });
    ui.add_space(6.0);
}

fn inspector_dock(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene, root: &Path) {
    ui.label(theme::heading("Inspector"));
    ui.separator();
    egui::ScrollArea::vertical().id_salt("editor_inspector_scroll").auto_shrink([false, false]).show(ui, |ui| inspector_body(app, ui, scene, root));
}

fn inspector_body(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene, _root: &Path) {
    if app.panels.editor.view2d.on {
        // 2D view: its own object, plus the region character's dialogue (same npc_ie bank as in 3D)
        let region = CUR_REGION.load(std::sync::atomic::Ordering::Relaxed);
        if let Some(id) = crate::ui::panels::editor2d::inspector(app, ui, region) {
            let prop = |name: &str, value: i64| Prop { name: name.into(), offset: String::new(), ty: "u16".into(), value, editable: false, hint: String::new() };
            let obj = SceneObject {
                id: format!("2d_{id}"),
                kind: "actor".into(),
                position: [0.0; 3],
                scale: [1.0; 3],
                rotation: [0.0; 3],
                record_offset: String::new(),
                label: String::new(),
                field_offsets: FieldOffsets::default(),
                shape: 0,
                deleted: false,
                new_from: None,
                props: vec![prop("entity class", 0x200), prop("entity id", id)],
                work: None,
                party_member: None,
                camp_prop: None,
                companion: None,
            };
            dialogue_section(app, ui, &obj, &scene.id);
        }
        if let Some((level, picked)) = app.panels.editor.view2d.picked() {
            use super::script_links as sl;
            match picked {
                Some(o) if o.kind == "gimmick" => sl::gimmick_section(app, ui, &level, &o.record_offset, true),
                Some(o) if o.kind == "exit" => sl::exit_section(app, ui, &level, o.destination_map.unwrap_or(-1)),
                Some(o) if o.kind == "trigger" => match sl::locator_2d(app, &level, &o.record_offset) {
                    Some(loc) => sl::arrival_section(app, ui, &level, loc),
                    None => {}
                },
                Some(_) => {}
                None => sl::level_section(app, ui, &level),
            }
        }
        return;
    }
    collision_section(app, ui);
    if !app.panels.editor.multi.is_empty() {
        let n = app.panels.editor.selection().len();
        egui::CollapsingHeader::new(egui::RichText::new(format!("Selection ({n} nodes)")).strong()).default_open(true).show(ui, |ui| {
            ui.label(theme::faint_label("Shift+click adds or removes nodes. The group moves and deletes as one undo step."));
            let mut off = app.panels.editor.multi_offset;
            ui.horizontal(|ui| {
                for (axis, name) in ["X", "Y", "Z"].iter().enumerate() {
                    ui.label(*name);
                    ui.add(egui::DragValue::new(&mut off[axis]).speed(0.05).suffix(" m"));
                }
            });
            app.panels.editor.multi_offset = off;
            ui.horizontal(|ui| {
                if ui.button("Move all by").clicked() {
                    app.panels.editor.move_selection(off);
                    app.panels.editor.multi_offset = [0.0; 3];
                }
                if ui.button("Delete all").clicked() {
                    app.panels.editor.delete_all_selected();
                }
                if ui.button("Clear selection").clicked() {
                    app.panels.editor.multi.clear();
                }
            });
        });
    }
    let Some(i) = app.panels.editor.selected_object.filter(|i| *i < scene.objects.len()) else {
        level_card::card(app, ui, scene);
        ui.add_space(14.0);
        ui.label(theme::faint_label("Click a marker in the viewport or a node in the Scene tree to edit it."));
        ui.add_space(10.0);
        ui.label(egui::RichText::new("Tools").color(theme::TEXT_FAINT).small());
        level_tools::check_section(app, ui, scene);
        level_tools::collision_gen_section(app, ui, scene);
        super::script_links::level_section(app, ui, &scene.id);
        ui.add_space(8.0);
        changes_section(app, ui, scene);
        return;
    };
    let obj = app.panels.editor.scene.as_ref().and_then(|s| s.objects.get(i)).cloned().unwrap_or_else(|| scene.objects[i].clone());
    let original = app
        .panels
        .editor
        .original
        .iter()
        .find(|o| o.id == obj.id)
        .cloned()
        .unwrap_or_else(|| obj.clone());
    if obj.deleted {
        ui.horizontal(|ui| {
            ui.label(theme::heading(object_label(i, &obj)));
        });
        ui.label(egui::RichText::new("This node is deleted and will be removed from the level on export.").color(theme::ERR));
        if ui.button("Restore").clicked() {
            let panel = &mut app.panels.editor;
            panel.begin_change();
            if let Some(o) = panel.scene.as_mut().and_then(|s| s.objects.get_mut(i)) {
                o.deleted = false;
            }
        }
        ui.add_space(8.0);
        changes_section(app, ui, scene);
        return;
    }
    let heading_resp = ui.horizontal(|ui| {
        ui.label(theme::heading(object_label(i, &obj)));
        ui.label(theme::faint_label(obj.kind.clone()));
    }).response;
    if obj.kind == "monster_spawn" {
        if let Some(kp) = obj.props.iter().find(|p| p.name == "key") {
            let full = kp.value as u32;
            let low = (full & 0xFFFF) as u16;
            heading_resp.on_hover_text(format!(
                "Spawn key: 0x{low:04X} (record +0x84: 0x{full:08X}). Must be unique per spawn point in the level."
            ));
        }
    }
    match &obj.new_from {
        Some(src) if src.starts_with("import:") => ui.label(theme::faint_label(format!(
            "new node  \u{b7}  a copy of a record of level {}; Save to mod adds it to this level (emulator-proven for a treasure chest: it appears in a level that had none)",
            src.split(':').nth(1).unwrap_or("")
        ))),
        Some(src) => ui.label(theme::faint_label(format!("new node  \u{b7}  copy of the record at {src}"))),
        None => ui.label(theme::faint_label(format!("id {}  \u{b7}  record at {}", obj.id, obj.record_offset))),
    };
    ui.add_space(4.0);
    if obj.kind == "actor" {
        copies_section(app, ui);
    }

    let before = app.panels.editor.scene.as_ref().map(|s| s.objects.clone());
    let mut edited: Option<SceneObject> = None;
    let mut working = obj.clone();
    let mut changed = false;
    egui::CollapsingHeader::new(egui::RichText::new("Transform").strong())
        .default_open(true)
        .show(ui, |ui| {
            changed |= vec3_row(ui, "Position", &mut working.position, original.position, 0.05, 1.0, "");
            let enc = super::encounters_ui::is_encounter_kind(&obj.kind);
            // encounter records store no rotation, and spawn points no size: hide rows that would not be saved
            if !enc {
                changed |= vec3_row(ui, "Rotation", &mut working.rotation, original.rotation, 0.5, 180.0 / std::f32::consts::PI, "\u{b0}");
            }
            if obj.kind != "actor" && (!enc || obj.field_offsets.scale.iter().any(|s| !s.is_empty())) {
                changed |= vec3_row(ui, if enc { "Size" } else { "Scale" }, &mut working.scale, original.scale, 0.05, 1.0, "");
            }
            if obj.kind == "gimmick" && obj.field_offsets.rotation.iter().any(|s| !s.is_empty()) {
                // facing in 90 degree steps: 0 = front toward +Z (emulator-proven on chests)
                ui.horizontal(|ui| {
                    ui.add_sized([86.0, 18.0], egui::Label::new(theme::dim_label("Face")));
                    for (label, yaw) in [("+Z", 0.0f32), ("+X", 90.0), ("\u{2212}Z", 180.0), ("\u{2212}X", 270.0)] {
                        let r = yaw.to_radians();
                        let d = (working.rotation[1] - r).rem_euclid(std::f32::consts::TAU);
                        let on = d.min(std::f32::consts::TAU - d) < 0.01;
                        if ui.selectable_label(on, label).on_hover_text(format!("Front toward {label} (yaw {yaw}\u{b0})")).clicked() {
                            working.rotation[1] = r;
                            changed = true;
                        }
                    }
                    if let Some(yaw) = level_tools::open_side(&app.panels.editor, working.position) {
                        if ui.button("Face open floor").on_hover_text("Turn the front toward the side with the most reachable floor (from Check level)").clicked() {
                            working.rotation[1] = yaw;
                            changed = true;
                        }
                    }
                });
            }
        });
    // encounter nodes: the monster lists have their own section; their other fields (spawn spread floats) are listed here
    let shown = |p: &Prop| {
        !(p.name.starts_with("story ")
            || p.name.starts_with("phase ")
            || is_walk_prop(p)
            || super::encounters_ui::is_encounter_prop(p)
            || (obj.kind == "monster_spawn" && p.name == "key"))
    };
    if working.props.iter().any(|p| shown(p) && (p.editable || !super::encounters_ui::is_encounter_kind(&obj.kind))) {
        egui::CollapsingHeader::new(egui::RichText::new("Properties").strong())
            .default_open(true)
            .show(ui, |ui| {
                for (k, prop) in working.props.iter_mut().enumerate() {
                    if !shown(prop) {
                        continue; // shown by name in the Encounters section
                    }
                    let orig_value = original.props.get(k).map(|p| p.value).unwrap_or(prop.value);
                    ui.horizontal(|ui| {
                        ui.add_sized([86.0, 18.0], egui::Label::new(theme::dim_label(prop.name.clone())));
                        if prop.editable && prop.ty == "f32" {
                            // the value holds the float's bits
                            let mut f = f32::from_bits(prop.value as u32);
                            if ui.add(egui::DragValue::new(&mut f).speed(0.05).max_decimals(3)).changed() && f.is_finite() {
                                prop.value = f.to_bits() as i64;
                                changed = true;
                            }
                            if ui
                                .add_enabled(prop.value != orig_value, egui::Button::new("reset").small())
                                .on_hover_text("Back to the value in the retail file")
                                .clicked()
                            {
                                prop.value = orig_value;
                                changed = true;
                            }
                        } else if prop.editable {
                            let mut v = prop.value;
                            let max = prop.max();
                            if ui.add(egui::DragValue::new(&mut v).range(0..=max).speed(0.2)).changed() {
                                prop.value = v;
                                changed = true;
                            }
                            ui.label(theme::faint_label(format!("0x{:X}", prop.value)));
                            if ui
                                .add_enabled(prop.value != orig_value, egui::Button::new("reset").small())
                                .on_hover_text("Back to the value in the retail file")
                                .clicked()
                            {
                                prop.value = orig_value;
                                changed = true;
                            }
                        } else {
                            ui.label(theme::mono(format!("0x{:X}", prop.value)));
                            ui.label(theme::faint_label("read-only"));
                        }
                    })
                    .response
                    .on_hover_text(prop.hint.clone());
                }
            });
    }
    if obj.kind == "monster_spawn" && working.props.iter().any(|p| walk_axis(&p.name).is_some()) {
        // walk path + fixed spawn position: one compact row per point (x, z; height in the tooltip)
        egui::CollapsingHeader::new(egui::RichText::new("Walk path").strong()).default_open(true).show(ui, |ui| {
            ui.label(theme::faint_label("Symbols appear at the ring and patrol the numbered points. Moving the spawn point moves its path."));
            egui::Grid::new("walk_path_grid").num_columns(4).spacing([8.0, 3.0]).show(ui, |ui| {
                let mut rows: Vec<(Option<usize>, [usize; 3])> = Vec::new();
                for (k, p) in working.props.iter().enumerate() {
                    if let Some((i, a)) = walk_axis(&p.name) {
                        match rows.iter_mut().find(|r| r.0 == i) {
                            Some(r) => r.1[a] = k,
                            None => {
                                let mut ix = [usize::MAX; 3];
                                ix[a] = k;
                                rows.push((i, ix));
                            }
                        }
                    }
                }
                rows.sort_by_key(|r| r.0.map(|i| i + 1).unwrap_or(0));
                for (i, ix) in rows {
                    let label = match i {
                        None => "spawn at".to_string(),
                        Some(i) => format!("point {}", i + 1),
                    };
                    let hint = ix.get(0).and_then(|k| working.props.get(*k)).map(|p| p.hint.clone()).unwrap_or_default();
                    ui.label(theme::dim_label(label)).on_hover_text(hint);
                    for (a, axis) in ["x", "y", "z"].iter().enumerate() {
                        let Some(prop) = working.props.get_mut(ix[a]) else {
                            ui.label("");
                            continue;
                        };
                        let mut f = f32::from_bits(prop.value as u32);
                        let r = ui.add(egui::DragValue::new(&mut f).speed(0.05).max_decimals(2).prefix(format!("{axis} ")));
                        if r.changed() && f.is_finite() {
                            prop.value = f.to_bits() as i64;
                            changed = true;
                        }
                    }
                    ui.end_row();
                }
            });
            let orig_walk: Vec<i64> = original.props.iter().filter(|p| walk_axis(&p.name).is_some()).map(|p| p.value).collect();
            let cur_walk: Vec<i64> = working.props.iter().filter(|p| walk_axis(&p.name).is_some()).map(|p| p.value).collect();
            if orig_walk.len() == cur_walk.len()
                && orig_walk != cur_walk
                && ui.button("reset path").on_hover_text("Back to the path in the retail file (and the spawn point to its retail position)").clicked()
            {
                for (p, q) in working.props.iter_mut().zip(original.props.iter()) {
                    if is_walk_prop(p) {
                        p.value = q.value;
                    }
                }
                working.position = original.position;
                changed = true;
            }
        });
    }
    if obj.kind == "actor" {
        let mut open_model: Option<String> = None;
        let mut open_char_import: Option<(i32, usize, String)> = None;
        egui::CollapsingHeader::new(egui::RichText::new("Entity").strong()).default_open(true).show(ui, |ui| {
            let npc = monster_of(&working);
            let cur_model = npc.as_ref().map(|m| m.model.clone()).unwrap_or_default();
            match npc {
                Some(m) => {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(if m.name.is_empty() { "(unnamed)" } else { m.name.as_str() }).color(theme::TEXT).strong());
                        ui.label(theme::faint_label(format!("model {}", m.model)));
                    });
                    if !m.jp.is_empty() {
                        ui.label(theme::faint_label(m.jp.clone()));
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Show model").on_hover_text("Open this actor's model in the Models panel").clicked() {
                            open_model = Some(format!("{}_h", m.model));
                        }
                        if ui
                            .button("Import character model\u{2026}")
                            .on_hover_text("Skin a glTF/GLB onto an unused character variant and point this NPC row at it")
                            .clicked()
                        {
                            let region = CUR_REGION.load(std::sync::atomic::Ordering::Relaxed) + 1;
                            let id = working.props.iter().find(|p| p.name == "entity id").map(|p| p.value.max(0) as usize).unwrap_or(0);
                            open_char_import = Some((region, id, cur_model.clone()));
                        }
                    });
                }
                None => {
                    ui.label(theme::faint_label(
                        "No model for this id in the level's region table.",
                    ));
                    if ui
                        .button("Import character model\u{2026}")
                        .on_hover_text("Skin a glTF/GLB onto an unused character variant and point this NPC row at it")
                        .clicked()
                    {
                        let region = CUR_REGION.load(std::sync::atomic::Ordering::Relaxed) + 1;
                        let id = working.props.iter().find(|p| p.name == "entity id").map(|p| p.value.max(0) as usize).unwrap_or(0);
                        open_char_import = Some((region, id, String::new()));
                    }
                }
            }
            // searchable monster picker: sets entity class 0x300 and the row id
            let filter_id = ui.make_persistent_id("entity_pick_filter");
            let open_id = ui.make_persistent_id("entity_pick_open");
            let mut filter: String = ui.data_mut(|d| d.get_temp(filter_id).unwrap_or_default());
            let was_open: bool = ui.data_mut(|d| d.get_temp(open_id).unwrap_or(false));
            let mut is_open = false;
            egui::ComboBox::from_id_salt("entity_picker")
                .selected_text("Change character\u{2026}")
                .width(220.0)
                .height(340.0)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show_ui(ui, |ui| {
                    is_open = true;
                    let search_resp = ui.add(
                        egui::TextEdit::singleline(&mut filter)
                            .hint_text("search name or model\u{2026}")
                            .desired_width(ui.available_width()),
                    );
                    if !was_open {
                        search_resp.request_focus();
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        ui.close();
                    }
                    let needle = filter.to_lowercase();
                    let region = CUR_REGION.load(std::sync::atomic::Ordering::Relaxed);
                    let list = NPC_TABLES.get().and_then(|t| t.get(&region)).map(|v| v.as_slice()).unwrap_or(&[]);
                    // rows no level places (tools/npc_usage.py): free to become a new character
                    let usage = level_tools::npc_usage(&app.dirs.root, region);
                    let unused_id = ui.make_persistent_id("entity_pick_unused");
                    let mut unused_only: bool = ui.data_mut(|d| d.get_temp(unused_id).unwrap_or(false));
                    ui.checkbox(&mut unused_only, "Only characters no level places")
                        .on_hover_text("Rows of this region's character table that no level record uses: safe to give a new model or new dialogue. Scripts may still spawn a row; those uses are not indexed.");
                    ui.data_mut(|d| d.insert_temp(unused_id, unused_only));
                    let hits: Vec<usize> = list
                        .iter()
                        .enumerate()
                        .filter(|(i, e)| {
                            !e.model.is_empty()
                                && (!unused_only || usage.get(i).is_none_or(|v| v.is_empty()))
                                && (needle.is_empty()
                                || e.name.to_lowercase().contains(&needle)
                                || e.model.to_lowercase().contains(&needle)
                                || e.jp.contains(&needle))
                        })
                        .map(|(i, _)| i)
                        .collect();
                    egui::ScrollArea::vertical().max_height(280.0).show_rows(ui, 18.0, hits.len(), |ui, range| {
                        for r in range {
                            let id = hits[r];
                            let e = &list[id];
                            let placed = usage.get(&id).map(|v| v.len()).unwrap_or(0);
                            let label = format!(
                                "{}  ({})  #{id}  \u{b7}  {}",
                                if e.name.is_empty() { "(unnamed)" } else { e.name.as_str() },
                                e.model,
                                if placed == 0 { "unused".to_string() } else { format!("in {placed} level(s)") }
                            );
                            let hover = usage.get(&id).map(|v| v.join(", ")).unwrap_or_else(|| "No level places this character.".into());
                            if ui.selectable_label(false, label).on_hover_text(hover).clicked() {
                                for prop in working.props.iter_mut() {
                                    match prop.name.as_str() {
                                        "entity id" => prop.value = id as i64,
                                        _ => {}
                                    }
                                }
                                changed = true;
                                ui.close();
                            }
                        }
                    });
                });
            if was_open && !is_open {
                filter.clear();
            }
            ui.data_mut(|d| {
                d.insert_temp(filter_id, filter);
                d.insert_temp(open_id, is_open);
            });
            // drop zone: drag a character model from the Project dock to give this actor that model
            let note_id = ui.make_persistent_id("entity_drop_note");
            let (_, dropped) = ui.dnd_drop_zone::<String, _>(egui::Frame::group(ui.style()), |ui| {
                ui.set_min_width(ui.available_width() - 12.0);
                ui.label(theme::faint_label("Drop a character model from the Project dock here"));
            });
            if let Some(name) = dropped {
                let region = CUR_REGION.load(std::sync::atomic::Ordering::Relaxed);
                let list = NPC_TABLES.get().and_then(|t| t.get(&region)).map(|v| v.as_slice()).unwrap_or(&[]);
                let want = name.to_lowercase();
                let want = want.trim_end_matches(".bch").trim_end_matches("_h").trim_end_matches("_l");
                let note = match list.iter().position(|e| !e.model.is_empty() && e.model.to_lowercase() == want) {
                    Some(id) => {
                        for prop in working.props.iter_mut() {
                            if prop.name == "entity id" {
                                prop.value = id as i64;
                            }
                        }
                        changed = true;
                        format!("{name} is NPC row #{id} of this region")
                    }
                    None => format!("No NPC row of this region uses {name}"),
                };
                ui.data_mut(|d| d.insert_temp(note_id, note));
            }
            if let Some(note) = ui.data(|d| d.get_temp::<String>(note_id)) {
                ui.label(theme::faint_label(note));
            }
        });
        if let Some(name) = open_model {
            app.open_model(&name);
        }
        if let Some((region, id, cur_model)) = open_char_import {
            app.panels.editor.character_import.open_for(&app.dirs.root, region, id, &cur_model);
        }
        if let Some(class) = working.props.iter().find(|p| p.name == "entity class").map(|p| p.value) {
            let shown = match (class >> 8) & 0xFF {
                1 => "only in the normal 3D view",
                2 => "only in the 2D mode (it will NOT appear in 3D)",
                3 => "in both the 3D view and the 2D mode",
                _ => "never (mask 0: the game skips this record)",
            };
            ui.label(theme::faint_label(format!("Created {shown}: the high byte of the entity class is a display-mode mask (docs/CUSTOM_ROOM.md).")));
        }
        if let Some(key) = working.props.iter().find(|p| p.name == "key 60").map(|p| p.value) {
            ui.label(theme::faint_label(format!(
                "Level group {}: the area script switches groups on and off (SetLevelGroupEnable); a record of a disabled group is not shown even in the right view.",
                (key >> 24) & 0xFF
            )));
        }
        dialogue_section(app, ui, &working, &scene.id);
        level_events::actor_section(app, ui, scene, &working);
    }
    if obj.kind == "gimmick" {
        let root = app.dirs.root.clone();
        let mut loot_status: Option<String> = None;
        egui::CollapsingHeader::new(egui::RichText::new("Loot / Contents").strong()).default_open(true).show(ui, |ui| {
            let salt = format!("3d_{}_{}", scene.id, working.id);
            if let Some(prop) = working.props.iter_mut().find(|p| p.name == "drop row") {
                let res = super::loot_ui::fixed_drop_editor(ui, &root, &mut prop.value, &salt, &scene.id);
                if res.record_changed {
                    changed = true;
                }
                if let Some(msg) = res.message {
                    loot_status = Some(msg);
                }
            } else if let Some(prop) = working.props.iter_mut().find(|p| p.name == "glitter row") {
                let res = super::loot_ui::glitter_drop_editor(ui, &root, &mut prop.value, &salt);
                if res.record_changed {
                    changed = true;
                }
                if let Some(msg) = res.message {
                    loot_status = Some(msg);
                }
            } else if let Some(prop) = working.props.iter_mut().find(|p| p.name == "book item") {
                let res = super::loot_ui::book_item_editor(ui, &root, &mut prop.value, &salt);
                if res.record_changed {
                    changed = true;
                }
                if let Some(msg) = res.message {
                    loot_status = Some(msg);
                }
            } else {
                ui.label(egui::RichText::new(gimmick_contents(&working).unwrap_or_else(|| "no loot".into())).color(theme::TEXT).strong());
            }
        });
        if let Some(msg) = loot_status {
            app.panels.editor.status = msg;
        }
        super::script_links::gimmick_section(app, ui, &scene.id, &obj.record_offset, false);
    }
    if obj.kind == "exit" {
        level_events::exit_section(app, ui, scene, &working);
        let mut open_level: Option<String> = None;
        egui::CollapsingHeader::new(egui::RichText::new("Destination").strong()).default_open(true).show(ui, |ui| {
            match exit_dest(&working) {
                Some(name) => {
                    ui.label(egui::RichText::new(super::level_kind::readable_level(&name, false)).color(theme::TEXT).strong())
                        .on_hover_text(name.as_str());
                    if ui.button("Open level").on_hover_text("Open the level this exit leads to").clicked() {
                        open_level = Some(name.clone());
                    }
                }
                None => {
                    ui.label(theme::faint_label("This map id has no level in syscmn/level_map."));
                }
            }
            ui.label(theme::faint_label("Entry of the level's map-jump table (+0x68). The scripts' TrgMapJumpEvent(map, locator, ...) takes the destination from it."));
            let filter_id = ui.make_persistent_id("dest_pick_filter");
            let open_id = ui.make_persistent_id("dest_pick_open");
            let mut filter: String = ui.data_mut(|d| d.get_temp(filter_id).unwrap_or_default());
            let was_open: bool = ui.data_mut(|d| d.get_temp(open_id).unwrap_or(false));
            let mut is_open = false;
            egui::ComboBox::from_id_salt("dest_picker")
                .selected_text("Change destination\u{2026}")
                .width(220.0)
                .height(340.0)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show_ui(ui, |ui| {
                    is_open = true;
                    let search_resp = ui.add(
                        egui::TextEdit::singleline(&mut filter)
                            .hint_text("level name\u{2026}")
                            .desired_width(ui.available_width()),
                    );
                    if !was_open {
                        search_resp.request_focus();
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        ui.close();
                    }
                    let needle = filter.to_lowercase();
                    let list = all_maps();
                    let retail = MAPS.get().map(|m| m.len()).unwrap_or(0);
                    // new levels first (they are what an exit is usually pointed at), then the game's
                    let mut hits: Vec<usize> = (retail..list.len()).chain(0..retail.min(list.len())).collect();
                    hits.retain(|&i| {
                        let n = &list[i];
                        !n.is_empty()
                            && (needle.is_empty()
                                || n.to_lowercase().contains(&needle)
                                || super::level_kind::readable_level(n, false).to_lowercase().contains(&needle))
                    });
                    egui::ScrollArea::vertical().max_height(280.0).show_rows(ui, 18.0, hits.len(), |ui, range| {
                        for r in range {
                            let id = hits[r];
                            let text = if id >= retail {
                                egui::RichText::new(format!("{}  \u{b7}  new", super::level_kind::readable_level(&list[id], false))).color(theme::ACCENT)
                            } else {
                                egui::RichText::new(super::level_kind::readable_level(&list[id], false))
                            };
                            if ui.selectable_label(false, text).on_hover_text(format!("{}  (map id {id})", list[id])).clicked() {
                                for prop in working.props.iter_mut().filter(|p| p.name == "destination map") {
                                    prop.value = id as i64;
                                }
                                changed = true;
                                ui.close();
                            }
                        }
                    });
                });
            if was_open && !is_open {
                filter.clear();
            }
            ui.data_mut(|d| {
                d.insert_temp(filter_id, filter);
                d.insert_temp(open_id, is_open);
            });
        });
        if let Some(name) = open_level {
            app.panels.editor.request(&name);
        }
        let dest = working.props.iter().find(|p| p.name == "destination map").map(|p| p.value).unwrap_or(0);
        super::script_links::exit_section(app, ui, &scene.id, dest);
    }
    if matches!(obj.kind.as_str(), "monster_zone" | "monster_spawn" | "encounter_area") {
        changed |= super::encounters_ui::section(app, ui, &obj.kind, &mut working.props, &original.props);
    }
    if obj.kind == "trigger" {
        let id = working.props.iter().find(|p| p.name == "trigger id").map(|p| p.value).unwrap_or(0);
        super::script_links::arrival_section(app, ui, &scene.id, id & 0xFF);
    }
    if changed {
        edited = Some(working);
    }
    if let (Some(o), Some(before)) = (edited, before) {
        let panel = &mut app.panels.editor;
        // one undo step per burst of edits to the same node
        if panel.edit_group != Some(i) || panel.undo.is_empty() {
            panel.undo.push(before);
            panel.redo.clear();
        }
        panel.edit_group = Some(i);
        panel.dirty = true;
        if let Some(target) = panel.scene.as_mut().and_then(|s| s.objects.get_mut(i)) {
            *target = o;
        }
    } else if !ui.ctx().input(|inp| inp.pointer.any_down()) {
        app.panels.editor.edit_group = None;
    }

    egui::CollapsingHeader::new(egui::RichText::new("Record").strong()).default_open(true).show(ui, |ui| {
        crate::ui::kv_rows(
            ui,
            &[
                ("kind", obj.kind.clone()),
                ("id", obj.id.clone()),
                ("record offset", obj.record_offset.clone()),
                ("level", scene.id.clone()),
            ],
        );
    });
    egui::CollapsingHeader::new(egui::RichText::new("File fields").strong()).default_open(false).show(ui, |ui| {
        ui.label(theme::faint_label("Bytes in level3d.bxon that Save to mod rewrites for this node."));
        let fo = &obj.field_offsets;
        let join = |v: &[String; 3]| v.iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("  ");
        crate::ui::kv_rows(
            ui,
            &[
                ("position", join(&fo.position)),
                ("position (shadow)", join(&fo.position_shadow)),
                ("scale", join(&fo.scale)),
                ("rotation", join(&fo.rotation)),
            ],
        );
    });
    ui.add_space(6.0);
    changes_section(app, ui, scene);
}

/// Every node that differs from the retail file, with a one-click revert.
fn changes_section(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene) {
    let changed = app.panels.editor.changed_objects();
    egui::CollapsingHeader::new(egui::RichText::new(format!("Changes ({})", changed.len())).strong())
        .default_open(true)
        .show(ui, |ui| {
            if changed.is_empty() {
                ui.label(theme::faint_label("This level matches the retail file."));
                return;
            }
            let mut revert: Option<usize> = None;
            let mut select: Option<usize> = None;
            egui::ScrollArea::vertical().max_height(160.0).id_salt("editor_changes").show(ui, |ui| {
                for &i in &changed {
                    ui.horizontal(|ui| {
                        if ui.add(egui::Button::new(object_label(i, &scene.objects[i])).frame(false)).clicked() {
                            select = Some(i);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("revert").clicked() {
                                revert = Some(i);
                            }
                        });
                    });
                }
            });
            if ui.button("Revert all").clicked() {
                let panel = &mut app.panels.editor;
                panel.begin_change();
                let original = panel.original.clone();
                if let Some(s) = panel.scene.as_mut() {
                    s.objects = original;
                }
            }
            let panel = &mut app.panels.editor;
            if let Some(i) = select {
                panel.selected_object = Some(i);
                panel.tree_scroll = true;
            }
            if let Some(i) = revert {
                panel.begin_change();
                let id = panel.scene.as_ref().and_then(|s| s.objects.get(i)).map(|o| o.id.clone());
                let orig = id.as_ref().and_then(|id| panel.original.iter().find(|o| &o.id == id).cloned());
                if let Some(s) = panel.scene.as_mut() {
                    match orig {
                        Some(orig) => {
                            if let Some(t) = s.objects.get_mut(i) {
                                *t = orig;
                            }
                        }
                        None => {
                            s.objects.remove(i);
                        }
                    }
                }
                panel.selected_object = None;
            }
        });
}

// -- viewport --------------------------------------------------------------------

/// Column-major model matrix: facing about the vertical axis, uniform scale, translation.
fn placement_matrix(position: [f32; 3], facing: f32, scale: f32) -> [f32; 16] {
    let (sn, cs) = facing.sin_cos();
    [
        cs * scale, 0.0, -sn * scale, 0.0,
        0.0, scale, 0.0, 0.0,
        sn * scale, 0.0, cs * scale, 0.0,
        position[0], position[1], position[2], 1.0,
    ]
}

/// The real model of every monster actor, loaded in the background and drawn at its position.
fn actor_instances(app: &mut ViewerApp, ctx: &egui::Context) -> Option<Instances> {
    // finished loads
    {
        let panel = &mut app.panels.editor;
        while let Ok((key, result)) = panel.model_rx.try_recv() {
            panel.models.insert(
                key,
                match result {
                    Ok(mesh) => ModelState::Ready(Arc::new(mesh)),
                    Err(_) => ModelState::Failed,
                },
            );
        }
    }
    if !app.panels.editor.show_models {
        return Some(Instances { uploads: Vec::new(), draws: Vec::new() });
    }
    let scene = app.panels.editor.scene.clone()?;
    let mut wanted: Vec<(String, [f32; 3], f32)> = Vec::new();
    for obj in scene.objects.iter().filter(|o| !o.deleted) {
        if obj.kind == "actor" {
            if let Some(m) = monster_of(obj) {
                if !m.model.is_empty() {
                    wanted.push((format!("{}_h", m.model), obj.position, obj.rotation[1]));
                }
            }
        } else if obj.kind == "gimmick" {
            if let Some(key) = gimmick_model_key(obj) {
                wanted.push((key, obj.position, obj.rotation[1]));
            }
        }
    }
    // start loads for models not seen yet (a few at a time)
    let loading = app.panels.editor.models.values().filter(|m| matches!(m, ModelState::Loading)).count();
    let mut budget = 4usize.saturating_sub(loading);
    for (key, _, _) in &wanted {
        if budget == 0 {
            break;
        }
        if app.panels.editor.models.contains_key(key) {
            continue;
        }
        if !app.data.as_deref().is_some_and(|d| d.models.ready) {
            // the model index loads in the background; try again next frame
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            break;
        }
        let path = app.data.as_deref().and_then(|d| {
            if let Some(m) = d.models.get(key) {
                return Some(m.obj.clone());
            }
            // Fallback for stems missing their variant letter (e.g. Tockles `ani00001` -> `ani00001aa_h`,
            // animals `ani24000` -> `ani24000a_h`)
            let stem = key.strip_suffix("_h").unwrap_or(key);
            for cand in [
                format!("{stem}a_h"),
                format!("{stem}aa_h"),
                stem.to_string(),
                format!("{stem}a"),
                format!("{stem}_l"),
                format!("{stem}a_l"),
                format!("{stem}aa_l"),
            ] {
                if let Some(m) = d.models.get(&cand) {
                    return Some(m.obj.clone());
                }
            }
            None
        });
        match path {
            Some(path) => {
                app.panels.editor.models.insert(key.clone(), ModelState::Loading);
                let tx = app.panels.editor.model_tx.clone();
                let key = key.clone();
                app.pool.submit(move || {
                    let _ = tx.send((key, crate::render::mesh::load_obj(&path)));
                });
                budget -= 1;
            }
            None => {
                app.panels.editor.models.insert(key.clone(), ModelState::Failed);
            }
        }
    }
    if std::env::var("DQXI_DEBUG_MODELS").is_ok() {
        let panel = &app.panels.editor;
        eprintln!("models: wanted={} ready={} index_ready={}", wanted.len(),
            panel.models.values().filter(|m| matches!(m, ModelState::Ready(_))).count(),
            app.data.as_deref().is_some_and(|d| d.models.ready));
        for (k, st) in &panel.models {
            eprintln!("  {k}: {}", match st { ModelState::Loading => "loading", ModelState::Ready(_) => "ready", ModelState::Failed => "failed" });
        }
    }
    let panel = &app.panels.editor;
    let mut uploads: Vec<(String, Arc<Mesh>)> = Vec::new();
    let mut draws: Vec<(String, [f32; 16])> = Vec::new();
    for (key, position, facing) in wanted {
        if let Some(ModelState::Ready(mesh)) = panel.models.get(&key) {
            if !uploads.iter().any(|(k, _)| *k == key) {
                uploads.push((key.clone(), mesh.clone()));
            }
            draws.push((key, placement_matrix(position, facing, 1.0)));
        }
    }
    if panel.models.values().any(|m| matches!(m, ModelState::Loading)) {
        ctx.request_repaint_after(std::time::Duration::from_millis(150));
    }
    Some(Instances { uploads, draws })
}

fn world(obj: &SceneObject) -> Vec3 {
    Vec3::new(obj.position[0], obj.position[1], obj.position[2])
}

fn gizmo_length(camera: &Camera) -> f32 {
    camera.distance * 0.16
}

fn dist_to_segment(p: egui::Pos2, a: egui::Pos2, b: egui::Pos2) -> f32 {
    let ab = b - a;
    let len2 = ab.length_sq();
    if len2 < 1e-6 {
        return p.distance(a);
    }
    let t = (((p - a).dot(ab)) / len2).clamp(0.0, 1.0);
    p.distance(a + ab * t)
}

fn ring_points(center: Vec3, axis: usize, radius: f32) -> Vec<Vec3> {
    let (u, v) = match axis {
        0 => (AXES[1], AXES[2]),
        1 => (AXES[2], AXES[0]),
        _ => (AXES[0], AXES[1]),
    };
    (0..=48)
        .map(|k| {
            let t = k as f32 / 48.0 * std::f32::consts::TAU;
            center.add(u.scale(t.cos() * radius)).add(v.scale(t.sin() * radius))
        })
        .collect()
}

/// Which gizmo handle (if any) is under the pointer: (axis, distance).
fn gizmo_hit(tool: Tool, obj: &SceneObject, camera: &Camera, rect: egui::Rect, pointer: egui::Pos2) -> Option<usize> {
    let mvp = camera.mvp(rect.width() / rect.height());
    let c = world(obj);
    let origin = project(mvp, c, rect)?;
    let len = gizmo_length(camera);
    let mut best: Option<(usize, f32)> = None;
    let mut consider = |axis: usize, d: f32, limit: f32| {
        if d < limit && best.map(|(_, b)| d < b).unwrap_or(true) {
            best = Some((axis, d));
        }
    };
    match tool {
        Tool::Select => {}
        Tool::Move | Tool::Scale => {
            for a in 0..3 {
                if let Some(tip) = project(mvp, c.add(AXES[a].scale(len)), rect) {
                    consider(a, dist_to_segment(pointer, origin, tip), 7.0);
                }
            }
            if tool == Tool::Scale {
                consider(3, pointer.distance(origin), 9.0);
            }
        }
        Tool::Rotate => {
            for a in 0..3 {
                let pts: Vec<Option<egui::Pos2>> = ring_points(c, a, len * 0.9).into_iter().map(|p| project(mvp, p, rect)).collect();
                for w in pts.windows(2) {
                    if let (Some(p), Some(q)) = (w[0], w[1]) {
                        consider(a, dist_to_segment(pointer, p, q), 6.0);
                    }
                }
            }
        }
    }
    best.map(|(a, _)| a)
}

fn draw_gizmo(painter: &egui::Painter, tool: Tool, obj: &SceneObject, camera: &Camera, rect: egui::Rect, hot: Option<usize>) {
    let mvp = camera.mvp(rect.width() / rect.height());
    let c = world(obj);
    let Some(origin) = project(mvp, c, rect) else { return };
    let len = gizmo_length(camera);
    let color = |a: usize| {
        let base = AXIS_COLORS[a];
        if hot == Some(a) { egui::Color32::from_rgb(0xff, 0xe0, 0x6a) } else { base }
    };
    match tool {
        Tool::Select => {}
        Tool::Move | Tool::Scale => {
            for a in 0..3 {
                let Some(tip) = project(mvp, c.add(AXES[a].scale(len)), rect) else { continue };
                painter.line_segment([origin, tip], egui::Stroke::new(if hot == Some(a) { 3.5 } else { 2.5 }, color(a)));
                if tool == Tool::Move {
                    let dir = (tip - origin).normalized();
                    let side = egui::vec2(-dir.y, dir.x);
                    painter.add(egui::Shape::convex_polygon(
                        vec![tip + dir * 9.0, tip - dir * 3.0 + side * 5.0, tip - dir * 3.0 - side * 5.0],
                        color(a),
                        egui::Stroke::NONE,
                    ));
                } else {
                    painter.rect_filled(egui::Rect::from_center_size(tip, egui::vec2(9.0, 9.0)), 1.0, color(a));
                }
            }
            if tool == Tool::Scale {
                let c3 = if hot == Some(3) { egui::Color32::from_rgb(0xff, 0xe0, 0x6a) } else { egui::Color32::WHITE };
                painter.rect_filled(egui::Rect::from_center_size(origin, egui::vec2(11.0, 11.0)), 1.0, c3);
            }
        }
        Tool::Rotate => {
            for a in 0..3 {
                let pts: Vec<egui::Pos2> = ring_points(c, a, len * 0.9).into_iter().filter_map(|p| project(mvp, p, rect)).collect();
                painter.add(egui::Shape::line(pts, egui::Stroke::new(if hot == Some(a) { 3.0 } else { 2.0 }, color(a))));
            }
        }
    }
    painter.circle_filled(origin, 3.0, egui::Color32::WHITE);
}

fn editor_viewport(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene) {
    let mut camera = app.panels.editor.camera;
    let opts = RenderOptions {
        wireframe: app.panels.editor.wireframe,
        show_grid: app.panels.editor.show_grid,
        show_axes: app.panels.editor.show_axes,
        flat: app.panels.editor.flat,
        ..Default::default()
    };
    let mesh = app.panels.editor.mesh.as_ref().map(|m| (app.panels.editor.mesh_id, m.clone()));
    let instances = actor_instances(app, ui.ctx());
    let response = paint_mesh_viewport_scene(ui, app.renderer.clone(), &camera, opts, mesh, None, instances, false);
    let rect = response.rect;
    let pointer = response.interact_pointer_pos();
    let hover = response.hover_pos();
    let tool = app.panels.editor.tool;
    let selected = app.panels.editor.selected_object.filter(|i| *i < scene.objects.len());
    let live_selected = selected.and_then(|i| app.panels.editor.scene.as_ref().and_then(|s| s.objects.get(i)).cloned());

    // -- drag handling: gizmo handle first, otherwise orbit
    if response.drag_started_by(egui::PointerButton::Primary) {
        let handle = match (&live_selected, pointer) {
            (Some(obj), Some(p)) if rect.width() > 1.0 => gizmo_hit(tool, obj, &camera, rect, p),
            _ => None,
        };
        if let (Some(axis), Some(i), Some(obj), Some(p)) = (handle, selected, &live_selected, pointer) {
            let start = match tool {
                Tool::Move => obj.position,
                Tool::Rotate => obj.rotation,
                _ => obj.scale,
            };
            app.panels.editor.begin_change();
            app.panels.editor.gizmo = Some(GizmoDrag { object: i, tool, axis, start, pointer: p });
        } else {
            app.panels.editor.gizmo = None;
            if tool == Tool::Select || ui.input(|i| i.modifiers.shift) {
                app.panels.editor.marquee = pointer;
            }
        }
    }
    if response.dragged_by(egui::PointerButton::Primary) {
        if app.panels.editor.marquee.is_some() {
            // box select: no orbit while the rectangle is being dragged
        } else if let (Some(g), Some(ptr)) = (app.panels.editor.gizmo, pointer) {
            let mvp = camera.mvp(rect.width() / rect.height());
            let snap = app.panels.editor.snap;
            let step = app.panels.editor.snap_step.max(0.001);
            let obj_pos = app
                .panels
                .editor
                .scene
                .as_ref()
                .and_then(|s| s.objects.get(g.object))
                .map(world)
                .unwrap_or_else(Vec3::zero);
            let len = gizmo_length(&camera);
            let delta = ptr - g.pointer;
            let mut value = g.start;
            let rounded = |v: f32, s: f32| if snap { (v / s).round() * s } else { v };
            match g.tool {
                Tool::Move | Tool::Scale if g.axis < 3 => {
                    if let (Some(o), Some(t)) = (project(mvp, obj_pos, rect), project(mvp, obj_pos.add(AXES[g.axis].scale(len)), rect)) {
                        let screen = t - o;
                        let px = screen.length().max(1.0);
                        let along = delta.dot(screen / px) / px * len;
                        value[g.axis] = rounded(g.start[g.axis] + along, step);
                    }
                }
                Tool::Scale => {
                    let factor = (1.0 + (delta.x - delta.y) * 0.005).max(0.01);
                    for k in 0..3 {
                        value[k] = g.start[k] * factor;
                    }
                }
                Tool::Rotate => {
                    let turn = delta.x * 0.012;
                    let snapped = if snap { (turn / 0.261_799_4).round() * 0.261_799_4 } else { turn };
                    value[g.axis] = g.start[g.axis] + snapped;
                }
                _ => {}
            }
            if g.tool == Tool::Move {
                // the whole Shift+click / box selection follows the dragged node
                let extra = app.panels.editor.multi.clone();
                if let Some(scene) = app.panels.editor.scene.as_mut() {
                    if let Some(old) = scene.objects.get(g.object).map(|o| o.position) {
                        for i in extra {
                            if i != g.object {
                                if let Some(o) = scene.objects.get_mut(i) {
                                    for a in 0..3 {
                                        o.position[a] += value[a] - old[a];
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(obj) = app.panels.editor.scene.as_mut().and_then(|s| s.objects.get_mut(g.object)) {
                match g.tool {
                    Tool::Move => obj.position = value,
                    Tool::Rotate => obj.rotation = value,
                    _ => obj.scale = value,
                }
            }
        } else {
            let d = response.drag_delta();
            if d != egui::Vec2::ZERO {
                camera.orbit(d.x, d.y);
            }
        }
    }
    if response.drag_stopped_by(egui::PointerButton::Primary) {
        app.panels.editor.gizmo = None;
        if let (Some(start), Some(end)) = (app.panels.editor.marquee.take(), pointer.or(hover)) {
            if rect.width() > 1.0 {
                let sel_rect = egui::Rect::from_two_pos(start, end);
                let mvp = camera.mvp(rect.width() / rect.height());
                let hits: Vec<usize> = app
                    .panels
                    .editor
                    .scene
                    .as_ref()
                    .map(|s| {
                        s.objects
                            .iter()
                            .enumerate()
                            .filter(|(_, o)| !o.deleted && o.kind != "exit" && project(mvp, world(o), rect).map(|p| sel_rect.contains(p)).unwrap_or(false))
                            .map(|(i, _)| i)
                            .collect()
                    })
                    .unwrap_or_default();
                let p = &mut app.panels.editor;
                p.multi.clear();
                if let Some((first, rest)) = hits.split_first() {
                    p.selected_object = Some(*first);
                    p.multi = rest.to_vec();
                    p.status = format!("Box selected {} node(s)", hits.len());
                }
            }
        }
    }
    if response.dragged_by(egui::PointerButton::Secondary) || response.dragged_by(egui::PointerButton::Middle) {
        let d = response.drag_delta();
        if d != egui::Vec2::ZERO {
            camera.pan(d.x, d.y, rect.height());
        }
    }
    let scroll = ui.input(|i| i.smooth_scroll_delta.y);
    if response.hovered() && scroll != 0.0 {
        camera.zoom(scroll);
    }
    app.panels.editor.camera = camera;

    // walk paths follow a moved spawn point
    if let Some(sc) = app.panels.editor.scene.as_mut() {
        sync_walk_anchors(&mut sc.objects);
    }
    // -- overlay: markers, bounds, gizmo
    let live_scene = app.panels.editor.scene.clone().unwrap_or_else(|| scene.clone());
    let hot = match (&live_selected, hover) {
        (Some(obj), Some(p)) if app.panels.editor.gizmo.is_none() && rect.width() > 1.0 => gizmo_hit(tool, obj, &camera, rect, p),
        _ => app.panels.editor.gizmo.map(|g| g.axis),
    };
    if rect.width() > 1.0 && rect.height() > 1.0 {
        let mvp = camera.mvp(rect.width() / rect.height());
        let painter = ui.painter_at(rect);
        let mut picked: Option<(usize, f32)> = None;
        if app.panels.editor.show_objects {
            for (i, obj) in live_scene.objects.iter().enumerate() {
                if obj.deleted || (obj.kind == "exit" && obj.position == [0.0, 0.0, 0.0]) || hidden_layout(&live_scene, obj) {
                    continue;
                }
                let Some(pos) = project(mvp, world(obj), rect) else { continue };
                let is_sel = selected == Some(i) || app.panels.editor.multi.contains(&i);
                let base = kind_color(&obj.kind);
                let color = if is_sel { theme::ACCENT } else { base };
                let r = if is_sel { 5.5 } else { 3.2 };
                painter.circle_filled(pos, r, color);
                painter.circle_stroke(pos, r + 1.0, egui::Stroke::new(1.0, egui::Color32::from_black_alpha(180)));
                if obj.kind == "actor" || (obj.kind == "gimmick" && obj.field_offsets.rotation.iter().any(|s| !s.is_empty())) {
                    // facing: the game's rotation about the vertical axis, 0 = +Z (actors and chests)
                    let ry = obj.rotation[1];
                    let tip = Vec3::new(obj.position[0] + ry.sin() * 1.0, obj.position[1], obj.position[2] + ry.cos() * 1.0);
                    if let Some(t) = project(mvp, tip, rect) {
                        painter.line_segment([pos, t], egui::Stroke::new(if is_sel { 2.5 } else { 1.5 }, color));
                    }
                }
                // zones always (their box is the full area monsters appear in), brighter when selected
                if obj.kind == "monster_zone" || (is_sel && obj.kind == "encounter_area") {
                    draw_bounds_box(&painter, mvp, obj, rect, if is_sel { base } else { base.gamma_multiply(0.45) });
                }
                let walk = if obj.kind == "monster_spawn" { walk_points(obj) } else { Vec::new() };
                if !walk.is_empty() {
                    draw_walk_path(&painter, mvp, rect, obj, &walk, base, is_sel, selected.is_some() && !is_sel);
                }
                // the wander ring only means something without a path (path followers patrol and ignore it)
                if obj.kind == "monster_spawn" && walk.is_empty() {
                    if let Some(sp) = obj.props.iter().find(|p| p.name == "spread" && p.ty == "f32") {
                        let r = f32::from_bits(sp.value as u32);
                        if r.is_finite() && r > 0.0 && r < 200.0 {
                            let ring: Vec<egui::Pos2> = (0..=32)
                                .filter_map(|k| {
                                    let a = k as f32 / 32.0 * std::f32::consts::TAU;
                                    project(mvp, Vec3::new(obj.position[0] + a.cos() * r, obj.position[1] + 0.05, obj.position[2] + a.sin() * r), rect)
                                })
                                .collect();
                            if ring.len() > 2 {
                                painter.add(egui::Shape::line(ring, egui::Stroke::new(if is_sel { 1.5 } else { 1.0 }, base.gamma_multiply(if is_sel { 1.0 } else { 0.5 }))));
                            }
                        }
                    }
                }
                if app.panels.editor.show_bounds && obj.kind == "placement" && (is_sel || live_scene.objects.len() < 400) {
                    draw_bounds_box(&painter, mvp, obj, rect, color);
                }
                if app.panels.editor.show_labels || is_sel {
                    painter.text(
                        pos + egui::vec2(8.0, -8.0),
                        egui::Align2::LEFT_BOTTOM,
                        object_label(i, obj),
                        egui::FontId::proportional(11.0),
                        if is_sel { theme::TEXT } else { theme::TEXT_DIM },
                    );
                }
                if let Some(p) = hover {
                    let d = p.distance(pos);
                    if d < 10.0 && picked.map(|(_, best)| d < best).unwrap_or(true) {
                        picked = Some((i, d));
                    }
                }
            }
        }
        level_map::draw_overlay(&app.panels.editor, &painter, mvp, rect);
        level_events::draw_badges(&app.panels.editor, &painter, mvp, rect, &live_scene);
        level_tools::draw_walk(&app.panels.editor, &painter, mvp, rect);
        if app.panels.editor.show_collision {
            let sel = app.panels.editor.collision_sel;
            let mut budget = 30000usize;
            let eye = app.panels.editor.camera.eye();
            let show_monster = app.panels.editor.show_monster_walls;
            for (si, shape) in app.panels.editor.collision.iter().enumerate() {
                if app.panels.editor.collision_dropped.get(si).copied().unwrap_or(false) {
                    continue;
                }
                let monster = shape.layer == crate::data::collision::Layer::Monster;
                let picked = sel == Some(si);
                if monster && !show_monster && !picked {
                    continue;
                }
                let color = if picked {
                    theme::ACCENT
                } else if monster {
                    egui::Color32::from_rgba_unmultiplied(0xb0, 0x7c, 0xff, 130)
                } else if shape.attribute == 0 {
                    egui::Color32::from_rgba_unmultiplied(0xf0, 0x5a, 0x4b, 150)
                } else {
                    egui::Color32::from_rgba_unmultiplied(0x4d, 0xd0, 0xb8, 90)
                };
                // a wall seen from its back does not block from this side: shown yellow (one-sided triangles, docs/COLLISION.md)
                let back = egui::Color32::from_rgba_unmultiplied(0xff, 0xd0, 0x40, 170);
                let moved = app.panels.editor.collision_moves.get(si).copied().unwrap_or([0.0; 3]);
                for tri in &shape.triangles {
                    if budget == 0 {
                        break;
                    }
                    budget -= 1;
                    let w: Vec<[f32; 3]> = tri
                        .iter()
                        .map(|k| {
                            let v = shape.vertices[*k as usize];
                            [v[0] + moved[0], v[1] + moved[1], v[2] + moved[2]]
                        })
                        .collect();
                    let n = crate::data::collision::normal(w[0], w[1], w[2]);
                    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                    let centre = Vec3::new((w[0][0] + w[1][0] + w[2][0]) / 3.0, (w[0][1] + w[1][1] + w[2][1]) / 3.0, (w[0][2] + w[1][2] + w[2][2]) / 3.0);
                    let wall = len > 1e-6 && (n[1] / len).abs() < 0.7;
                    let facing_away = wall && Vec3::new(n[0], n[1], n[2]).dot(eye.sub(centre)) < 0.0;
                    let stroke = egui::Stroke::new(if picked { 2.0 } else { 1.0 }, if facing_away && !picked { back } else { color });
                    let pts: Vec<Option<egui::Pos2>> = w.iter().map(|v| project(mvp, Vec3::new(v[0], v[1], v[2]), rect)).collect();
                    for (a, b) in [(0usize, 1usize), (1, 2), (2, 0)] {
                        if let (Some(p), Some(q)) = (pts[a], pts[b]) {
                            painter.line_segment([p, q], stroke);
                        }
                    }
                    // facing tick: from the triangle centre 0.4 units along the normal, the side the wall blocks from
                    if wall {
                        let tip = centre.add(Vec3::new(n[0], n[1], n[2]).scale(0.4 / len));
                        if let (Some(p), Some(q)) = (project(mvp, centre, rect), project(mvp, tip, rect)) {
                            painter.line_segment([p, q], stroke);
                        }
                    }
                }
            }
        }
        if app.panels.editor.show_collision {
            let stroke = egui::Stroke::new(1.5, egui::Color32::from_rgb(0x9b, 0xe5, 0x6a));
            for (lo, hi) in &app.panels.editor.collision_boxes {
                let corner = |i: usize| {
                    let x = if i & 1 == 0 { lo[0] } else { hi[0] };
                    let y = if i & 2 == 0 { lo[1] } else { hi[1] };
                    let z = if i & 4 == 0 { lo[2] } else { hi[2] };
                    project(mvp, Vec3::new(x, y, z), rect)
                };
                for a in 0..8usize {
                    for bit in [1usize, 2, 4] {
                        let b = a ^ bit;
                        if a < b {
                            if let (Some(p), Some(q)) = (corner(a), corner(b)) {
                                painter.line_segment([p, q], stroke);
                            }
                        }
                    }
                }
            }
        }
        if let Some(obj) = live_scene.objects.get(selected.unwrap_or(usize::MAX)).filter(|o| !o.deleted && o.kind != "exit") {
            draw_gizmo(&painter, tool, obj, &camera, rect, hot);
        }
        // clicking an empty spot keeps the selection; clicking a marker selects it
        if response.clicked() && hot.is_none() {
            if let Some((i, _)) = picked {
                if ui.input(|inp| inp.modifiers.shift) && app.panels.editor.selected_object.is_some() {
                    let p = &mut app.panels.editor;
                    if let Some(at) = p.multi.iter().position(|m| *m == i) {
                        p.multi.remove(at);
                    } else if p.selected_object != Some(i) {
                        p.multi.push(i);
                    }
                } else {
                    app.panels.editor.selected_object = Some(i);
                    app.panels.editor.multi.clear();
                    app.panels.editor.tree_scroll = true;
                }
            }
        }
        if let (Some(start), Some(now)) = (app.panels.editor.marquee, hover.or(pointer)) {
            let r = egui::Rect::from_two_pos(start, now);
            painter.rect_filled(r, 0.0, theme::ACCENT.gamma_multiply(0.15));
            painter.rect_stroke(r, 0.0, egui::Stroke::new(1.0, theme::ACCENT), egui::StrokeKind::Inside);
        }
        // viewport HUD
        let hud = format!(
            "{}  \u{b7}  {}  \u{b7}  {}",
            tool.label(),
            if app.panels.editor.snap { format!("snap {}", app.panels.editor.snap_step) } else { "free".into() },
            app.panels.editor.status
        );
        painter.text(
            rect.left_bottom() + egui::vec2(10.0, -8.0),
            egui::Align2::LEFT_BOTTOM,
            hud,
            egui::FontId::proportional(11.0),
            theme::TEXT_FAINT,
        );
        if rect.width() >= 680.0 {
            painter.text(
                rect.right_bottom() + egui::vec2(-10.0, -8.0),
                egui::Align2::RIGHT_BOTTOM,
                if tool == Tool::Select {
                    "drag: box select \u{b7} Shift+click: add \u{b7} right-drag: pan \u{b7} wheel: zoom \u{b7} F: focus"
                } else {
                    "drag: orbit \u{b7} Shift+drag: box select \u{b7} right-drag: pan \u{b7} wheel: zoom \u{b7} F: focus"
                },
                egui::FontId::proportional(11.0),
                theme::TEXT_FAINT,
            );
        }
        if let Some(g) = app.panels.editor.gizmo {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            let _ = g;
        } else if hot.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
    }
    if app.panels.editor.loading || app.panels.editor.gizmo.is_some() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }
}

/// A spawn point's walk path: a line through its points (closed for loops of 3+), numbered when selected, and a dashed
/// tie from the spawn marker (through its fixed spawn position) to the first point, so each path shows whose it is.
/// Same colour as the spawn markers; dim unless the spawn is selected, dimmer still while another object is selected.
#[allow(clippy::too_many_arguments)]
fn draw_walk_path(painter: &egui::Painter, mvp: Mat4, rect: egui::Rect, obj: &SceneObject, walk: &[[f32; 3]], base: egui::Color32, is_sel: bool, other_sel: bool) {
    let col = if is_sel { base } else { base.gamma_multiply(if other_sel { 0.25 } else { 0.55 }) };
    let lift = |p: [f32; 3]| Vec3::new(p[0], p[1] + 0.1, p[2]);
    let pts: Vec<Option<egui::Pos2>> = walk.iter().map(|p| project(mvp, lift(*p), rect)).collect();
    let stroke = egui::Stroke::new(if is_sel { 2.5 } else { 1.4 }, col);
    let n = pts.len();
    let segs = if n > 2 { n } else { n.saturating_sub(1) };
    for k in 0..segs {
        if let (Some(a), Some(b)) = (pts[k], pts[(k + 1) % n]) {
            painter.line_segment([a, b], stroke);
            if is_sel && a.distance(b) > 14.0 {
                // walking direction
                let m = a + (b - a) * 0.5;
                let dir = (b - a).normalized();
                let side = egui::vec2(-dir.y, dir.x);
                painter.add(egui::Shape::convex_polygon(vec![m + dir * 5.0, m - dir * 3.0 + side * 3.5, m - dir * 3.0 - side * 3.5], col, egui::Stroke::NONE));
            }
        }
    }
    for (k, p) in pts.iter().enumerate() {
        let Some(p) = *p else { continue };
        painter.circle_filled(p, if is_sel { 4.0 } else { 2.3 }, col);
        if is_sel {
            painter.text(p + egui::vec2(6.0, 6.0), egui::Align2::LEFT_TOP, format!("{}", k + 1), egui::FontId::proportional(11.0), theme::TEXT);
        }
    }
    // tie: marker -> fixed spawn position (a ring) -> first path point
    let mut chain = vec![lift(obj.position)];
    if let Some(at) = spawn_at(obj) {
        if (at[0] - obj.position[0]).hypot(at[2] - obj.position[2]) > 0.05 {
            chain.push(lift(at));
        }
        if let Some(q) = project(mvp, lift(at), rect) {
            painter.circle_stroke(q, if is_sel { 6.0 } else { 4.0 }, egui::Stroke::new(1.0, col));
        }
    }
    chain.push(lift(walk[0]));
    let thin = egui::Stroke::new(1.0, col);
    for w in chain.windows(2) {
        if let (Some(a), Some(b)) = (project(mvp, w[0], rect), project(mvp, w[1], rect)) {
            if a.distance(b) > 2.0 {
                painter.extend(egui::Shape::dashed_line(&[a, b], thin, 4.0, 3.0));
            }
        }
    }
}

fn draw_bounds_box(
    painter: &egui::Painter,
    mvp: Mat4,
    obj: &SceneObject,
    rect: egui::Rect,
    color: egui::Color32,
) {
    let c = Vec3::new(obj.position[0], obj.position[1], obj.position[2]);
    let h = Vec3::new(
        (obj.scale[0].abs() * 0.5).max(0.01),
        (obj.scale[1].abs() * 0.5).max(0.01),
        (obj.scale[2].abs() * 0.5).max(0.01),
    );
    let corners = [
        Vec3::new(c.x - h.x, c.y - h.y, c.z - h.z),
        Vec3::new(c.x + h.x, c.y - h.y, c.z - h.z),
        Vec3::new(c.x + h.x, c.y + h.y, c.z - h.z),
        Vec3::new(c.x - h.x, c.y + h.y, c.z - h.z),
        Vec3::new(c.x - h.x, c.y - h.y, c.z + h.z),
        Vec3::new(c.x + h.x, c.y - h.y, c.z + h.z),
        Vec3::new(c.x + h.x, c.y + h.y, c.z + h.z),
        Vec3::new(c.x - h.x, c.y + h.y, c.z + h.z),
    ];
    let projected: Vec<Option<egui::Pos2>> = corners.iter().map(|p| project(mvp, *p, rect)).collect();
    let edges = [(0, 1), (1, 2), (2, 3), (3, 0), (4, 5), (5, 6), (6, 7), (7, 4), (0, 4), (1, 5), (2, 6), (3, 7)];
    let stroke = egui::Stroke::new(1.0, color.gamma_multiply(0.55));
    for (a, b) in edges {
        if let (Some(a), Some(b)) = (projected[a], projected[b]) {
            painter.line_segment([a, b], stroke);
        }
    }
}

fn project(mvp: Mat4, p: Vec3, rect: egui::Rect) -> Option<egui::Pos2> {
    let m = mvp.0;
    let x = m[0] * p.x + m[4] * p.y + m[8] * p.z + m[12];
    let y = m[1] * p.x + m[5] * p.y + m[9] * p.z + m[13];
    let z = m[2] * p.x + m[6] * p.y + m[10] * p.z + m[14];
    let w = m[3] * p.x + m[7] * p.y + m[11] * p.z + m[15];
    if w.abs() < 1e-6 || z / w < -1.0 || z / w > 1.0 {
        return None;
    }
    let nx = x / w;
    let ny = y / w;
    if !nx.is_finite() || !ny.is_finite() {
        return None;
    }
    Some(egui::pos2(
        rect.left() + (nx * 0.5 + 0.5) * rect.width(),
        rect.top() + (1.0 - (ny * 0.5 + 0.5)) * rect.height(),
    ))
}

#[cfg(test)]
mod record_tests {
    use super::*;

    fn object(id: &str, offset: &str) -> SceneObject {
        SceneObject {
            id: id.into(),
            kind: "transform".into(),
            position: [1.0, 2.0, 3.0],
            scale: [1.0, 1.0, 1.0],
            rotation: [0.0; 3],
            record_offset: offset.into(),
            label: String::new(),
            field_offsets: Default::default(),
            shape: 120,
            deleted: false,
            new_from: None,
            props: Vec::new(),
            work: None,
            party_member: None,
            camp_prop: None,
            companion: None,
        }
    }

    fn fprop(name: &str, off: &str, v: f32, editable: bool) -> Prop {
        Prop { name: name.into(), offset: off.into(), ty: "f32".into(), value: v.to_bits() as i64, editable, hint: String::new() }
    }

    #[test]
    fn walk_path_moves_with_its_spawn_point_and_saves_shifted() {
        let mut spawn = object("s", "0x100");
        spawn.kind = "monster_spawn".into();
        spawn.props = vec![
            fprop("walk 1 x", "0x200", 0.0, true),
            fprop("walk 1 y", "0x204", 2.0, true),
            fprop("walk 1 z", "0x208", -5.0, true),
            fprop("walk 2 x", "0x20C", 0.0, true),
            fprop("walk 2 y", "0x210", 2.0, true),
            fprop("walk 2 z", "0x214", 5.0, true),
            fprop("spawn at x", "0x218", 1.0, true),
            fprop("spawn at y", "0x21C", 2.0, true),
            fprop("spawn at z", "0x220", 3.0, true),
            fprop("anchor x", "", 1.0, false),
            fprop("anchor y", "", 2.0, false),
            fprop("anchor z", "", 3.0, false),
        ];
        let original = vec![spawn.clone()];
        let mut objects = original.clone();
        assert!(!sync_walk_anchors(&mut objects));
        objects[0].position[0] += 4.0;
        assert!(sync_walk_anchors(&mut objects));
        assert!(!sync_walk_anchors(&mut objects), "applied once");
        assert_eq!(walk_points(&objects[0]), vec![[4.0, 2.0, -5.0], [4.0, 2.0, 5.0]]);
        assert_eq!(spawn_at(&objects[0]), Some([5.0, 2.0, 3.0]));
        let edits = prop_edits_between(&objects, &original);
        // three x values change; anchors are never written
        assert_eq!(edits.len(), 3);
        assert!(edits.iter().all(|(off, _, _)| !off.is_empty()));
    }

    #[test]
    fn duplicates_and_deletes_become_ops_and_moves_stay_float_edits() {
        let original = vec![object("a", "0x928"), object("b", "0x9A0")];
        let mut objects = original.clone();
        objects[0].field_offsets.position = ["0x928".into(), "0x92C".into(), "0x930".into()];
        objects[0].position[0] = 9.0; // moved
        let mut copy = objects[0].clone();
        copy.id = "new_1".into();
        copy.new_from = Some("0x928".into());
        objects.push(copy);
        objects[1].deleted = true;
        let ops = ops_between(&objects, &original);
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0]["op"], "duplicate");
        assert_eq!(ops[0]["offset"], "0x928");
        assert_eq!(ops[0]["set"]["position"][0], 9.0);
        assert_eq!(ops[1]["op"], "delete");
        assert_eq!(ops[1]["offset"], "0x9A0");
        // only the retail record that is still there and moved yields float edits
        let edits = edits_between(&objects, &original);
        assert_eq!(edits, vec![("0x928".to_string(), 9.0)]);
        // all three differences show up as changed nodes
        assert_eq!(changed_between(&objects, &original), vec![0, 1, 2]);
    }

    #[test]
    fn edited_properties_become_typed_edits_and_duplicates_carry_them() {
        let prop = |value| Prop {
            name: "entity id".into(),
            offset: "0xF5C".into(),
            ty: "u16".into(),
            value,
            editable: true,
            hint: String::new(),
        };
        let mut a = object("a", "0xF00");
        a.kind = "actor".into();
        a.shape = 100;
        a.props = vec![prop(58)];
        let original = vec![a.clone()];
        let mut objects = original.clone();
        objects[0].props[0].value = 108; // swap the NPC for a spider
        assert_eq!(prop_edits_between(&objects, &original), vec![("0xF5C".to_string(), "u16".to_string(), 108)]);
        assert_eq!(changed_between(&objects, &original), vec![0]);
        let mut copy = objects[0].clone();
        copy.id = "new_1".into();
        copy.new_from = Some("0xF00".into());
        objects.push(copy);
        let ops = ops_between(&objects, &original);
        assert_eq!(ops[0]["set"]["props"]["entity id"], 108);
        assert_eq!(ops[0]["shape"], 100);
    }

    #[test]
    fn clean_entity_name_and_cjk_check_work() {
        assert_eq!(clean_entity_name("\u{e008}Slime"), "Slime");
        assert_eq!(clean_entity_name("\u{e008}Malicious \nplatypunk"), "Malicious platypunk");
        assert!(!has_cjk("\u{00dc}berkilling machine"));
        assert!(!has_cjk("J\u{00f6}rmun"));
        assert!(has_cjk("スライム"));
    }

    fn spawn_with_key(id: &str, key: u32) -> SceneObject {
        let mut s = object(id, "0x100");
        s.kind = "monster_spawn".into();
        s.shape = 136;
        s.props.push(Prop {
            name: "key".into(),
            offset: "0x184".into(),
            ty: "u32".into(),
            value: key as i64,
            editable: false,
            hint: String::new(),
        });
        s
    }

    #[test]
    fn spawn_keys_stay_unique_on_add_and_duplicate_preserving_high_u16() {
        let mut panel = EditorPanel::default();
        let first = spawn_with_key("s0", 0x0500_A12B);
        panel.scene = Some(Scene {
            id: "test".into(),
            source: String::new(),
            background_bch: None,
            objects: vec![first.clone()],
        });
        let donor = Donor {
            title: "Monster spawn point".into(),
            level: "d002_003a".into(),
            object: spawn_with_key("d", 0x0300_A12B),
        };
        panel.add_from_donor(&donor).unwrap();
        panel.selected_object = Some(1);
        panel.duplicate_selected().unwrap();

        let objs = &panel.scene.as_ref().unwrap().objects;
        let keys: Vec<u32> = objs
            .iter()
            .map(|o| o.props.iter().find(|p| p.name == "key").unwrap().value as u32)
            .collect();
        assert_eq!(keys[0], 0x0500_A12B);
        assert_eq!(keys[1] >> 16, 0x0300);
        assert_eq!(keys[2] >> 16, 0x0300);
        let lows: std::collections::HashSet<u16> = keys.iter().map(|k| (*k & 0xFFFF) as u16).collect();
        assert_eq!(lows.len(), 3);
    }
}
