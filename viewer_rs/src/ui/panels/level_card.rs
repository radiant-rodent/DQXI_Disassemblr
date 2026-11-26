//! The "Level" card: what the inspector shows when nothing is selected. One place for everything about the level that is
//! not an object in it: its name, bottom-screen map, music, where battles are fought, its events, and its type / region.
//!
//! Each line is a short summary that opens in place. Changes are drafts (a dot on the line and on the toolbar's save
//! button) until **Save to mod**, which writes them together with the level file, one tool after another.

use eframe::egui;

use super::level_map::MapDraft;
use super::*;

#[derive(Default)]
pub struct LevelCard {
    /// which line is open: 0 map, 1 music, 2 battles, 3 events, 4 details
    open: Option<u8>,
    /// Save to mod: tool runs still to do, one at a time
    steps: Vec<Flush>,
    confirm_discard: bool,
    pub(super) last_errors: Vec<String>,
}

pub enum Flush {
    Settings(Vec<String>),
    Map(&'static str, &'static str, Vec<String>),
    Music(String, String, Vec<String>),
    Events,
    Replace(String),
}

static PICKED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Windows file dialog for a picture, off the UI thread.
fn pick_picture(ctx: egui::Context) {
    std::thread::spawn(move || {
        let script = "Add-Type -AssemblyName System.Windows.Forms; \
            $d = New-Object System.Windows.Forms.OpenFileDialog; \
            $d.Filter = 'Pictures (*.png;*.jpg;*.jpeg;*.bmp)|*.png;*.jpg;*.jpeg;*.bmp|All files (*.*)|*.*'; \
            $d.Title = 'Choose a map picture'; \
            if ($d.ShowDialog() -eq 'OK') { $d.FileName }";
        let mut cmd = std::process::Command::new("powershell");
        cmd.args(["-NoProfile", "-STA", "-Command", script]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        if let Ok(out) = cmd.output() {
            let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !chosen.is_empty() {
                *PICKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(chosen);
                ctx.request_repaint();
            }
        }
    });
}

// ------------------------------------------------------------------------------------------------------- drafts
fn music_changed(le: &level_events::LevelEvents) -> bool {
    le.music.as_ref().is_some_and(|m| m["bgm"].as_i64().is_some() && (Some(le.mus_day) != m["bgm"].as_i64() || le.mus_night != m["night"].as_i64().unwrap_or(-1)))
}

fn stage_changed(le: &level_events::LevelEvents) -> bool {
    le.battle.as_ref().is_some_and(|b| b["stage"].as_i64().is_some_and(|s| s != le.battle_pick))
}

/// What Save to mod would write besides the level file, in words.
pub(super) fn pending(p: &EditorPanel) -> Vec<&'static str> {
    let mut out = Vec::new();
    let lt = &p.level_tools;
    if let (Some(a), Some(b)) = (&lt.settings, &lt.settings_edit) {
        if a.name != b.name {
            out.push("name");
        }
        if a.map_type != b.map_type || a.region != b.region {
            out.push("details");
        }
    }
    if p.level_map.draft.is_some() {
        out.push("map");
    }
    let le = &p.level_events;
    if music_changed(le) {
        out.push("music");
    }
    if stage_changed(le) {
        out.push("battle place");
    }
    if !level_events::scenario_changes(le).is_empty() {
        out.push("boss battles");
    }
    if level_events::events_pending(le) {
        out.push("events");
    }
    out
}

pub(super) fn saving(p: &EditorPanel) -> bool {
    !p.level_card.steps.is_empty()
}

