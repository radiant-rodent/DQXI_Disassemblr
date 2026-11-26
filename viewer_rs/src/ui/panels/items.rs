//! Dedicated Item Editor & Creator backed by `syscmn/item.json` (`TableDoc`).
//!
//! Uses `game_assets/maps/item_catalog.json` for rich categories & subcategories
//! and `game_assets/textures/ui/item/<icon>.png` for live in-game icon previews,
//! matching the categorized icon-card browser from the Loot Picker (`loot_ui.rs`).
//! Only type-appropriate fields are shown for each item category (e.g. Weapons
//! show Attack + Forge tier + 3D models; Consumables show Name/Description/Prices).

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::Receiver;

use eframe::egui;

use crate::app::ViewerApp;
use crate::data::tables::{Field, TableDoc, Value};
use crate::theme;
use crate::ui::icons::{self, Icon};

const ITEM_REL: &str = "syscmn/item.json";

const CATEGORIES: &[&str] = &[
    "All",
    "Consumables",
    "Weapons",
    "Armour",
    "Accessories",
    "Materials",
    "Recipes",
    "Key Items",
];

const SPECIAL_EFFECTS: &[(u8, &str)] = &[
    (0, "Poison on hit (%)"),
    (1, "Envenom on hit (%)"),
    (2, "Sleep on hit (%)"),
    (4, "Dazzle on hit (%)"),
    (7, "Confusion on hit (%)"),
    (8, "Beguile on hit (%)"),
    (9, "Instant death on hit (%)"),
    (10, "Lower Defence on hit (%)"),
    (11, "Lower Attack on hit (%)"),
    (13, "Lower elemental resist on hit (%)"),
    (25, "Extra damage vs Metal (%)"),
    (34, "Drain HP on hit (%)"),
    (37, "Fire damage reduction (%)"),
    (38, "Ice damage reduction (%)"),
    (39, "Wind damage reduction (%)"),
    (40, "Lightning damage reduction (%)"),
    (41, "Earth damage reduction (%)"),
    (42, "Dark damage reduction (%)"),
    (43, "Light damage reduction (%)"),
    (44, "All elemental reduction (%)"),
    (51, "Resist Sleep (%)"),
    (53, "Resist Confusion (%)"),
    (54, "Resist Beguile (%)"),
    (55, "Resist Fizzle (%)"),
    (56, "Resist Dazzle (%)"),
    (57, "Resist Paralysis (%)"),
    (58, "Resist Poison (%)"),
    (59, "Resist Instant Death (%)"),
    (60, "Resist Death / Curse (%)"),
    (61, "Resist Curse (%)"),
    (62, "Resist Hex / Drain (%)"),
    (63, "Resist Immobility (%)"),
    (64, "Resist Status (Group A) (%)"),
    (65, "Resist Status (Group B) (%)"),
    (66, "Resist Status (Group C) (%)"),
    (67, "Resist Status (Group D) (%)"),
    (70, "Reflect spells (%)"),
    (71, "Auto-heal HP / turn (%)"),
    (72, "Auto-heal MP / turn"),
    (73, "Auto-heal HP / turn"),
    (74, "Strike twice (Falcon)"),
    (75, "1 dmg or instant kill"),
    (76, "Hit all enemies in group"),
    (77, "+1 dmg to Metal monsters"),
    (81, "Reflect physical damage (%)"),
    (82, "Recover HP while walking"),
    (83, "Recover MP while walking"),
    (85, "Earn EXP while walking"),
    (86, "Recover MP when hit (%)"),
    (87, "Boost item drop rate (%)"),
    (89, "Bonus dmg vs Slimes (%)"),
    (90, "Bonus dmg vs Beasts (%)"),
    (91, "Bonus dmg vs Dragons (%)"),
    (92, "Bonus dmg vs Demons (%)"),
    (93, "Bonus dmg vs Plants (%)"),
    (94, "Bonus dmg vs Undead (%)"),
    (95, "Bonus dmg vs Bugs (%)"),
    (96, "Bonus dmg vs Birds (%)"),
    (97, "Bonus dmg vs Aquatic (%)"),
    (98, "Bonus dmg vs Material (%)"),
    (99, "Bonus dmg vs Machine (%)"),
    (100, "Bonus dmg vs Humanoid (%)"),
    (114, "Pep chance boost (%)"),
    (115, "Steal rate boost (%)"),
    (116, "Bonus EXP (%)"),
    (117, "Bonus Gold (%)"),
    (119, "Fire elemental attack"),
    (120, "Ice elemental attack"),
    (121, "Wind elemental attack"),
    (122, "Lightning elemental attack"),
    (125, "Light elemental attack"),
];

fn effect_label(id: u8) -> String {
    if id == 255 {
        return "None".into();
    }
    if let Some((_, name)) = SPECIAL_EFFECTS.iter().find(|(k, _)| *k == id) {
        format!("{name}  (#{id})")
    } else if id >= 127 {
        format!("Outfit / Set piece  (#{id})")
    } else {
        format!("Special effect #{id}")
    }
}

const PARTY_BITS: &[(&str, u16)] = &[
    ("Hero", 0x001),
    ("Erik", 0x002),
    ("Veronica", 0x004),
    ("Serena", 0x008 | 0x100),
    ("Sylvando", 0x010),
    ("Rab", 0x020),
    ("Jade", 0x040),
    ("Hendrik", 0x080),
];

#[derive(Clone, Debug)]
struct CatalogEntry {
    cat: String,
    sub: String,
}

#[derive(Default)]
struct NewItemDialog {
    open: bool,
    template_row: usize,
    cat: String,
    sub: String,
    icon: String,
    name: String,
    description: String,
    buy_price: u32,
    attack: u16,
    defence: u8,
    error: Option<String>,
    /// true: a NEW row with its own id (tools/table_extend.py), false: take over an unused placeholder row
    as_new_row: bool,
}

pub struct ItemsPanel {
    doc: Option<TableDoc>,
    tried_load: bool,
    model_refs: Vec<(i64, String)>,
    /// Keyed by `item.bxon` row index (matching `item_catalog.json`'s `"id"` field).
    catalog_by_row: HashMap<usize, CatalogEntry>,
    icon_cache: HashMap<String, Option<egui::TextureHandle>>,
    query: String,
    category: String,
    subcategory: String,
    base_only: bool,
    only_modified: bool,
    rows: Vec<usize>,
    filter_dirty: bool,
    selected: usize,
    // Draft text buffers so typing doesn't spam the undo stack one char at a time
    draft_for: Option<usize>,
    name_draft: String,
    desc_draft: String,
    model_search: String,
    effect_search: String,
    new_dialog: NewItemDialog,
    save_job: Option<Receiver<Result<String, String>>>,
    /// the save rebuilt item_catalog.json: re-read it here, in the loot picker and the level editor
    catalog_stale: bool,
    /// icon picker / PNG import (tools/item_icon.py)
    icon_filter: String,
    icon_png: String,
    icon_job: crate::ui::tool_job::ToolJob,
    icon_target: Option<(usize, String)>,
    icon_msg: String,
    icon_files: Option<Vec<String>>,
    /// weapon model from a sprite (tools/weapon_model.py)
    weapon_png: String,
    weapon_grip: [f32; 2],
    weapon_px: f32,
    weapon_free: Option<serde_json::Value>,
    weapon_pick: usize,
    weapon_job: crate::ui::tool_job::ToolJob,
    weapon_kind: String,
    weapon_target: Option<usize>,
    weapon_msg: String,
    status: String,
    status_bad: bool,
}

impl Default for ItemsPanel {
    fn default() -> Self {
        Self {
            doc: None,
            tried_load: false,
            model_refs: Vec::new(),
            catalog_by_row: HashMap::new(),
            icon_cache: HashMap::new(),
            query: String::new(),
            category: "All".into(),
            subcategory: "All".into(),
            base_only: true,
            only_modified: false,
            rows: Vec::new(),
            filter_dirty: true,
            selected: 0,
            draft_for: None,
            name_draft: String::new(),
            desc_draft: String::new(),
            model_search: String::new(),
            effect_search: String::new(),
            new_dialog: NewItemDialog::default(),
            save_job: None,
            catalog_stale: false,
            icon_filter: String::new(),
            icon_png: String::new(),
            icon_job: Default::default(),
            icon_target: None,
            icon_msg: String::new(),
            icon_files: None,
            weapon_png: String::new(),
            weapon_grip: [3.0, 3.0],
            weapon_px: 0.06,
            weapon_free: None,
            weapon_pick: 0,
            weapon_job: Default::default(),
            weapon_kind: String::new(),
            weapon_target: None,
            weapon_msg: String::new(),
            status: String::new(),
            status_bad: false,
        }
    }
}

