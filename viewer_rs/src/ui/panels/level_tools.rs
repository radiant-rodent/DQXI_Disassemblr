//! Level-wide tools of the Level Editor: the walkability check (docs/EDITOR_GAPS_PLAN.md 2.4) and the level actions that
//! run a Python tool (collision from a model, level settings, slot picker, model import). A child module of `editor`, so it
//! reads the panel's collision state directly.

use std::sync::Arc;

use eframe::egui;

use super::*;
use crate::data::collision::Layer;
use crate::data::walk::{self, Tri, WalkResult};

#[derive(Default)]
pub struct LevelTools {
    pub walk: Option<Arc<WalkResult>>,
    /// level + collision edit count the check ran on (a stale check is labelled as such)
    walk_for: String,
    pub show_walk: bool,
    issues: Vec<Issue>,
    /// "Collision from model": source OBJ, wall height, highest walkable floor
    gen_obj: String,
    gen_wall: f32,
    gen_floor_max: Option<f32>,
    gen_stage: bool,
    /// one Python tool at a time (collision_gen, level_settings, ...); `job_kind` says whose result it is
    pub(super) job: crate::ui::tool_job::ToolJob,
    pub(super) job_kind: String,
    pub(super) job_msg: String,
    /// the JSON line the last finished tool printed, by kind
    pub(super) last_json: Option<(String, serde_json::Value)>,
    /// Level settings: the level they were read for, and the values (as read / as edited)
    pub(super) settings_for: String,
    pub(super) settings: Option<Settings>,
    pub(super) settings_edit: Option<Settings>,
    /// "Build from OBJ" in the clone dialog: source OBJ, scale, and the built .bch handed to the dialog once
    lm_obj: String,
    lm_scale: f32,
    pub(super) model_bch: Option<String>,
}

#[derive(Clone, PartialEq, Default)]
pub(super) struct Settings {
    pub(super) name: String,
    pub(super) region: i64,
    pub(super) map_type: i64,
    pub(super) map_id: i64,
}

#[derive(Clone)]
struct Issue {
    node: Option<usize>,
    text: String,
    bad: bool,
}

/// The hero collision as the game will see it after Save to mod: moved shapes, dropped shapes left out, new boxes added.
pub(super) fn hero_triangles(p: &EditorPanel) -> Vec<Tri> {
    let mut out = Vec::new();
    for (si, s) in p.collision.iter().enumerate() {
        if s.layer != Layer::Hero || p.collision_dropped.get(si).copied().unwrap_or(false) {
            continue;
        }
        let m = p.collision_moves.get(si).copied().unwrap_or([0.0; 3]);
        for t in &s.triangles {
            let v = |k: u16| {
                let v = s.vertices[k as usize];
                [v[0] + m[0], v[1] + m[1], v[2] + m[2]]
            };
            out.push([v(t[0]), v(t[1]), v(t[2])]);
        }
    }
    for (lo, hi) in &p.collision_boxes {
        out.extend(box_triangles(*lo, *hi));
    }
    out
}

/// A solid box: 12 triangles with outward normals (sides block from outside, the top is floor).
pub(super) fn box_triangles(lo: [f32; 3], hi: [f32; 3]) -> Vec<Tri> {
    let c = |i: usize| [if i & 1 == 0 { lo[0] } else { hi[0] }, if i & 2 == 0 { lo[1] } else { hi[1] }, if i & 4 == 0 { lo[2] } else { hi[2] }];
    // faces as corner index quads, wound counter-clockwise seen from outside
    let faces = [[0, 4, 6, 2], [1, 3, 7, 5], [0, 1, 5, 4], [2, 6, 7, 3], [0, 2, 3, 1], [4, 5, 7, 6]];
    let mut out = Vec::new();
    for f in faces {
        out.push([c(f[0]), c(f[1]), c(f[2])]);
        out.push([c(f[0]), c(f[2]), c(f[3])]);
    }
    out
}

fn walk_key(p: &EditorPanel) -> String {
    format!("{}:{}:{}:{}", p.collision_for, p.collision_undo.len(), p.collision_boxes.len(), p.collision_dropped.iter().filter(|d| **d).count())
}