/// Queue everything pending, then (with `replace`) the level file itself. Runs one tool at a time from [`poll`].
pub(super) fn flush(p: &mut EditorPanel, root: &std::path::Path, replace: Option<String>) {
    if !p.level_card.steps.is_empty() {
        return;
    }
    let md = level_events::mod_dir(root);
    let mut steps = Vec::new();
    let lt = &p.level_tools;
    if let (Some(a), Some(b)) = (&lt.settings, &lt.settings_edit) {
        if a != b && !b.name.trim().is_empty() {
            let mut args = vec!["set".to_string(), lt.settings_for.clone(), "--mod".into(), md.clone()];
            if a.name != b.name {
                args.extend(["--name".into(), b.name.clone()]);
            }
            if a.region != b.region {
                args.extend(["--region".into(), b.region.to_string()]);
            }
            if a.map_type != b.map_type {
                args.extend(["--map-type".into(), b.map_type.to_string()]);
            }
            steps.push(Flush::Settings(args));
        }
    }
    if let Some((k, l, a)) = level_map::draft_job(&p.level_map, root) {
        steps.push(Flush::Map(k, l, a));
    }
    let le = &p.level_events;
    let level = le.for_level.clone();
    if music_changed(le) {
        let mut a = vec!["music-set".into(), level.clone(), "--bgm".into(), le.mus_day.to_string(), "--mod".into(), md.clone()];
        if le.mus_night >= 0 {
            a.extend(["--night".into(), le.mus_night.to_string()]);
        }
        if !le.mus_story {
            a.push("--default-only".into());
        }
        steps.push(Flush::Music("music_set".into(), "Saving the level music".into(), a));
    }
    if stage_changed(le) {
        let a = vec!["set-stage".into(), level.clone(), "--stage".into(), le.battle_pick.to_string(), "--mod".into(), md.clone()];
        steps.push(Flush::Music("battle_set".into(), "Saving where battles are fought".into(), a));
    }
    for (row, st, bg) in level_events::scenario_changes(le) {
        let a = vec!["scenario-set".into(), row.to_string(), "--stage".into(), st.to_string(), "--bgm".into(), bg.to_string(), "--mod".into(), md.clone()];
        steps.push(Flush::Music("scen_set".into(), format!("Saving battle #{row}"), a));
    }
    if level_events::events_pending(le) {
        steps.push(Flush::Events);
    }
    if let Some(map) = replace {
        steps.push(Flush::Replace(map));
    }
    p.level_card.last_errors.clear();
    // older messages are not this save's failures
    for m in [&mut p.level_tools.job_msg, &mut p.level_map.msg, &mut p.level_events.msg] {
        m.clear();
    }
    p.level_card.steps = steps;
}

/// Runs the next Save to mod step when no tool is busy.
pub(super) fn poll(app: &mut ViewerApp, ctx: &egui::Context) {
    let root = app.dirs.root.clone();
    let p = &mut app.panels.editor;
    if p.level_card.steps.is_empty() {
        return;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(200));
    // collect failures of the step that just ran
    for m in [&p.level_tools.job_msg, &p.level_map.msg, &p.level_events.msg] {
        if m.starts_with("Failed") && !p.level_card.last_errors.contains(m) {
            p.level_card.last_errors.push(m.clone());
        }
    }
    if p.level_tools.job.running() || p.level_map.job.running() || level_events::busy(&p.level_events) || p.tools.job.running {
        return;
    }
    match p.level_card.steps.remove(0) {
        Flush::Settings(args) => {
            let lt = &mut p.level_tools;
            lt.job_kind = "settings".into();
            lt.job_msg = "Saving the level name\u{2026}".into();
            lt.job.start(&root, "Saving the level name", "tools.level_settings", args, None);
        }
        Flush::Map(kind, label, args) => {
            p.level_map.draft = None;
            level_map::start(&mut p.level_map, &root, kind, label, args);
        }
        Flush::Music(kind, label, args) => level_events::queue(&mut p.level_events, &kind, &label, "tools.level_music", args),
        Flush::Events => level_events::build(&mut p.level_events, &root, true),
        Flush::Replace(map) => p.tools.start_replace(&root, "map", &map, Vec::new(), true),
    }
}

fn discard(app: &mut ViewerApp) {
    let root = app.dirs.root.clone();
    let p = &mut app.panels.editor;
    if let Some(s) = p.level_tools.settings.clone() {
        p.level_tools.settings_edit = Some(s);
    }
    level_map::discard(&mut p.level_map, &root);
    level_events::discard(&mut p.level_events);
    // battle steps: forget unsaved place / music
    let scen = p.level_events.scen.clone();
    if let Some(doc) = p.level_events.doc.as_mut() {
        fn walk(v: &mut serde_json::Value, scen: &std::collections::HashMap<i64, (i64, i64)>) {
            if let Some(a) = v.as_array_mut() {
                for s in a {
                    if s["do"] == "battle" {
                        if let Some(&(st, bg)) = s["scenario"].as_i64().and_then(|r| scen.get(&r)) {
                            s["stage"] = serde_json::json!(st);
                            s["bgm"] = serde_json::json!(bg);
                        }
                    }
                    for b in ["yes", "no", "then", "else"] {
                        walk(&mut s[b], scen);
                    }
                }
            }
        }
        if let Some(evs) = doc["events"].as_array_mut() {
            for e in evs {
                walk(&mut e["steps"], &scen);
            }
        }
    }
}

