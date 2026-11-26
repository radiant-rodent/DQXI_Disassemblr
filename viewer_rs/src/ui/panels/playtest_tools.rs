//! Playtest panel extras (docs/EDITOR_GAPS_PLAN.md 6.1 and 6.3): install the mod into the user's own Azahar / Citra
//! (`tools/azahar_install.py`) and test builds with shortcuts (`tools/playtest_build.py`): start next to the object
//! selected in the Level editor, only the selected monster or one skill, the selected weapon on every weapon of its kind.
//! Test builds go to `build/test_mod`, never into `mod/`.

use crate::app::ViewerApp;
use eframe::egui;
use crate::theme;
use crate::ui::tool_job::ToolJob;

#[derive(Default)]
pub struct PlaytestTools {
    job: ToolJob,
    job_kind: String,
    msg: String,
    status: Option<serde_json::Value>,
    profile: String,
    use_arrive: bool,
    use_monster: bool,
    use_skill: bool,
    skill: i64,
    use_weapon: bool,
    /// the last test build was made; "Install test build" uses it
    test_built: bool,
}

fn poll(t: &mut PlaytestTools, ctx: &egui::Context) {
    if t.job.running() {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    let Some(res) = t.job.poll() else { return };
    let kind = std::mem::take(&mut t.job_kind);
    let last = res.stdout.lines().rev().find(|l| l.trim_start().starts_with('[')).unwrap_or("").to_string();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&last) {
        t.status = Some(v);
    }
    if !res.ok {
        t.msg = format!("Failed: {}", res.summary());
        return;
    }
    t.msg = match kind.as_str() {
        "status" => String::new(),
        "test" => {
            t.test_built = true;
            let lines: Vec<&str> = res.stdout.lines().filter(|l| !l.trim().is_empty()).collect();
            format!("Test build ready: {}", lines.join(" \u{b7} "))
        }
        _ => res.stdout.lines().find(|l| l.starts_with("installed") || l.contains("removed")).unwrap_or("Done").to_string(),
    };
}

fn start(t: &mut PlaytestTools, root: &std::path::Path, kind: &str, label: &str, module: &str, args: Vec<String>) {
    if t.job.running() {
        return;
    }
    t.job_kind = kind.into();
    if kind != "status" {
        t.msg = format!("{label}\u{2026}");
    }
    t.job.start(root, label, module, args, None);
}