impl ItemsPanel {
    /// The selected item when it is a weapon (icon w_...): (row, name), for the Playtest panel's equip-look switch.
    pub fn selected_weapon(&self) -> Option<(usize, String)> {
        let doc = self.doc.as_ref()?;
        let icon = doc.text_value(self.selected, &field_by(doc, "icon")?);
        if !icon.starts_with("w_") {
            return None;
        }
        let name = field_by(doc, "name").map(|f| doc.text_value(self.selected, &f)).unwrap_or_default();
        Some((self.selected, name.split_whitespace().collect::<Vec<_>>().join(" ")))
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn modified_cells(&self) -> usize {
        let Some(doc) = &self.doc else { return 0 };
        let mut n = 0;
        for row in 0..doc.row_count() {
            for field in doc.fields() {
                if doc.is_dirty(row, field) {
                    n += 1;
                }
            }
        }
        n
    }

    pub fn can_undo(&self) -> bool {
        self.doc.as_ref().is_some_and(|d| d.can_undo())
    }

    pub fn can_redo(&self) -> bool {
        self.doc.as_ref().is_some_and(|d| d.can_redo())
    }

    fn ensure_loaded(&mut self, dirs: &crate::utils::Dirs, data: &mut crate::app::Data) {
        if self.tried_load {
            return;
        }
        self.tried_load = true;
        self.doc = TableDoc::open(dirs, ITEM_REL);
        self.model_refs = data.tables.reference_options(dirs, "gamecmn/res_model3d.json");
        self.catalog_by_row = load_catalog_meta(&dirs.root);
        self.filter_dirty = true;
        if let Some(doc) = &self.doc {
            if let Some(id_f) = field_by(doc, "id") {
                if let Some(first) = (0..doc.row_count()).find(|&r| int_val(doc, r, &id_f) != 0) {
                    self.selected = first;
                }
            }
        }
    }

    fn classify_row(&self, doc: &TableDoc, row: usize) -> (String, String) {
        if let Some(entry) = self.catalog_by_row.get(&row) {
            return (entry.cat.clone(), entry.sub.clone());
        }
        // Fallback for newly created items or entries missing from item_catalog.json
        let icon = field_by(doc, "icon").map(|f| doc.text_value(row, &f)).unwrap_or_default();
        let atk = field_by(doc, "attack").map(|f| int_val(doc, row, &f)).unwrap_or(0);
        let def = field_by(doc, "defence").map(|f| int_val(doc, row, &f)).unwrap_or(0);
        let grp = field_by(doc, "group").map(|f| int_val(doc, row, &f)).unwrap_or(0);
        if icon.starts_with("w_") || atk > 0 {
            ("Weapons".into(), "Weapon".into())
        } else if icon.starts_with("a_") || icon.starts_with("s_") || icon.starts_with("h_") || def > 0 {
            ("Armour".into(), "Armour".into())
        } else if icon.starts_with("i_acc") {
            ("Accessories".into(), "Accessory".into())
        } else if icon.starts_with("i_use") || grp == 37 || grp == 39 || grp == 45 {
            ("Consumables".into(), "Consumable".into())
        } else if icon.starts_with("i_mat") {
            ("Materials".into(), "Material".into())
        } else if icon.starts_with("i_rec") || grp == 7 {
            ("Recipes".into(), "Recipe".into())
        } else if icon.starts_with("i_key") || icon.starts_with("i_imp") {
            ("Key Items".into(), "Key Item".into())
        } else {
            ("Materials".into(), "Other".into())
        }
    }

    fn icon_tex(&mut self, ctx: &egui::Context, root: &Path, icon_stem: &str) -> Option<egui::TextureHandle> {
        if icon_stem.is_empty() {
            return None;
        }
        if let Some(cached) = self.icon_cache.get(icon_stem) {
            return cached.clone();
        }
        let path = root.join("game_assets/textures/ui/item").join(format!("{icon_stem}.png"));
        let handle = crate::utils::decode_image(&path, None)
            .ok()
            .map(|img| ctx.load_texture(format!("item_ed_icon/{icon_stem}"), img, egui::TextureOptions::NEAREST));
        self.icon_cache.insert(icon_stem.to_string(), handle.clone());
        handle
    }

    fn sync_drafts(&mut self) {
        if self.draft_for == Some(self.selected) {
            return;
        }
        let Some(doc) = &self.doc else { return };
        self.draft_for = Some(self.selected);
        self.name_draft = field_by(doc, "name")
            .map(|f| doc.text_value(self.selected, &f))
            .unwrap_or_default();
        self.desc_draft = field_by(doc, "description")
            .map(|f| doc.text_value(self.selected, &f))
            .unwrap_or_default();
    }

    fn rebuild_rows(&mut self) {
        self.filter_dirty = false;
        self.rows.clear();
        let Some(doc) = &self.doc else { return };
        let q = self.query.trim().to_lowercase();
        let f_id = field_by(doc, "id");
        let f_name = field_by(doc, "name");
        let f_desc = field_by(doc, "description");
        let f_icon = field_by(doc, "icon");
        let f_upg = field_by(doc, "upgrade_level");

        for row in 0..doc.row_count() {
            let id = f_id.as_ref().map(|f| int_val(doc, row, f)).unwrap_or(0);
            if id == 0 {
                continue;
            }
            let dirty = row_is_dirty(doc, row);
            if self.only_modified && !dirty {
                continue;
            }
            let upg = f_upg.as_ref().map(|f| int_val(doc, row, f)).unwrap_or(0);
            if self.base_only && upg > 0 && !self.only_modified {
                continue;
            }
            let (cat, sub) = self.classify_row(doc, row);
            if self.category != "All" && cat != self.category {
                continue;
            }
            if self.subcategory != "All" && sub != self.subcategory {
                continue;
            }
            if !q.is_empty() {
                let name = f_name.as_ref().map(|f| doc.text_value(row, f)).unwrap_or_default();
                let desc = f_desc.as_ref().map(|f| doc.text_value(row, f)).unwrap_or_default();
                let icon = f_icon.as_ref().map(|f| doc.text_value(row, f)).unwrap_or_default();
                let hit = name.to_lowercase().contains(&q)
                    || desc.to_lowercase().contains(&q)
                    || icon.to_lowercase().contains(&q)
                    || id.to_string().contains(&q);
                if !hit {
                    continue;
                }
            }
            self.rows.push(row);
        }
    }

    fn open_new_dialog(&mut self, template_row: usize) {
        let Some(doc) = &self.doc else { return };
        let (cat, sub) = self.classify_row(doc, template_row);
        let name = field_by(doc, "name").map(|f| doc.text_value(template_row, &f)).unwrap_or_default();
        let desc = field_by(doc, "description").map(|f| doc.text_value(template_row, &f)).unwrap_or_default();
        let icon = field_by(doc, "icon").map(|f| doc.text_value(template_row, &f)).unwrap_or_default();
        let buy = field_by(doc, "buy_price").map(|f| int_val(doc, template_row, &f).max(0) as u32).unwrap_or(0);
        let atk = field_by(doc, "attack").map(|f| int_val(doc, template_row, &f).clamp(0, 400) as u16).unwrap_or(0);
        let def = field_by(doc, "defence").map(|f| int_val(doc, template_row, &f).clamp(0, 255) as u8).unwrap_or(0);
        self.new_dialog = NewItemDialog {
            open: true,
            template_row,
            cat,
            sub,
            icon,
            name: if name.is_empty() { "New Item".into() } else { format!("{name} +") },
            description: desc,
            buy_price: buy,
            attack: atk,
            defence: def,
            error: None,
            as_new_row: self.doc.as_ref().is_some_and(|d| new_rows_left(d) > 0),
        };
    }

    fn poll_save(&mut self) {
        let done = self.save_job.as_ref().and_then(|rx| rx.try_recv().ok());
        if let Some(result) = done {
            self.save_job = None;
            match result {
                Ok(msg) => {
                    self.status = msg;
                    self.status_bad = false;
                    self.catalog_stale = true;
                }
                Err(err) => {
                    self.status = err;
                    self.status_bad = true;
                }
            }
        }
    }

    fn start_save(&mut self, root: &Path) {
        let Some(doc) = &self.doc else { return };
        if let Some(error) = doc.validation_error() {
            self.status = format!("Cannot save: {error}");
            self.status_bad = true;
            return;
        }
        let out = root.join("build").join("table_edits").join(ITEM_REL).with_extension("bxon");
        if let Some(parent) = out.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                self.status = format!("Cannot create {}", parent.display());
                self.status_bad = true;
                return;
            }
        }
        if let Err(err) = std::fs::write(&out, &doc.bytes) {
            self.status = format!("Cannot write {}: {err}", out.display());
            self.status_bad = true;
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.save_job = Some(rx);
        self.status = "Rebuilding syscmn.pack into mod/romfs\u{2026}".into();
        self.status_bad = false;
        let root = root.to_path_buf();
        std::thread::spawn(move || {
            let script = root.join("tools").join("table_edit.py");
            let result = std::process::Command::new("python")
                .arg(&script)
                .arg("save-mod")
                .arg(ITEM_REL)
                .arg("--patched")
                .arg(&out)
                .current_dir(&root)
                .output();
            if matches!(&result, Ok(o) if o.status.success()) {
                // names for the loot picker / chest summaries (docs/EDITOR_GAPS_PLAN.md 5.4)
                let _ = std::process::Command::new("python")
                    .args(["-m", "tools.item_catalog", "--table"])
                    .arg(&out)
                    .current_dir(&root)
                    .output();
            }
            let message = match result {
                Ok(o) if o.status.success() => Ok(format!("Saved: {}", String::from_utf8_lossy(&o.stdout).trim())),
                Ok(o) => Err(format!("Pack rebuild failed: {}", String::from_utf8_lossy(&o.stderr).trim())),
                Err(e) => Err(format!("Could not run python: {e}")),
            };
            let _ = tx.send(message);
        });
    }
}

pub fn undo_active(app: &mut ViewerApp) {
    if let Some(doc) = app.panels.items.doc.as_mut() {
        doc.undo();
    }
    app.panels.items.draft_for = None;
    app.panels.items.filter_dirty = true;
}

pub fn redo_active(app: &mut ViewerApp) {
    if let Some(doc) = app.panels.items.doc.as_mut() {
        doc.redo();
    }
    app.panels.items.draft_for = None;
    app.panels.items.filter_dirty = true;
}

pub fn save_active(app: &mut ViewerApp) {
    if app.panels.items.save_job.is_none() && app.panels.items.modified_cells() > 0 {
        let root = app.dirs.root.clone();
        app.panels.items.start_save(&root);
    }
}