// ----------------------------------------------------------------------------------------------------------- UI
/// One summary line; returns true when clicked.
fn line(ui: &mut egui::Ui, open: bool, title: &str, summary: &str, thumb: Option<&egui::TextureHandle>, dirty: bool, busy: bool) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 36.0), egui::Sense::click());
    let painter = ui.painter_at(rect);
    let fill = if open {
        theme::BG_RAISED
    } else if resp.hovered() {
        theme::BG_HOVER
    } else {
        egui::Color32::TRANSPARENT
    };
    painter.rect_filled(rect, 4.0, fill);
    let mut x = rect.left() + 8.0;
    painter.text(egui::pos2(x, rect.center().y), egui::Align2::LEFT_CENTER, title, egui::FontId::proportional(12.0), theme::TEXT_FAINT);
    x += 64.0;
    if let Some(t) = thumb {
        let r = egui::Rect::from_min_size(egui::pos2(x, rect.center().y - 13.0), egui::vec2(26.0, 26.0));
        painter.image(t.id(), r, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
        painter.rect_stroke(r, 2.0, egui::Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside);
        x += 34.0;
    }
    let right = rect.right() - 26.0;
    let text = if busy { format!("{summary}\u{2026}") } else { summary.to_string() };
    let galley = painter.layout(text, egui::FontId::proportional(13.5), if busy { theme::TEXT_DIM } else { theme::TEXT }, f32::INFINITY);
    let clip = egui::Rect::from_min_max(egui::pos2(x, rect.top()), egui::pos2(right - 4.0, rect.bottom()));
    painter.with_clip_rect(clip).galley(egui::pos2(x, rect.center().y - galley.size().y / 2.0), galley.clone(), theme::TEXT);
    if galley.size().x > clip.width() {
        // fade the cut-off end
        painter.text(egui::pos2(right - 4.0, rect.center().y), egui::Align2::RIGHT_CENTER, "\u{2026}", egui::FontId::proportional(13.5), theme::TEXT_DIM);
    }
    // chevron
    let c = egui::pos2(rect.right() - 13.0, rect.center().y);
    let pts = if open {
        vec![c + egui::vec2(-4.0, -2.0), c + egui::vec2(4.0, -2.0), c + egui::vec2(0.0, 3.0)]
    } else {
        vec![c + egui::vec2(-2.0, -4.0), c + egui::vec2(3.0, 0.0), c + egui::vec2(-2.0, 4.0)]
    };
    painter.add(egui::Shape::convex_polygon(pts, if resp.hovered() { theme::TEXT } else { theme::TEXT_FAINT }, egui::Stroke::NONE));
    if dirty {
        painter.circle_filled(egui::pos2(rect.right() - 24.0, rect.center().y), 3.5, theme::ACCENT);
    }
    resp.on_hover_text(if dirty { "Changed: Save to mod writes it" } else if open { "Click to close" } else { "Click to change" })
}