fn duplicate_spawn_key_issues(live: &Scene) -> Vec<(usize, u16)> {
    let mut counts: std::collections::HashMap<u16, usize> = std::collections::HashMap::new();
    for o in &live.objects {
        if o.deleted || hidden_layout(live, o) || o.kind != "monster_spawn" {
            continue;
        }
        if let Some(p) = o.props.iter().find(|p| p.name == "key") {
            let low = (p.value as u32 & 0xFFFF) as u16;
            *counts.entry(low).or_insert(0) += 1;
        }
    }
    let mut dupes = Vec::new();
    for (i, o) in live.objects.iter().enumerate() {
        if o.deleted || hidden_layout(live, o) || o.kind != "monster_spawn" {
            continue;
        }
        if let Some(p) = o.props.iter().find(|p| p.name == "key") {
            let low = (p.value as u32 & 0xFFFF) as u16;
            if counts.get(&low).copied().unwrap_or(0) > 1 {
                dupes.push((i, low));
            }
        }
    }
    dupes
}

fn run_check(app: &mut ViewerApp, scene: &Scene) {
    let p = &mut app.panels.editor;
    let tris = hero_triangles(p);
    let live = p.scene.clone().unwrap_or_else(|| scene.clone());
    let mut starts: Vec<[f32; 3]> = live.objects.iter().filter(|o| !o.deleted && o.kind == "trigger").map(|o| o.position).collect();
    let from_camera = starts.is_empty();
    if from_camera {
        let t = p.camera.target;
        starts.push([t.x, t.y, t.z]);
    }
    let r = walk::check(&tris, &starts);
    let mut issues = Vec::new();
    if r.floors.is_empty() {
        issues.push(Issue { node: None, text: "No hero floor in the collision: nothing can be walked on.".into(), bad: true });
    } else if r.starts == 0 {
        issues.push(Issue { node: None, text: "No arrival point stands on hero floor (or the level has none).".into(), bad: true });
    }
    if from_camera && r.starts > 0 {
        issues.push(Issue { node: None, text: "The level has no arrival point; the fill starts at the camera target.".into(), bad: false });
    }
    let dup_keys: std::collections::HashMap<usize, u16> = duplicate_spawn_key_issues(&live).into_iter().collect();
    for (i, o) in live.objects.iter().enumerate() {
        if o.deleted || hidden_layout(&live, o) {
            continue;
        }
        let [x, y, z] = o.position;
        let name = object_label(i, o);
        match o.kind.as_str() {
            "monster_zone" | "encounter_area" => {
                // the zone box is the full extent (emulator-proven): symbols appear anywhere inside it
                let lo = [x - o.scale[0] * 0.5, z - o.scale[2] * 0.5];
                let hi = [x + o.scale[0] * 0.5, z + o.scale[2] * 0.5];
                let (ok, all) = r.coverage(lo, hi, y);
                if all > 0 && ok < all {
                    let pct = ok as f32 * 100.0 / all as f32;
                    issues.push(Issue {
                        node: Some(i),
                        text: format!("{name}: {pct:.0}% of its area is reachable floor; monsters can appear in the rest"),
                        bad: pct < 90.0,
                    });
                }
            }
            "monster_spawn" | "actor" | "trigger" => {
                if !r.reachable(x, y, z) && o.kind != "trigger" {
                    issues.push(Issue { node: Some(i), text: format!("{name}: not on reachable floor"), bad: true });
                }
                if let Some(&low) = dup_keys.get(&i) {
                    issues.push(Issue {
                        node: Some(i),
                        text: format!("{name}: duplicate spawn key (0x{low:04X}) \u{2014} symbols will glitch or despawn"),
                        bad: true,
                    });
                }
            }
            "gimmick" => {
                // a chest is opened from next to it: reachable floor within 1.2 units counts
                let near = [(0.0, 0.0), (1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)].iter().any(|(dx, dz)| r.reachable(x + dx, y, z + dz));
                if !near && o.props.iter().any(|p| p.name == "object type" && p.value == 715) {
                    issues.push(Issue { node: Some(i), text: format!("{name}: no reachable floor next to it"), bad: true });
                }
            }
            _ => {}
        }
    }
    if !r.leaks.is_empty() {
        issues.insert(
            0,
            Issue {
                node: None,
                text: format!(
                    "{} reachable floor cells border the void with no wall facing the hero (missing wall, or a wall wound the wrong way): shown red",
                    r.leaks.len()
                ),
                bad: true,
            },
        );
    }
    let key = walk_key(p);
    let lt = &mut p.level_tools;
    lt.walk_for = key;
    lt.issues = issues;
    lt.show_walk = true;
    lt.walk = Some(Arc::new(r));
}

