//! Level events without code (docs/EDITOR_LEVEL_EVENTS_PLAN.md EV4-EV7): cutscene steps, triggers, "visible while" rules,
//! exits that only work after a flag, and the level's battle stage / music.
//!
//! The events of a level are kept in `editor_projects/events/<level>.json` (saved as you edit) and compiled into the area
//! script by `tools/level_events.py` when the level is saved to the mod; battle stage and music go through
//! `tools/level_music.py`. Flags get names in `editor_projects/flags.json`, shared by all levels.
//!
//! UI: a large "Events" window (event list on the left, a When / Only if / Then editor on the right, plus Rules and
//! Flags tabs), short summaries in the inspector of a selected character or exit, and badges over them in the viewport.

use std::collections::{BTreeMap, HashMap, HashSet};

use eframe::egui;
use serde_json::{json, Value};

use super::*;

#[derive(Clone, Default)]
pub struct Bgm {
    pub id: i64,
    /// "Town · Heliodor, Gallopolis"
    pub name: String,
    pub file: String,
    pub wav: Option<String>,
    pub secs: Option<f64>,
}

#[derive(Clone, Default)]
struct BossForm {
    actor: i64,
    exit: Option<(i64, i64)>,
    scenario: i64,
}

#[derive(Default)]
pub struct LevelEvents {
    pub(super) for_level: String,
    pub(super) doc: Option<Value>,
    /// what editor_projects/events/<level>.json holds (the doc is saved there as it changes)
    on_disk: Option<Value>,
    /// the doc as last compiled into mod/ (editor_projects/events/<level>.built.json)
    pub(super) built: Option<Value>,
    building: Option<Value>,
    pub(super) catalog: Option<Value>,
    pub(super) bgm: Vec<Bgm>,
    pub(super) stages: Vec<(i64, String)>,
    pub(super) battle: Option<Value>,
    pub(super) battle_pick: i64,
    /// scenario battle row -> (stage, bgm) as the mod has it
    pub(super) scen: HashMap<i64, (i64, i64)>,
    scen_asked: HashSet<i64>,
    pub(super) music: Option<Value>,
    pub(super) mus_day: i64,
    /// -1 = same as day
    pub(super) mus_night: i64,
    pub(super) mus_story: bool,
    pub(super) job: crate::ui::tool_job::ToolJob,
    pub(super) job_kind: String,
    pub(super) queue: Vec<(String, String, String, Vec<String>)>,
    pub(super) msg: String,
    /// the Events window
    pub(super) window: bool,
    pub(super) sel: Option<usize>,
    /// 0 events, 1 rules, 2 flags
    pub(super) tab: u8,
    /// WAV being previewed
    pub(super) playing: Option<String>,
    boss: Option<BossForm>,
    confirm_delete: Option<usize>,
}

fn events_file(root: &std::path::Path, level: &str) -> std::path::PathBuf {
    root.join("editor_projects").join("events").join(format!("{level}.json"))
}

fn built_file(root: &std::path::Path, level: &str) -> std::path::PathBuf {
    root.join("editor_projects").join("events").join(format!("{level}.built.json"))
}

fn empty_doc() -> Value {
    json!({"events": [], "conditions": [], "exits": []})
}

fn is_empty_doc(v: &Value) -> bool {
    ["events", "conditions", "exits"].iter().all(|k| v[*k].as_array().is_none_or(|a| a.is_empty()))
}

fn read_doc(path: &std::path::Path) -> Option<Value> {
    let mut v = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())?;
    for k in ["events", "conditions", "exits"] {
        if !v[k].is_array() {
            v[k] = json!([]);
        }
    }
    Some(v)
}

pub(super) fn queue(le: &mut LevelEvents, kind: &str, label: &str, module: &str, args: Vec<String>) {
    le.queue.push((kind.into(), label.into(), module.into(), args));
}

pub(super) fn mod_dir(root: &std::path::Path) -> String {
    root.join("mod").to_string_lossy().into_owned()
}

pub(super) fn busy(le: &LevelEvents) -> bool {
    le.job.running() || !le.queue.is_empty()
}

/// Events of the level that are not compiled into mod/ yet.
pub(super) fn events_pending(le: &LevelEvents) -> bool {
    le.doc.is_some() && le.doc != le.built
}

/// Battle steps whose stage / music differ from the mod's scenario_battle rows: (row, stage, bgm).
pub(super) fn scenario_changes(le: &LevelEvents) -> Vec<(i64, i64, i64)> {
    let mut out: Vec<(i64, i64, i64)> = Vec::new();
    fn walk(v: &Value, f: &mut dyn FnMut(&Value)) {
        if let Some(a) = v.as_array() {
            for s in a {
                f(s);
                for b in ["yes", "no", "then", "else"] {
                    walk(&s[b], f);
                }
            }
        }
    }
    if let Some(doc) = &le.doc {
        for e in doc["events"].as_array().into_iter().flatten() {
            walk(&e["steps"], &mut |s| {
                if s["do"] != "battle" {
                    return;
                }
                let row = s["scenario"].as_i64().unwrap_or(304);
                let Some(&(st, bg)) = le.scen.get(&row) else { return };
                let (ns, nb) = (s["stage"].as_i64().unwrap_or(st), s["bgm"].as_i64().unwrap_or(bg));
                if (ns, nb) != (st, bg) && !out.iter().any(|o| o.0 == row) {
                    out.push((row, ns, nb));
                }
            });
        }
    }
    out
}

pub(super) fn poll(app: &mut ViewerApp, ctx: &egui::Context) {
    let root = app.dirs.root.clone();
    let le = &mut app.panels.editor.level_events;
    // the doc is the project file: keep it on disk as it changes
    if !le.for_level.is_empty() && le.doc.is_some() && le.doc != le.on_disk {
        let path = events_file(&root, &le.for_level);
        if let Some(p) = path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        if std::fs::write(&path, serde_json::to_string_pretty(le.doc.as_ref().unwrap_or(&Value::Null)).unwrap_or_default()).is_ok() {
            le.on_disk = le.doc.clone();
        }
    }
    if le.playing.is_some() && !crate::ui::panels::audio::preview_playing() {
        le.playing = None;
    }
    if le.job.running() {
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    } else if !le.queue.is_empty() {
        let (kind, label, module, args) = le.queue.remove(0);
        le.job_kind = kind;
        le.job.start(&root, &label, &module, args, None);
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }
    let Some(res) = le.job.poll() else { return };
    let kind = std::mem::take(&mut le.job_kind);
    if !res.ok {
        let why = res.stderr.lines().rev().find(|l| !l.trim().is_empty()).map(str::to_string).unwrap_or_else(|| res.summary());
        le.msg = format!("Failed: {why}");
        if kind == "build" || kind == "check" {
            le.building = None;
        }
        return;
    }
    let last = res.stdout.lines().rev().find(|l| l.trim_start().starts_with('{') || l.trim_start().starts_with('[')).unwrap_or("").to_string();
    let Ok(v) = serde_json::from_str::<Value>(&last) else { return };
    match kind.as_str() {
        "catalog" => le.catalog = Some(v),
        "bgm" => {
            le.bgm = v.as_array().map(|a| a.iter().map(bgm_entry).collect()).unwrap_or_default();
        }
        "stages" => {
            le.stages = v
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|s| {
                            let lv = s["level"].as_str().unwrap_or("");
                            // a battle background is a level of its own with no place name: name it after where it is seen
                            let places: Vec<&str> = s["places"].as_array().map(|a| a.iter().filter_map(|p| p.as_str()).take(2).collect()).unwrap_or_default();
                            let name = if places.is_empty() { crate::ui::panels::level_kind::readable_level(lv, false) } else { places.join(", ") };
                            (s["id"].as_i64().unwrap_or(0), name)
                        })
                        .collect::<Vec<(i64, String)>>()
                })
                .unwrap_or_default();
            // the same place twice: tell them apart by the level they come from
            let levels: HashMap<i64, String> = v.as_array().into_iter().flatten().filter_map(|s| Some((s["id"].as_i64()?, s["level"].as_str()?.to_string()))).collect();
            let names: Vec<String> = le.stages.iter().map(|s| s.1.clone()).collect();
            for (id, name) in le.stages.iter_mut() {
                if names.iter().filter(|n| *n == name).count() > 1 {
                    if let Some(l) = levels.get(id) {
                        *name = format!("{name} \u{b7} {}", crate::ui::panels::level_kind::readable_level(l, true));
                    }
                }
            }
        }
        "battle" | "battle_set" => {
            le.battle_pick = v["stage"].as_i64().unwrap_or(0);
            if kind == "battle_set" {
                le.msg = "Battle stage saved.".into();
                app.panels.editor.collision_for.clear();
            }
            app.panels.editor.level_events.battle = Some(v);
        }
        "scen" | "scen_set" => {
            if let Some(row) = v["row"].as_i64() {
                le.scen.insert(row, (v["stage"].as_i64().unwrap_or(0), v["bgm"].as_i64().unwrap_or(0)));
            }
            if kind == "scen_set" {
                le.msg = format!("Battle #{} saved.", v["row"]);
            }
        }
        "music" | "music_set" => {
            le.mus_day = v["bgm"].as_i64().unwrap_or(0);
            le.mus_night = v["night"].as_i64().unwrap_or(-1);
            if kind == "music_set" {
                le.msg = "Level music saved.".into();
            }
            le.music = Some(v);
        }
        "build" | "check" => {
            let n = v["events"].as_i64().unwrap_or(0);
            if v["staged"].as_bool() == Some(true) {
                if let Some(b) = le.building.take() {
                    let _ = std::fs::write(built_file(&root, &le.for_level), serde_json::to_string_pretty(&b).unwrap_or_default());
                    le.built = Some(b);
                }
                le.msg = format!("Events saved into the game ({n} in this area).");
            } else {
                le.building = None;
                le.msg = format!("Check passed: the area script compiles with {n} event{}.", if n == 1 { "" } else { "s" });
            }
        }
        _ => {}
    }
}

fn bgm_entry(t: &Value) -> Bgm {
    let file = t["file"].as_str().unwrap_or("?").to_string();
    let kind = t["kind"].as_str().unwrap_or("");
    let places: Vec<String> = t["places"].as_array().map(|a| a.iter().filter_map(|p| p.as_str().map(str::to_string)).take(2).collect()).unwrap_or_default();
    let mut kind_name = match kind {
        "" => String::new(),
        k => {
            let mut c = k.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    };
    if kind_name == "Event" {
        kind_name = "Cutscene".into();
    }
    let name = match (kind_name.is_empty(), places.is_empty()) {
        (true, _) => file.trim_start_matches("BGM_").to_string(),
        (false, true) => format!("{kind_name} {}", file.trim_start_matches("BGM_").trim_start_matches(|c: char| c.is_ascii_alphabetic())),
        (false, false) => format!("{kind_name} \u{b7} {}", places.join(", ")),
    };
    Bgm { id: t["id"].as_i64().unwrap_or(0), name, file, wav: t["wav"].as_str().map(str::to_string), secs: t["seconds"].as_f64() }
}

// ------------------------------------------------------------------------------------------------------------ flags
static FLAGS: std::sync::Mutex<Option<BTreeMap<i64, String>>> = std::sync::Mutex::new(None);

fn flags_path(root: &std::path::Path) -> std::path::PathBuf {
    root.join("editor_projects").join("flags.json")
}

/// Names the user gave to game flags (editor_projects/flags.json), shared by every level.
pub(super) fn flag_names(root: &std::path::Path) -> BTreeMap<i64, String> {
    let mut g = FLAGS.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        let m = std::fs::read_to_string(flags_path(root))
            .ok()
            .and_then(|t| serde_json::from_str::<BTreeMap<String, String>>(&t).ok())
            .map(|m| m.into_iter().filter_map(|(k, v)| Some((k.parse().ok()?, v))).collect())
            .unwrap_or_default();
        *g = Some(m);
    }
    g.clone().unwrap_or_default()
}