fn body<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(theme::BG_RAISED)
        .corner_radius(egui::CornerRadius { nw: 0, ne: 0, sw: 4, se: 4 })
        .inner_margin(egui::Margin { left: 10, right: 10, top: 4, bottom: 10 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

fn type_label(t: i64) -> String {
    super::super::level_kind::type_name(t as u8).0.to_string()
}

pub(super) fn card(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene) {
    let root = app.dirs.root.clone();
    level_events::ensure(app, scene);
    level_map::ensure(app, scene);
    if app.panels.editor.level_tools.settings_for != scene.id && !app.panels.editor.level_tools.job.running() {
        let lt = &mut app.panels.editor.level_tools;
        lt.settings_for = scene.id.clone();
        lt.settings = None;
        lt.settings_edit = None;
        level_tools::start_job(app, "settings_get", "Reading level settings", "tools.level_settings", vec!["get".into(), scene.id.clone(), "--mod".into(), level_events::mod_dir(&root)]);
        app.panels.editor.level_tools.job_msg.clear();
    }
    if let Some(png) = PICKED.lock().unwrap_or_else(|e| e.into_inner()).take() {
        level_map::set_draft(&mut app.panels.editor.level_map, &root, MapDraft::Import(png));
        app.panels.editor.level_card.open = Some(0);
    }
    let pend = pending(&app.panels.editor);

    // ---- header: the name the player sees, and what kind of place it is
    ui.add_space(4.0);
    {
        let lt = &mut app.panels.editor.level_tools;
        match lt.settings_edit.as_mut() {
            Some(edit) => {
                let r = ui.add(
                    egui::TextEdit::singleline(&mut edit.name)
                        .font(egui::TextStyle::Heading)
                        .hint_text(crate::ui::panels::level_kind::readable_level(&scene.id, false))
                        .desired_width(f32::INFINITY)
                        .margin(egui::Margin::symmetric(6, 4)),
                );
                r.on_hover_text(if edit.name.is_empty() { "This level has no map title of its own. Type one to give it a name on the bottom-screen map." } else { "The name on the bottom-screen map. Click to rename." });
                let sub = format!("{} \u{b7} {}", type_label(edit.map_type), scene.id);
                ui.label(theme::faint_label(sub)).on_hover_text(format!("level_map id {}, region {}", edit.map_id, edit.region));
            }
            None => {
                ui.label(theme::heading(crate::ui::panels::level_kind::readable_level(&scene.id, false)));
                ui.label(theme::faint_label(if lt.job.running() { "Reading\u{2026}".to_string() } else { scene.id.clone() }));
            }
        }
    }
    ui.add_space(8.0);

    let open = app.panels.editor.level_card.open;
    let toggle = |app: &mut ViewerApp, k: u8| {
        let c = &mut app.panels.editor.level_card;
        c.open = if c.open == Some(k) { None } else { Some(k) };
    };

    // ---- map
    {
        let lm = &mut app.panels.editor.level_map;
        let tex = level_map::texture(lm, ui.ctx());
        let summary = match (&lm.draft, lm.info.as_ref()) {
            (Some(MapDraft::Generate(_)), _) => "Drawn from the level".to_string(),
            (Some(MapDraft::Import(p)), _) => format!("Picture: {}", std::path::Path::new(p).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()),
            (Some(MapDraft::Reset), _) => "Retail map".to_string(),
            (None, Some(i)) if i["changed"].as_bool() == Some(true) => match i["source"].as_str() {
                Some("generated") => "Drawn from the level".into(),
                Some(_) => "Your picture".into(),
                None => "Changed".into(),
            },
            (None, Some(_)) => "Retail map".into(),
            (None, None) if lm.job.running() => "Reading".into(),
            (None, None) => "No bottom-screen map".into(),
        };
        let busy = lm.job.running() && lm.info.is_none();
        if line(ui, open == Some(0), "Map", &summary, tex.as_ref(), lm.draft.is_some(), busy).clicked() {
            toggle(app, 0);
        }
        if open == Some(0) {
            map_body(app, ui);
        }
    }
    // ---- music
    {
        let le = &app.panels.editor.level_events;
        let summary = match &le.music {
            None => "Reading".to_string(),
            Some(m) if m["entries"].as_array().is_none_or(|a| a.is_empty()) => "No music list".into(),
            Some(_) => {
                let day = level_events::bgm_name(&le.bgm, le.mus_day);
                if le.mus_night >= 0 && le.mus_night != le.mus_day {
                    format!("{day} \u{b7} night: {}", level_events::bgm_name(&le.bgm, le.mus_night))
                } else {
                    day
                }
            }
        };
        if line(ui, open == Some(1), "Music", &summary, None, music_changed(le), le.music.is_none()).clicked() {
            toggle(app, 1);
        }
        if open == Some(1) {
            music_body(app, ui);
        }
    }
    // ---- battles
    {
        let le = &app.panels.editor.level_events;
        let summary = match &le.battle {
            None => "Reading".to_string(),
            Some(_) if le.battle_pick == 65535 => "No random battles".into(),
            Some(_) => format!("Backdrop as in {}", level_events::stage_name(&le.stages, le.battle_pick)),
        };
        let dirty = stage_changed(le) || !level_events::scenario_changes(le).is_empty();
        if line(ui, open == Some(2), "Battles", &summary, None, dirty, le.battle.is_none()).clicked() {
            toggle(app, 2);
        }
        if open == Some(2) {
            battle_body(app, ui);
        }
    }
    // ---- events
    {
        let le = &app.panels.editor.level_events;
        let (ne, nr) = le.doc.as_ref().map(|d| {
            (d["events"].as_array().map(|a| a.len()).unwrap_or(0), d["conditions"].as_array().map(|a| a.len()).unwrap_or(0) + d["exits"].as_array().map(|a| a.len()).unwrap_or(0))
        }).unwrap_or((0, 0));
        let summary = match (ne, nr) {
            (0, 0) => "None yet".to_string(),
            (e, 0) => format!("{e} event{}", if e == 1 { "" } else { "s" }),
            (0, r) => format!("{r} rule{}", if r == 1 { "" } else { "s" }),
            (e, r) => format!("{e} event{} \u{b7} {r} rule{}", if e == 1 { "" } else { "s" }, if r == 1 { "" } else { "s" }),
        };
        if line(ui, open == Some(3), "Events", &summary, None, level_events::events_pending(le), false).clicked() {
            toggle(app, 3);
        }
        if open == Some(3) {
            events_body(app, ui, scene);
        }
    }
    // ---- details
    {
        let lt = &app.panels.editor.level_tools;
        let summary = lt.settings_edit.as_ref().map(|e| format!("{} \u{b7} region {}", type_label(e.map_type), e.region)).unwrap_or_else(|| "Reading".into());
        let dirty = matches!((&lt.settings, &lt.settings_edit), (Some(a), Some(b)) if a.map_type != b.map_type || a.region != b.region);
        if line(ui, open == Some(4), "Details", &summary, None, dirty, lt.settings_edit.is_none()).clicked() {
            toggle(app, 4);
        }
        if open == Some(4) {
            details_body(app, ui, scene);
        }
    }

    // ---- unsaved changes
    let saving = saving(&app.panels.editor);
    if !pend.is_empty() || saving || !app.panels.editor.level_card.last_errors.is_empty() {
        ui.add_space(10.0);
        save_bar(app, ui, &pend, saving);
    }
}

fn save_bar(app: &mut ViewerApp, ui: &mut egui::Ui, pend: &[&str], saving: bool) {
    let root = app.dirs.root.clone();
    let mut save = false;
    let mut discard_now = false;
    egui::Frame::new()
        .fill(egui::Color32::from_rgb(0x2b, 0x26, 0x1a))
        .stroke(egui::Stroke::new(1.0, theme::ACCENT_DIM))
        .corner_radius(5.0)
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let c = &mut app.panels.editor.level_card;
            if saving {
                let now = [&app.panels.editor.level_events.job, &app.panels.editor.level_map.job, &app.panels.editor.level_tools.job]
                    .iter()
                    .find(|j| j.running())
                    .map(|j| j.label.clone())
                    .unwrap_or_else(|| "Saving".into());
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(egui::RichText::new(format!("{now}\u{2026}")).color(theme::TEXT));
                });
                return;
            }
            if !c.last_errors.is_empty() {
                for e in &c.last_errors {
                    ui.label(egui::RichText::new(e).color(theme::ERR).small());
                }
                if pend.is_empty() && ui.small_button("OK").clicked() {
                    c.last_errors.clear();
                }
            }
            if pend.is_empty() {
                return;
            }
            let mut what = pend.join(", ");
            if let Some(f) = what.get_mut(0..1) {
                f.make_ascii_uppercase();
            }
            ui.label(egui::RichText::new(format!("Not saved yet: {what}")).color(theme::TEXT));
            ui.horizontal(|ui| {
                save = ui.add(theme::filled_button("Save to mod", theme::ACCENT)).on_hover_text("Writes these and the level into mod/ (same as the toolbar's Save to mod)").clicked();
                if c.confirm_discard {
                    if ui.add(theme::filled_button("Discard them", theme::ERR)).clicked() {
                        discard_now = true;
                        c.confirm_discard = false;
                    }
                    if ui.small_button("Keep").clicked() {
                        c.confirm_discard = false;
                    }
                } else if ui.button("Discard\u{2026}").on_hover_text("Go back to what the mod has").clicked() {
                    c.confirm_discard = true;
                }
            });
        });
    if save {
        app.panels.editor.save_to_mod(&root);
    }
    if discard_now {
        discard(app);
    }
}