/// "Check level" in the Inspector (shown when no node is selected).
pub(super) fn check_section(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene) {
    egui::CollapsingHeader::new(egui::RichText::new("Check level").strong()).id_salt("check_level").default_open(false).show(ui, |ui| {
        ui.label(theme::faint_label(
            "Flood-fills the hero floor from the arrival points through the collision as it will be saved (one-sided walls). Green = reachable, red = a leak into the void. Lists chests, characters, spawn points and zones that are off the reachable floor.",
        ));
        ui.horizontal(|ui| {
            if ui.button("Run check").clicked() {
                run_check(app, scene);
            }
            let lt = &mut app.panels.editor.level_tools;
            if lt.walk.is_some() {
                ui.checkbox(&mut lt.show_walk, "Show in viewport");
            }
        });
        let stale = app.panels.editor.level_tools.walk.is_some() && app.panels.editor.level_tools.walk_for != walk_key(&app.panels.editor);
        if stale {
            ui.label(egui::RichText::new("The collision changed since the check: run it again.").color(theme::WARN));
        }
        let Some(r) = app.panels.editor.level_tools.walk.clone() else { return };
        ui.label(format!(
            "{} reachable cells ({:.0} m\u{b2}) from {} start point(s), {} leak cells",
            r.reached.len(),
            r.reached.len() as f32 * walk::CELL * walk::CELL,
            r.starts,
            r.leaks.len()
        ));
        let issues = app.panels.editor.level_tools.issues.clone();
        if issues.is_empty() {
            ui.label(egui::RichText::new("Everything placed is on reachable floor.").color(theme::OK));
        }
        for is in issues {
            let color = if is.bad { theme::ERR } else { theme::WARN };
            match is.node {
                Some(n) => {
                    if ui.link(egui::RichText::new(&is.text).color(color)).clicked() {
                        app.panels.editor.selected_object = Some(n);
                        app.panels.editor.tree_scroll = true;
                        app.panels.editor.pending_focus = true;
                    }
                }
                None => {
                    ui.label(egui::RichText::new(&is.text).color(color));
                }
            }
        }
    });
    ui.add_space(6.0);
}

/// Draws the reachable floor (green) and leaks (red) as small squares in the viewport.
pub(super) fn draw_walk(p: &EditorPanel, painter: &egui::Painter, mvp: Mat4, rect: egui::Rect) {
    let lt = &p.level_tools;
    let (Some(r), true) = (lt.walk.as_ref(), lt.show_walk) else { return };
    let green = egui::Color32::from_rgba_unmultiplied(0x5e, 0xc9, 0x8a, 120);
    let red = egui::Color32::from_rgb(0xff, 0x40, 0x40);
    // big levels: thin out the green dots so the overlay stays cheap
    let step = (r.reached.len() / 20000).max(1);
    for (c, y) in r.reached.iter().step_by(step) {
        let [x, z] = r.center(*c);
        if let Some(pt) = project(mvp, Vec3::new(x, *y + 0.05, z), rect) {
            painter.circle_filled(pt, 1.6, green);
        }
    }
    for (c, y) in &r.leaks {
        let [x, z] = r.center(*c);
        if let Some(pt) = project(mvp, Vec3::new(x, *y + 0.05, z), rect) {
            painter.circle_filled(pt, 3.0, red);
        }
    }
}

/// Starts a `python -m tools.<module>` run; the result arrives in `poll_job`.
pub(super) fn start_job(app: &mut ViewerApp, kind: &str, label: &str, module: &str, args: Vec<String>) {
    let root = app.dirs.root.clone();
    let lt = &mut app.panels.editor.level_tools;
    if lt.job.running() {
        lt.job_msg = format!("Busy: {}", lt.job.label);
        return;
    }
    lt.job_kind = kind.to_string();
    lt.job_msg = format!("{label}\u{2026}");
    lt.job.start(&root, label, module, args, None);
}