pub(super) fn set_flag_name(root: &std::path::Path, id: i64, name: &str) {
    let mut m = flag_names(root);
    if name.trim().is_empty() {
        m.remove(&id);
    } else {
        m.insert(id, name.to_string());
    }
    let out: BTreeMap<String, String> = m.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
    let _ = std::fs::create_dir_all(root.join("editor_projects"));
    let _ = std::fs::write(flags_path(root), serde_json::to_string_pretty(&out).unwrap_or_default());
    *FLAGS.lock().unwrap_or_else(|e| e.into_inner()) = Some(m);
}

/// A flag no retail script uses and no other named flag has, named `name`.
pub(super) fn new_flag(root: &std::path::Path, name: &str) -> i64 {
    let names = flag_names(root);
    let used = flags_in_events(root);
    let id = free_flags(root).into_iter().find(|f| !names.contains_key(f) && !used.contains(f)).unwrap_or(900);
    set_flag_name(root, id, name);
    id
}

/// Flags the events of any level already use (editor_projects/events/*.json), named or not.
fn flags_in_events(root: &std::path::Path) -> HashSet<i64> {
    fn walk(v: &Value, out: &mut HashSet<i64>) {
        match v {
            Value::Object(o) => {
                for k in ["flag", "win_flag"] {
                    if let Some(f) = o.get(k).and_then(|x| x.as_i64()) {
                        out.insert(f);
                    }
                }
                o.values().for_each(|x| walk(x, out));
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = HashSet::new();
    for e in std::fs::read_dir(root.join("editor_projects").join("events")).into_iter().flatten().flatten() {
        if let Some(v) = std::fs::read_to_string(e.path()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            walk(&v, &mut out);
        }
    }
    out
}

/// game_assets/maps/free_flags.json (tools/free_flags.py): flag ids no retail script reads or writes, highest first.
pub(super) fn free_flags(root: &std::path::Path) -> Vec<i64> {
    static CACHE: std::sync::OnceLock<Vec<i64>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            std::fs::read_to_string(root.join("game_assets/maps/free_flags.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .and_then(|v| v["free"].as_array().map(|a| a.iter().filter_map(|x| x.as_i64()).collect()))
                .unwrap_or_default()
        })
        .clone()
}

// -------------------------------------------------------------------------------------------------------- pickers
/// Names for pickers: the level's characters (entity id -> label), exits (map, locator, label), music, stages, flags.
pub(super) struct Ctx {
    pub(super) actors: Vec<(i64, String)>,
    pub(super) exits: Vec<(i64, i64, String)>,
    pub(super) bgm: Vec<Bgm>,
    pub(super) stages: Vec<(i64, String)>,
    steps: Value,
    free: Vec<i64>,
    pub(super) flags: BTreeMap<i64, String>,
    root: std::path::PathBuf,
    scen: HashMap<i64, (i64, i64)>,
    /// scenario rows a battle step shows that are not read yet
    need_scen: std::cell::RefCell<Vec<i64>>,
    playing: std::cell::RefCell<Option<Option<String>>>,
    now_playing: Option<String>,
}

pub(super) fn scene_ctx(le: &LevelEvents, scene: &Scene, root: &std::path::Path) -> Ctx {
    let mut actors: Vec<(i64, String)> = vec![(0, "Hero".into())];
    let mut exits = Vec::new();
    for (i, o) in scene.objects.iter().enumerate() {
        if o.deleted {
            continue;
        }
        let p = |n: &str| o.props.iter().find(|p| p.name == n).map(|p| p.value);
        if o.kind == "actor" {
            if let Some(id) = p("entity id") {
                if !actors.iter().any(|(a, _)| *a == id) {
                    actors.push((id, object_label(i, o)));
                }
            }
        } else if o.kind == "exit" {
            if let (Some(m), Some(l)) = (p("destination map"), p("locator")) {
                exits.push((m, l, object_label(i, o)));
            }
        }
    }
    Ctx {
        actors,
        exits,
        bgm: le.bgm.clone(),
        stages: le.stages.clone(),
        steps: le.catalog.as_ref().map(|c| c["steps"].clone()).unwrap_or(Value::Null),
        free: free_flags(root),
        flags: flag_names(root),
        root: root.to_path_buf(),
        scen: le.scen.clone(),
        need_scen: Default::default(),
        playing: Default::default(),
        now_playing: le.playing.clone(),
    }
}

/// After drawing with a Ctx: read battle rows it needed, start / stop music previews.
fn after_ctx(le: &mut LevelEvents, ctx: Ctx) {
    let root = ctx.root.clone();
    for row in ctx.need_scen.take() {
        if le.scen_asked.insert(row) {
            queue(le, "scen", "Reading battle", "tools.level_music", vec!["scenario-get".into(), row.to_string(), "--mod".into(), mod_dir(&root)]);
        }
    }
    if let Some(p) = ctx.playing.take() {
        play(le, &root, p);
    }
}

pub(super) fn play(le: &mut LevelEvents, root: &std::path::Path, wav: Option<String>) {
    crate::ui::panels::audio::preview_stop();
    le.playing = None;
    if let Some(w) = wav {
        if crate::ui::panels::audio::preview_play(&root.join(&w)) {
            le.playing = Some(w);
        }
    }
}

pub(super) fn actor_name(ctx: &Ctx, id: i64) -> String {
    ctx.actors.iter().find(|(a, _)| *a == id).map(|(_, n)| n.clone()).unwrap_or_else(|| format!("character {id}"))
}

fn exit_name(ctx: &Ctx, m: i64, l: i64) -> String {
    ctx.exits.iter().find(|(em, el, _)| *em == m && *el == l).map(|(_, _, n)| n.clone()).unwrap_or_else(|| {
        let to = map_name(m).map(|n| crate::ui::panels::level_kind::readable_level(&n, false)).unwrap_or_else(|| format!("map {m}"));
        format!("exit to {to}")
    })
}

pub(super) fn flag_label(ctx: &Ctx, id: i64) -> String {
    ctx.flags.get(&id).cloned().unwrap_or_else(|| format!("flag {id}"))
}

/// The flag's name inside a sentence, in quotes.
fn flag_q(ctx: &Ctx, id: i64) -> String {
    match ctx.flags.get(&id) {
        Some(n) => format!("\u{201c}{n}\u{201d}"),
        None => format!("flag {id}"),
    }
}

pub(super) fn bgm_name(bgm: &[Bgm], id: i64) -> String {
    bgm.iter().find(|b| b.id == id).map(|b| b.name.clone()).unwrap_or_else(|| format!("music {id}"))
}

pub(super) fn stage_name(stages: &[(i64, String)], id: i64) -> String {
    if id == 65535 {
        return "no battles".into();
    }
    stages.iter().find(|(i, _)| *i == id).map(|(_, n)| n.clone()).unwrap_or_else(|| format!("stage {id}"))
}

fn secs(frames: &Value) -> String {
    let f = frames.as_f64().unwrap_or(0.0) / 30.0;
    if f >= 10.0 {
        format!("{f:.0} s")
    } else {
        format!("{f:.1} s")
    }
}

fn label_cell(ui: &mut egui::Ui, text: &str) {
    ui.allocate_ui_with_layout(egui::vec2(96.0, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.set_min_width(96.0);
        ui.label(theme::dim_label(text));
    });
}

/// A searchable pick list in a popup. `items` = (id, label, tooltip).
fn search_pick(ui: &mut egui::Ui, salt: impl std::hash::Hash + std::fmt::Debug, selected: String, width: f32, items: &[(i64, String, String)], cur: &mut i64) -> bool {
    let mut changed = false;
    let id = ui.make_persistent_id(("search_pick", &salt));
    egui::ComboBox::from_id_salt(("sp", salt)).selected_text(selected).width(width).height(320.0).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show_ui(ui, |ui| {
        let mut q: String = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        let r = ui.add(egui::TextEdit::singleline(&mut q).hint_text("Search\u{2026}").desired_width(f32::INFINITY));
        if q.is_empty() {
            r.request_focus();
        }
        let ql = q.to_lowercase();
        for (v, label, tip) in items {
            if !ql.is_empty() && !label.to_lowercase().contains(&ql) && !tip.to_lowercase().contains(&ql) {
                continue;
            }
            let mut b = ui.selectable_label(*cur == *v, label);
            if !tip.is_empty() {
                b = b.on_hover_text(tip);
            }
            if b.clicked() {
                *cur = *v;
                changed = true;
                ui.close();
            }
        }
        ui.data_mut(|d| d.insert_temp(id, q));
    });
    changed
}

pub(super) fn search_pick_for(ui: &mut egui::Ui, salt: &str, selected: String, width: f32, items: &[(i64, String, String)], cur: &mut i64) -> bool {
    search_pick(ui, ("card", salt), selected, width, items, cur)
}

pub(super) fn bgm_items(bgm: &[Bgm]) -> Vec<(i64, String, String)> {
    bgm.iter()
        .map(|b| {
            let len = b.secs.map(|s| format!(", {}:{:02}", (s as i64) / 60, (s as i64) % 60)).unwrap_or_default();
            (b.id, b.name.clone(), format!("{}{len}", b.file))
        })
        .collect()
}

/// Music picker with a play / stop button. Returns true when the pick changed.
pub(super) fn bgm_pick(ui: &mut egui::Ui, bgm: &[Bgm], cur: &mut i64, salt: &str, playing: &Option<String>, play: &mut Option<Option<String>>) -> bool {
    let changed = search_pick(ui, ("bgm", salt), bgm_name(bgm, *cur), 210.0, &bgm_items(bgm), cur);
    play_button(ui, bgm, *cur, playing, play);
    changed
}

pub(super) fn play_button(ui: &mut egui::Ui, bgm: &[Bgm], cur: i64, playing: &Option<String>, play: &mut Option<Option<String>>) {
    use crate::ui::icons::{icon_button, Icon};
    let wav = bgm.iter().find(|b| b.id == cur).and_then(|b| b.wav.clone());
    let on = wav.is_some() && *playing == wav;
    if icon_button(ui, if on { Icon::Stop } else { Icon::Play }, on, wav.is_some(), if on { "Stop" } else { "Listen" }).clicked() {
        *play = Some(if on { None } else { wav });
    }
}

fn actor_pick(ui: &mut egui::Ui, ctx: &Ctx, cur: &mut i64, salt: &str) -> bool {
    let items: Vec<(i64, String, String)> = ctx.actors.iter().map(|(id, n)| (*id, n.clone(), if *id == 0 { String::new() } else { format!("character {id}") })).collect();
    search_pick(ui, ("actor", salt), actor_name(ctx, *cur), 200.0, &items, cur)
}

fn exit_pick(ui: &mut egui::Ui, ctx: &Ctx, m: &mut i64, l: &mut i64, salt: &str) -> bool {
    let mut changed = false;
    egui::ComboBox::from_id_salt(("exit_pick", salt)).selected_text(exit_name(ctx, *m, *l)).width(220.0).show_ui(ui, |ui| {
        if ctx.exits.is_empty() {
            ui.label(theme::faint_label("This level has no exits."));
        }
        for (em, el, n) in &ctx.exits {
            if ui.selectable_label(*em == *m && *el == *l, n).clicked() {
                (*m, *l) = (*em, *el);
                changed = true;
            }
        }
    });
    changed
}

/// Flag picker: named flags first, "New flag" picks one no retail script uses; the current flag can be renamed in place.
pub(super) fn flag_pick(ui: &mut egui::Ui, ctx: &Ctx, n: &mut i64, salt: &str) -> bool {
    let mut changed = false;
    let r = egui::ComboBox::from_id_salt(("flag_pick", salt))
        .selected_text(egui::RichText::new(flag_label(ctx, *n)).color(if ctx.flags.contains_key(n) { theme::TEXT } else { theme::TEXT_DIM }))
        .width(180.0)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show_ui(ui, |ui| {
            ui.set_min_width(240.0);
            if *n > 0 {
                ui.label(theme::dim_label(format!("Name of flag {n}")));
                let mut name = ctx.flags.get(n).cloned().unwrap_or_default();
                if ui.add(egui::TextEdit::singleline(&mut name).hint_text("e.g. Dragon defeated").desired_width(f32::INFINITY)).changed() {
                    set_flag_name(&ctx.root, *n, &name);
                }
                ui.separator();
            }
            if ui.button("+ New flag").on_hover_text("Takes a flag no retail script uses, so story events are not affected").clicked() {
                *n = new_flag(&ctx.root, &format!("New flag {}", ctx.flags.len() + 1));
                changed = true;
            }
            if !ctx.flags.is_empty() {
                ui.add_space(4.0);
                ui.label(theme::faint_label("Your flags"));
                egui::ScrollArea::vertical().max_height(200.0).id_salt(("flag_list", salt)).show(ui, |ui| {
                    for (id, name) in &ctx.flags {
                        if ui.selectable_label(*n == *id, name).on_hover_text(format!("flag {id}")).clicked() {
                            *n = *id;
                            changed = true;
                            ui.close();
                        }
                    }
                });
            }
            ui.add_space(4.0);
            egui::CollapsingHeader::new(theme::faint_label("A game flag by number")).id_salt(("flag_num", salt)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    changed |= ui.add(egui::DragValue::new(n).range(0..=4095).prefix("flag ")).changed();
                    if *n > 0 && !ctx.free.contains(n) && !ctx.flags.contains_key(n) {
                        ui.label(egui::RichText::new("used by the story").small().color(theme::WARN))
                            .on_hover_text("Retail scripts read or write this flag; changing it can change story events");
                    }
                });
            });
        });
    r.response.on_hover_text(format!("flag {n}"));
    changed
}

