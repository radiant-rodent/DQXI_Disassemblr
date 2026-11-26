//! Monster model & animation importer modal (`tools/monster_import.py`, B1).
//!
//! Guides the user through picking a target monster family (highlighting unused
//! placeholder families), inspecting a `.glb`/`.gltf`, mapping source bones onto
//! `enemy_battle` attachment slots and the donor's field skeleton carriers, and
//! mapping source clips onto DQXI field & battle animations.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::theme;
use crate::ui::icons;
use crate::ui::tool_job::ToolJob;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SourceBone {
    pub index: usize,
    pub name: String,
    pub parent: isize,
    pub vertex_count: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SourceClip {
    pub name: String,
    pub duration: f32,
    pub frames: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SourceMesh {
    pub name: String,
    pub triangles: usize,
    pub vertices: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, Default)]
pub struct SourceBounds {
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SourceInfo {
    pub source: String,
    pub bones: Vec<SourceBone>,
    pub clips: Vec<SourceClip>,
    pub meshes: Vec<SourceMesh>,
    pub bounds: SourceBounds,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DonorClip {
    pub name: String,
    pub frames: usize,
    #[serde(rename = "loop")]
    pub is_loop: bool,
    #[serde(default)]
    pub actions: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FamilyInfo {
    pub family: String,
    pub variant: String,
    pub btl_from: String,
    pub has_model_h: bool,
    pub has_model_l: bool,
    pub has_btl_pack: bool,
    pub has_fld_pack: bool,
    pub has_field_bxon: bool,
    pub field_carriers: Vec<String>,
    pub battle_clips: Vec<DonorClip>,
    pub field_clips: Vec<DonorClip>,
    pub donor_has_focus_point: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AttachBonesOut {
    pub head_bone: String,
    pub root_bone: String,
    pub body_bone: String,
    pub focus_bone: String,
    pub hit_bone: String,
}

#[derive(Clone, Debug, Deserialize)]
struct ImportResult {
    family: String,
    variant: String,
    staged: Vec<String>,
    preview_obj: String,
    attach_bones: AttachBonesOut,
    #[serde(default)]
    warnings: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ImportApply {
    pub family_row: usize,
    pub variant: u8,
    pub family_code: String,
    pub preview_obj: PathBuf,
    pub attach_bones: AttachBonesOut,
    pub staged: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct FamilyChoice {
    pub row: usize,
    pub family: String,
    pub label: String,
    pub search_text: String,
    pub free: bool,
}

pub struct MonsterImportDialog {
    pub open: bool,
    pub family_row: usize,
    pub variant: u8,
    pub btl_from: String,
    pub source_path: String,
    pub scale: f32,
    pub add_field_bxon: bool,
    pub source_info: Option<SourceInfo>,
    pub family_info: Option<FamilyInfo>,
    pub inspected_family_key: String,
    pub bone_map: BTreeMap<String, String>,
    /// [focus, head, body, root, hit] -> source bone name
    pub attach_bones: [String; 5],
    pub field_clip_map: BTreeMap<String, String>,
    pub battle_clip_map: BTreeMap<String, String>,
    pub source_job: ToolJob,
    pub family_job: ToolJob,
    pub import_job: ToolJob,
    pub status: String,
    pub error: String,
    pub family_filter: String,
    pub pending_apply: Option<ImportApply>,
}

impl Default for MonsterImportDialog {
    fn default() -> Self {
        Self {
            open: false,
            family_row: 205,
            variant: 0,
            btl_from: String::new(),
            source_path: String::new(),
            scale: 1.0,
            add_field_bxon: true,
            source_info: None,
            family_info: None,
            inspected_family_key: String::new(),
            bone_map: BTreeMap::new(),
            attach_bones: Default::default(),
            field_clip_map: BTreeMap::new(),
            battle_clip_map: BTreeMap::new(),
            source_job: ToolJob::default(),
            family_job: ToolJob::default(),
            import_job: ToolJob::default(),
            status: String::new(),
            error: String::new(),
            family_filter: String::new(),
            pending_apply: None,
        }
    }
}

impl MonsterImportDialog {
    pub fn open_for(&mut self, root: &Path, family_row: usize, variant: u8, family_code: &str) {
        self.open = true;
        self.family_row = family_row;
        self.variant = variant.min(7);
        self.error.clear();
        self.status.clear();
        self.pending_apply = None;
        if !family_code.is_empty() {
            let key = self.family_key(family_code);
            if self.inspected_family_key != key {
                self.start_inspect_family(root, family_code);
            }
        }
    }

    fn family_key(&self, family_code: &str) -> String {
        let var = (b'a' + self.variant.min(7)) as char;
        format!("{family_code}:{var}:{}", self.btl_from.trim())
    }

    fn start_inspect_family(&mut self, root: &Path, family_code: &str) {
        if family_code.is_empty() || self.family_job.running() {
            return;
        }
        let var = ((b'a' + self.variant.min(7)) as char).to_string();
        let mut args = vec!["inspect-family".into(), family_code.into(), "--variant".into(), var];
        let btl = self.btl_from.trim();
        if !btl.is_empty() {
            args.push("--btl-from".into());
            args.push(btl.into());
        }
        self.inspected_family_key = self.family_key(family_code);
        self.error.clear();
        self.status = format!("Inspecting family {family_code}\u{2026}");
        self.family_job.start(root, "Inspecting donor family", "tools.monster_import", args, None);
    }

    fn start_inspect_source(&mut self, root: &Path) {
        let path = self.source_path.trim();
        if path.is_empty() || self.source_job.running() {
            return;
        }
        self.error.clear();
        self.status = "Inspecting glTF/GLB model\u{2026}".into();
        self.source_job
            .start(root, "Inspecting source model", "tools.monster_import", vec!["inspect-source".into(), path.into()], None);
    }

    fn auto_map_all(&mut self) {
        if let Some(src) = &self.source_info {
            self.attach_bones = auto_map_attach_bones(&src.bones);
            if let Some(fam) = &self.family_info {
                self.bone_map = auto_map_bones(&src.bones, &fam.field_carriers);
                self.field_clip_map = auto_map_clips(&fam.field_clips, &src.clips);
                self.battle_clip_map = auto_map_clips(&fam.battle_clips, &src.clips);
            }
        }
    }

    fn start_import(&mut self, root: &Path, family_code: &str) {
        if self.import_job.running() || family_code.is_empty() || self.source_path.trim().is_empty() {
            return;
        }
        let var = ((b'a' + self.variant.min(7)) as char).to_string();
        let attach = serde_json::json!({
            "focus": self.attach_bones[0],
            "head": self.attach_bones[1],
            "body": self.attach_bones[2],
            "root": self.attach_bones[3],
            "hit": self.attach_bones[4],
        });
        let spec = serde_json::json!({
            "source": self.source_path.trim(),
            "family": family_code,
            "variant": var,
            "btl_from": if self.btl_from.trim().is_empty() { serde_json::Value::Null } else { serde_json::Value::String(self.btl_from.trim().to_string()) },
            "scale": self.scale.max(0.001),
            "bone_map": self.bone_map,
            "attach_bones": attach,
            "battle_clip_map": self.battle_clip_map,
            "field_clip_map": self.field_clip_map,
            "add_field_bxon": self.add_field_bxon,
        });
        self.error.clear();
        self.status = format!("Building and staging {family_code}{var}\u{2026}");
        self.import_job.start(
            root,
            "Importing monster model",
            "tools.monster_import",
            vec!["import".into(), "--spec".into(), "-".into()],
            Some(spec.to_string()),
        );
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        if self.source_job.running() || self.family_job.running() || self.import_job.running() {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
        if let Some(res) = self.source_job.poll() {
            if res.ok {
                match serde_json::from_str::<SourceInfo>(&res.stdout) {
                    Ok(info) => {
                        self.source_info = Some(info);
                        self.auto_map_all();
                        self.error.clear();
                        self.status = "Inspected source model.".into();
                    }
                    Err(e) => self.error = format!("Could not parse source info: {e}"),
                }
            } else {
                self.error = res.summary();
            }
        }
        if let Some(res) = self.family_job.poll() {
            if res.ok {
                match serde_json::from_str::<FamilyInfo>(&res.stdout) {
                    Ok(info) => {
                        self.family_info = Some(info);
                        self.auto_map_all();
                        self.error.clear();
                        self.status = "Inspected target family.".into();
                    }
                    Err(e) => self.error = format!("Could not parse family info: {e}"),
                }
            } else {
                self.error = res.summary();
            }
        }
        if let Some(res) = self.import_job.poll() {
            if res.ok {
                match serde_json::from_str::<ImportResult>(&res.stdout) {
                    Ok(out) => {
                        self.pending_apply = Some(ImportApply {
                            family_row: self.family_row,
                            variant: self.variant,
                            family_code: format!("{}{}", out.family, out.variant),
                            preview_obj: PathBuf::from(&out.preview_obj),
                            attach_bones: out.attach_bones,
                            staged: out.staged,
                            warnings: out.warnings,
                        });
                        self.open = false;
                        self.error.clear();
                        self.status.clear();
                    }
                    Err(e) => self.error = format!("Could not parse import result: {e}"),
                }
            } else {
                self.error = res.summary();
            }
        }
    }
}

pub fn auto_map_bones(source_bones: &[SourceBone], carriers: &[String]) -> BTreeMap<String, String> {
    let mut ranked: Vec<&SourceBone> = source_bones.iter().collect();
    if carriers.len() < ranked.len() {
        ranked.sort_by(|a, b| {
            (a.parent >= 0)
                .cmp(&(b.parent >= 0))
                .then(b.vertex_count.cmp(&a.vertex_count))
                .then(a.index.cmp(&b.index))
        });
    }
    let mut map = BTreeMap::new();
    for (bone, carrier) in ranked.into_iter().zip(carriers.iter()) {
        map.insert(bone.name.clone(), carrier.clone());
    }
    map
}

pub fn auto_map_attach_bones(source_bones: &[SourceBone]) -> [String; 5] {
    let find = |needles: &[&str]| -> Option<String> {
        source_bones
            .iter()
            .find(|b| {
                let lo = b.name.to_ascii_lowercase();
                needles.iter().any(|k| lo.contains(k))
            })
            .map(|b| b.name.clone())
    };
    let root = find(&["root", "hips", "pelvis", "base"])
        .or_else(|| source_bones.iter().find(|b| b.parent < 0).map(|b| b.name.clone()))
        .or_else(|| source_bones.first().map(|b| b.name.clone()))
        .unwrap_or_default();
    let body = find(&["body", "spine", "chest", "torso", "kosi"]).unwrap_or_else(|| root.clone());
    let head = find(&["head", "skull", "kao"]).unwrap_or_else(|| body.clone());
    let focus = find(&["focus", "head", "skull", "kao"]).unwrap_or_else(|| head.clone());
    let hit = find(&["hit", "body", "spine", "chest"]).unwrap_or_else(|| body.clone());
    [focus, head, body, root, hit]
}

fn clip_category(text: &str) -> Option<&'static str> {
    let s = text.to_ascii_lowercase();
    if s.contains("sleep_1") || s.contains("sleep_bgn") {
        return Some("sleep_start");
    }
    if s.contains("sleep_3") || s.contains("sleep_end") {
        return Some("sleep_end");
    }
    if s.contains("sleep") {
        return Some("sleep");
    }
    if s.contains("dead") || s.contains("death") || s.contains("die") {
        return Some("death");
    }
    if s.contains("dmag") || s.contains("dmg") || s.contains("damage") || s.contains("hurt") || s.contains("hit") {
        return Some("damage");
    }
    if s.contains("guard") || s.contains("block") || s.contains("defend") {
        return Some("guard");
    }
    if s.contains("walk") {
        return Some("walk");
    }
    if s.contains("run") || s.contains("sprint") || s.contains("dash") {
        return Some("run");
    }
    if s.contains("idle") || s.contains("nut") || s.contains("stand") || s.contains("wait") {
        return Some("idle");
    }
    if s.contains("atk") || s.contains("attack") || s.contains("bite") || s.contains("slash") || s.contains("punch") {
        return Some("attack");
    }
    if s.contains("skl") || s.contains("skill") || s.contains("cast") || s.contains("special") || s.contains("sp") {
        return Some("skill");
    }
    if s.contains("ges") || s.contains("gesture") || s.contains("roar") || s.contains("taunt") {
        return Some("gesture");
    }
    None
}

pub fn auto_map_clips(dqxi_clips: &[DonorClip], source_clips: &[SourceClip]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for dc in dqxi_clips {
        let mut combined = dc.name.clone();
        for a in &dc.actions {
            combined.push(' ');
            combined.push_str(a);
        }
        let target_cat = clip_category(&combined);
        let hit = source_clips.iter().find(|sc| {
            let sl = sc.name.to_ascii_lowercase();
            let dl = dc.name.to_ascii_lowercase();
            sl == dl || target_cat.is_some() && clip_category(&sc.name) == target_cat
        });
        let fallback = if target_cat == Some("skill") {
            source_clips.iter().find(|sc| clip_category(&sc.name) == Some("attack"))
        } else if target_cat == Some("run") {
            source_clips.iter().find(|sc| clip_category(&sc.name) == Some("walk"))
        } else {
            None
        };
        if let Some(sc) = hit.or(fallback) {
            map.insert(dc.name.clone(), sc.name.clone());
        }
    }
    map
}

pub fn readable_clip_label(clip_name: &str, actions: &[String]) -> String {
    let lo = clip_name.to_ascii_lowercase();
    if lo.contains("idle") {
        return "Idle".into();
    }
    if lo.contains("walk") {
        return "Walk".into();
    }
    if lo.contains("run") {
        return "Run".into();
    }
    if lo.contains("ges") {
        return "Gesture / taunt".into();
    }
    if lo.contains("dead") {
        return "Death".into();
    }
    if lo.contains("dmag") {
        return "Hit / damage".into();
    }
    if lo.contains("guard") {
        return "Guard".into();
    }
    if lo.contains("sleep_1") {
        return "Sleep (fall asleep)".into();
    }
    if lo.contains("sleep_2") {
        return "Sleep (loop)".into();
    }
    if lo.contains("sleep_3") {
        return "Sleep (wake up)".into();
    }
    if let Some(rest) = lo.split("atk").nth(1) {
        let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        return match num.parse::<u32>() {
            Ok(n) => format!("Attack {n}"),
            Err(_) => "Attack".into(),
        };
    }
    if let Some(rest) = lo.split("skl").nth(1) {
        let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        return match num.parse::<u32>() {
            Ok(n) => format!("Skill {n}"),
            Err(_) => "Skill".into(),
        };
    }
    if !actions.is_empty() {
        return actions.join(", ");
    }
    clip_name.to_string()
}

pub fn show_dialog(ui: &egui::Ui, root: &Path, dlg: &mut MonsterImportDialog, families: &[FamilyChoice], category_bases: &[String]) {
    if !dlg.open {
        return;
    }
    let mut open = true;
    egui::Window::new("Import Monster Model & Animations")
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .default_size([780.0, 620.0])
        .show(ui.ctx(), |ui| {
            let cur_family = category_bases.get(dlg.family_row).cloned().unwrap_or_default();
            let cur_label = families
                .iter()
                .find(|f| f.row == dlg.family_row)
                .map(|f| f.label.as_str())
                .unwrap_or("Pick a family\u{2026}");

            // -- Step 1: Target family & source glTF/GLB ---------------------
            egui::Grid::new("import_hdr_grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label(theme::dim_label("Target family"))
                    .on_hover_text("Row of gamecmn/enemy_category to replace. Unused families (highlighted) affect no retail monster.");
                ui.horizontal(|ui| {
                    let mut picked_row: Option<usize> = None;
                    egui::ComboBox::from_id_salt("import_target_family")
                        .selected_text(cur_label)
                        .width(280.0)
                        .show_ui(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut dlg.family_filter)
                                        .hint_text("Search monster or family\u{2026}")
                                        .desired_width(220.0),
                                );
                                if !dlg.family_filter.is_empty() && ui.small_button("\u{00d7}").clicked() {
                                    dlg.family_filter.clear();
                                }
                            });
                            ui.separator();
                            let q = dlg.family_filter.trim().to_lowercase();
                            egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                                for fc in families {
                                    if !q.is_empty() && !fc.search_text.contains(&q) {
                                        continue;
                                    }
                                    let text = if fc.free {
                                        egui::RichText::new(&fc.label).color(theme::OK)
                                    } else {
                                        egui::RichText::new(&fc.label)
                                    };
                                    if ui
                                        .selectable_label(fc.row == dlg.family_row, text)
                                        .on_hover_text(format!("Family {} (row #{})", fc.family, fc.row))
                                        .clicked()
                                    {
                                        picked_row = Some(fc.row);
                                    }
                                }
                            });
                        });
                    if let Some(new_row) = picked_row {
                        dlg.family_row = new_row;
                        dlg.family_info = None;
                        if let Some(fc) = category_bases.get(new_row) {
                            dlg.start_inspect_family(root, fc);
                        }
                    }

                    ui.label(theme::dim_label("Variant"));
                    if let Some(v) = icons::segmented(
                        ui,
                        &[
                            ("a", dlg.variant == 0, true, "Variant a"),
                            ("b", dlg.variant == 1, true, "Variant b"),
                            ("c", dlg.variant == 2, true, "Variant c"),
                            ("d", dlg.variant == 3, true, "Variant d"),
                        ],
                    ) {
                        dlg.variant = v as u8;
                        dlg.family_info = None;
                        dlg.start_inspect_family(root, &cur_family);
                    }
                });
                ui.end_row();

                ui.label(theme::dim_label("Source model"))
                    .on_hover_text("Path to a rigged .glb or .gltf file (relative to workspace root or absolute)");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut dlg.source_path)
                            .hint_text("path/to/monster.glb or .gltf")
                            .desired_width(390.0),
                    );
                    let can_inspect = !dlg.source_path.trim().is_empty() && !dlg.source_job.running();
                    if ui.add_enabled(can_inspect, egui::Button::new("Inspect model")).clicked() {
                        dlg.start_inspect_source(root);
                    }
                    let can_fam = !cur_family.is_empty() && !dlg.family_job.running();
                    if ui
                        .add_enabled(can_fam, egui::Button::new("Inspect family"))
                        .on_hover_text("Inspect donor skeleton and required clips for the target family")
                        .clicked()
                    {
                        dlg.start_inspect_family(root, &cur_family);
                    }
                });
                ui.end_row();

                ui.label(theme::dim_label("Scale & options"));
                ui.horizontal(|ui| {
                    ui.label(theme::dim_label("Scale"));
                    ui.add(egui::DragValue::new(&mut dlg.scale).range(0.001..=100.0).speed(0.02).max_decimals(3));
                    ui.add_space(8.0);
                    ui.label(theme::dim_label("Battle pack from"))
                        .on_hover_text("Optional donor family whose battle script & clip set to borrow (e.g. m162)");
                    ui.add(egui::TextEdit::singleline(&mut dlg.btl_from).hint_text("same as family").desired_width(110.0));
                    ui.add_space(8.0);
                    ui.checkbox(&mut dlg.add_field_bxon, "Add field animation map")
                        .on_hover_text("Copy m161's field.bxon if this family's _fld pack lacks one");
                });
                ui.end_row();
            });

            // Summaries
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if let Some(src) = &dlg.source_info {
                    let tris: usize = src.meshes.iter().map(|m| m.triangles).sum();
                    ui.label(theme::faint_label(format!(
                        "Model: {} bone(s), {} mesh(es), {} tris, {:.2} \u{00d7} {:.2} u, {} clip(s)",
                        src.bones.len(),
                        src.meshes.len(),
                        tris,
                        src.bounds.width * dlg.scale,
                        src.bounds.height * dlg.scale,
                        src.clips.len()
                    )));
                }
                if let Some(fam) = &dlg.family_info {
                    ui.label(theme::faint_label(format!(
                        "  \u{b7}  Donor {}{}: {} field carrier(s), {} battle clip(s), {} field clip(s){}",
                        fam.family,
                        fam.variant,
                        fam.field_carriers.len(),
                        fam.battle_clips.len(),
                        fam.field_clips.len(),
                        if fam.has_field_bxon { "" } else { " (no field.bxon)" }
                    )));
                }
            });

            ui.separator();

            // -- Step 2 & 3: Bone & Clip mapping inside ScrollArea ----------
            egui::ScrollArea::vertical().max_height(350.0).show(ui, |ui| {
                if let Some(src) = dlg.source_info.clone() {
                    let bone_names: Vec<String> = src.bones.iter().map(|b| b.name.clone()).collect();
                    let clip_names: Vec<String> = src.clips.iter().map(|c| c.name.clone()).collect();

                    egui::CollapsingHeader::new(egui::RichText::new("Battle bone anchors (enemy_battle)").strong())
                        .default_open(true)
                        .show(ui, |ui| {
                            let labels = [
                                ("Focus target", "Where battle cameras & target cursor focus (FocusPoint)"),
                                ("Head bone", "Head attachment bone (effects / hats)"),
                                ("Body bone", "Torso attachment bone"),
                                ("Root bone", "Root bone on the ground"),
                                ("Hit bone", "Hit-effect attachment bone"),
                            ];
                            egui::Grid::new("import_attach_grid").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                                for (k, (lbl, tip)) in labels.iter().enumerate() {
                                    ui.label(theme::dim_label(*lbl)).on_hover_text(*tip);
                                    let cur = dlg.attach_bones[k].clone();
                                    egui::ComboBox::from_id_salt(("imp_attach", k))
                                        .selected_text(if cur.is_empty() { "(first bone)" } else { cur.as_str() })
                                        .width(220.0)
                                        .show_ui(ui, |ui| {
                                            for bn in &bone_names {
                                                if ui.selectable_label(cur == *bn, bn).clicked() {
                                                    dlg.attach_bones[k] = bn.clone();
                                                }
                                            }
                                        });
                                    ui.end_row();
                                }
                            });
                        });

                    if let Some(fam) = dlg.family_info.clone() {
                        ui.add_space(4.0);
                        let carriers = &fam.field_carriers;
                        let mapped_cnt = dlg.bone_map.values().filter(|v| !v.is_empty()).count();
                        egui::CollapsingHeader::new(
                            egui::RichText::new(format!("Field skeleton mapping ({mapped_cnt} / {} donor joints)", carriers.len())).strong(),
                        )
                        .default_open(true)
                        .show(ui, |ui| {
                            if src.bones.len() > carriers.len() {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Model has {} bones and donor has {} field joints: unmapped bones follow their nearest mapped parent.",
                                        src.bones.len(),
                                        carriers.len()
                                    ))
                                    .small()
                                    .color(theme::WARN),
                                );
                            }
                            if ui.small_button("Auto-map bones").clicked() {
                                dlg.bone_map = auto_map_bones(&src.bones, carriers);
                            }
                            egui::Grid::new("import_bone_map_grid").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                                for sb in &src.bones {
                                    ui.label(format!("{} ({} verts)", sb.name, sb.vertex_count));
                                    let cur = dlg.bone_map.get(&sb.name).cloned().unwrap_or_default();
                                    egui::ComboBox::from_id_salt(("imp_bone_map", sb.index))
                                        .selected_text(if cur.is_empty() { "(inherit parent)" } else { cur.as_str() })
                                        .width(220.0)
                                        .show_ui(ui, |ui| {
                                            if ui.selectable_label(cur.is_empty(), "(inherit parent)").clicked() {
                                                dlg.bone_map.remove(&sb.name);
                                            }
                                            for c in carriers {
                                                if ui.selectable_label(cur == *c, c).clicked() {
                                                    dlg.bone_map.insert(sb.name.clone(), c.clone());
                                                }
                                            }
                                        });
                                    ui.end_row();
                                }
                            });
                        });

                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui.small_button("Auto-map clips").clicked() {
                                dlg.field_clip_map = auto_map_clips(&fam.field_clips, &src.clips);
                                dlg.battle_clip_map = auto_map_clips(&fam.battle_clips, &src.clips);
                            }
                        });

                        egui::CollapsingHeader::new(egui::RichText::new("Field animations").strong())
                            .default_open(true)
                            .show(ui, |ui| {
                                clip_mapping_grid(ui, "fld_clip_grid", &fam.field_clips, &clip_names, &mut dlg.field_clip_map);
                            });

                        egui::CollapsingHeader::new(egui::RichText::new("Battle animations").strong())
                            .default_open(true)
                            .show(ui, |ui| {
                                clip_mapping_grid(ui, "btl_clip_grid", &fam.battle_clips, &clip_names, &mut dlg.battle_clip_map);
                            });
                    }
                } else {
                    ui.label(theme::faint_label("Enter a .glb or .gltf path and click \"Inspect model\" to configure bone and animation mappings."));
                }
            });

            ui.separator();
            if !dlg.error.is_empty() {
                ui.label(egui::RichText::new(&dlg.error).color(theme::ERR));
            } else if !dlg.status.is_empty() {
                ui.label(theme::dim_label(&dlg.status));
            }

            ui.horizontal(|ui| {
                let busy = dlg.import_job.running() || dlg.source_job.running() || dlg.family_job.running();
                let ready = dlg.source_info.is_some() && dlg.family_info.is_some() && !cur_family.is_empty() && !busy;
                if ui
                    .add_enabled(ready, theme::filled_button("Import & Stage to Mod", theme::ACCENT))
                    .clicked()
                {
                    dlg.start_import(root, &cur_family);
                }
                if ui.button("Close").clicked() {
                    dlg.open = false;
                }
            });
        });
    if !open {
        dlg.open = false;
    }
}