fn map_body(app: &mut ViewerApp, ui: &mut egui::Ui) {
    let root = app.dirs.root.clone();
    body(ui, |ui| {
        let lm = &mut app.panels.editor.level_map;
        let running = lm.job.running();
        if lm.info.is_none() {
            ui.label(theme::faint_label(if running { "Reading the map\u{2026}" } else { "This level has no bottom-screen map in 3D mode." }));
            return;
        }
        if let Some(t) = level_map::texture(lm, ui.ctx()) {
            let side = ui.available_width().min(300.0);
            let r = ui.add(egui::Image::new(&t).fit_to_exact_size(egui::vec2(side, side)).corner_radius(3.0));
            if running {
                ui.put(egui::Rect::from_center_size(r.rect.center(), egui::vec2(24.0, 24.0)), egui::Spinner::new());
            }
            let info = lm.info.clone().unwrap_or_default();
            r.on_hover_text(format!("{} \u{b7} {}\u{d7}{} {}", info["texture"].as_str().unwrap_or(""), info["width"], info["height"], info["format"].as_str().unwrap_or("")));
        }
        if lm.draft.is_some() {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Not saved yet").color(theme::ACCENT).small());
                if ui.small_button("Undo").clicked() {
                    level_map::discard(lm, &root);
                }
            });
        }
        if lm.msg.starts_with("Failed") {
            ui.label(egui::RichText::new(&lm.msg).color(theme::ERR).small());
        }
        ui.add_space(4.0);
        let changed = lm.info.as_ref().and_then(|i| i["changed"].as_bool()).unwrap_or(false);
        let mut set: Option<MapDraft> = None;
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(!running, theme::filled_button("Draw from the level", theme::ACCENT))
                .on_hover_text("Draws the map from the floors you can walk on, in the game's style: one tone per floor height, green marks at the exits (chests are never shown).")
                .clicked()
            {
                set = Some(MapDraft::Generate(lm.marks));
            }
            if ui.add_enabled(!running, egui::Button::new("Use a picture\u{2026}")).on_hover_text("Any PNG or JPG; it is fitted into the level's map").clicked() {
                pick_picture(ui.ctx().clone());
            }
            let has_custom = changed || matches!(lm.draft, Some(MapDraft::Generate(_)) | Some(MapDraft::Import(_)));
            if has_custom && lm.draft != Some(MapDraft::Reset) && ui.add_enabled(!running, egui::Button::new("Retail map")).on_hover_text("Go back to the game's own map").clicked() {
                set = Some(MapDraft::Reset);
            }
        });
        ui.horizontal(|ui| {
            if ui.checkbox(&mut lm.marks, "Exit marks").on_hover_text("Green marks where the exits are, like the game's maps").changed() {
                if matches!(lm.draft, Some(MapDraft::Generate(_))) {
                    set = Some(MapDraft::Generate(lm.marks));
                }
            }
            ui.checkbox(&mut lm.overlay, "Show on the floor").on_hover_text("Lays the picture over the level in the viewport, where the game puts it, to check that it lines up");
            if lm.overlay {
                ui.add(egui::DragValue::new(&mut lm.overlay_y).speed(0.05).prefix("at height "));
            }
        });
        if let Some(d) = set {
            level_map::set_draft(lm, &root, d);
        }
        if matches!(lm.draft, Some(MapDraft::Import(_))) || changed && !matches!(lm.info.as_ref().and_then(|i| i["source"].as_str()), Some("generated")) {
            egui::CollapsingHeader::new(theme::dim_label("Placement of the picture")).id_salt("map_place").show(ui, |ui| {
                ui.label(theme::faint_label("Where the picture sits on the level: map pixels per metre and the world point at its middle. The game's maps use 3 to 4."));
                ui.horizontal(|ui| {
                    ui.label(theme::dim_label("Scale"));
                    ui.add(egui::DragValue::new(&mut lm.scale).speed(0.05).range(0.5..=16.0).suffix(" px/m"));
                });
                ui.horizontal(|ui| {
                    ui.label(theme::dim_label("Centre"));
                    ui.add(egui::DragValue::new(&mut lm.center[0]).speed(0.1).prefix("x "));
                    ui.add(egui::DragValue::new(&mut lm.center[1]).speed(0.1).prefix("z "));
                });
                if let Some((s, c, w, h)) = lm.shown_geom.as_mut() {
                    *s = lm.scale;
                    *c = lm.center;
                    let _ = (w, h);
                }
            });
        }
        if let Some(p) = lm.shown_png.clone() {
            if ui.add(egui::Button::new(theme::faint_label("Open the picture")).frame(false)).on_hover_text(&p).clicked() {
                let _ = std::process::Command::new("explorer").arg(p.replace('/', "\\")).spawn();
            }
        }
    });
}