// ----------------------------------------------------------------------------------------------------- conditions
const COND_MODES: [(&str, &str); 6] = [("on", "is on"), ("off", "is off"), ("eq", "equals"), ("ge", "is at least"), ("lt", "is below"), ("ne", "is not")];

fn cond_mode(c: &Value) -> &'static str {
    let v = c["value"].as_i64().unwrap_or(0);
    match (c["op"].as_str().unwrap_or("=="), v) {
        ("!=", 0) | (">", 0) => "on",
        ("==", 0) => "off",
        ("==", _) => "eq",
        (">=", _) | (">", _) => "ge",
        ("<", _) | ("<=", _) => "lt",
        _ => "ne",
    }
}

fn cond_phrase(ctx: &Ctx, c: &Value) -> String {
    let f = flag_q(ctx, c["flag"].as_i64().unwrap_or(0));
    let v = c["value"].as_i64().unwrap_or(0);
    match cond_mode(c) {
        "on" => format!("{f} is on"),
        "off" => format!("{f} is off"),
        "eq" => format!("{f} = {v}"),
        "ge" => format!("{f} \u{2265} {v}"),
        "lt" => format!("{f} < {v}"),
        _ => format!("{f} \u{2260} {v}"),
    }
}

pub(super) fn cond_text(ctx: &Ctx, c: &Value) -> String {
    let parts: Vec<String> = c.as_array().map(|a| a.iter().map(|x| cond_phrase(ctx, x)).collect()).unwrap_or_default();
    if parts.is_empty() {
        "always".into()
    } else {
        parts.join(" and ")
    }
}

/// "[flag] [is on]" on one line.
fn cond_row(ui: &mut egui::Ui, ctx: &Ctx, c: &mut Value, salt: &str) -> bool {
    let mut changed = false;
    let mut f = c["flag"].as_i64().unwrap_or(0);
    changed |= flag_pick(ui, ctx, &mut f, salt);
    c["flag"] = json!(f);
    let mode = cond_mode(c);
    let mut pick = mode;
    egui::ComboBox::from_id_salt(("cond_mode", salt)).selected_text(COND_MODES.iter().find(|m| m.0 == mode).map(|m| m.1).unwrap_or("")).width(84.0).show_ui(ui, |ui| {
        for (k, label) in COND_MODES {
            ui.selectable_value(&mut pick, k, label);
        }
    });
    if pick != mode {
        let v = c["value"].as_i64().unwrap_or(0).max(1);
        let (op, val) = match pick {
            "on" => ("!=", 0),
            "off" => ("==", 0),
            "eq" => ("==", v),
            "ge" => (">=", v),
            "lt" => ("<", v),
            _ => ("!=", v),
        };
        c["op"] = json!(op);
        c["value"] = json!(val);
        changed = true;
    }
    if !matches!(pick, "on" | "off") {
        let mut v = c["value"].as_i64().unwrap_or(0);
        changed |= ui.add(egui::DragValue::new(&mut v).range(0..=255)).changed();
        c["value"] = json!(v);
    }
    changed
}

/// Conditions joined by "and"; `empty` is shown when there are none.
pub(super) fn conds_ui(ui: &mut egui::Ui, ctx: &Ctx, conds: &mut Value, salt: &str, empty: &str) -> bool {
    use crate::ui::icons::{icon_button, Icon};
    if !conds.is_array() {
        *conds = json!([]);
    }
    let mut changed = false;
    let n = conds.as_array().map(|a| a.len()).unwrap_or(0);
    let mut del = None;
    if n == 0 {
        ui.label(theme::faint_label(empty));
    }
    for i in 0..n {
        ui.horizontal(|ui| {
            if i > 0 {
                ui.label(theme::faint_label("and"));
            }
            changed |= cond_row(ui, ctx, &mut conds[i], &format!("{salt}/c{i}"));
            if icon_button(ui, Icon::Delete, false, true, "Remove this condition").clicked() {
                del = Some(i);
            }
        });
    }
    if let Some(i) = del {
        conds.as_array_mut().map(|a| a.remove(i));
        changed = true;
    }
    if ui.small_button(if n == 0 { "+ Add a condition" } else { "+ and\u{2026}" }).clicked() {
        let first = ctx.flags.keys().next().copied().unwrap_or(0);
        conds.as_array_mut().map(|a| a.push(json!({"flag": first, "op": "!=", "value": 0})));
        changed = true;
    }
    changed
}

// ---------------------------------------------------------------------------------------------------------- steps
const STEP_GROUPS: &[(&str, &[&str])] = &[
    ("Talk", &["say", "ask"]),
    ("Camera & screen", &["shake", "zoom", "flash", "fade_out", "fade_in", "screen_effect"]),
    ("Sound", &["music", "sound", "stop_music"]),
    ("Characters", &["turn", "show", "hide"]),
    ("Game", &["battle", "set_flag", "give_item", "warp", "wait"]),
    ("Logic", &["if", "script"]),
];

fn step_color(kind: &str) -> egui::Color32 {
    let g = STEP_GROUPS.iter().position(|(_, ks)| ks.contains(&kind)).unwrap_or(5);
    [
        egui::Color32::from_rgb(0x6d, 0xb3, 0xf2),
        egui::Color32::from_rgb(0xc7, 0x92, 0xea),
        egui::Color32::from_rgb(0x5e, 0xc9, 0x8a),
        egui::Color32::from_rgb(0xe8, 0xb8, 0x4b),
        egui::Color32::from_rgb(0xf0, 0x8a, 0x5d),
        egui::Color32::from_rgb(0x9a, 0xa2, 0xb1),
    ][g]
}

fn step_label(kind: &str) -> &'static str {
    match kind {
        "say" => "Character speaks",
        "ask" => "Ask yes or no",
        "shake" => "Shake the camera",
        "zoom" => "Zoom the camera",
        "flash" => "Flash the screen white",
        "fade_out" => "Fade to black",
        "fade_in" => "Fade back in",
        "screen_effect" => "Screen effect (sepia)",
        "music" => "Play music",
        "sound" => "Play a sound effect",
        "stop_music" => "Stop the music",
        "turn" => "Turn to face someone",
        "show" => "Show a character",
        "hide" => "Hide a character",
        "battle" => "Start a battle",
        "set_flag" => "Turn a flag on or off",
        "give_item" => "Give an item",
        "warp" => "Go to another level",
        "wait" => "Wait",
        "if" => "If a flag\u{2026} (branch)",
        "script" => "Script line (expert)",
        _ => "Step",
    }
}

fn default_step(ctx: &Ctx, kind: &str) -> Value {
    let mut s = json!({"do": kind});
    if let Some(fields) = ctx.steps[kind]["fields"].as_object() {
        for (k, spec) in fields {
            s[k] = spec[1].clone();
        }
    }
    if let Some(br) = ctx.steps[kind]["branches"].as_array() {
        for b in br.iter().filter_map(|b| b.as_str()) {
            s[b] = json!([]);
        }
    }
    let npc = ctx.actors.get(1).map(|a| a.0).unwrap_or(0);
    match kind {
        "say" | "ask" | "show" | "hide" => s["actor"] = json!(npc),
        "turn" => s["who"] = json!(npc),
        "if" => {
            s["flag"] = json!(ctx.flags.keys().next().copied().unwrap_or(0));
            s["op"] = json!("!=");
            s["value"] = json!(0);
        }
        "set_flag" | "battle" => {
            let k = if kind == "battle" { "win_flag" } else { "flag" };
            s[k] = json!(ctx.flags.keys().next().copied().unwrap_or(0));
        }
        _ => {}
    }
    s
}