pub fn show(app: &mut ViewerApp, ui: &mut egui::Ui) {
    if !app.data().is_some_and(|d| d.tables.ready) {
        ui.centered_and_justified(|ui| {
            ui.label(theme::dim_label("Indexing game tables\u{2026}"));
        });
        return;
    }
    let dirs = app.dirs.clone();
    if let Some(data) = app.data.as_mut() {
        app.panels.items.ensure_loaded(&dirs, data);
    }
    app.panels.items.poll_save();
    if std::mem::take(&mut app.panels.items.catalog_stale) {
        let root = app.dirs.root.clone();
        app.panels.items.catalog_by_row = load_catalog_meta(&root);
        crate::ui::panels::loot_ui::reload_catalog(&root);
        crate::ui::panels::editor::reload_item_names(&root);
        app.panels.items.filter_dirty = true;
    }
    poll_icon_job(&mut app.panels.items, ui.ctx());
    poll_weapon_job(&mut app.panels.items, ui.ctx());
    if app.panels.items.save_job.is_some() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(120));
    }
    if app.panels.items.doc.is_none() {
        ui.centered_and_justified(|ui| {
            ui.label(theme::dim_label("Could not open syscmn/item.json (check game_assets/tables/packs/syscmn/item.json)."));
        });
        return;
    }
    if app.panels.items.filter_dirty {
        app.panels.items.rebuild_rows();
    }
    app.panels.items.sync_drafts();

    let ctx = ui.ctx().clone();
    let mut open_raw_table = false;
    let mut jump_model: Option<String> = None;

    // -- Top action bar ------------------------------------------------------
    let bar = egui::Frame::new()
        .fill(theme::BG_RAISED)
        .inner_margin(egui::Margin::symmetric(10, 5))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let panel = &mut app.panels.items;
                let free_slots = panel.doc.as_ref().map(|d| d.free_rows().len()).unwrap_or(0);
                let new_left = panel.doc.as_ref().map(new_rows_left).unwrap_or(0);
                let new_btn = theme::filled_button("+ New Item", theme::ACCENT);
                let tip = if free_slots + new_left > 0 {
                    "Create a new item, starting as a copy of the selected one (type, icon, stats)".to_string()
                } else {
                    "No room left: the save cannot track more items and there are no unused placeholder slots".into()
                };
                if ui.add_enabled(free_slots + new_left > 0, new_btn).on_hover_text(tip).clicked() {
                    let tpl = panel.selected;
                    panel.open_new_dialog(tpl);
                }
                ui.label(theme::faint_label(format!("{new_left} new rows left \u{b7} {free_slots} free slots")))
                    .on_hover_text("New rows: added after the game's items, with their own id. Free slots: unused placeholder rows of the game.");

                if !panel.status.is_empty() {
                    icons::vsep(ui);
                    let col = if panel.status_bad { theme::ERR } else { theme::OK };
                    ui.label(egui::RichText::new(&panel.status).color(col).size(12.0));
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let dirty_cells = panel.modified_cells();
                    let dirty = dirty_cells > 0;
                    let saving = panel.save_job.is_some();
                    let label = if saving {
                        "Saving\u{2026}".to_string()
                    } else if dirty {
                        format!("Save to mod ({dirty_cells})")
                    } else {
                        "Save to mod".to_string()
                    };
                    let save_btn = if dirty && !saving {
                        theme::filled_button(label, theme::ACCENT)
                    } else {
                        egui::Button::new(egui::RichText::new(label).color(theme::TEXT_DIM)).fill(theme::BG_HOVER)
                    };
                    if ui
                        .add_enabled(dirty && !saving, save_btn)
                        .on_hover_text("Write patched syscmn/item.bxon and rebuild mod/romfs/syscmn.pack  (Ctrl+S)")
                        .clicked()
                    {
                        panel.start_save(&dirs.root);
                    }
                    icons::icon_menu_button(ui, "items_more_menu", Icon::More, None, "More item table actions", |ui| {
                        if ui.add_enabled(dirty, egui::Button::new("Revert all changes").frame(false)).clicked() {
                            if let Some(doc) = panel.doc.as_mut() {
                                doc.revert();
                            }
                            panel.draft_for = None;
                            panel.filter_dirty = true;
                            panel.status = "Reverted all item edits".into();
                            panel.status_bad = false;
                            ui.close();
                        }
                        if ui.add(egui::Button::new("Open raw table in Tables\u{2026}").frame(false)).clicked() {
                            open_raw_table = true;
                            ui.close();
                        }
                    });
                    icons::vsep(ui);
                    if icons::icon_button(ui, Icon::Redo, false, panel.can_redo(), "Redo  (Ctrl+Y)").clicked() {
                        if let Some(doc) = panel.doc.as_mut() {
                            doc.redo();
                        }
                        panel.draft_for = None;
                        panel.filter_dirty = true;
                    }
                    if icons::icon_button(ui, Icon::Undo, false, panel.can_undo(), "Undo  (Ctrl+Z)").clicked() {
                        if let Some(doc) = panel.doc.as_mut() {
                            doc.undo();
                        }
                        panel.draft_for = None;
                        panel.filter_dirty = true;
                    }
                });
            });
        });
    let br = bar.response.rect;
    ui.painter().line_segment([egui::pos2(br.left(), br.bottom()), egui::pos2(br.right(), br.bottom())], egui::Stroke::new(1.0, theme::BORDER));

    // -- Left categorized icon-card browser (matching loot_ui.rs) ------------
    egui::Panel::left("items_master_list")
        .resizable(true)
        .default_size(450.0)
        .min_size(270.0)
        .max_size(680.0)
        .frame(egui::Frame::new().fill(theme::BG_PANEL).inner_margin(egui::Margin::same(10)))
        .show(ui, |ui| {
            let panel = &mut app.panels.items;

            // 1. Search + Base-only toggle
            ui.horizontal(|ui| {
                let clear_w = if panel.query.is_empty() { 0.0 } else { 24.0 };
                let w = (ui.available_width() - clear_w).max(120.0);
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut panel.query)
                        .hint_text("Search name, description, or #ID\u{2026}")
                        .desired_width(w),
                );
                if edit.changed() {
                    panel.filter_dirty = true;
                }
                if !panel.query.is_empty() && ui.small_button("\u{00d7}").on_hover_text("Clear search").clicked() {
                    panel.query.clear();
                    panel.filter_dirty = true;
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui
                    .checkbox(&mut panel.base_only, "Base items only (hide +1/+2/+3)")
                    .on_hover_text("Hide forged +1, +2, +3 equipment tiers; switch tiers in the inspector header")
                    .changed()
                {
                    panel.filter_dirty = true;
                }
                let mod_count = panel.modified_cells();
                if mod_count > 0 || panel.only_modified {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let lbl = egui::RichText::new("\u{25cf} Edited").size(11.5).color(theme::ACCENT);
                        if ui.selectable_label(panel.only_modified, lbl).clicked() {
                            panel.only_modified = !panel.only_modified;
                            panel.filter_dirty = true;
                        }
                    });
                }
            });

            ui.add_space(4.0);

            // 2. Clean single-row Category + Subcategory dropdowns
            let mut subcats: Vec<String> = Vec::new();
            if panel.category != "All" {
                for entry in panel.catalog_by_row.values() {
                    if entry.cat == panel.category && !subcats.contains(&entry.sub) {
                        subcats.push(entry.sub.clone());
                    }
                }
                subcats.sort();
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let has_sub = subcats.len() > 1;
                let half_w = if has_sub {
                    ((ui.available_width() - 10.0) * 0.5).max(110.0)
                } else {
                    ui.available_width().max(140.0)
                };
                egui::ComboBox::from_id_salt("item_cat_combo")
                    .selected_text(format!("Category: {}", panel.category))
                    .width(half_w)
                    .show_ui(ui, |ui| {
                        for &cat in CATEGORIES {
                            if ui.selectable_label(panel.category == cat, cat).clicked() && panel.category != cat {
                                panel.category = cat.to_string();
                                panel.subcategory = "All".into();
                                panel.filter_dirty = true;
                            }
                        }
                    });
                if has_sub {
                    egui::ComboBox::from_id_salt("item_sub_combo")
                        .selected_text(format!("Type: {}", panel.subcategory))
                        .width(half_w)
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(panel.subcategory == "All", "All").clicked() {
                                panel.subcategory = "All".into();
                                panel.filter_dirty = true;
                            }
                            for sub in &subcats {
                                if ui.selectable_label(panel.subcategory == *sub, sub).clicked() {
                                    panel.subcategory = sub.clone();
                                    panel.filter_dirty = true;
                                }
                            }
                        });
                }
            });

            ui.add_space(2.0);
            ui.label(theme::faint_label(format!("{} items", panel.rows.len())));
            ui.separator();

            // 4. Virtualized 1- or 2-column icon card grid
            let list_w = ui.available_width();
            let cols = if list_w >= 400.0 { 2 } else { 1 };
            let card_h = 46.0;
            let card_w = ((list_w - 14.0 - (cols as f32 - 1.0) * 6.0) / cols as f32).max(140.0);
            let row_count = panel.rows.len().div_ceil(cols);

            if panel.rows.is_empty() {
                ui.add_space(16.0);
                ui.label(theme::faint_label("No items match this filter."));
                return;
            }

            let rows_snapshot = panel.rows.clone();
            let selected_row = panel.selected;
            let mut newly_selected: Option<usize> = None;
            let mut scroll_row: Option<usize> = None;

            if !ui.ctx().egui_wants_keyboard_input() && !rows_snapshot.is_empty() {
                if cols == 1 {
                    if let Some((row, pos)) = crate::ui::list_nav(ui.ctx(), &rows_snapshot, Some(&selected_row)) {
                        newly_selected = Some(row);
                        scroll_row = Some(pos);
                    }
                } else {
                    let (left, right, up, down, pu, pd, home, end) = ui.ctx().input(|i| {
                        (
                            i.key_pressed(egui::Key::ArrowLeft),
                            i.key_pressed(egui::Key::ArrowRight),
                            i.key_pressed(egui::Key::ArrowUp),
                            i.key_pressed(egui::Key::ArrowDown),
                            i.key_pressed(egui::Key::PageUp),
                            i.key_pressed(egui::Key::PageDown),
                            i.key_pressed(egui::Key::Home),
                            i.key_pressed(egui::Key::End),
                        )
                    });
                    if left || right || up || down || pu || pd || home || end {
                        let last = rows_snapshot.len() - 1;
                        let cur = rows_snapshot.iter().position(|&r| r == selected_row).unwrap_or(0);
                        let next_pos = if home {
                            0
                        } else if end {
                            last
                        } else if left {
                            cur.saturating_sub(1)
                        } else if right {
                            (cur + 1).min(last)
                        } else if up {
                            cur.saturating_sub(cols)
                        } else if down {
                            (cur + cols).min(last)
                        } else if pu {
                            cur.saturating_sub(cols * 10)
                        } else {
                            (cur + cols * 10).min(last)
                        };
                        newly_selected = Some(rows_snapshot[next_pos]);
                        scroll_row = Some(next_pos / cols);
                    }
                }
            }

            crate::ui::show_rows_scrolled(
                ui,
                "items_card_grid_scroll",
                card_h,
                4.0,
                row_count,
                scroll_row,
                |ui, row_range| {
                    for r in row_range {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            for c in 0..cols {
                                let pos = r * cols + c;
                                let Some(&row) = rows_snapshot.get(pos) else { break };
                                let Some(doc) = panel.doc.as_ref() else { break };
                                let dirty = row_is_dirty(doc, row);
                                let raw_name = field_by(doc, "name").map(|f| doc.text_value(row, &f)).unwrap_or_else(|| format!("Row {row}"));
                                let icon_stem = field_by(doc, "icon").map(|f| doc.text_value(row, &f)).unwrap_or_default();
                                let upg = field_by(doc, "upgrade_level").map(|f| int_val(doc, row, &f)).unwrap_or(0);
                                let atk = field_by(doc, "attack").map(|f| int_val(doc, row, &f)).unwrap_or(0);
                                let def = field_by(doc, "defence").map(|f| int_val(doc, row, &f)).unwrap_or(0);
                                let buy = field_by(doc, "buy_price").map(|f| int_val(doc, row, &f)).unwrap_or(0);
                                let id = field_by(doc, "id").map(|f| int_val(doc, row, &f)).unwrap_or(0);
                                let (_cat, sub) = panel.classify_row(doc, row);

                                let title = if upg > 0 { format!("{raw_name} +{upg}") } else { raw_name };
                                let stat = if atk > 0 {
                                    format!("ATK {atk}")
                                } else if def > 0 {
                                    format!("DEF {def}")
                                } else if buy > 0 {
                                    format!("{buy} G")
                                } else {
                                    format!("#{id}")
                                };

                                let tex = panel.icon_tex(&ctx, &dirs.root, &icon_stem);
                                let is_sel = selected_row == row;
                                let fill = if is_sel {
                                    theme::ACCENT.linear_multiply(0.22)
                                } else {
                                    theme::BG_RAISED
                                };
                                let stroke = if is_sel {
                                    egui::Stroke::new(1.5, theme::ACCENT)
                                } else if dirty {
                                    egui::Stroke::new(1.0, theme::ACCENT_DIM)
                                } else {
                                    egui::Stroke::new(1.0, theme::BORDER)
                                };

                                let frame_resp = egui::Frame::new()
                                    .fill(fill)
                                    .stroke(stroke)
                                    .corner_radius(5.0)
                                    .inner_margin(egui::Margin::symmetric(6, 4))
                                    .show(ui, |ui| {
                                        ui.set_width((card_w - 14.0).max(120.0));
                                        ui.set_height(card_h - 10.0);
                                        ui.horizontal_centered(|ui| {
                                            draw_icon(ui, tex.as_ref(), 32.0);
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 1.0;
                                                ui.horizontal(|ui| {
                                                    if dirty {
                                                        ui.label(egui::RichText::new("\u{25cf}").color(theme::ACCENT).size(10.0));
                                                    }
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(&title)
                                                                .color(if is_sel { theme::TEXT } else { theme::TEXT_DIM })
                                                                .size(12.5)
                                                                .strong(),
                                                        )
                                                        .truncate(),
                                                    );
                                                });
                                                ui.horizontal(|ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(format!("{sub} \u{b7} {stat}"))
                                                                .color(theme::TEXT_FAINT)
                                                                .size(10.5),
                                                        )
                                                        .truncate(),
                                                    );
                                                });
                                            });
                                        });
                                    });
                                let resp = ui.interact(frame_resp.response.rect, ui.scope_id().with(("item_card", row)), egui::Sense::click());
                                if resp.hovered() && !is_sel {
                                    ui.painter().rect_stroke(frame_resp.response.rect, 5.0, egui::Stroke::new(1.0, theme::BORDER_LIGHT), egui::StrokeKind::Inside);
                                }
                                if resp.clicked() {
                                    newly_selected = Some(row);
                                }
                            }
                        });
                    }
                },
            );
            if let Some(r) = newly_selected {
                panel.selected = r;
            }
        });

    // -- Right detail inspector (type-aware cards!) --------------------------
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::same(14)))
        .show(ui, |ui| {
            let panel = &mut app.panels.items;
            let row = panel.selected;
            egui::ScrollArea::vertical().id_salt("items_detail_scroll").auto_shrink([false, false]).show(ui, |ui| {
                ui.set_max_width(720.0);
                let Some(doc) = panel.doc.as_ref() else { return };
                let f_name = field_by(doc, "name");
                let f_desc = field_by(doc, "description");
                let f_icon = field_by(doc, "icon");
                let f_id = field_by(doc, "id");
                let f_buy = field_by(doc, "buy_price");
                let f_sell = field_by(doc, "sell_price");
                let f_group = field_by(doc, "group");
                let f_upg = field_by(doc, "upgrade_level");
                let f_atk = field_by(doc, "attack");
                let f_def = field_by(doc, "defence");
                let f_fmod = field_by(doc, "field_model");
                let f_bmod = field_by(doc, "battle_model");
                let f_mvar = field_by(doc, "model_variant");

                let cur_name = f_name.as_ref().map(|f| doc.text_value(row, f)).unwrap_or_default();
                let cur_icon = f_icon.as_ref().map(|f| doc.text_value(row, f)).unwrap_or_default();
                let cur_id = f_id.as_ref().map(|f| int_val(doc, row, f)).unwrap_or(0);
                let cur_upg = f_upg.as_ref().map(|f| int_val(doc, row, f)).unwrap_or(0);
                let cur_atk = f_atk.as_ref().map(|f| int_val(doc, row, f)).unwrap_or(0);
                let cur_def = f_def.as_ref().map(|f| int_val(doc, row, f)).unwrap_or(0);
                let cur_buy = f_buy.as_ref().map(|f| int_val(doc, row, f)).unwrap_or(0);
                let cur_sell = f_sell.as_ref().map(|f| int_val(doc, row, f)).unwrap_or(0);
                let cur_fmod = f_fmod.as_ref().map(|f| int_val(doc, row, f)).unwrap_or(65535);
                let cur_bmod = f_bmod.as_ref().map(|f| int_val(doc, row, f)).unwrap_or(65535);
                let free_slots = doc.free_rows().len();
                let (cat, sub) = panel.classify_row(doc, row);

                // Determine which cards/fields apply to this item's type
                let is_weapon = cat == "Weapons";
                let is_armour = cat == "Armour";
                let is_accessory = cat == "Accessories";
                let is_equip = is_weapon || is_armour || is_accessory;
                let show_prices = !matches!(cat.as_str(), "Key Items" | "Recipes") || cur_buy > 0 || cur_sell > 0;
                let show_attack = is_weapon || cur_atk > 0;
                let show_defence = is_armour || is_accessory || cur_def > 0;
                let show_models = is_weapon || is_armour || cur_fmod != 65535 || cur_bmod != 65535;

                // Detect forge upgrade family (+0..+3 consecutive rows sharing the same name)
                let forge_base = row.saturating_sub(cur_upg.clamp(0, 3) as usize);
                let forge_group: Vec<(usize, i64)> = if is_equip {
                    if let (Some(fnm), Some(fup)) = (&f_name, &f_upg) {
                        (0..4usize)
                            .filter_map(|k| {
                                let r = forge_base + k;
                                if r < doc.row_count() && doc.text_value(r, fnm) == cur_name && int_val(doc, r, fup) == k as i64 {
                                    Some((r, k as i64))
                                } else {
                                    None
                                }
                            })
                            .collect()
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                };

                let header_tex = panel.icon_tex(&ctx, &dirs.root, &cur_icon);

                // -- Header with 48×48 live icon preview ---------------------
                ui.horizontal(|ui| {
                    draw_icon(ui, header_tex.as_ref(), 48.0);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        let heading = if cur_upg > 0 { format!("{cur_name} +{cur_upg}") } else { cur_name.clone() };
                        ui.label(theme::heading(if heading.is_empty() { format!("Row {row}") } else { heading }));
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(format!("{cat} \u{203a} {sub}")).color(theme::ACCENT).size(12.0));
                            ui.label(theme::faint_label("\u{b7}"));
                            ui.label(theme::mono(format!("#{cur_id}")));
                            if !cur_icon.is_empty() {
                                ui.label(theme::faint_label(format!("\u{b7}  {cur_icon}")));
                            }
                        });
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(free_slots > 0, egui::Button::new("Clone as new item"))
                            .on_hover_text("Create a new item starting from this one's type, stats and icon")
                            .clicked()
                        {
                            panel.open_new_dialog(row);
                        }
                        let row_dirty = panel.doc.as_ref().is_some_and(|d| row_is_dirty(d, row));
                        if row_dirty && ui.button("Revert item").on_hover_text("Revert every field on this item back to retail").clicked() {
                            if let Some(doc) = panel.doc.as_mut() {
                                doc.revert_row(row);
                            }
                            panel.draft_for = None;
                            panel.filter_dirty = true;
                        }
                    });
                });

                if forge_group.len() > 1 {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(theme::faint_label("Forge tier:"));
                        for (r, tier) in forge_group {
                            if ui.selectable_label(r == row, format!("+{tier}")).clicked() {
                                panel.selected = r;
                            }
                        }
                    });
                }
                ui.add_space(10.0);

                // -- Card 1: Identity & Text ---------------------------------
                card(ui, "Identity & Text", |ui| {
                    let doc_name = f_name.as_ref().and_then(|f| panel.doc.as_ref().map(|d| d.text_value(row, f))).unwrap_or_default();
                    let doc_desc = f_desc.as_ref().and_then(|f| panel.doc.as_ref().map(|d| d.text_value(row, f))).unwrap_or_default();
                    let name_changed = panel.name_draft != doc_name;
                    let desc_changed = panel.desc_draft != doc_desc;

                    egui::Grid::new("item_text_grid").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                        ui.label(theme::dim_label("Name"));
                        ui.horizontal(|ui| {
                            let resp = ui.add(egui::TextEdit::singleline(&mut panel.name_draft).desired_width(320.0));
                            let commit = (resp.lost_focus() && name_changed)
                                || (resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && name_changed);
                            if (name_changed && ui.small_button("Apply").clicked()) || commit {
                                if let (Some(doc), Some(f)) = (panel.doc.as_mut(), f_name.as_ref()) {
                                    match doc.set(row, f, &Value::Text(panel.name_draft.clone())) {
                                        Ok(_) => {
                                            panel.status.clear();
                                            panel.status_bad = false;
                                            panel.filter_dirty = true;
                                        }
                                        Err(e) => {
                                            panel.status = e;
                                            panel.status_bad = true;
                                        }
                                    }
                                }
                            }
                            if let Some(f) = f_name.as_ref() {
                                if revert_field_btn(ui, panel, row, f) {
                                    panel.draft_for = None;
                                }
                            }
                        });
                        ui.end_row();

                        ui.label(theme::dim_label("Description"));
                        ui.vertical(|ui| {
                            ui.horizontal_top(|ui| {
                                let resp = ui.add(
                                    egui::TextEdit::multiline(&mut panel.desc_draft)
                                        .desired_rows(3)
                                        .desired_width(440.0),
                                );
                                if let Some(f) = f_desc.as_ref() {
                                    if revert_field_btn(ui, panel, row, f) {
                                        panel.draft_for = None;
                                    }
                                }
                                if desc_changed && resp.lost_focus() {
                                    if let (Some(doc), Some(f)) = (panel.doc.as_mut(), f_desc.as_ref()) {
                                        let _ = doc.set(row, f, &Value::Text(panel.desc_draft.clone()));
                                    }
                                }
                            });
                            if desc_changed {
                                ui.horizontal(|ui| {
                                    if ui.small_button("Apply description").clicked() {
                                        if let (Some(doc), Some(f)) = (panel.doc.as_mut(), f_desc.as_ref()) {
                                            match doc.set(row, f, &Value::Text(panel.desc_draft.clone())) {
                                                Ok(_) => {
                                                    panel.status.clear();
                                                    panel.status_bad = false;
                                                }
                                                Err(e) => {
                                                    panel.status = e;
                                                    panel.status_bad = true;
                                                }
                                            }
                                        }
                                    }
                                    ui.label(theme::faint_label("Shown in the 2-3 line help box in-game"));
                                });
                            }
                        });
                        ui.end_row();

                        if let Some(f) = f_icon.as_ref() {
                            ui.label(theme::dim_label("Icon"));
                            icon_row(ui, panel, &ctx, &dirs.root, row, f);
                            ui.end_row();
                        }
                    });
                });

                // -- Card 2: Prices (hidden for Key Items / Recipes unless set)
                if show_prices {
                    ui.add_space(10.0);
                    card(ui, "Shop Prices", |ui| {
                        egui::Grid::new("item_price_grid").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                            if let (Some(fb), Some(fs)) = (f_buy.as_ref(), f_sell.as_ref()) {
                                let mut buy = panel.doc.as_ref().map(|d| int_val(d, row, fb)).unwrap_or(0);
                                let mut sell = panel.doc.as_ref().map(|d| int_val(d, row, fs)).unwrap_or(0);
                                ui.label(theme::dim_label("Buy / Sell"));
                                ui.horizontal(|ui| {
                                    if ui.add(egui::DragValue::new(&mut buy).range(0..=2_000_000).speed(5).suffix(" G")).changed() {
                                        set_int(panel, row, fb, buy);
                                    }
                                    revert_field_btn(ui, panel, row, fb);
                                    ui.label(theme::faint_label("/"));
                                    if ui.add(egui::DragValue::new(&mut sell).range(0..=2_000_000).speed(5).suffix(" G")).changed() {
                                        set_int(panel, row, fs, sell);
                                    }
                                    revert_field_btn(ui, panel, row, fs);
                                    if ui.small_button("= Buy / 2").on_hover_text("Set sell price to half of buy price").clicked() {
                                        set_int(panel, row, fs, buy / 2);
                                    }
                                });
                                ui.end_row();
                            }
                        });
                    });
                }

                // -- Card 3: Equipment Stats (only for Weapons / Armour / Accessories)
                if is_equip || show_attack || show_defence {
                    let stat_fields: Vec<(&str, Option<Field>, i64, &str)> = panel
                        .doc
                        .as_ref()
                        .map(|d| {
                            vec![
                                ("Attack", field_by(d, "attack"), 400, ""),
                                ("Defence", field_by(d, "defence"), 255, ""),
                                ("Max HP", field_by(d, "max_hp"), 255, ""),
                                ("Max MP", field_by(d, "max_mp"), 255, ""),
                                ("Magical Might", field_by(d, "magical_might"), 255, ""),
                                ("Magical Mending", field_by(d, "magical_mending"), 255, ""),
                                ("Agility", field_by(d, "agility"), 255, ""),
                                ("Deftness", field_by(d, "deftness"), 255, ""),
                                ("Charm", field_by(d, "charm"), 255, ""),
                                ("Evasion", field_by(d, "evasion"), 100, "%"),
                                ("Crit rate", field_by(d, "crit_rate"), 100, "%"),
                                ("Block rate", field_by(d, "block_rate"), 100, "%"),
                                ("MP absorb", field_by(d, "mp_absorb"), 100, "%"),
                            ]
                        })
                        .unwrap_or_default();

                    ui.add_space(10.0);
                    card(ui, "Equipment Stats", |ui| {
                        egui::Grid::new("item_stats_grid").num_columns(4).spacing([14.0, 6.0]).show(ui, |ui| {
                            let mut col = 0;
                            for (lbl, f_opt, max_v, suffix) in &stat_fields {
                                let Some(f) = f_opt else { continue };
                                // Keep weapon/armour-specific secondary stats clean when zero
                                if *lbl == "Block rate" && !is_armour && panel.doc.as_ref().map(|d| int_val(d, row, f)).unwrap_or(0) == 0 {
                                    continue;
                                }
                                if *lbl == "MP absorb" && !is_weapon && panel.doc.as_ref().map(|d| int_val(d, row, f)).unwrap_or(0) == 0 {
                                    continue;
                                }
                                let mut v = panel.doc.as_ref().map(|d| int_val(d, row, f)).unwrap_or(0);
                                let lbl_col = if v > 0 { theme::TEXT } else { theme::TEXT_FAINT };
                                ui.label(egui::RichText::new(*lbl).color(lbl_col).size(12.0));
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 3.0;
                                    let dv = egui::DragValue::new(&mut v).range(0..=*max_v).suffix(*suffix);
                                    if ui.add(dv).changed() {
                                        set_int(panel, row, f, v);
                                    }
                                    revert_field_btn(ui, panel, row, f);
                                });
                                col += 1;
                                if col % 2 == 0 {
                                    ui.end_row();
                                }
                            }
                            if col % 2 != 0 {
                                ui.end_row();
                            }
                        });
                        if is_equip {
                            if let Some(fu) = f_upg.as_ref() {
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    let upg = panel.doc.as_ref().map(|d| int_val(d, row, fu)).unwrap_or(0);
                                    ui.label(theme::dim_label("Forge upgrade"));
                                    if let Some(i) = icons::segmented(
                                        ui,
                                        &[
                                            ("+0", upg == 0, true, "Base equipment"),
                                            ("+1", upg == 1, true, "Forged +1"),
                                            ("+2", upg == 2, true, "Forged +2"),
                                            ("+3", upg == 3, true, "Forged +3"),
                                        ],
                                    ) {
                                        set_int(panel, row, fu, i as i64);
                                    }
                                    revert_field_btn(ui, panel, row, fu);
                                });
                            }
                        }
                    });

                    // -- Card 3b: Special Effects (4 slots) ------------------
                    let eff_slots: Vec<(Option<Field>, Option<Field>)> = panel
                        .doc
                        .as_ref()
                        .map(|d| {
                            [
                                ("effect_1_id", "effect_1_val"),
                                ("effect_2_id", "effect_2_val"),
                                ("effect_3_id", "effect_3_val"),
                                ("effect_4_id", "effect_4_val"),
                            ]
                            .into_iter()
                            .map(|(a, b)| (field_by(d, a), field_by(d, b)))
                            .collect()
                        })
                        .unwrap_or_default();

                    ui.add_space(10.0);
                    card(ui, "Special Effects (up to 4)", |ui| {
                        let mut first_empty: Option<usize> = None;
                        let mut active_count = 0usize;
                        for (slot_idx, (fid_opt, fval_opt)) in eff_slots.iter().enumerate() {
                            let (Some(fid), Some(fval)) = (fid_opt, fval_opt) else { continue };
                            let cur_id = panel.doc.as_ref().map(|d| int_val(d, row, fid)).unwrap_or(255) as u8;
                            let mut cur_val = panel.doc.as_ref().map(|d| int_val(d, row, fval)).unwrap_or(0);
                            let slot_dirty = panel.doc.as_ref().is_some_and(|d| d.is_dirty(row, fid) || d.is_dirty(row, fval));
                            if cur_id == 255 && !slot_dirty {
                                if first_empty.is_none() {
                                    first_empty = Some(slot_idx);
                                }
                                continue;
                            }
                            active_count += 1;
                            ui.horizontal(|ui| {
                                ui.label(theme::faint_label(format!("#{}", slot_idx + 1)));
                                let mut picked_id: Option<u8> = None;
                                egui::ComboBox::from_id_salt(("item_eff", row, slot_idx))
                                    .selected_text(effect_label(cur_id))
                                    .width(260.0)
                                    .show_ui(ui, |ui| {
                                        ui.add(egui::TextEdit::singleline(&mut panel.effect_search).hint_text("Filter effects\u{2026}"));
                                        let q = panel.effect_search.trim().to_lowercase();
                                        for &(eid, ename) in SPECIAL_EFFECTS {
                                            if !q.is_empty() && !ename.to_lowercase().contains(&q) && !eid.to_string().contains(&q) {
                                                continue;
                                            }
                                            if ui.selectable_label(cur_id == eid, format!("{ename}  (#{eid})")).clicked() {
                                                picked_id = Some(eid);
                                            }
                                        }
                                    });
                                if let Some(new_id) = picked_id {
                                    set_int(panel, row, fid, new_id as i64);
                                }
                                let mut raw_id = cur_id as i64;
                                if ui.add(egui::DragValue::new(&mut raw_id).range(0..=254).prefix("id ")).on_hover_text("Raw special-effect id (0..254)").changed() {
                                    set_int(panel, row, fid, raw_id);
                                }
                                if ui.add(egui::DragValue::new(&mut cur_val).range(0..=255).prefix("val ")).on_hover_text("Effect strength / percentage").changed() {
                                    set_int(panel, row, fval, cur_val);
                                }
                                if cur_id != 255 && ui.small_button("\u{00d7}").on_hover_text("Remove this special effect").clicked() {
                                    set_int(panel, row, fid, 255);
                                    set_int(panel, row, fval, 0);
                                }
                                if slot_dirty {
                                    let orig_tip = panel
                                        .doc
                                        .as_ref()
                                        .map(|d| format!("Revert slot #{} to original (id {}, val {})", slot_idx + 1, d.pristine_display(row, fid), d.pristine_display(row, fval)))
                                        .unwrap_or_default();
                                    if icons::icon_button_sized(ui, Icon::Undo, egui::vec2(20.0, 20.0), false, true, Some(theme::ACCENT), &orig_tip).clicked() {
                                        if let Some(doc) = panel.doc.as_mut() {
                                            doc.revert_field(row, fid);
                                            doc.revert_field(row, fval);
                                        }
                                    }
                                }
                            });
                        }
                        if active_count == 0 {
                            ui.label(theme::faint_label("No special effects on this item."));
                        }
                        if let Some(empty_idx) = first_empty {
                            ui.add_space(4.0);
                            if ui.small_button("+ Add special effect").clicked() {
                                if let (Some(fid), Some(fval)) = &eff_slots[empty_idx] {
                                    set_int(panel, row, fid, 63); // Resist Immobility as a sensible default
                                    set_int(panel, row, fval, 10);
                                }
                            }
                        }
                    });

                    // -- Card 3c: Equippable By (party bitmask) --------------
                    let f_mask = panel.doc.as_ref().and_then(|d| field_by(d, "equip_mask"));
                    if let Some(fm) = f_mask.as_ref() {
                        let mask = panel.doc.as_ref().map(|d| int_val(d, row, fm)).unwrap_or(0) as u16;
                        ui.add_space(10.0);
                        card(ui, "Equippable By", |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                                for &(name, bits) in PARTY_BITS {
                                    let on = (mask & bits) != 0;
                                    if ui.selectable_label(on, name).clicked() {
                                        let next = if on { mask & !bits } else { mask | bits };
                                        set_int(panel, row, fm, next as i64);
                                    }
                                }
                                icons::vsep(ui);
                                if ui.small_button("All").clicked() {
                                    set_int(panel, row, fm, 0x1FF);
                                }
                                if ui.small_button("None").clicked() {
                                    set_int(panel, row, fm, 0);
                                }
                                revert_field_btn(ui, panel, row, fm);
                            });
                        });
                    }
                }

                // -- Card 4: 3D Equipment Models (only for Weapons / Armour) -
                if show_models {
                    ui.add_space(10.0);
                    card(ui, "3D Equipment Models", |ui| {
                        egui::Grid::new("item_models_grid").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                            for (label, field_opt, salt) in [
                                ("Field model", f_fmod.as_ref(), "item_fmod"),
                                ("Battle model", f_bmod.as_ref(), "item_bmod"),
                            ] {
                                let Some(f) = field_opt else { continue };
                                let cur = panel.doc.as_ref().map(|d| int_val(d, row, f)).unwrap_or(65535);
                                let model_label = if cur == 65535 {
                                    "None (65535)".to_string()
                                } else {
                                    panel
                                        .model_refs
                                        .iter()
                                        .find(|(id, _)| *id == cur)
                                        .map(|(_, l)| l.clone())
                                        .unwrap_or_else(|| format!("#{cur}"))
                                };
                                ui.label(theme::dim_label(label));
                                ui.horizontal(|ui| {
                                    let mut picked: Option<i64> = None;
                                    egui::ComboBox::from_id_salt(salt)
                                        .selected_text(&model_label)
                                        .width(220.0)
                                        .show_ui(ui, |ui| {
                                            ui.add(egui::TextEdit::singleline(&mut panel.model_search).hint_text("Filter models\u{2026}"));
                                            if ui.selectable_label(cur == 65535, "None (65535)").clicked() {
                                                picked = Some(65535);
                                            }
                                            let q = panel.model_search.trim().to_lowercase();
                                            let mut shown = 0;
                                            for (id, lbl) in &panel.model_refs {
                                                if !q.is_empty() && !lbl.to_lowercase().contains(&q) && !id.to_string().contains(&q) {
                                                    continue;
                                                }
                                                if ui.selectable_label(*id == cur, lbl).clicked() {
                                                    picked = Some(*id);
                                                }
                                                shown += 1;
                                                if shown >= 80 {
                                                    break;
                                                }
                                            }
                                        });
                                    if let Some(v) = picked {
                                        set_int(panel, row, f, v);
                                    }
                                    revert_field_btn(ui, panel, row, f);
                                    if cur != 65535 {
                                        let code = model_label.split_whitespace().last().unwrap_or("").trim_matches(|c| c == '(' || c == ')');
                                        if !code.is_empty() && ui.small_button("View 3D \u{2197}").clicked() {
                                            let var_idx = f_mvar.as_ref().and_then(|fv| panel.doc.as_ref().map(|d| int_val(d, row, fv))).unwrap_or(0);
                                            let suffix = match var_idx {
                                                1 => "b",
                                                2 => "c",
                                                3 => "d",
                                                _ => "a",
                                            };
                                            let full = if code.ends_with(['a', 'b', 'c', 'd']) {
                                                code.to_string()
                                            } else {
                                                format!("{code}{suffix}")
                                            };
                                            jump_model = Some(full);
                                        }
                                    }
                                });
                                ui.end_row();
                            }

                            if let Some(fv) = f_mvar.as_ref() {
                                let var = panel.doc.as_ref().map(|d| int_val(d, row, fv)).unwrap_or(0);
                                ui.label(theme::dim_label("Model variant"));
                                ui.horizontal(|ui| {
                                    if let Some(i) = icons::segmented(
                                        ui,
                                        &[
                                            ("a", var == 0, true, "Variant a"),
                                            ("b", var == 1, true, "Variant b"),
                                            ("c", var == 2, true, "Variant c"),
                                            ("d", var == 3, true, "Variant d"),
                                        ],
                                    ) {
                                        set_int(panel, row, fv, i as i64);
                                    }
                                    revert_field_btn(ui, panel, row, fv);
                                });
                                ui.end_row();
                            }
                        });
                        if is_weapon {
                            weapon_import(ui, panel, &dirs.root, row);
                        }
                    });
                }

                // -- Collapsible Advanced metadata (out of the way by default)
                ui.add_space(10.0);
                egui::CollapsingHeader::new(theme::faint_label("Advanced / table metadata"))
                    .default_open(false)
                    .show(ui, |ui| {
                        egui::Grid::new("item_adv_grid").num_columns(2).spacing([14.0, 6.0]).show(ui, |ui| {
                            if let Some(fg) = f_group.as_ref() {
                                let mut grp = panel.doc.as_ref().map(|d| int_val(d, row, fg)).unwrap_or(0);
                                ui.label(theme::dim_label("Display group"));
                                ui.horizontal(|ui| {
                                    if ui.add(egui::DragValue::new(&mut grp).range(0..=255)).changed() {
                                        set_int(panel, row, fg, grp);
                                    }
                                    revert_field_btn(ui, panel, row, fg);
                                    ui.label(theme::faint_label("Bag sorting / category byte"));
                                });
                                ui.end_row();
                            }
                            ui.label(theme::dim_label("Table row"));
                            ui.label(theme::mono(format!("{row} (id #{cur_id})")));
                            ui.end_row();
                        });
                    });
            });
        });

    // -- New Item Creator Modal (type-aware fields + icon preview) -----------
    if app.panels.items.new_dialog.open {
        let mut open = true;
        let mut create_now = false;
        let tpl_icon_stem = app.panels.items.new_dialog.icon.clone();
        let tpl_tex = app.panels.items.icon_tex(&ctx, &dirs.root, &tpl_icon_stem);
        egui::Window::new("Create New Item")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .fixed_size([450.0, 0.0])
            .show(ui.ctx(), |ui| {
                let panel = &mut app.panels.items;
                let free = panel.doc.as_ref().map(|d| d.free_rows().len()).unwrap_or(0);
                let cat = panel.new_dialog.cat.clone();
                let sub = panel.new_dialog.sub.clone();
                let is_weapon = cat == "Weapons";
                let is_armour = cat == "Armour";
                let is_accessory = cat == "Accessories";
                let show_price = !matches!(cat.as_str(), "Key Items" | "Recipes");

                ui.horizontal(|ui| {
                    draw_icon(ui, tpl_tex.as_ref(), 36.0);
                    ui.vertical(|ui| {
                        let tpl_label = panel
                            .doc
                            .as_ref()
                            .map(|d| d.label(panel.new_dialog.template_row))
                            .unwrap_or_default();
                        ui.label(egui::RichText::new(format!("Template: {tpl_label}")).strong());
                        ui.label(theme::faint_label(format!("{cat} \u{203a} {sub}")));
                    });
                });
                ui.add_space(8.0);
                let new_left = panel.doc.as_ref().map(new_rows_left).unwrap_or(0);
                let unsaved = panel.modified_cells() > 0;
                ui.label(theme::dim_label("Where it goes"));
                ui.add_enabled_ui(new_left > 0, |ui| {
                    ui.radio_value(&mut panel.new_dialog.as_new_row, true, format!("New row \u{2014} nothing existing changes  ({new_left} left)"))
                        .on_hover_text("Adds a row after the game's items, with its own id, and raises the item count in code.bin (tools/table_extend.py). From the 6th new item on, the save keeps its \"obtained\" and \"forged\" marks in a larger area (tools/save_ext.py, set up automatically).")
                        .on_disabled_hover_text("The save cannot track more items");
                });
                ui.add_enabled_ui(free > 0, |ui| {
                    ui.radio_value(&mut panel.new_dialog.as_new_row, false, format!("Unused placeholder slot  ({free} left)"))
                        .on_hover_text("Takes over one of the game's empty placeholder rows. No code change.")
                        .on_disabled_hover_text("No unused placeholder slots left");
                });
                if panel.new_dialog.as_new_row && unsaved {
                    ui.label(egui::RichText::new("Save to mod first: a new row reloads the item table.").color(theme::WARN).size(12.0));
                }
                ui.add_space(8.0);
                egui::Grid::new("new_item_grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label(theme::dim_label("Name"));
                    ui.add(egui::TextEdit::singleline(&mut panel.new_dialog.name).desired_width(300.0));
                    ui.end_row();

                    ui.label(theme::dim_label("Description"));
                    ui.add(egui::TextEdit::multiline(&mut panel.new_dialog.description).desired_rows(2).desired_width(300.0));
                    ui.end_row();

                    if show_price {
                        ui.label(theme::dim_label("Buy price"));
                        ui.add(egui::DragValue::new(&mut panel.new_dialog.buy_price).range(0..=2_000_000).suffix(" G"));
                        ui.end_row();
                    }
                    if is_weapon {
                        ui.label(theme::dim_label("Attack"));
                        ui.add(egui::Slider::new(&mut panel.new_dialog.attack, 0..=400));
                        ui.end_row();
                    }
                    if is_armour || is_accessory {
                        ui.label(theme::dim_label("Defence"));
                        ui.add(egui::Slider::new(&mut panel.new_dialog.defence, 0..=255));
                        ui.end_row();
                    }
                });
                if let Some(err) = &panel.new_dialog.error {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(err).color(theme::ERR).size(12.0));
                }
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let room = if panel.new_dialog.as_new_row { new_left > 0 && !unsaved } else { free > 0 };
                    let tip = if panel.new_dialog.as_new_row {
                        "Writes the new row into mod/romfs and mod/code/code.bin now; your name and values are then edits to Save to mod"
                    } else {
                        "Fills the placeholder row; click Save to mod afterwards"
                    };
                    if ui
                        .add_enabled(!panel.new_dialog.name.trim().is_empty() && room, theme::filled_button("Create Item", theme::ACCENT))
                        .on_hover_text(tip)
                        .clicked()
                    {
                        create_now = true;
                    }
                    if ui.button("Cancel").clicked() {
                        panel.new_dialog.open = false;
                    }
                });
            });
        if !open {
            app.panels.items.new_dialog.open = false;
        }
        if create_now {
            let panel = &mut app.panels.items;
            let tpl = panel.new_dialog.template_row;
            let name = panel.new_dialog.name.clone();
            let desc = panel.new_dialog.description.clone();
            let cat = panel.new_dialog.cat.clone();
            let sub = panel.new_dialog.sub.clone();
            let buy = panel.new_dialog.buy_price as i64;
            let atk = panel.new_dialog.attack as i64;
            let def = panel.new_dialog.defence as i64;
            let as_new_row = panel.new_dialog.as_new_row;
            let claimed = if as_new_row {
                // a NEW row: the tool grows the tables in mod/ and patches code.bin, then the grown table is reopened
                match std::process::Command::new("python")
                    .args(["-m", "tools.table_extend", "editor", "item", &tpl.to_string(), name.trim()])
                    .current_dir(&dirs.root)
                    .output()
                {
                    Ok(o) if o.status.success() => {
                        let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap_or_default();
                        crate::data::new_ids::invalidate();
                        panel.doc = TableDoc::open(&dirs, ITEM_REL);
                        v.get("item_row").and_then(|x| x.as_u64()).map(|r| r as usize).ok_or_else(|| "the tool gave no row".to_string())
                    }
                    Ok(o) => Err(String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("failed").trim_start_matches("error: ").to_string()),
                    Err(e) => Err(e.to_string()),
                }
            } else {
                panel.doc.as_mut().map(|d| d.claim_row(tpl)).unwrap_or_else(|| Err("no item table".into()))
            };
            if let Some(doc) = panel.doc.as_mut() {
                match claimed {
                    Ok(new_row) => {
                        if let Some(f) = field_by(doc, "name") {
                            let _ = doc.set(new_row, &f, &Value::Text(name.clone()));
                        }
                        if let Some(f) = field_by(doc, "description") {
                            let _ = doc.set(new_row, &f, &Value::Text(desc));
                        }
                        if !matches!(cat.as_str(), "Key Items" | "Recipes") {
                            if let Some(f) = field_by(doc, "buy_price") {
                                let _ = doc.set(new_row, &f, &Value::Int(buy));
                            }
                            if let Some(f) = field_by(doc, "sell_price") {
                                let _ = doc.set(new_row, &f, &Value::Int(buy / 2));
                            }
                        }
                        if cat == "Weapons" {
                            if let Some(f) = field_by(doc, "attack") {
                                let _ = doc.set(new_row, &f, &Value::Int(atk));
                            }
                        }
                        if cat == "Armour" || cat == "Accessories" {
                            if let Some(f) = field_by(doc, "defence") {
                                let _ = doc.set(new_row, &f, &Value::Int(def));
                            }
                        }
                        let new_id = field_by(doc, "id").map(|f| int_val(doc, new_row, &f)).unwrap_or(0);
                        panel.catalog_by_row.insert(new_row, CatalogEntry { cat, sub });
                        panel.selected = new_row;
                        panel.draft_for = None;
                        panel.filter_dirty = true;
                        panel.new_dialog.open = false;
                        panel.status = if as_new_row {
                            format!("Added \"{name}\" as new row {new_row} (#{new_id}) to the mod \u{2014} click Save to mod to keep its description and price")
                        } else {
                            format!("Created \"{name}\" (#{new_id}, row {new_row}) \u{2014} click Save to mod when ready")
                        };
                        panel.status_bad = false;
                    }
                    Err(e) => {
                        panel.new_dialog.error = Some(e);
                    }
                }
            }
        }
    }

    if open_raw_table {
        app.open_tables("item");
    }
    if let Some(code) = jump_model {
        app.open_model(&code);
    }
}