fn music_body(app: &mut ViewerApp, ui: &mut egui::Ui) {
    let root = app.dirs.root.clone();
    body(ui, |ui| {
        let le = &mut app.panels.editor.level_events;
        let Some(m) = le.music.clone() else {
            ui.label(theme::faint_label("Reading\u{2026}"));
            return;
        };
        if m["entries"].as_array().is_none_or(|a| a.is_empty()) {
            ui.label(theme::faint_label("This level has no music list of its own (it keeps what was playing)."));
            return;
        }
        let bgm = le.bgm.clone();
        let mut play: Option<Option<String>> = None;
        egui::Grid::new("music_grid").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
            ui.label(theme::dim_label("Day"));
            ui.horizontal(|ui| {
                level_events::bgm_pick(ui, &bgm, &mut le.mus_day, "mus_day", &le.playing, &mut play);
            });
            ui.end_row();
            ui.label(theme::dim_label("Night"));
            ui.horizontal(|ui| {
                let mut items = vec![(-1i64, "Same as day".to_string(), String::new())];
                items.extend(level_events::bgm_items(&bgm));
                let sel = if le.mus_night < 0 { "Same as day".to_string() } else { level_events::bgm_name(&bgm, le.mus_night) };
                let _ = search_pick_pub(ui, "mus_night", sel, &items, &mut le.mus_night);
                let id = if le.mus_night < 0 { le.mus_day } else { le.mus_night };
                level_events::play_button(ui, &bgm, id, &le.playing, &mut play);
            });
            ui.end_row();
        });
        let story = m["entries"].as_array().map(|a| a.len().saturating_sub(1)).unwrap_or(0);
        if story > 0 {
            ui.checkbox(&mut le.mus_story, "Keep it all through the story")
                .on_hover_text(format!("The level switches to other music at {story} points of the story. Ticked, those change too; unticked, only the normal track changes."));
        }
        let shared: Vec<String> = m["shared_with"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|n| crate::ui::panels::level_kind::readable_level(n, false))).collect())
            .unwrap_or_default();
        if !shared.is_empty() {
            let mut uniq: Vec<String> = Vec::new();
            for s in shared {
                if !uniq.contains(&s) {
                    uniq.push(s);
                }
            }
            let more = uniq.len().saturating_sub(4);
            let mut t = uniq.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
            if more > 0 {
                t.push_str(&format!(" and {more} more"));
            }
            ui.label(egui::RichText::new(format!("Also plays in {t}")).color(theme::WARN).small())
                .on_hover_text("These levels share one music list with this level, so they change too");
        }
        if let Some(p) = play {
            level_events::play(le, &root, p);
        }
    });
}