/// One readable sentence per step.
fn step_sentence(ctx: &Ctx, s: &Value) -> String {
    let kind = s["do"].as_str().unwrap_or("?");
    let a = |k: &str| actor_name(ctx, s[k].as_i64().unwrap_or(0));
    match kind {
        "say" => match s["block"].as_str().filter(|b| !b.is_empty()) {
            Some(b) => format!("{} says \u{201c}{b}\u{201d}", a("actor")),
            None => format!("{} speaks", a("actor")),
        },
        "ask" => format!("{} asks a yes / no question", a("actor")),
        "shake" => {
            let p = s["power"].as_f64().unwrap_or(0.3);
            let w = if p < 0.2 { "lightly" } else if p < 0.5 { "" } else { "hard" };
            format!("Shake the camera {w} for {}", secs(&s["frames"])).replace("  ", " ")
        }
        "zoom" => format!("Zoom the camera to {} over {}", s["zoom"], secs(&s["frames"])),
        "flash" => "Flash the screen white".into(),
        "fade_out" => format!("Fade to black ({})", secs(&s["frames"])),
        "fade_in" => format!("Fade back in ({})", secs(&s["frames"])),
        "screen_effect" => match s["effect"].as_i64() {
            Some(2) => "Turn the screen sepia".into(),
            Some(0) | Some(255) => "Turn the screen effect off".into(),
            e => format!("Screen effect {}", e.unwrap_or(0)),
        },
        "music" => format!("Play {}", bgm_name(&ctx.bgm, s["bgm"].as_i64().unwrap_or(0))),
        "sound" => format!("Play sound effect {}", s["se"]),
        "stop_music" => format!("Fade the music out ({})", secs(&s["frames"])),
        "turn" => format!("{} turns to {}", a("who"), a("to")),
        "show" => format!("Show {}", a("actor")),
        "hide" => format!("Hide {}", a("actor")),
        "battle" => {
            let w = s["win_flag"].as_i64().unwrap_or(0);
            let tail = if w > 0 { format!(" \u{b7} a win turns {} on", flag_q(ctx, w)) } else { String::new() };
            format!("Fight battle #{}{tail}", s["scenario"])
        }
        "set_flag" => match s["value"].as_i64().unwrap_or(1) {
            0 => format!("Turn {} off", flag_q(ctx, s["flag"].as_i64().unwrap_or(0))),
            1 => format!("Turn {} on", flag_q(ctx, s["flag"].as_i64().unwrap_or(0))),
            v => format!("Set {} to {v}", flag_q(ctx, s["flag"].as_i64().unwrap_or(0))),
        },
        "give_item" => {
            let n = s["count"].as_i64().unwrap_or(1);
            let item = item_name(s["item"].as_i64().unwrap_or(0) as u32);
            if n == 1 {
                format!("Give the hero {item}")
            } else {
                format!("Give the hero {n} \u{d7} {item}")
            }
        }
        "warp" => format!("Go to {}", map_name(s["map"].as_i64().unwrap_or(-1)).map(|n| crate::ui::panels::level_kind::readable_level(&n, false)).unwrap_or_else(|| "another level".into())),
        "wait" => format!("Wait {}", secs(&s["frames"])),
        "if" => format!("If {}", cond_phrase(ctx, s)),
        "script" => format!("Script: {}", s["code"].as_str().unwrap_or("")),
        _ => kind.to_string(),
    }
}

fn field_label(kind: &str, key: &str, fallback: &str) -> String {
    match (kind, key) {
        ("say" | "ask", "actor") => "Who",
        ("say", "block") => "Dialogue block",
        ("turn", "who") => "Who",
        ("turn", "to") => "Faces",
        (_, "frames") if kind == "zoom" => "Over",
        (_, "frames") if kind == "stop_music" => "Fade out over",
        (_, "frames") if kind == "screen_effect" => "Fade over",
        (_, "frames") => "Duration",
        ("shake", "power") => "Strength",
        ("shake", "speed") => "Speed",
        ("set_flag", "flag") => "Flag",
        ("set_flag", "value") => "Turn it",
        ("give_item", "item") => "Item",
        ("give_item", "count") => "How many",
        ("battle", "scenario") => "Battle #",
        ("battle", "win_flag") => "Winning turns on",
        ("warp", "map") => "Level",
        ("warp", "locator") => "Arrive at",
        ("sound", "se") => "Sound",
        ("music", "bgm") => "Music",
        ("zoom", "zoom") => "Zoom",
        ("screen_effect", "effect") => "Effect",
        _ => fallback,
    }
    .to_string()
}

fn item_items() -> Vec<(i64, String, String)> {
    static CACHE: std::sync::OnceLock<Vec<(i64, String, String)>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            let g = ITEM_NAMES.read().ok();
            let mut v: Vec<(i64, String, String)> =
                g.as_ref().and_then(|g| g.as_ref()).map(|m| m.iter().map(|(k, n)| (*k as i64, n.clone(), format!("item {k}"))).collect()).unwrap_or_default();
            v.sort_by_key(|x| x.0);
            v
        })
        .clone()
}

/// The editor of one step's values. Returns true when changed.
fn step_fields(ui: &mut egui::Ui, ctx: &Ctx, s: &mut Value, salt: &str) -> bool {
    let kind = s["do"].as_str().unwrap_or("").to_string();
    let mut changed = false;
    if kind == "if" {
        ui.horizontal(|ui| {
            label_cell(ui, "If");
            changed |= cond_row(ui, ctx, s, &format!("{salt}/if"));
        });
        return changed;
    }
    let Some(fields) = ctx.steps[&kind]["fields"].as_object().cloned() else { return false };
    for (k, spec) in &fields {
        let ty = spec[0].as_str().unwrap_or("int");
        if s.get(k).is_none() {
            s[k] = spec[1].clone();
        }
        if kind == "battle" && k == "win_value" && s[k].as_i64() == Some(1) {
            continue;
        }
        let label = field_label(&kind, k, spec[2].as_str().unwrap_or(k));
        let fs = format!("{salt}/{k}");
        let v = &mut s[k.as_str()];
        ui.horizontal(|ui| {
            label_cell(ui, &label);
            if k == "frames" {
                let mut sec = v.as_f64().unwrap_or(0.0) as f32 / 30.0;
                if ui.add(egui::DragValue::new(&mut sec).speed(0.05).range(0.0..=60.0).max_decimals(1).suffix(" s")).changed() {
                    *v = json!((sec * 30.0).round() as i64);
                    changed = true;
                }
                return;
            }
            match (kind.as_str(), k.as_str(), ty) {
                ("shake", "power", _) => {
                    let mut f = v.as_f64().unwrap_or(0.3) as f32;
                    changed |= ui.add(egui::Slider::new(&mut f, 0.05..=1.0).show_value(false)).changed();
                    ui.label(theme::faint_label(if f < 0.2 { "light" } else if f < 0.5 { "medium" } else { "strong" }));
                    *v = json!((f * 100.0).round() / 100.0);
                }
                ("zoom", "zoom", _) => {
                    let mut z = v.as_i64().unwrap_or(28);
                    changed |= ui.add(egui::Slider::new(&mut z, 16..=40)).on_hover_text("The game's normal field of view is 24-32; smaller = closer").changed();
                    *v = json!(z);
                }
                ("screen_effect", "effect", _) => {
                    let mut e = v.as_i64().unwrap_or(2);
                    egui::ComboBox::from_id_salt(("fx", &fs)).selected_text(if e == 2 { "Sepia (memory)" } else if e == 0 || e == 255 { "Off" } else { "Other" }).show_ui(ui, |ui| {
                        changed |= ui.selectable_value(&mut e, 2, "Sepia (memory)").changed();
                        changed |= ui.selectable_value(&mut e, 0, "Off").changed();
                    });
                    *v = json!(e);
                }
                ("set_flag", "value", _) => {
                    let mut n = v.as_i64().unwrap_or(1);
                    egui::ComboBox::from_id_salt(("fv", &fs)).selected_text(match n {
                        1 => "on".to_string(),
                        0 => "off".to_string(),
                        x => format!("to {x}"),
                    }).width(70.0).show_ui(ui, |ui| {
                        changed |= ui.selectable_value(&mut n, 1, "on").changed();
                        changed |= ui.selectable_value(&mut n, 0, "off").changed();
                        if ui.selectable_label(n > 1, "a number").clicked() && n <= 1 {
                            n = 2;
                            changed = true;
                        }
                    });
                    if n > 1 {
                        changed |= ui.add(egui::DragValue::new(&mut n).range(0..=255)).changed();
                    }
                    *v = json!(n);
                }
                (_, _, "actor") => {
                    let mut cur = v.as_i64().unwrap_or(0);
                    changed |= actor_pick(ui, ctx, &mut cur, &fs);
                    *v = json!(cur);
                }
                (_, _, "bgm") => {
                    let mut cur = v.as_i64().unwrap_or(0);
                    let mut p = None;
                    changed |= bgm_pick(ui, &ctx.bgm, &mut cur, &fs, &ctx.now_playing, &mut p);
                    if p.is_some() {
                        *ctx.playing.borrow_mut() = p;
                    }
                    *v = json!(cur);
                }
                (_, _, "flag") => {
                    let mut n = v.as_i64().unwrap_or(0);
                    changed |= flag_pick(ui, ctx, &mut n, &fs);
                    *v = json!(n);
                }
                (_, _, "item") => {
                    let mut n = v.as_i64().unwrap_or(0);
                    changed |= search_pick(ui, ("item", &fs), item_name(n as u32), 200.0, &item_items(), &mut n);
                    *v = json!(n);
                }
                (_, _, "map") => {
                    let mut n = v.as_i64().unwrap_or(0);
                    changed |= ui.add(egui::DragValue::new(&mut n).range(0..=65535)).on_hover_text("level_map id").changed();
                    if let Some(name) = map_name(n) {
                        ui.label(theme::faint_label(crate::ui::panels::level_kind::readable_level(&name, false))).on_hover_text(name);
                    }
                    *v = json!(n);
                }
                (_, _, "text") => {
                    let mut t = v.as_str().unwrap_or("").to_string();
                    let hint = if k == "block" { "empty = the character's first line" } else { "" };
                    changed |= ui.add(egui::TextEdit::singleline(&mut t).desired_width(220.0).hint_text(hint)).changed();
                    *v = json!(t);
                }
                (_, _, "float") => {
                    let mut f = v.as_f64().unwrap_or(0.0);
                    changed |= ui.add(egui::DragValue::new(&mut f).speed(0.05)).changed();
                    *v = json!(f);
                }
                _ => {
                    let mut n = v.as_i64().unwrap_or(0);
                    let hint = match (kind.as_str(), ty) {
                        (_, "se") => "Sound effect id (PlaySE). The common menu / jingle sounds are 264-279.",
                        ("battle", _) => "Row of gamecmn/scenario_battle: which monsters are fought. 304 is a Slime (checked in the emulator).",
                        ("warp", _) => "Locator of the arrival point in the target level (the exits that lead there show theirs)",
                        _ => "",
                    };
                    let r = ui.add(egui::DragValue::new(&mut n).range(0..=65535));
                    changed |= r.changed();
                    if !hint.is_empty() {
                        r.on_hover_text(hint);
                    }
                    *v = json!(n);
                }
            }
        });
    }
    if kind == "battle" {
        // where it is fought and its music: the battle row of gamecmn/scenario_battle, written on Save to mod
        let row = s["scenario"].as_i64().unwrap_or(304);
        match ctx.scen.get(&row).copied() {
            None => {
                ctx.need_scen.borrow_mut().push(row);
                ui.label(theme::faint_label("Reading the battle\u{2026}"));
            }
            Some((st, bg)) => {
                let mut stage = s["stage"].as_i64().unwrap_or(st);
                let mut bgm = s["bgm"].as_i64().unwrap_or(bg);
                ui.horizontal(|ui| {
                    label_cell(ui, "Fought in");
                    let items: Vec<(i64, String, String)> = ctx.stages.iter().map(|(i, n)| (*i, n.clone(), format!("battle background {i}"))).collect();
                    changed |= search_pick(ui, ("bst", salt), stage_name(&ctx.stages, stage), 210.0, &items, &mut stage);
                });
                ui.horizontal(|ui| {
                    label_cell(ui, "Battle music");
                    let mut p = None;
                    changed |= bgm_pick(ui, &ctx.bgm, &mut bgm, &format!("{salt}/bbgm"), &ctx.now_playing, &mut p);
                    if p.is_some() {
                        *ctx.playing.borrow_mut() = p;
                    }
                });
                if stage != st || s.get("stage").is_some() {
                    s["stage"] = json!(stage);
                }
                if bgm != bg || s.get("bgm").is_some() {
                    s["bgm"] = json!(bgm);
                }
                if (stage, bgm) != (st, bg) {
                    ui.label(theme::faint_label(format!("Battle #{row} uses this place and music everywhere it is fought.")));
                }
            }
        }
    }
    changed
}