/// Each frame: picks up a finished tool run and refreshes what it changed.
pub(super) fn poll_job(app: &mut ViewerApp, ctx: &egui::Context) {
    let lt = &mut app.panels.editor.level_tools;
    if lt.job.running() {
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }
    let Some(res) = lt.job.poll() else { return };
    let kind = std::mem::take(&mut lt.job_kind);
    lt.job_msg = if res.ok { format!("Done: {}", res.summary()) } else { format!("Failed: {}", res.summary()) };
    if !res.ok {
        return;
    }
    match kind.as_str() {
        "collision" => {
            // reload the collision (the generated file is now what the editor and Save to mod start from)
            app.panels.editor.collision_for.clear();
            app.panels.editor.level_tools.walk = None;
        }
        _ => {}
    }
    let last = res.stdout.lines().rev().find(|l| l.trim_start().starts_with('{')).unwrap_or("").to_string();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&last) {
        if kind == "settings" || kind == "settings_get" {
            let st = Settings {
                name: v["name"].as_str().unwrap_or("").to_string(),
                region: v["region"].as_i64().unwrap_or(0),
                map_type: v["map_type"].as_i64().unwrap_or(0),
                map_id: v["map_id"].as_i64().unwrap_or(-1),
            };
            let lt = &mut app.panels.editor.level_tools;
            lt.settings = Some(st.clone());
            lt.settings_edit = Some(st);
            if kind == "settings" {
                super::super::level_kind::reload_overrides(&app.dirs.root);
            }
        }
        if kind == "model" {
            let lt = &mut app.panels.editor.level_tools;
            lt.model_bch = v["bch"].as_str().map(str::to_string);
            if let Some(obj) = v["scaled_obj"].as_str() {
                lt.gen_obj = obj.to_string();
            }
            let warn: Vec<String> = v["warnings"].as_array().map(|a| a.iter().filter_map(|w| w.as_str().map(str::to_string)).collect()).unwrap_or_default();
            lt.job_msg = format!(
                "Built {} ({} materials, {} triangles). Clone into a slot with it, then use Collision from model (filled in).{}",
                v["bch"].as_str().unwrap_or(""),
                v["materials"],
                v["triangles"],
                if warn.is_empty() { String::new() } else { format!(" Warning: {}", warn.join("; ")) }
            );
        }
        app.panels.editor.level_tools.last_json = Some((kind, v));
    }
}