fn clip_mapping_grid(ui: &mut egui::Ui, id: &str, dqxi_clips: &[DonorClip], source_clips: &[String], map: &mut BTreeMap<String, String>) {
    egui::Grid::new(id).num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
        for (i, dc) in dqxi_clips.iter().enumerate() {
            let label = readable_clip_label(&dc.name, &dc.actions);
            let mut tip = format!("Clip: {} ({} frames{})", dc.name, dc.frames, if dc.is_loop { ", looping" } else { "" });
            if !dc.actions.is_empty() {
                tip.push_str(&format!("\nActions: {}", dc.actions.join(", ")));
            }
            ui.label(theme::dim_label(label)).on_hover_text(tip);
            let cur = map.get(&dc.name).cloned().unwrap_or_default();
            egui::ComboBox::from_id_salt((id, i))
                .selected_text(if cur.is_empty() { "(keep donor / none)" } else { cur.as_str() })
                .width(240.0)
                .show_ui(ui, |ui| {
                    if ui.selectable_label(cur.is_empty(), "(keep donor / none)").clicked() {
                        map.remove(&dc.name);
                    }
                    for sc in source_clips {
                        if ui.selectable_label(cur == *sc, sc).clicked() {
                            map.insert(dc.name.clone(), sc.clone());
                        }
                    }
                });
            ui.end_row();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_map_bones_prefers_roots_and_weighted_bones_within_carrier_limit() {
        let bones = vec![
            SourceBone { index: 0, name: "root".into(), parent: -1, vertex_count: 10 },
            SourceBone { index: 1, name: "tiny_tip".into(), parent: 0, vertex_count: 0 },
            SourceBone { index: 2, name: "body".into(), parent: 0, vertex_count: 250 },
            SourceBone { index: 3, name: "head".into(), parent: 2, vertex_count: 120 },
        ];
        let carriers = vec!["BN_Hips".into(), "BN_Spine1".into(), "BN_Head".into()];
        let mapped = auto_map_bones(&bones, &carriers);
        assert_eq!(mapped.len(), 3);
        assert_eq!(mapped.get("root").map(String::as_str), Some("BN_Hips"));
        assert_eq!(mapped.get("body").map(String::as_str), Some("BN_Spine1"));
        assert_eq!(mapped.get("head").map(String::as_str), Some("BN_Head"));
        assert!(!mapped.contains_key("tiny_tip"));
    }

    #[test]
    fn auto_map_attach_bones_and_clips_match_standard_names() {
        let bones = vec![
            SourceBone { index: 0, name: "Hips".into(), parent: -1, vertex_count: 20 },
            SourceBone { index: 1, name: "Spine_Torso".into(), parent: 0, vertex_count: 100 },
            SourceBone { index: 2, name: "Skull_Head".into(), parent: 1, vertex_count: 60 },
        ];
        assert_eq!(
            auto_map_attach_bones(&bones),
            ["Skull_Head", "Skull_Head", "Spine_Torso", "Hips", "Spine_Torso"]
        );

        let dq_clips = vec![
            DonorClip { name: "cbhm_idle0".into(), frames: 30, is_loop: true, actions: vec!["nut".into()] },
            DonorClip { name: "cblm_walk_f".into(), frames: 34, is_loop: true, actions: vec!["Walk".into()] },
            DonorClip { name: "cbhm_atk1".into(), frames: 41, is_loop: false, actions: vec!["atk1".into()] },
            DonorClip { name: "cbhm_skl01_1".into(), frames: 60, is_loop: false, actions: vec![] },
            DonorClip { name: "cbhm_dead".into(), frames: 80, is_loop: false, actions: vec!["dead".into()] },
        ];
        let src_clips = vec![
            SourceClip { name: "Idle_Loop".into(), duration: 1.0, frames: 30 },
            SourceClip { name: "Walk_Cycle".into(), duration: 1.1, frames: 33 },
            SourceClip { name: "Bite_Attack".into(), duration: 0.8, frames: 24 },
            SourceClip { name: "Death_Fall".into(), duration: 1.5, frames: 45 },
        ];
        let cm = auto_map_clips(&dq_clips, &src_clips);
        assert_eq!(cm.get("cbhm_idle0").map(String::as_str), Some("Idle_Loop"));
        assert_eq!(cm.get("cblm_walk_f").map(String::as_str), Some("Walk_Cycle"));
        assert_eq!(cm.get("cbhm_atk1").map(String::as_str), Some("Bite_Attack"));
        assert_eq!(cm.get("cbhm_skl01_1").map(String::as_str), Some("Bite_Attack")); // fallback from attack
        assert_eq!(cm.get("cbhm_dead").map(String::as_str), Some("Death_Fall"));
        assert_eq!(readable_clip_label("cblm_walk_f", &["Walk".into()]), "Walk");
        assert_eq!(readable_clip_label("cbhm_atk1", &["atk1".into()]), "Attack 1");
        assert_eq!(readable_clip_label("cbhm_skl02_1", &[]), "Skill 2");
    }
}