/// A list of step cards with add / move / delete; branches of "ask" and "if" are nested lists.
fn steps_ui(ui: &mut egui::Ui, ctx: &Ctx, steps: &mut Value, salt: &str) -> bool {
    use crate::ui::icons::{icon_button, Icon};
    if !steps.is_array() {
        *steps = json!([]);
    }
    let mut changed = false;
    let n = steps.as_array().map(|a| a.len()).unwrap_or(0);
    let mut action: Option<(usize, i32)> = None;
    if n == 0 {
        ui.label(theme::faint_label("Nothing happens yet. Add the first step below."));
    }
    for i in 0..n {
        let s = &mut steps[i];
        let kind = s["do"].as_str().unwrap_or("").to_string();
        let open_id = ui.make_persistent_id(("le_step_open", salt, i));
        let mut open: bool = ui.data(|d| d.get_temp(open_id)).unwrap_or(false);
        let color = step_color(&kind);
        egui::Frame::new()
            .fill(if open { theme::BG_HOVER } else { theme::BG_RAISED })
            .stroke(egui::Stroke::new(1.0, theme::BORDER))
            .corner_radius(4.0)
            .inner_margin(egui::Margin { left: 10, right: 6, top: 5, bottom: 5 })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let head = ui.horizontal(|ui| {
                    ui.label(theme::faint_label(format!("{}", i + 1)));
                    let r = ui.add(egui::Label::new(egui::RichText::new(step_sentence(ctx, s)).color(theme::TEXT)).truncate().sense(egui::Sense::click()));
                    if r.clicked() {
                        open = !open;
                    }
                    r.on_hover_text(if open { "Click to close" } else { "Click to change" });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, Icon::Delete, false, true, "Delete this step").clicked() {
                            action = Some((i, 0));
                        }
                        if ui.add_enabled(i + 1 < n, egui::Button::new(egui::RichText::new("Down").small()).frame(false)).on_hover_text("Move later").clicked() {
                            action = Some((i, 1));
                        }
                        if ui.add_enabled(i > 0, egui::Button::new(egui::RichText::new("Up").small()).frame(false)).on_hover_text("Move earlier").clicked() {
                            action = Some((i, -1));
                        }
                    });
                });
                let bar = egui::Rect::from_min_size(head.response.rect.left_top() - egui::vec2(8.0, 0.0), egui::vec2(3.0, head.response.rect.height()));
                ui.painter().rect_filled(bar, 1.0, color);
                if open {
                    ui.add_space(4.0);
                    changed |= step_fields(ui, ctx, s, &format!("{salt}/{i}"));
                }
                if let Some(br) = ctx.steps[&kind]["branches"].as_array() {
                    for b in br.iter().filter_map(|b| b.as_str()) {
                        let head = match b {
                            "yes" => "If the answer is Yes",
                            "no" => "If the answer is No",
                            "then" => "Then",
                            _ => "Otherwise",
                        };
                        ui.add_space(2.0);
                        ui.label(theme::dim_label(head));
                        ui.indent(("le_br", salt, i, b), |ui| {
                            changed |= steps_ui(ui, ctx, &mut s[b], &format!("{salt}/{i}/{b}"));
                        });
                    }
                }
            });
        ui.data_mut(|d| d.insert_temp(open_id, open));
        ui.add_space(3.0);
    }
    if let Some((i, d)) = action {
        if let Some(a) = steps.as_array_mut() {
            match d {
                0 => {
                    a.remove(i);
                }
                -1 => a.swap(i, i - 1),
                _ => a.swap(i, i + 1),
            }
            changed = true;
        }
    }
    let mut added = None;
    ui.menu_button(egui::RichText::new("+ Add step").color(theme::ACCENT), |ui| {
        ui.set_min_width(220.0);
        for (group, kinds) in STEP_GROUPS {
            ui.label(theme::faint_label(*group));
            for k in *kinds {
                if ctx.steps.get(*k).is_none() {
                    continue;
                }
                let r = ui.horizontal(|ui| {
                    let (dot, _) = ui.allocate_exact_size(egui::vec2(6.0, 14.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot.center(), 3.0, step_color(k));
                    ui.add(egui::Button::new(step_label(k)).frame(false))
                });
                if r.inner.clicked() {
                    added = Some(k.to_string());
                    ui.close();
                }
            }
            ui.add_space(2.0);
        }
    });
    if let Some(k) = added {
        if let Some(a) = steps.as_array_mut() {
            a.push(default_step(ctx, &k));
            let open_id = ui.make_persistent_id(("le_step_open", salt, a.len() - 1));
            ui.data_mut(|d| d.insert_temp(open_id, true));
            changed = true;
        }
    }
    changed
}

// -------------------------------------------------------------------------------------------------------- triggers
pub(super) fn trigger_sentence(ctx: &Ctx, t: &Value) -> String {
    match t["kind"].as_str() {
        Some("talk") => format!("When the hero talks to {}", actor_name(ctx, t["actor"].as_i64().unwrap_or(0))),
        Some("step_on") => format!("When the hero walks into {}", exit_name(ctx, t["map"].as_i64().unwrap_or(-1), t["locator"].as_i64().unwrap_or(-1))),
        _ => "When the level loads".into(),
    }
}

fn trigger_ui(ui: &mut egui::Ui, ctx: &Ctx, t: &mut Value, salt: &str) -> bool {
    if !t.is_object() {
        *t = json!({"kind": "enter"});
    }
    let mut changed = false;
    let mut kind = t["kind"].as_str().unwrap_or("enter").to_string();
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt(("le_trig", salt))
            .selected_text(match kind.as_str() {
                "talk" => "the hero talks to",
                "step_on" => "the hero walks into",
                _ => "the level loads",
            })
            .width(150.0)
            .show_ui(ui, |ui| {
                changed |= ui.selectable_value(&mut kind, "enter".into(), "the level loads").changed();
                changed |= ui.selectable_value(&mut kind, "talk".into(), "the hero talks to a character").changed();
                changed |= ui.selectable_value(&mut kind, "step_on".into(), "the hero walks into an exit / area").changed();
            });
        t["kind"] = json!(kind);
        match kind.as_str() {
            "talk" => {
                if t.get("actor").is_none() {
                    t["actor"] = json!(ctx.actors.get(1).map(|a| a.0).unwrap_or(0));
                }
                let mut a = t["actor"].as_i64().unwrap_or(0);
                changed |= actor_pick(ui, ctx, &mut a, &format!("{salt}/ta"));
                t["actor"] = json!(a);
            }
            "step_on" => {
                if t.get("map").is_none() {
                    if let Some((m, l, _)) = ctx.exits.first() {
                        t["map"] = json!(m);
                        t["locator"] = json!(l);
                    }
                }
                let (mut m, mut l) = (t["map"].as_i64().unwrap_or(-1), t["locator"].as_i64().unwrap_or(-1));
                if exit_pick(ui, ctx, &mut m, &mut l, salt) {
                    t["map"] = json!(m);
                    t["locator"] = json!(l);
                    changed = true;
                }
            }
            _ => {}
        }
    });
    match kind.as_str() {
        "step_on" => {
            ui.label(theme::faint_label(
                "The exit stops moving the hero to another level; walking into it runs this event instead. For an invisible trigger area, add an exit (Add \u{2192} Exit), size it, and give it a locator no other exit uses.",
            ));
        }
        "talk" => {
            ui.label(theme::faint_label("Runs instead of the character's normal dialogue."));
        }
        _ => {
            ui.label(theme::faint_label("Runs every time the hero arrives here, after the screen fades in. Add an \u{201c}Only if\u{201d} so it plays once."));
        }
    }
    changed
}

// ------------------------------------------------------------------------------------------------------- loading
pub(super) fn ensure(app: &mut ViewerApp, scene: &Scene) {
    let root = app.dirs.root.clone();
    let le = &mut app.panels.editor.level_events;
    if le.catalog.is_none() && le.queue.iter().all(|q| q.0 != "catalog") && le.job_kind != "catalog" {
        queue(le, "catalog", "Reading step list", "tools.level_events", vec!["steps".into()]);
        queue(le, "bgm", "Reading music list", "tools.level_music", vec!["bgm-list".into()]);
        queue(le, "stages", "Reading battle stages", "tools.level_music", vec!["stages".into(), "--mod".into(), mod_dir(&root)]);
    }
    if le.for_level != scene.id {
        le.for_level = scene.id.clone();
        let doc = read_doc(&events_file(&root, &scene.id)).unwrap_or_else(empty_doc);
        // compiled into mod/ before: as recorded; never compiled: only an empty doc counts as "in the game"
        le.built = read_doc(&built_file(&root, &scene.id)).or_else(|| is_empty_doc(&doc).then(|| doc.clone()));
        le.on_disk = Some(doc.clone());
        le.doc = Some(doc);
        le.battle = None;
        le.music = None;
        le.mus_story = true;
        le.sel = None;
        le.boss = None;
        le.msg.clear();
        queue(le, "music", "Reading level music", "tools.level_music", vec!["music-get".into(), scene.id.clone(), "--mod".into(), mod_dir(&root)]);
        queue(le, "battle", "Reading battle stage", "tools.level_music", vec!["get".into(), scene.id.clone(), "--mod".into(), mod_dir(&root)]);
    }
}