/// "Collision from model": replaces the level's hero + monster collision by walls and floor taken from a model.
pub(super) fn collision_gen_section(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene) {
    let root = app.dirs.root.clone();
    egui::CollapsingHeader::new(egui::RichText::new("Collision from model").strong()).id_salt("collision_gen").default_open(false).show(ui, |ui| {
        ui.label(theme::faint_label(
            "Builds both collision files from a model (OBJ, game units: 1.7 = adult height). Floor = up-facing faces up to the highest walkable floor (rock tops above it are left out, or monsters spawn on them). Walls = steep faces raised to the wall height, with both windings so they block from both sides. Hero file = walls + floor, monster file = walls.",
        ));
        let generated = crate::data::collision::generated(&root, &scene.id);
        let lt = &mut app.panels.editor.level_tools;
        if lt.gen_wall <= 0.0 {
            lt.gen_wall = 3.0;
        }
        if lt.gen_obj.is_empty() {
            if let Some(p) = scene.background_bch.as_deref().and_then(|b| background_obj(&root, &scene.id, b)) {
                lt.gen_obj = p.strip_prefix(&root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
            }
        }
        ui.horizontal(|ui| {
            ui.label("Model");
            ui.add(egui::TextEdit::singleline(&mut lt.gen_obj).desired_width(240.0).hint_text("path/to/level.obj"));
        });
        ui.horizontal(|ui| {
            ui.label("Wall height");
            ui.add(egui::DragValue::new(&mut lt.gen_wall).speed(0.05).range(0.5..=20.0).suffix(" m"));
        });
        ui.horizontal(|ui| {
            let mut on = lt.gen_floor_max.is_some();
            ui.checkbox(&mut on, "Highest walkable floor");
            if on && lt.gen_floor_max.is_none() {
                lt.gen_floor_max = Some(0.5);
            } else if !on {
                lt.gen_floor_max = None;
            }
            if let Some(v) = lt.gen_floor_max.as_mut() {
                ui.add(egui::DragValue::new(v).speed(0.05).suffix(" m"));
            }
        });
        ui.checkbox(&mut lt.gen_stage, "Also stage into mod/ now (otherwise Save to mod writes it)");
        if generated {
            ui.label(egui::RichText::new("This level uses a generated collision.").color(theme::WARN));
        }
        let busy = lt.job.running();
        let mut args = vec![scene.id.clone(), "--obj".into(), lt.gen_obj.trim().into(), "--wall-height".into(), format!("{}", lt.gen_wall)];
        if let Some(v) = lt.gen_floor_max {
            args.extend(["--floor-max".into(), format!("{v}")]);
        }
        if lt.gen_stage {
            args.extend(["--stage".into(), root.join("mod").to_string_lossy().into_owned()]);
        }
        let can = !busy && !lt.gen_obj.trim().is_empty();
        let mut run: Option<Vec<String>> = None;
        ui.horizontal(|ui| {
            if ui.add_enabled(can, egui::Button::new("Generate")).clicked() {
                run = Some(args.clone());
            }
            if generated && ui.add_enabled(!busy, egui::Button::new("Back to retail collision")).clicked() {
                run = Some(vec![scene.id.clone(), "--reset".into()]);
            }
        });
        if let Some(args) = run {
            start_job(app, "collision", "Generating collision", "tools.collision_gen", args);
        }
        job_status(app, ui, "collision");
    });
    ui.add_space(6.0);
}

fn job_status(app: &ViewerApp, ui: &mut egui::Ui, _kind: &str) {
    let lt = &app.panels.editor.level_tools;
    if !lt.job_msg.is_empty() {
        let color = if lt.job_msg.starts_with("Failed") { theme::ERR } else { theme::TEXT_DIM };
        ui.label(egui::RichText::new(&lt.job_msg).color(color).small());
    }
}

/// Yaw (0 = +Z) toward the side of `pos` with the most reachable floor, from the last Check level run.
pub(super) fn open_side(p: &EditorPanel, pos: [f32; 3]) -> Option<f32> {
    let r = p.level_tools.walk.as_ref()?;
    let mut best: Option<(usize, f32)> = None;
    for k in 0..4 {
        let yaw = k as f32 * std::f32::consts::FRAC_PI_2;
        let (dx, dz) = (yaw.sin(), yaw.cos());
        let score = (1..=6).filter(|i| r.reachable(pos[0] + dx * 0.4 * *i as f32, pos[1], pos[2] + dz * 0.4 * *i as f32)).count();
        if best.is_none_or(|(s, _)| score > s) {
            best = Some((score, yaw));
        }
    }
    best.filter(|(s, _)| *s > 0).map(|(_, y)| y)
}

/// "Level settings": map name, map type and region, which live in the UI packs and syscmn/level_map, not the level file.
#[allow(dead_code)]
pub(super) fn settings_section(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene) {
    let root = app.dirs.root.clone();
    let mod_dir = root.join("mod").to_string_lossy().into_owned();
    if app.panels.editor.level_tools.settings_for != scene.id && !app.panels.editor.level_tools.job.running() {
        let lt = &mut app.panels.editor.level_tools;
        lt.settings_for = scene.id.clone();
        lt.settings = None;
        lt.settings_edit = None;
        start_job(app, "settings_get", "Reading level settings", "tools.level_settings", vec!["get".into(), scene.id.clone(), "--mod".into(), mod_dir.clone()]);
    }
    // the map name is in the header, so the user sees it (and finds where to change it) without opening the section
    let title = match app.panels.editor.level_tools.settings.as_ref().map(|s| s.name.clone()).filter(|n| !n.is_empty()) {
        Some(n) => format!("Level settings \u{00b7} {n}"),
        None => "Level settings".to_string(),
    };
    egui::CollapsingHeader::new(egui::RichText::new(title).strong()).id_salt("level_settings").default_open(true).show(ui, |ui| {
        ui.label(theme::faint_label(
            "Stored outside the level file: the map title (bottom screen, ui/common_*.pack), the map type (town / dungeon / field ...: whether monsters appear, which camera) and the region (whose characters and dialogue the level uses), in syscmn/level_map. Values shown are the mod's (mod/) when it changed them.",
        ));
        let busy = app.panels.editor.level_tools.job.running();
        let lt = &mut app.panels.editor.level_tools;
        let (Some(orig), Some(edit)) = (lt.settings.clone(), lt.settings_edit.as_mut()) else {
            ui.label(theme::faint_label(if busy { "Reading\u{2026}" } else { "Not read yet." }));
            return;
        };
        ui.horizontal(|ui| {
            ui.add_sized([86.0, 18.0], egui::Label::new(theme::dim_label("Map name")));
            ui.add(egui::TextEdit::singleline(&mut edit.name).desired_width(220.0)).on_hover_text(
                "The title of the bottom-screen map. Any length: the new text is added to the file and the level's entries point at it (a longer name than the old one is not checked in the emulator yet).",
            );
        });
        ui.horizontal(|ui| {
            ui.add_sized([86.0, 18.0], egui::Label::new(theme::dim_label("Map type")));
            let label = |t: i64| format!("{} ({t})", super::super::level_kind::type_name(t as u8).0);
            egui::ComboBox::from_id_salt("map_type_pick").selected_text(label(edit.map_type)).show_ui(ui, |ui| {
                for t in 0..=11i64 {
                    ui.selectable_value(&mut edit.map_type, t, label(t));
                }
            });
        });
        ui.horizontal(|ui| {
            ui.add_sized([86.0, 18.0], egui::Label::new(theme::dim_label("Region")));
            ui.add(egui::DragValue::new(&mut edit.region).range(0..=255))
                .on_hover_text("param/region/r<N>: the npc_list and npc_ie (characters and their dialogue) the level's actors are looked up in");
        });
        ui.label(theme::faint_label(format!("level_map id {}", orig.map_id)));
        let dirty = *edit != orig;
        let mut args = vec!["set".to_string(), scene.id.clone(), "--mod".into(), mod_dir.clone()];
        if edit.name != orig.name {
            args.extend(["--name".into(), edit.name.clone()]);
        }
        if edit.region != orig.region {
            args.extend(["--region".into(), edit.region.to_string()]);
        }
        if edit.map_type != orig.map_type {
            args.extend(["--map-type".into(), edit.map_type.to_string()]);
        }
        let can = dirty && !busy && !edit.name.trim().is_empty();
        let mut go = false;
        let mut revert = false;
        ui.horizontal(|ui| {
            go = ui.add_enabled(can, egui::Button::new("Apply to mod")).clicked();
            revert = ui.add_enabled(dirty, egui::Button::new("Revert")).clicked();
        });
        if revert {
            lt.settings_edit = Some(orig);
        }
        if go {
            start_job(app, "settings", "Writing level settings", "tools.level_settings", args);
        }
        job_status(app, ui, "settings");
    });
    ui.add_space(6.0);
}

/// game_assets/maps/slot_info.json (tools/slot_info.py), re-read when the file changes.
pub(super) fn slot_info(root: &std::path::Path) -> std::collections::HashMap<String, serde_json::Value> {
    static CACHE: std::sync::Mutex<Option<(std::time::SystemTime, std::collections::HashMap<String, serde_json::Value>)>> = std::sync::Mutex::new(None);
    let path = root.join("game_assets/maps/slot_info.json");
    let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().is_none_or(|(t, _)| *t != stamp) {
        let map = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<std::collections::HashMap<String, serde_json::Value>>(&t).ok())
            .unwrap_or_default();
        *guard = Some((stamp, map));
    }
    guard.as_ref().map(|(_, m)| m.clone()).unwrap_or_default()
}