/// How many more items the game can get as new rows: the save's owned-item mask has room for 2,880.
fn new_rows_left(doc: &TableDoc) -> usize {
    crate::data::new_ids::ITEM_LIMIT.saturating_sub(doc.row_count())
}

fn load_catalog_meta(root: &Path) -> HashMap<usize, CatalogEntry> {
    let mut map = HashMap::new();
    let Ok(text) = std::fs::read_to_string(root.join("game_assets/maps/item_catalog.json")) else {
        return map;
    };
    let Ok(serde_json::Value::Array(arr)) = serde_json::from_str::<serde_json::Value>(&text) else {
        return map;
    };
    for entry in arr {
        let Some(row) = entry.get("id").and_then(|v| v.as_u64()).map(|n| n as usize) else {
            continue;
        };
        let cat = entry.get("cat").and_then(|v| v.as_str()).unwrap_or("Other").to_string();
        let sub = entry.get("sub").and_then(|v| v.as_str()).unwrap_or("Other").to_string();
        map.insert(row, CatalogEntry { cat, sub });
    }
    map
}

/// Icon files (ui/item/<stem>.bch) of the game, sorted.
fn icon_files(panel: &mut ItemsPanel, root: &Path) -> Vec<String> {
    panel
        .icon_files
        .get_or_insert_with(|| {
            let mut v: Vec<String> = std::fs::read_dir(root.join("game_data/romfs/ui/item"))
                .map(|rd| {
                    rd.flatten()
                        .filter_map(|e| e.path().file_name()?.to_str()?.strip_suffix(".bch").map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            v.sort();
            v
        })
        .clone()
}

/// Icon picker plus "Import PNG as new icon" (docs/EDITOR_GAPS_PLAN.md 5.2). A new picture goes over an icon file no item
/// row names (LayeredFS cannot add files); tools/item_icon.py writes it into mod/romfs/ui/item and refreshes the preview.
fn icon_row(ui: &mut egui::Ui, panel: &mut ItemsPanel, ctx: &egui::Context, root: &Path, row: usize, f: &Field) {
    let cur = panel.doc.as_ref().map(|d| d.text_value(row, f)).unwrap_or_default();
    let files = icon_files(panel, root);
    let used: std::collections::HashSet<String> =
        panel.doc.as_ref().map(|d| (0..d.row_count()).map(|r| d.text_value(r, f)).collect()).unwrap_or_default();
    let in_mod = |s: &str| root.join("mod/romfs/ui/item").join(format!("{s}.bch")).is_file();
    let free: Vec<String> = files.iter().filter(|s| !used.contains(*s) && !in_mod(s)).cloned().collect();
    let mut pick: Option<String> = None;
    ui.vertical(|ui| {
        ui.horizontal(|ui| {
            let tex = panel.icon_tex(ctx, root, &cur);
            draw_icon(ui, tex.as_ref(), 32.0);
            egui::ComboBox::from_id_salt("item_icon_pick").selected_text(if cur.is_empty() { "(none)".to_string() } else { cur.clone() }).width(200.0).show_ui(ui, |ui| {
                ui.add(egui::TextEdit::singleline(&mut panel.icon_filter).hint_text("search icons").desired_width(180.0));
                let q = panel.icon_filter.to_lowercase();
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    for s in files.iter().filter(|s| q.is_empty() || s.to_lowercase().contains(&q)).take(300) {
                        ui.horizontal(|ui| {
                            let tex = panel.icon_tex(ctx, root, s);
                            draw_icon(ui, tex.as_ref(), 20.0);
                            let note = if used.contains(s) { "" } else { "  (unused)" };
                            if ui.selectable_label(*s == cur, format!("{s}{note}")).clicked() {
                                pick = Some(s.clone());
                            }
                        });
                    }
                });
            })
            .response
            .on_hover_text("The icon file this item shows (ui/item/<name>.bch). Items can share an icon.");
        });
        ui.horizontal(|ui| {
            // a PNG dropped on the window fills the path
            if let Some(path) = ctx.input(|i| i.raw.dropped_files.iter().next().map(|d| d.path().to_path_buf())) {
                if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
                    panel.icon_png = path.to_string_lossy().into_owned();
                }
            }
            ui.add(egui::TextEdit::singleline(&mut panel.icon_png).hint_text("picture.png (or drop it here)").desired_width(200.0));
            let target = free.first().cloned();
            let busy = panel.icon_job.running();
            let tip = match &target {
                Some(t) => format!("Scale the PNG to 64x64 (sharp pixels up to 64 px, smooth above), write it over the unused icon file {t} in mod/romfs/ui/item and point this item at it. {} unused icon files left.", free.len()),
                None => "No unused icon file left: every icon file is named by an item row or already replaced in mod/.".to_string(),
            };
            if ui.add_enabled(!busy && target.is_some() && !panel.icon_png.trim().is_empty(), egui::Button::new("Import PNG as new icon")).on_hover_text(tip).clicked() {
                let t = target.unwrap_or_default();
                panel.icon_target = Some((row, t.clone()));
                panel.icon_msg = format!("Writing icon {t}\u{2026}");
                panel.icon_job.start(root, "Importing the icon", "tools.item_icon", vec!["import".into(), panel.icon_png.trim().to_string(), t], None);
            }
            if in_mod(&cur) {
                if ui.add_enabled(!busy, egui::Button::new("Restore retail picture")).on_hover_text("Remove the imported picture of this icon file from mod/").clicked() {
                    panel.icon_target = Some((row, cur.clone()));
                    panel.icon_msg = format!("Restoring {cur}\u{2026}");
                    panel.icon_job.start(root, "Restoring the icon", "tools.item_icon", vec!["reset".into(), cur.clone()], None);
                }
            }
        });
        if !panel.icon_msg.is_empty() {
            ui.label(egui::RichText::new(&panel.icon_msg).small().color(if panel.icon_msg.starts_with("Failed") { theme::ERR } else { theme::TEXT_DIM }));
        }
    });
    if let Some(name) = pick.filter(|n| *n != cur) {
        set_icon(panel, row, f, &name);
    }
}