/// Compile the events: `stage` = into mod/ (Save to mod), otherwise only check that the script compiles.
pub(super) fn build(le: &mut LevelEvents, root: &std::path::Path, stage: bool) {
    let mut args = vec!["build".into(), le.for_level.clone(), "--mod".into(), mod_dir(root)];
    if stage {
        args.push("--stage".into());
        le.building = le.doc.clone();
    }
    le.msg = if stage { "Saving events\u{2026}" } else { "Checking\u{2026}" }.into();
    queue(le, if stage { "build" } else { "check" }, if stage { "Saving events" } else { "Checking events" }, "tools.level_events", args);
}

/// Back to what the mod has.
pub(super) fn discard(le: &mut LevelEvents) {
    if let Some(b) = le.built.clone() {
        le.doc = Some(b);
    }
    if let Some(m) = &le.music {
        le.mus_day = m["bgm"].as_i64().unwrap_or(0);
        le.mus_night = m["night"].as_i64().unwrap_or(-1);
    }
    if let Some(b) = &le.battle {
        le.battle_pick = b["stage"].as_i64().unwrap_or(0);
    }
}

// --------------------------------------------------------------------------------------------------- templates
fn templates_menu(ui: &mut egui::Ui, le: &mut LevelEvents, ctx: &Ctx) {
    let doc = le.doc.as_mut().expect("doc");
    let npc = ctx.actors.get(1).map(|a| a.0);
    let mut new_ev: Option<Value> = None;
    let r = ui.menu_button(egui::RichText::new("+ New event").color(theme::ACCENT).strong(), |ui| {
        ui.set_min_width(280.0);
        let item = |ui: &mut egui::Ui, title: &str, what: &str, enabled: bool| -> bool {
            let r = ui.add_enabled_ui(enabled, |ui| {
                ui.vertical(|ui| {
                    let b = ui.add(egui::Button::new(egui::RichText::new(title).strong()).frame(false));
                    ui.label(theme::faint_label(what));
                    b
                })
                .inner
            });
            ui.add_space(4.0);
            r.inner.clicked()
        };
        if item(ui, "Boss fight", "Talk to a character, fight, and they are gone afterwards. Can open an exit too.", npc.is_some()) {
            le.boss = Some(BossForm { actor: npc.unwrap_or(0), exit: None, scenario: 304 });
            ui.close();
        }
        if item(ui, "Talk to a character", "Your own dialogue and actions instead of their normal talk.", npc.is_some()) {
            let a = npc.unwrap_or(0);
            new_ev = Some(json!({"name": format!("Talk to {}", actor_name(ctx, a)), "trigger": {"kind": "talk", "actor": a}, "only_if": [],
                "steps": [{"do": "turn", "who": a, "to": 0}, {"do": "say", "actor": a, "block": ""}]}));
            ui.close();
        }
        if item(ui, "Cutscene when arriving", "Plays when the hero enters the level, once (a flag remembers it).", true) {
            let f = new_flag(&ctx.root, "Arrival cutscene seen");
            let mut steps = vec![json!({"do": "wait", "frames": 15}), json!({"do": "shake", "power": 0.3, "speed": 5.0, "frames": 20})];
            if let Some(a) = npc {
                steps.push(json!({"do": "say", "actor": a, "block": ""}));
            }
            steps.push(json!({"do": "set_flag", "flag": f, "value": 1}));
            new_ev = Some(json!({"name": "Arrival cutscene", "trigger": {"kind": "enter"}, "only_if": [{"flag": f, "op": "==", "value": 0}], "steps": steps}));
            ui.close();
        }
        if item(ui, "Trigger area", "Something happens when the hero walks into an exit or area.", !ctx.exits.is_empty()) {
            let (m, l, _) = ctx.exits[0].clone();
            new_ev = Some(json!({"name": "Trigger area", "trigger": {"kind": "step_on", "map": m, "locator": l}, "only_if": [], "steps": [{"do": "shake", "power": 0.3, "speed": 5.0, "frames": 20}]}));
            ui.close();
        }
        ui.separator();
        if item(ui, "Empty event", "Start from nothing.", true) {
            let k = doc["events"].as_array().map(|a| a.len()).unwrap_or(0);
            new_ev = Some(json!({"name": format!("Event {}", k + 1), "trigger": {"kind": "enter"}, "only_if": [], "steps": []}));
            ui.close();
        }
    });
    r.response.on_hover_text("Start from a ready-made event");
    if let Some(e) = new_ev {
        doc["events"].as_array_mut().map(|a| a.push(e));
        le.sel = doc["events"].as_array().map(|a| a.len() - 1);
        le.boss = None;
        le.tab = 0;
    }
}

fn boss_form(ui: &mut egui::Ui, le: &mut LevelEvents, ctx: &Ctx) {
    let Some(mut f) = le.boss.clone() else { return };
    ui.label(theme::heading("New boss fight"));
    ui.label(theme::faint_label("Sets up three things at once: the talk event with the battle, a flag that remembers the win, and a rule that hides the boss once beaten."));
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        label_cell(ui, "Boss");
        actor_pick(ui, ctx, &mut f.actor, "boss_actor");
    });
    ui.horizontal(|ui| {
        label_cell(ui, "Battle #");
        ui.add(egui::DragValue::new(&mut f.scenario).range(0..=311))
            .on_hover_text("Row of gamecmn/scenario_battle: which monsters are fought. 304 is a Slime (checked in the emulator). Place and music can be changed on the battle step afterwards.");
    });
    ui.horizontal(|ui| {
        label_cell(ui, "Opens exit");
        let cur = f.exit.map(|(m, l)| exit_name(ctx, m, l)).unwrap_or_else(|| "none".into());
        egui::ComboBox::from_id_salt("boss_exit").selected_text(cur).width(220.0).show_ui(ui, |ui| {
            if ui.selectable_label(f.exit.is_none(), "none").clicked() {
                f.exit = None;
            }
            for (m, l, n) in &ctx.exits {
                if ui.selectable_label(f.exit == Some((*m, *l)), n).clicked() {
                    f.exit = Some((*m, *l));
                }
            }
        });
    })
    .response
    .on_hover_text("This exit does nothing until the boss is beaten");
    ui.add_space(10.0);
    let mut create = false;
    let mut cancel = false;
    ui.horizontal(|ui| {
        create = ui.add(theme::filled_button("Create boss fight", theme::ACCENT)).clicked();
        cancel = ui.button("Cancel").clicked();
    });
    if cancel {
        le.boss = None;
        return;
    }
    if create {
        let name = actor_name(ctx, f.actor);
        let flag = new_flag(&ctx.root, &format!("{name} defeated"));
        let doc = le.doc.as_mut().expect("doc");
        doc["events"].as_array_mut().map(|a| {
            a.push(json!({"name": format!("Fight {name}"), "trigger": {"kind": "talk", "actor": f.actor},
                "only_if": [{"flag": flag, "op": "==", "value": 0}],
                "steps": [{"do": "turn", "who": f.actor, "to": 0}, {"do": "say", "actor": f.actor, "block": ""},
                          {"do": "shake", "power": 0.4, "speed": 5.0, "frames": 20},
                          {"do": "battle", "scenario": f.scenario, "win_flag": flag, "win_value": 1}]}))
        });
        doc["conditions"].as_array_mut().map(|a| {
            a.retain(|c| c["actor"].as_i64() != Some(f.actor));
            a.push(json!({"actor": f.actor, "visible_if": [{"flag": flag, "op": "==", "value": 0}]}))
        });
        if let Some((m, l)) = f.exit {
            doc["exits"].as_array_mut().map(|a| {
                a.retain(|x| !(x["map"].as_i64() == Some(m) && x["locator"].as_i64() == Some(l)));
                a.push(json!({"map": m, "locator": l, "works_if": [{"flag": flag, "op": "!=", "value": 0}]}))
            });
        }
        le.sel = doc["events"].as_array().map(|a| a.len() - 1);
        le.boss = None;
        return;
    }
    le.boss = Some(f);
}

// ---------------------------------------------------------------------------------------------------- the window
pub(super) fn open_window(app: &mut ViewerApp, sel: Option<usize>, tab: u8) {
    let le = &mut app.panels.editor.level_events;
    le.window = true;
    le.tab = tab;
    if sel.is_some() {
        le.sel = sel;
    }
    le.boss = None;
}

fn event_card(ui: &mut egui::Ui, ctx: &Ctx, e: &Value, selected: bool, i: usize) -> egui::Response {
    let fill = if selected { theme::BG_SELECT } else { theme::BG_RAISED };
    let r = egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, if selected { theme::ACCENT_DIM } else { theme::BORDER }))
        .corner_radius(5.0)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(egui::RichText::new(e["name"].as_str().unwrap_or("Event")).strong().color(theme::TEXT)).truncate());
            ui.add(egui::Label::new(theme::faint_label(trigger_sentence(ctx, &e["trigger"]))).truncate());
            let n = e["steps"].as_array().map(|a| a.len()).unwrap_or(0);
            let only = e["only_if"].as_array().map(|a| !a.is_empty()).unwrap_or(false);
            ui.label(theme::faint_label(format!("{n} step{}{}", if n == 1 { "" } else { "s" }, if only { " \u{b7} only sometimes" } else { "" })));
        });
    ui.interact(r.response.rect, ui.scope_id().with(("ev_card", i)), egui::Sense::click())
}

pub(super) fn window(app: &mut ViewerApp, ectx: &egui::Context, scene: &Scene) {
    if !app.panels.editor.level_events.window {
        return;
    }
    ensure(app, scene);
    let root = app.dirs.root.clone();
    let level_name = app.panels.editor.level_tools.settings_edit.as_ref().map(|s| s.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| crate::ui::panels::level_kind::readable_level(&scene.id, false));
    let mut open = true;
    let le = &mut app.panels.editor.level_events;
    let ctx = scene_ctx(le, scene, &root);
    egui::Window::new(format!("Events \u{b7} {level_name}"))
        .id(egui::Id::unique("level_events_window"))
        .open(&mut open)
        .default_size([820.0, 560.0])
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ectx.content_rect().center())
        .min_size([560.0, 320.0])
        .resizable(true)
        .collapsible(false)
        .show(ectx, |ui| {
            if le.catalog.is_none() || le.doc.is_none() {
                ui.label(theme::faint_label("Reading\u{2026}"));
                return;
            }
            let (ne, nr, nf) = {
                let d = le.doc.as_ref().unwrap();
                (
                    d["events"].as_array().map(|a| a.len()).unwrap_or(0),
                    d["conditions"].as_array().map(|a| a.len()).unwrap_or(0) + d["exits"].as_array().map(|a| a.len()).unwrap_or(0),
                    ctx.flags.len(),
                )
            };
            ui.horizontal(|ui| {
                for (i, t) in [format!("Events  {ne}"), format!("Rules  {nr}"), format!("Flags  {nf}")].iter().enumerate() {
                    if ui.selectable_label(le.tab == i as u8, egui::RichText::new(t).strong()).clicked() {
                        le.tab = i as u8;
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!busy(le), egui::Button::new("Check")).on_hover_text("Compile the area script with these events, without changing the mod").clicked() {
                        build(le, &root, false);
                    }
                    let pending = events_pending(le);
                    ui.label(if pending {
                        egui::RichText::new("Not in the game yet: Save to mod").color(theme::ACCENT).small()
                    } else {
                        theme::faint_label("In the game")
                    })
                    .on_hover_text("Edits are kept in the project as you make them; Save to mod compiles them into the game");
                });
            });
            if !le.msg.is_empty() || le.job.running() {
                let (t, c) = if le.job.running() { (format!("{}\u{2026}", le.job.label), theme::TEXT_DIM) } else { (le.msg.clone(), if le.msg.starts_with("Failed") { theme::ERR } else { theme::OK }) };
                ui.label(egui::RichText::new(t).color(c).small());
            }
            ui.separator();
            match le.tab {
                1 => rules_tab(ui, le, &ctx),
                2 => flags_tab(ui, le, &ctx),
                _ => events_tab(ui, le, &ctx),
            }
        });
    after_ctx(le, ctx);
    if !open {
        le.window = false;
    }
}