/// (0 free, 1 unknown, 2 risky) and why, for the clone slot list.
pub(super) fn slot_rank(v: Option<&serde_json::Value>) -> (u8, String) {
    let Some(v) = v else { return (1, "not indexed (run tools/slot_info.py)".into()) };
    let mut why = Vec::new();
    if v["taken"].as_bool() == Some(true) {
        why.push("already used by the mod".to_string());
    }
    if v["own_bg"].as_bool() == Some(false) {
        why.push("no background pack of its own".to_string());
    }
    let ex = v["exits_in"].as_u64().unwrap_or(0);
    if ex > 0 {
        why.push(format!("{ex} exit(s) lead here"));
    }
    let sc = v["script_checks"].as_u64().unwrap_or(0);
    if sc > 0 {
        why.push(format!("{sc} script check(s): story events may run here"));
    }
    if why.is_empty() {
        (0, "free: no exit leads here, no script uses it".into())
    } else {
        (2, why.join(", "))
    }
}

/// Clone dialog: build the slot's background model from an OBJ (tools/level_model.py on the church donor).
pub(super) fn model_import_row(p: &mut EditorPanel, ui: &mut egui::Ui, root: &std::path::Path) {
    let lt = &mut p.level_tools;
    if lt.lm_scale <= 0.0 {
        lt.lm_scale = 1.0;
    }
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut lt.lm_obj).hint_text("or build one from a model: path/to/level.obj").desired_width(220.0));
        ui.label("scale");
        ui.add(egui::DragValue::new(&mut lt.lm_scale).speed(0.01).range(0.001..=1000.0))
            .on_hover_text("Model units to game units: 1.7 game units = adult height");
    });
    let busy = lt.job.running();
    if ui
        .add_enabled(!busy && !lt.lm_obj.trim().is_empty(), egui::Button::new("Build model from OBJ"))
        .on_hover_text("One mesh per material, textures from the MTL (map_Kd) or its colours (Kd), vertex colours as baked light (0.5 = unlit). Built on the Heliodor church background, the donor the game loads. Warns about roofs over the walkable area.")
        .clicked()
    {
        let obj = std::path::PathBuf::from(lt.lm_obj.trim());
        let stem = obj.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "level".into());
        let out = root.join("build").join("level_model").join(&stem).join(&stem);
        let args = vec![lt.lm_obj.trim().to_string(), out.to_string_lossy().into_owned(), "--scale".into(), format!("{}", lt.lm_scale)];
        if !lt.job.running() {
            lt.job_kind = "model".into();
            lt.job_msg = "Building the level model\u{2026}".into();
            lt.job.start(root, "Building the level model", "tools.level_model", args, None);
        }
    }
    if !lt.job_msg.is_empty() {
        ui.label(egui::RichText::new(&lt.job_msg).small().color(if lt.job_msg.starts_with("Failed") { theme::ERR } else { theme::TEXT_DIM }));
    }
}