fn set_icon(panel: &mut ItemsPanel, row: usize, f: &Field, name: &str) {
    if let Some(doc) = panel.doc.as_mut() {
        match doc.set(row, f, &Value::Text(name.to_string())) {
            Ok(_) => {
                panel.status.clear();
                panel.status_bad = false;
                panel.filter_dirty = true;
            }
            Err(e) => {
                panel.status = e;
                panel.status_bad = true;
            }
        }
    }
}

/// Free (field, battle) weapon model pairs with the same variant letter (one model_variant byte serves both).
fn weapon_pairs(v: &serde_json::Value) -> Vec<(serde_json::Value, serde_json::Value)> {
    let list = |k: &str| v[k].as_array().cloned().unwrap_or_default();
    let (field, battle) = (list("field"), list("battle"));
    let mut out = Vec::new();
    let mut used_b = std::collections::HashSet::new();
    for f in &field {
        if let Some((i, b)) = battle.iter().enumerate().find(|(i, b)| !used_b.contains(i) && b["variant"] == f["variant"]) {
            used_b.insert(i);
            out.push((f.clone(), b.clone()));
        }
    }
    out
}

/// "Weapon from a sprite" (docs/EDITOR_GAPS_PLAN.md 5.3): extrude a pixel-art PNG into a solid model for the field + battle model
/// pair no item uses, write both into mod/romfs/3d/model and point this item at them.
fn weapon_import(ui: &mut egui::Ui, panel: &mut ItemsPanel, root: &Path, row: usize) {
    ui.add_space(6.0);
    ui.separator();
    ui.label(theme::dim_label("New weapon model from a sprite"));
    if panel.weapon_free.is_none() && !panel.weapon_job.running() && panel.weapon_kind.is_empty() {
        panel.weapon_kind = "free".into();
        panel.weapon_job.start(root, "Looking for free weapon models", "tools.weapon_model", vec!["free".into()], None);
    }
    let pairs = panel.weapon_free.as_ref().map(weapon_pairs).unwrap_or_default();
    let busy = panel.weapon_job.running();
    egui::Grid::new("weapon_import_grid").num_columns(2).spacing([10.0, 4.0]).show(ui, |ui| {
        ui.label(theme::faint_label("Sprite"));
        ui.add(egui::TextEdit::singleline(&mut panel.weapon_png).hint_text("sword.png (pixel art, e.g. 16x16)").desired_width(260.0));
        ui.end_row();
        ui.label(theme::faint_label("Models to take over"));
        if pairs.is_empty() {
            ui.label(theme::faint_label(if busy { "looking\u{2026}" } else { "no free field + battle pair" }));
        } else {
            panel.weapon_pick = panel.weapon_pick.min(pairs.len() - 1);
            let lbl = |p: &(serde_json::Value, serde_json::Value)| {
                let mark = if p.0["in_mod"].as_bool() == Some(true) || p.1["in_mod"].as_bool() == Some(true) { "  (already replaced in mod/)" } else { "" };
                format!("{} + {}{mark}", p.0["model"].as_str().unwrap_or("?"), p.1["model"].as_str().unwrap_or("?"))
            };
            egui::ComboBox::from_id_salt("weapon_pair").selected_text(lbl(&pairs[panel.weapon_pick])).width(260.0).show_ui(ui, |ui| {
                for (i, p) in pairs.iter().enumerate() {
                    ui.selectable_value(&mut panel.weapon_pick, i, lbl(p));
                }
            })
            .response
            .on_hover_text("Weapon model files (field w0..., battle w1...) no item row names. Scripts could still show one; w0131a + w1307a were checked in the emulator.");
        }
        ui.end_row();
        ui.label(theme::faint_label("Grip pixel / size"));
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut panel.weapon_grip[0]).range(0.0..=64.0).speed(0.1).prefix("x "));
            ui.add(egui::DragValue::new(&mut panel.weapon_grip[1]).range(0.0..=64.0).speed(0.1).prefix("y "));
            ui.add(egui::DragValue::new(&mut panel.weapon_px).range(0.005..=0.5).speed(0.002).suffix(" per px"))
                .on_hover_text("game units per sprite pixel: 0.06 makes a 16 px sword about 1.3 units, like retail swords");
        })
        .response
        .on_hover_text("The pixel the hand holds, counted from the bottom left. The sprite runs from the pommel (bottom left) to the tip (top right).");
        ui.end_row();
    });
    let can = !busy && !pairs.is_empty() && !panel.weapon_png.trim().is_empty();
    if ui.add_enabled(can, egui::Button::new("Build weapon model")).on_hover_text("python -m tools.weapon_model sprite").clicked() {
        let (f, b) = &pairs[panel.weapon_pick];
        let spec = |v: &serde_json::Value| format!("{}:{}", v["row"].as_u64().unwrap_or(0), v["variant"].as_u64().unwrap_or(0));
        panel.weapon_kind = "build".into();
        panel.weapon_target = Some(row);
        panel.weapon_msg = "Building the weapon model\u{2026}".into();
        panel.weapon_job.start(
            root,
            "Building the weapon model",
            "tools.weapon_model",
            vec![
                "sprite".into(),
                panel.weapon_png.trim().to_string(),
                "--field".into(),
                spec(f),
                "--battle".into(),
                spec(b),
                "--grip".into(),
                format!("{},{}", panel.weapon_grip[0], panel.weapon_grip[1]),
                "--px".into(),
                format!("{}", panel.weapon_px),
            ],
            None,
        );
    }
    if !panel.weapon_msg.is_empty() {
        ui.label(egui::RichText::new(&panel.weapon_msg).small().color(if panel.weapon_msg.starts_with("Failed") { theme::ERR } else { theme::TEXT_DIM }));
    }
}