/// level_events' searchable list, for the card.
fn search_pick_pub(ui: &mut egui::Ui, salt: &str, sel: String, items: &[(i64, String, String)], cur: &mut i64) -> bool {
    level_events::search_pick_for(ui, salt, sel, 210.0, items, cur)
}

fn battle_body(app: &mut ViewerApp, ui: &mut egui::Ui) {
    body(ui, |ui| {
        let le = &mut app.panels.editor.level_events;
        let Some(b) = le.battle.clone() else {
            ui.label(theme::faint_label("Reading\u{2026}"));
            return;
        };
        if b["stage"].as_i64() == Some(65535) {
            ui.label(theme::faint_label("Monsters don't attack on this ground."));
        } else {
            ui.label(theme::dim_label("Random battles use the backdrop seen in"));
            let items: Vec<(i64, String, String)> = le.stages.iter().map(|(i, n)| (*i, n.clone(), format!("battle background {i}"))).collect();
            let sel = level_events::stage_name(&le.stages, le.battle_pick);
            level_events::search_pick_for(ui, "card_stage", sel, 240.0, &items, &mut le.battle_pick);
            ui.label(theme::faint_label("Only this level changes: its floors get their own copy of the ground types."));
        }
        ui.add_space(6.0);
        ui.label(theme::faint_label("Boss battles: choose their place and music on the \u{201c}Start a battle\u{201d} step of an event."));
    });
}