/// Levels that place each character row of a region (game_assets/maps/npc_usage.json, tools/npc_usage.py).
pub(super) fn npc_usage(root: &std::path::Path, region: i32) -> std::collections::HashMap<usize, Vec<String>> {
    static CACHE: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    let doc = CACHE.get_or_init(|| {
        std::fs::read_to_string(root.join("game_assets/maps/npc_usage.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(serde_json::Value::Null)
    });
    doc.get(region.to_string())
        .and_then(|v| v.as_object())
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| Some((k.parse().ok()?, v.as_array()?.iter().filter_map(|s| s.as_str().map(str::to_string)).collect())))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawn(id: &str, key: u32, deleted: bool) -> SceneObject {
        SceneObject {
            id: id.into(),
            kind: "monster_spawn".into(),
            position: [0.0; 3],
            scale: [1.0; 3],
            rotation: [0.0; 3],
            record_offset: "0x100".into(),
            label: String::new(),
            field_offsets: Default::default(),
            shape: 136,
            deleted,
            new_from: None,
            props: vec![Prop {
                name: "key".into(),
                offset: "0x184".into(),
                ty: "u32".into(),
                value: key as i64,
                editable: false,
                hint: String::new(),
            }],
            work: None,
            party_member: None,
            camp_prop: None,
            companion: None,
        }
    }

    #[test]
    fn duplicate_spawn_keys_flagged_ignoring_deleted_and_high_u16() {
        let scene = Scene {
            id: "test".into(),
            source: String::new(),
            background_bch: None,
            objects: vec![
                spawn("a", 0x0100_A12B, false),
                spawn("b", 0x0200_A12B, false),
                spawn("c", 0x0300_A13B, false),
                spawn("d", 0x0400_A13B, true),
            ],
        };
        assert_eq!(duplicate_spawn_key_issues(&scene), vec![(0, 0xA12B), (1, 0xA12B)]);
    }
}