fn poll_weapon_job(panel: &mut ItemsPanel, ctx: &egui::Context) {
    if panel.weapon_job.running() {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    let Some(res) = panel.weapon_job.poll() else { return };
    let kind = std::mem::take(&mut panel.weapon_kind);
    let last = res.stdout.lines().rev().find(|l| l.trim_start().starts_with('{')).unwrap_or("").to_string();
    let json = serde_json::from_str::<serde_json::Value>(&last).ok();
    if !res.ok {
        panel.weapon_msg = format!("Failed: {}", res.summary());
        if kind == "free" {
            panel.weapon_free = Some(serde_json::json!({}));
        }
        return;
    }
    if kind == "free" {
        panel.weapon_free = json;
        return;
    }
    let Some(v) = json else { return };
    if let Some(row) = panel.weapon_target.take() {
        for k in ["field_model", "battle_model", "model_variant"] {
            if let (Some(f), Some(n)) = (panel.doc.as_ref().and_then(|d| field_by(d, k)), v[k].as_i64()) {
                set_int(panel, row, &f, n);
            }
        }
    }
    panel.weapon_msg = "Weapon models written to mod/romfs/3d/model; this item now points at them (Save to mod writes the item row).".into();
    panel.weapon_free = None; // re-list (the pair is now "already replaced")
}

fn poll_icon_job(panel: &mut ItemsPanel, ctx: &egui::Context) {
    if panel.icon_job.running() {
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }
    let Some(res) = panel.icon_job.poll() else { return };
    let target = panel.icon_target.take();
    if !res.ok {
        panel.icon_msg = format!("Failed: {}", res.summary());
        return;
    }
    panel.icon_msg = format!("{} (Save to mod writes the item row)", res.summary());
    if let Some((row, stem)) = target {
        panel.icon_cache.remove(&stem);
        ctx.forget_image(&format!("item_ed_icon/{stem}"));
        if let Some(f) = panel.doc.as_ref().and_then(|d| field_by(d, "icon")) {
            if panel.doc.as_ref().map(|d| d.text_value(row, &f)).unwrap_or_default() != stem {
                set_icon(panel, row, &f, &stem);
            }
        }
    }
}

fn draw_icon(ui: &mut egui::Ui, tex: Option<&egui::TextureHandle>, size: f32) {
    let dim = egui::vec2(size, size);
    if let Some(t) = tex {
        ui.add(egui::Image::new((t.id(), dim)).fit_to_exact_size(dim));
    } else {
        let (rect, _) = ui.allocate_exact_size(dim, egui::Sense::hover());
        ui.painter().rect_filled(rect, 4.0, theme::BG_INPUT);
        ui.painter().rect_stroke(rect, 4.0, egui::Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside);
    }
}

fn field_by(doc: &TableDoc, name: &str) -> Option<Field> {
    doc.fields().iter().find(|f| f.name == name).cloned()
}

fn int_val(doc: &TableDoc, row: usize, field: &Field) -> i64 {
    match doc.value(row, field) {
        Value::Int(v) => v,
        _ => 0,
    }
}

fn row_is_dirty(doc: &TableDoc, row: usize) -> bool {
    doc.fields().iter().any(|f| doc.is_dirty(row, f))
}

fn set_int(panel: &mut ItemsPanel, row: usize, field: &Field, value: i64) {
    if let Some(doc) = panel.doc.as_mut() {
        if let Err(e) = doc.set(row, field, &Value::Int(value)) {
            panel.status = e;
            panel.status_bad = true;
        } else {
            panel.status.clear();
            panel.status_bad = false;
        }
    }
}

fn revert_field_btn(ui: &mut egui::Ui, panel: &mut ItemsPanel, row: usize, field: &Field) -> bool {
    let dirty = panel.doc.as_ref().is_some_and(|d| d.is_dirty(row, field));
    if !dirty {
        return false;
    }
    let orig = panel.doc.as_ref().map(|d| d.pristine_display(row, field)).unwrap_or_default();
    let tip = format!("Revert {} to original ({})", field.name, orig.replace('\n', " "));
    if icons::icon_button_sized(ui, Icon::Undo, egui::vec2(20.0, 20.0), false, true, Some(theme::ACCENT), &tip).clicked() {
        if let Some(doc) = panel.doc.as_mut() {
            doc.revert_field(row, field);
        }
        panel.filter_dirty = true;
        return true;
    }
    false
}

fn card(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(theme::BG_PANEL)
        .stroke(egui::Stroke::new(1.0, theme::BORDER))
        .corner_radius(6.0)
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(egui::RichText::new(title).color(theme::TEXT).size(13.5).strong());
            ui.add_space(6.0);
            body(ui);
        });
}