fn events_tab(ui: &mut egui::Ui, le: &mut LevelEvents, ctx: &Ctx) {
    let h = ui.available_height();
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width(230.0);
            ui.set_min_height(h);
            templates_menu(ui, le, ctx);
            ui.add_space(4.0);
            egui::ScrollArea::vertical().id_salt("le_ev_list").max_height(h - 30.0).show(ui, |ui| {
                let doc = le.doc.as_ref().unwrap();
                let n = doc["events"].as_array().map(|a| a.len()).unwrap_or(0);
                if n == 0 {
                    ui.add_space(6.0);
                    ui.label(theme::faint_label("No events yet. Start with \u{201c}+ New event\u{201d}: a boss fight, a character with new dialogue, or a cutscene."));
                }
                let mut pick = None;
                for i in 0..n {
                    if event_card(ui, ctx, &doc["events"][i], le.sel == Some(i) && le.boss.is_none(), i).clicked() {
                        pick = Some(i);
                    }
                    ui.add_space(3.0);
                }
                if let Some(i) = pick {
                    le.sel = Some(i);
                    le.boss = None;
                    le.confirm_delete = None;
                }
            });
        });
        ui.separator();
        ui.vertical(|ui| {
            egui::ScrollArea::vertical().id_salt("le_ev_body").max_height(h).auto_shrink([false, false]).show(ui, |ui| {
                if le.boss.is_some() {
                    boss_form(ui, le, ctx);
                    return;
                }
                let n = le.doc.as_ref().unwrap()["events"].as_array().map(|a| a.len()).unwrap_or(0);
                let Some(i) = le.sel.filter(|i| *i < n) else {
                    ui.add_space(20.0);
                    ui.label(theme::faint_label(if n == 0 { "" } else { "Pick an event on the left." }));
                    return;
                };
                event_editor(ui, le, ctx, i);
            });
        });
    });
}

fn section_title(ui: &mut egui::Ui, t: &str) {
    ui.add_space(10.0);
    ui.label(egui::RichText::new(t).strong().color(theme::TEXT_DIM));
    ui.add_space(2.0);
}

fn event_editor(ui: &mut egui::Ui, le: &mut LevelEvents, ctx: &Ctx, i: usize) {
    use crate::ui::icons::{icon_button, Icon};
    let mut delete = false;
    let confirming = le.confirm_delete == Some(i);
    let mut confirm = None;
    {
        let e = &mut le.doc.as_mut().unwrap()["events"][i];
        ui.horizontal(|ui| {
            let mut name = e["name"].as_str().unwrap_or("").to_string();
            let r = ui.add(egui::TextEdit::singleline(&mut name).font(egui::TextStyle::Heading).desired_width(ui.available_width() - 120.0).hint_text("Event name"));
            if r.changed() {
                e["name"] = json!(name);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if confirming {
                    if ui.add(theme::filled_button("Delete", theme::ERR)).clicked() {
                        delete = true;
                    }
                    if ui.small_button("Keep").clicked() {
                        confirm = Some(None);
                    }
                } else if icon_button(ui, Icon::Delete, false, true, "Delete this event").clicked() {
                    confirm = Some(Some(i));
                }
            });
        });
        section_title(ui, "WHEN");
        trigger_ui(ui, ctx, &mut e["trigger"], &format!("ev{i}"));
        section_title(ui, "ONLY IF");
        conds_ui(ui, ctx, &mut e["only_if"], &format!("ev{i}/only"), "Always (every time it is triggered)");
        section_title(ui, "THEN");
        steps_ui(ui, ctx, &mut e["steps"], &format!("ev{i}/steps"));
        ui.add_space(12.0);
    }
    if let Some(c) = confirm {
        le.confirm_delete = c;
    }
    if delete {
        le.doc.as_mut().unwrap()["events"].as_array_mut().map(|a| a.remove(i));
        le.sel = None;
        le.confirm_delete = None;
    }
}

fn rules_tab(ui: &mut egui::Ui, le: &mut LevelEvents, ctx: &Ctx) {
    use crate::ui::icons::{icon_button, Icon};
    egui::ScrollArea::vertical().id_salt("le_rules").auto_shrink([false, false]).show(ui, |ui| {
        let doc = le.doc.as_mut().unwrap();
        ui.label(egui::RichText::new("Characters that appear only sometimes").strong());
        ui.label(theme::faint_label("Checked each time the level loads. A hidden character can't be seen or talked to."));
        ui.add_space(4.0);
        let n = doc["conditions"].as_array().map(|a| a.len()).unwrap_or(0);
        let mut del = None;
        for i in 0..n {
            let c = &mut doc["conditions"][i];
            egui::Frame::new().fill(theme::BG_RAISED).corner_radius(4.0).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let mut a = c["actor"].as_i64().unwrap_or(0);
                    if actor_pick(ui, ctx, &mut a, &format!("rule_a{i}")) {
                        c["actor"] = json!(a);
                    }
                    ui.label(theme::dim_label("is there only while"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, Icon::Delete, false, true, "Always there").clicked() {
                            del = Some(i);
                        }
                    });
                });
                conds_ui(ui, ctx, &mut c["visible_if"], &format!("rule_c{i}"), "always");
            });
            ui.add_space(3.0);
        }
        if let Some(i) = del {
            doc["conditions"].as_array_mut().map(|a| a.remove(i));
        }
        if ctx.actors.len() > 1 && ui.small_button("+ Character rule").clicked() {
            let used: Vec<i64> = doc["conditions"].as_array().map(|a| a.iter().filter_map(|c| c["actor"].as_i64()).collect()).unwrap_or_default();
            let a = ctx.actors.iter().skip(1).find(|(id, _)| !used.contains(id)).map(|x| x.0).unwrap_or(ctx.actors[1].0);
            let f = ctx.flags.keys().next().copied().unwrap_or(0);
            doc["conditions"].as_array_mut().map(|v| v.push(json!({"actor": a, "visible_if": [{"flag": f, "op": "==", "value": 0}]})));
        }
        ui.add_space(14.0);
        ui.label(egui::RichText::new("Exits that work only sometimes").strong());
        ui.label(theme::faint_label("Otherwise walking into them does nothing, e.g. the way out opens after the boss."));
        ui.add_space(4.0);
        let n = doc["exits"].as_array().map(|a| a.len()).unwrap_or(0);
        let mut del = None;
        for i in 0..n {
            let x = &mut doc["exits"][i];
            egui::Frame::new().fill(theme::BG_RAISED).corner_radius(4.0).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (mut m, mut l) = (x["map"].as_i64().unwrap_or(-1), x["locator"].as_i64().unwrap_or(-1));
                    if exit_pick(ui, ctx, &mut m, &mut l, &format!("rule_x{i}")) {
                        x["map"] = json!(m);
                        x["locator"] = json!(l);
                    }
                    ui.label(theme::dim_label("works only while"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, Icon::Delete, false, true, "Always works").clicked() {
                            del = Some(i);
                        }
                    });
                });
                conds_ui(ui, ctx, &mut x["works_if"], &format!("rule_w{i}"), "always");
            });
            ui.add_space(3.0);
        }
        if let Some(i) = del {
            doc["exits"].as_array_mut().map(|a| a.remove(i));
        }
        if !ctx.exits.is_empty() && ui.small_button("+ Exit rule").clicked() {
            let (m, l, _) = ctx.exits[0].clone();
            let f = ctx.flags.keys().next().copied().unwrap_or(0);
            doc["exits"].as_array_mut().map(|v| v.push(json!({"map": m, "locator": l, "works_if": [{"flag": f, "op": "!=", "value": 0}]})));
        }
    });
}

/// Every place a flag is named in a doc (conditions, steps, battle wins).
fn flag_uses(doc: &Value, flag: i64) -> usize {
    fn walk(v: &Value, flag: i64) -> usize {
        match v {
            Value::Object(o) => {
                let me = ["flag", "win_flag"].iter().filter(|k| o.get(**k).and_then(|x| x.as_i64()) == Some(flag)).count();
                me + o.values().map(|x| walk(x, flag)).sum::<usize>()
            }
            Value::Array(a) => a.iter().map(|x| walk(x, flag)).sum(),
            _ => 0,
        }
    }
    walk(doc, flag)
}

fn flags_tab(ui: &mut egui::Ui, le: &mut LevelEvents, ctx: &Ctx) {
    use crate::ui::icons::{icon_button, Icon};
    ui.label(theme::faint_label(
        "Flags are switches the game saves: an event turns one on, conditions check it. Name them here; they are shared by all levels. New flags use numbers no retail script touches.",
    ));
    ui.add_space(6.0);
    if ui.button("+ New flag").clicked() {
        new_flag(&ctx.root, &format!("New flag {}", ctx.flags.len() + 1));
    }
    ui.add_space(4.0);
    let doc = le.doc.as_ref().unwrap();
    egui::ScrollArea::vertical().id_salt("le_flags").auto_shrink([false, false]).show(ui, |ui| {
        egui::Grid::new("le_flag_grid").num_columns(4).spacing([10.0, 6.0]).striped(true).show(ui, |ui| {
            ui.label(theme::faint_label("Name"));
            ui.label(theme::faint_label("Number"));
            ui.label(theme::faint_label("Used in this level"));
            ui.label("");
            ui.end_row();
            for (id, name) in &ctx.flags {
                let mut n = name.clone();
                if ui.add(egui::TextEdit::singleline(&mut n).desired_width(220.0)).changed() && !n.trim().is_empty() {
                    set_flag_name(&ctx.root, *id, &n);
                }
                ui.label(theme::faint_label(format!("{id}")));
                let u = flag_uses(doc, *id);
                ui.label(if u == 0 { theme::faint_label("not used") } else { theme::dim_label(format!("{u}\u{d7}")) });
                if icon_button(ui, Icon::Delete, false, true, "Forget this name (the flag itself stays in the game)").clicked() {
                    set_flag_name(&ctx.root, *id, "");
                }
                ui.end_row();
            }
        });
    });
}

// -------------------------------------------------------------------------------------------- inspector summaries
fn summary_row(ui: &mut egui::Ui, text: &str, sub: &str) -> bool {
    let mut edit = false;
    egui::Frame::new().fill(theme::BG_RAISED).corner_radius(4.0).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.add(egui::Label::new(egui::RichText::new(text).color(theme::TEXT)).truncate());
                if !sub.is_empty() {
                    ui.add(egui::Label::new(theme::faint_label(sub)).truncate());
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                edit = ui.button("Edit").clicked();
            });
        });
    });
    edit
}