pub fn section(app: &mut ViewerApp, ui: &mut egui::Ui) {
    let root = app.dirs.root.clone();
    // what the other panels have selected
    let target = app.panels.editor.test_target();
    let monster = app.panels.monsters.selected_row();
    let first_skill = app.panels.monsters.first_pool_skill(monster);
    let weapon = app.panels.items.selected_weapon();
    let skill_name = app.panels.monsters.skill_label(app.panels.playtest.tools.skill as u16);
    let t = &mut app.panels.playtest.tools;
    poll(t, ui.ctx());
    if t.status.is_none() && !t.job.running() && t.job_kind.is_empty() {
        start(t, &root, "status", "Looking for Azahar", "tools.azahar_install", vec!["status".into()]);
    }
    let busy = t.job.running();

    ui.add_space(8.0);
    ui.label(theme::heading("Your own emulator"));
    let profiles: Vec<serde_json::Value> = t.status.as_ref().and_then(|v| v.as_array().cloned()).unwrap_or_default();
    if profiles.is_empty() {
        ui.label(theme::faint_label(if busy { "Looking for Azahar / AzaharPlus / Citra\u{2026}" } else { "No Azahar, AzaharPlus or Citra profile found in %APPDATA% (start the emulator once)." }));
    } else {
        if t.profile.is_empty() {
            t.profile = profiles[0]["profile"].as_str().unwrap_or("").to_string();
        }
        egui::Grid::new("own_emu_grid").num_columns(2).spacing([12.0, 3.0]).show(ui, |ui| {
            for p in &profiles {
                let name = p["profile"].as_str().unwrap_or("");
                ui.radio_value(&mut t.profile, name.to_string(), name).on_hover_text(p["path"].as_str().unwrap_or(""));
                let state = if p["ours"].as_bool() == Some(true) {
                    format!("editor build installed {}", p["when"].as_str().unwrap_or(""))
                } else if p["installed"].as_bool() == Some(true) {
                    "another mod is installed (it is backed up before installing)".to_string()
                } else {
                    "no mod installed".to_string()
                };
                let n = p["backups"].as_array().map(|a| a.len()).unwrap_or(0);
                ui.label(theme::faint_label(if n > 0 { format!("{state} \u{b7} {n} backup(s)") } else { state }));
                ui.end_row();
            }
        });
        ui.horizontal(|ui| {
            let prof = t.profile.clone();
            if ui
                .add_enabled(!busy, egui::Button::new(format!("Install mod into {prof}")))
                .on_hover_text("Export mod/ (Luma, whole code.bin, English patch as base) and copy it as romfs/ + exefs/code.bin into the emulator's load/mods/0004000000199200. Another mod there is moved to <folder>.bak-<date> first.")
                .clicked()
            {
                start(t, &root, "install", "Exporting and installing", "tools.azahar_install", vec!["install".into(), "--profile".into(), prof.clone()]);
            }
            if ui
                .add_enabled(!busy && t.test_built, egui::Button::new("Install test build"))
                .on_hover_text("Install build/test_mod (the test build below) instead of mod/. Install the mod again to go back.")
                .clicked()
            {
                let m = root.join("build").join("test_mod").to_string_lossy().into_owned();
                start(t, &root, "install", "Exporting and installing the test build", "tools.azahar_install", vec!["install".into(), "--profile".into(), prof.clone(), "--mod".into(), m]);
            }
            let ours = profiles.iter().any(|p| p["profile"].as_str() == Some(prof.as_str()) && p["ours"].as_bool() == Some(true));
            if ui
                .add_enabled(!busy && ours, egui::Button::new("Remove"))
                .on_hover_text("Delete the editor's install and put the newest backup back")
                .clicked()
            {
                start(t, &root, "remove", "Removing", "tools.azahar_install", vec!["remove".into(), "--profile".into(), prof.clone()]);
            }
        });
    }

    ui.add_space(8.0);
    ui.label(theme::heading("Test shortcuts"));
    ui.label(theme::faint_label(
        "A test build copies mod/ (as last saved) to build/test_mod and applies the switches there; mod/ is never changed. The test save stands in the Heliodor church: walk out of its door.",
    ));
    egui::Grid::new("test_switch_grid").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
        let arrive_txt = match &target {
            Some((map, pos, label)) => format!("Start next to {label} in {map} ({:.1}, {:.1}, {:.1})", pos[0], pos[1], pos[2]),
            None => "Start next to the selected object (select one in the Level editor)".to_string(),
        };
        ui.add_enabled(target.is_some(), egui::Checkbox::new(&mut t.use_arrive, arrive_txt))
            .on_hover_text("Moves the level's arrival points 1 unit in front of the object and points the church exits at the level");
        ui.label("");
        ui.end_row();
        let mob = crate::ui::panels::editor::monster_name(monster as u32);
        ui.add_enabled(target.is_some(), egui::Checkbox::new(&mut t.use_monster, format!("Only {mob} in this level")))
            .on_hover_text("Every encounter group the level's monster zones and spawn points use spawns only the monster selected in the Monsters panel");
        ui.label("");
        ui.end_row();
        if t.skill == 0 {
            t.skill = first_skill as i64;
        }
        ui.checkbox(&mut t.use_skill, format!("{mob} only uses {skill_name}"));
        ui.add(egui::DragValue::new(&mut t.skill).range(0..=65534)).on_hover_text("skill id (Skills table row); starts at the monster's first pool entry");
        ui.end_row();
        let wtxt = match &weapon {
            Some((_, name)) => format!("Equip look: every weapon of this kind shows {name}"),
            None => "Equip look: select a weapon in the Items panel".to_string(),
        };
        ui.add_enabled(weapon.is_some(), egui::Checkbox::new(&mut t.use_weapon, wtxt))
            .on_hover_text("Every item row with the same weapon icon prefix (w_swd, w_spr ...) gets this item's field and battle model, so the save's equipped weapon looks like it");
        ui.label("");
        ui.end_row();
    });
    let any = (t.use_arrive && target.is_some()) || (t.use_monster && target.is_some()) || t.use_skill || (t.use_weapon && weapon.is_some());
    ui.horizontal(|ui| {
        if ui.add_enabled(!busy && any, egui::Button::new("Build test")).on_hover_text("python -m tools.playtest_build").clicked() {
            let mut args: Vec<String> = Vec::new();
            if let Some((map, pos, _)) = &target {
                if t.use_arrive || t.use_monster {
                    args.extend(["--level".into(), map.clone()]);
                }
                if t.use_arrive {
                    args.extend(["--at".into(), format!("{},{},{}", pos[0], pos[1], pos[2] + 1.0)]);
                }
                if t.use_monster {
                    args.extend(["--only-monster".into(), monster.to_string()]);
                }
            }
            if t.use_skill {
                args.extend(["--only-skill".into(), format!("{monster}:{}", t.skill)]);
            }
            if let (true, Some((row, _))) = (t.use_weapon, &weapon) {
                args.extend(["--weapon".into(), row.to_string()]);
            }
            t.test_built = false;
            start(t, &root, "test", "Building the test", "tools.playtest_build", args);
        }
        if busy {
            ui.spinner();
        }
    });
    if !t.msg.is_empty() {
        ui.label(egui::RichText::new(&t.msg).small().color(if t.msg.starts_with("Failed") { theme::ERR } else { theme::TEXT_DIM }));
    }
}