fn events_body(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene) {
    let root = app.dirs.root.clone();
    let mut open: Option<(Option<usize>, u8)> = None;
    body(ui, |ui| {
        let le = &app.panels.editor.level_events;
        let Some(doc) = le.doc.as_ref() else { return };
        let ctx = level_events::scene_ctx(le, scene, &root);
        let evs = doc["events"].as_array().cloned().unwrap_or_default();
        if evs.is_empty() {
            ui.label(theme::faint_label("Make things happen without code: a boss fight, a character with new lines, a cutscene when the hero arrives, an exit that opens later."));
        }
        for (i, e) in evs.iter().enumerate() {
            let r = ui.add(egui::Button::new(egui::RichText::new(e["name"].as_str().unwrap_or("Event")).color(theme::TEXT)).frame(false));
            ui.label(theme::faint_label(level_events::trigger_sentence(&ctx, &e["trigger"])));
            if r.on_hover_text("Open in the event editor").clicked() {
                open = Some((Some(i), 0));
            }
            ui.add_space(2.0);
        }
        let mut rules = Vec::new();
        for c in doc["conditions"].as_array().into_iter().flatten() {
            rules.push(format!("{} appears only while {}", level_events::actor_name(&ctx, c["actor"].as_i64().unwrap_or(0)), level_events::cond_text(&ctx, &c["visible_if"])));
        }
        for x in doc["exits"].as_array().into_iter().flatten() {
            let n = ctx.exits.iter().find(|(m, l, _)| Some(*m) == x["map"].as_i64() && Some(*l) == x["locator"].as_i64()).map(|e| e.2.clone()).unwrap_or_else(|| "An exit".into());
            rules.push(format!("{n} works only while {}", level_events::cond_text(&ctx, &x["works_if"])));
        }
        if !rules.is_empty() {
            ui.add_space(4.0);
            for r in rules {
                if ui.add(egui::Label::new(theme::dim_label(r)).sense(egui::Sense::click())).on_hover_text("Open the rules").clicked() {
                    open = Some((None, 1));
                }
            }
        }
        ui.add_space(6.0);
        if ui.add(theme::filled_button("Open the event editor", theme::ACCENT)).clicked() {
            open = Some((None, 0));
        }
    });
    if let Some((sel, tab)) = open {
        level_events::open_window(app, sel, tab);
    }
}

fn details_body(app: &mut ViewerApp, ui: &mut egui::Ui, scene: &Scene) {
    body(ui, |ui| {
        let lt = &mut app.panels.editor.level_tools;
        let Some(edit) = lt.settings_edit.as_mut() else {
            ui.label(theme::faint_label("Reading\u{2026}"));
            return;
        };
        egui::Grid::new("details_grid").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
            ui.label(theme::dim_label("Type"));
            egui::ComboBox::from_id_salt("card_map_type").selected_text(type_label(edit.map_type)).width(180.0).show_ui(ui, |ui| {
                for t in 0..=11i64 {
                    ui.selectable_value(&mut edit.map_type, t, type_label(t));
                }
            })
            .response
            .on_hover_text("Town, dungeon, field \u{2026}: decides whether monsters appear and how the camera works");
            ui.end_row();
            ui.label(theme::dim_label("Region"));
            ui.add(egui::DragValue::new(&mut edit.region).range(0..=255))
                .on_hover_text("Whose characters and dialogue the level uses (param/region/r<N>)");
            ui.end_row();
        });
        ui.label(theme::faint_label(format!("Level {} \u{b7} map id {}", scene.id, edit.map_id)));
    });
}