/// Inspector of a selected character: its events and when it is there.
pub(super) fn actor_section(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene, obj: &SceneObject) {
    let Some(id) = obj.props.iter().find(|p| p.name == "entity id").map(|p| p.value) else { return };
    ensure(app, scene);
    let root = app.dirs.root.clone();
    let mut open: Option<Option<usize>> = None;
    egui::CollapsingHeader::new(egui::RichText::new("Events").strong()).id_salt("le_actor_sec").default_open(true).show(ui, |ui| {
        let le = &mut app.panels.editor.level_events;
        if le.catalog.is_none() {
            ui.label(theme::faint_label("Reading\u{2026}"));
            return;
        }
        let ctx = scene_ctx(le, scene, &root);
        let doc = le.doc.as_mut().unwrap();
        let mine: Vec<usize> = doc["events"]
            .as_array()
            .map(|a| a.iter().enumerate().filter(|(_, e)| e["trigger"]["kind"] == "talk" && e["trigger"]["actor"].as_i64() == Some(id)).map(|(i, _)| i).collect())
            .unwrap_or_default();
        if mine.is_empty() {
            ui.label(theme::faint_label("Talking to this character shows their normal dialogue."));
        }
        for i in &mine {
            let e = &doc["events"][*i];
            let n = e["steps"].as_array().map(|a| a.len()).unwrap_or(0);
            let only = cond_text(&ctx, &e["only_if"]);
            let sub = if only == "always" { format!("{n} steps") } else { format!("{n} steps \u{b7} only if {only}") };
            if summary_row(ui, &format!("When talked to: {}", e["name"].as_str().unwrap_or("Event")), &sub) {
                open = Some(Some(*i));
            }
        }
        ui.horizontal(|ui| {
            if ui.small_button("+ Talk event").on_hover_text("Your own dialogue and actions when the hero talks to this character").clicked() {
                let name = actor_name(&ctx, id);
                doc["events"].as_array_mut().map(|a| {
                    a.push(json!({"name": format!("Talk to {name}"), "trigger": {"kind": "talk", "actor": id}, "only_if": [],
                                  "steps": [{"do": "turn", "who": id, "to": 0}, {"do": "say", "actor": id, "block": ""}]}))
                });
                open = Some(doc["events"].as_array().map(|a| a.len() - 1));
            }
            if ui.small_button("+ Boss fight").on_hover_text("Talk, fight, and the character is gone after the win").clicked() {
                le.boss = Some(BossForm { actor: id, exit: None, scenario: 304 });
                le.window = true;
                le.tab = 0;
            }
        });
        ui.add_space(6.0);
        let doc = le.doc.as_mut().unwrap();
        let ci = doc["conditions"].as_array().and_then(|a| a.iter().position(|c| c["actor"].as_i64() == Some(id)));
        match ci {
            Some(ci) => {
                ui.label(theme::dim_label("Appears only while"));
                conds_ui(ui, &ctx, &mut doc["conditions"][ci]["visible_if"], "vis", "always");
                if ui.small_button("Always appears").clicked() {
                    doc["conditions"].as_array_mut().map(|a| a.remove(ci));
                }
            }
            None => {
                ui.horizontal(|ui| {
                    ui.label(theme::dim_label("Always appears"));
                    if ui.small_button("Only sometimes\u{2026}").on_hover_text("Hide this character unless flags match, e.g. a boss that is gone after the fight").clicked() {
                        let f = ctx.flags.keys().next().copied().unwrap_or(0);
                        doc["conditions"].as_array_mut().map(|a| a.push(json!({"actor": id, "visible_if": [{"flag": f, "op": "==", "value": 0}]})));
                    }
                });
            }
        }
        after_ctx(le, ctx);
    });
    if let Some(sel) = open {
        open_window(app, sel, 0);
    }
}

/// Inspector of a selected exit: run an event instead of leaving, or work only after a flag.
pub(super) fn exit_section(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene, obj: &SceneObject) {
    let p = |n: &str| obj.props.iter().find(|p| p.name == n).map(|p| p.value);
    let (Some(m), Some(l)) = (p("destination map"), p("locator")) else { return };
    ensure(app, scene);
    let root = app.dirs.root.clone();
    let mut open: Option<Option<usize>> = None;
    egui::CollapsingHeader::new(egui::RichText::new("Events").strong()).id_salt("le_exit_sec").default_open(true).show(ui, |ui| {
        let le = &mut app.panels.editor.level_events;
        if le.catalog.is_none() {
            ui.label(theme::faint_label("Reading\u{2026}"));
            return;
        }
        let ctx = scene_ctx(le, scene, &root);
        let doc = le.doc.as_mut().unwrap();
        let ev = doc["events"].as_array().and_then(|a| {
            a.iter().position(|e| e["trigger"]["kind"] == "step_on" && e["trigger"]["map"].as_i64() == Some(m) && e["trigger"]["locator"].as_i64() == Some(l))
        });
        match ev {
            Some(i) => {
                let e = &doc["events"][i];
                let n = e["steps"].as_array().map(|a| a.len()).unwrap_or(0);
                if summary_row(ui, &format!("Walking in runs: {}", e["name"].as_str().unwrap_or("Event")), &format!("{n} steps; the hero does not leave")) {
                    open = Some(Some(i));
                }
                if ui.small_button("Make it a normal exit again").clicked() {
                    doc["events"].as_array_mut().map(|a| a.remove(i));
                }
            }
            None => {
                ui.label(theme::faint_label("Walking in takes the hero to the destination."));
                if ui.small_button("+ Run an event here instead").on_hover_text("Walking into this exit runs an event (cutscene, battle ...) instead of changing level").clicked() {
                    doc["events"].as_array_mut().map(|a| {
                        a.push(json!({"name": "Trigger area", "trigger": {"kind": "step_on", "map": m, "locator": l}, "only_if": [], "steps": []}))
                    });
                    open = Some(doc["events"].as_array().map(|a| a.len() - 1));
                }
            }
        }
        ui.add_space(6.0);
        let xi = doc["exits"].as_array().and_then(|a| a.iter().position(|x| x["map"].as_i64() == Some(m) && x["locator"].as_i64() == Some(l)));
        match xi {
            Some(xi) => {
                ui.label(theme::dim_label("Works only while"));
                conds_ui(ui, &ctx, &mut doc["exits"][xi]["works_if"], "x/works", "always");
                if ui.small_button("Always works").clicked() {
                    doc["exits"].as_array_mut().map(|a| a.remove(xi));
                }
            }
            None => {
                ui.horizontal(|ui| {
                    ui.label(theme::dim_label("Always works"));
                    if ev.is_none() && ui.small_button("Only sometimes\u{2026}").on_hover_text("e.g. the way out opens after the boss").clicked() {
                        let f = ctx.flags.keys().next().copied().unwrap_or(0);
                        doc["exits"].as_array_mut().map(|a| a.push(json!({"map": m, "locator": l, "works_if": [{"flag": f, "op": "!=", "value": 0}]})));
                    }
                });
            }
        }
        after_ctx(le, ctx);
    });
    if let Some(sel) = open {
        open_window(app, sel, 0);
    }
}

// ------------------------------------------------------------------------------------------------ viewport badges
/// Small badges over characters and exits that have events ("!") or rules (eye / lock), so they can be found in the level.
pub(super) fn draw_badges(p: &EditorPanel, painter: &egui::Painter, mvp: Mat4, rect: egui::Rect, scene: &Scene) {
    let le = &p.level_events;
    let Some(doc) = le.doc.as_ref().filter(|_| le.for_level == scene.id) else { return };
    let talk: HashSet<i64> = doc["events"].as_array().into_iter().flatten().filter(|e| e["trigger"]["kind"] == "talk").filter_map(|e| e["trigger"]["actor"].as_i64()).collect();
    let rules: HashSet<i64> = doc["conditions"].as_array().into_iter().flatten().filter_map(|c| c["actor"].as_i64()).collect();
    let steps: HashSet<(i64, i64)> = doc["events"].as_array().into_iter().flatten().filter(|e| e["trigger"]["kind"] == "step_on").filter_map(|e| Some((e["trigger"]["map"].as_i64()?, e["trigger"]["locator"].as_i64()?))).collect();
    let gated: HashSet<(i64, i64)> = doc["exits"].as_array().into_iter().flatten().filter_map(|x| Some((x["map"].as_i64()?, x["locator"].as_i64()?))).collect();
    if talk.is_empty() && rules.is_empty() && steps.is_empty() && gated.is_empty() {
        return;
    }
    let font = egui::FontId::proportional(11.0);
    let badge = |at: egui::Pos2, fill: egui::Color32, glyph: u8| {
        painter.circle_filled(at, 7.5, fill);
        painter.circle_stroke(at, 7.5, egui::Stroke::new(1.0, egui::Color32::from_black_alpha(200)));
        let ink = egui::Color32::from_rgb(0x11, 0x13, 0x18);
        match glyph {
            0 => {
                painter.text(at, egui::Align2::CENTER_CENTER, "!", font.clone(), ink);
            }
            1 => {
                // eye: shown only sometimes
                painter.circle_stroke(at, 3.2, egui::Stroke::new(1.4, ink));
                painter.circle_filled(at, 1.4, ink);
            }
            _ => {
                // padlock: works only sometimes
                painter.rect_filled(egui::Rect::from_center_size(at + egui::vec2(0.0, 1.5), egui::vec2(7.0, 5.0)), 1.0, ink);
                painter.circle_stroke(at + egui::vec2(0.0, -1.5), 2.4, egui::Stroke::new(1.3, ink));
            }
        }
    };
    for o in &scene.objects {
        if o.deleted {
            continue;
        }
        let pv = |n: &str| o.props.iter().find(|p| p.name == n).map(|p| p.value);
        let (mut marks, lift) = (Vec::new(), if o.kind == "actor" { 1.95 } else { 1.2 });
        if o.kind == "actor" {
            let Some(id) = pv("entity id") else { continue };
            if talk.contains(&id) {
                marks.push((theme::ACCENT, 0u8));
            }
            if rules.contains(&id) {
                marks.push((theme::INFO, 1u8));
            }
        } else if o.kind == "exit" {
            let (Some(m), Some(l)) = (pv("destination map"), pv("locator")) else { continue };
            if steps.contains(&(m, l)) {
                marks.push((theme::ACCENT, 0u8));
            }
            if gated.contains(&(m, l)) {
                marks.push((theme::WARN, 2u8));
            }
        }
        if marks.is_empty() {
            continue;
        }
        let Some(at) = project(mvp, Vec3::new(o.position[0], o.position[1] + lift, o.position[2]), rect) else { continue };
        let w = marks.len() as f32 * 17.0;
        for (k, (c, g)) in marks.into_iter().enumerate() {
            badge(at + egui::vec2(-w / 2.0 + 8.5 + 17.0 * k as f32, 0.0), c, g);
        }
    }
}
