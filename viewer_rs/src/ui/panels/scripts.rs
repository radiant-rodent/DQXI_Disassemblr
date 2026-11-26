//! DQXI Studio - Squirrel script editor.
//!
//! Shows the 769 script packs as a tree (category -> area/event), opens either
//! the readable `.nut` source or the annotated disassembly listing, and builds
//! the edited text back into `script.cnut` with `tools/script_build.py`.
//!
//! The right side lists the script's functions/events, the native engine calls
//! it makes (name + summary), and who calls the selected function.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};

use eframe::egui;
use serde::Deserialize;

use crate::app::ViewerApp;
use crate::data::scripts::{local_callers, AreaMeta, FuncMeta};
use crate::theme;
use crate::ui::code_symbols::NutSymbols;
use crate::ui::code_view::{self, CodeView, Marker, Nav, Target};
use crate::ui::Lang;
use crate::utils::{human_count, human_size};

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Mode {
    #[default]
    Source,
    Assembly,
}

impl Mode {
    fn tier(self) -> &'static str {
        match self {
            Mode::Source => "source",
            Mode::Assembly => "asm",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum SideTab {
    #[default]
    Functions,
    Natives,
    Callers,
}

#[derive(Default)]
struct Buffer {
    text: String,
    loaded: String,
    path: Option<PathBuf>,
    /// Set when the readable source does not exist for this pack.
    unavailable: Option<String>,
}

impl Buffer {
    fn open(&mut self, path: Option<PathBuf>, text: Option<String>, missing: Option<String>) {
        self.path = path;
        self.text = text.unwrap_or_default();
        self.loaded = self.text.clone();
        self.unavailable = missing;
    }

    fn dirty(&self) -> bool {
        self.text != self.loaded
    }

    fn revert(&mut self) {
        self.text = self.loaded.clone();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JobKind {
    Compile,
    Save,
}

#[derive(Default, Deserialize)]
struct ToolResult {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    errors: Vec<String>,
    #[serde(default)]
    tier: String,
    #[serde(default)]
    bytes: usize,
    #[serde(default)]
    reused: usize,
    #[serde(default)]
    compiled: usize,
    #[serde(default)]
    functions: usize,
    #[serde(default)]
    pack: String,
    #[serde(default)]
    member: String,
    #[serde(default)]
    mod_file: String,
    #[serde(default)]
    size: usize,
    #[serde(default)]
    #[allow(dead_code)]
    sha256: String,
}

enum Job {
    Built(ToolResult, JobKind),
    Failed(String),
}

#[derive(Default)]
pub struct ScriptsPanel {
    pub query: String,
    dirty: bool,
    list: Vec<usize>,
    selected: Option<usize>,
    /// Index whose files are currently in the buffers.
    loaded_index: Option<usize>,
    mode: Mode,
    source: Buffer,
    asm: Buffer,
    errors: Vec<String>,
    status: String,
    status_bad: bool,
    job: Option<Receiver<Job>>,
    side_tab: SideTab,
    func_index: Option<usize>,
    native_index: Option<usize>,
    find: String,
    /// 1-based line the editor caret should move to.
    jump_to: Option<usize>,
    /// Scroll the editor to this 1-based line on the next frame.
    scroll_to: Option<usize>,
    /// Area/line requested by a cross-reference click.
    pending_open: Option<(String, usize)>,
    /// Area requested by global search / `DQXI_START_QUERY`.
    pending_select: Option<String>,
    pub request: Option<String>,
    group_meta_missing: bool,
    /// (area, mode, line) visited before, for Back / Forward
    back: Vec<(String, Mode, usize)>,
    forward: Vec<(String, Mode, usize)>,
    caret: Option<(usize, usize)>,
    /// open the find bar with this text on the next frame
    pending_find: Option<String>,
    /// Alt+F7 in the editor: show this function in the Callers tab
    pending_callers: Option<String>,
}

impl ScriptsPanel {
    pub fn new() -> Self {
        Self {
            dirty: true,
            ..Default::default()
        }
    }

    pub fn request(&mut self, query: &str) {
        self.request = Some(query.to_string());
        self.dirty = true;
    }

    pub fn open_at(&mut self, area: &str, line: usize, symbol: &str) {
        self.query = area.to_string();
        self.pending_select = Some(area.to_string());
        self.pending_open = (line > 0).then(|| (area.to_string(), line));
        if !symbol.is_empty() {
            self.find = symbol.to_string();
            self.pending_find = Some(symbol.to_string());
        }
        self.loaded_index = None;
        self.dirty = true;
    }

    pub fn reset(&mut self) {
        self.query.clear();
        self.dirty = true;
    }

    fn buffer(&self) -> &Buffer {
        match self.mode {
            Mode::Source => &self.source,
            Mode::Assembly => &self.asm,
        }
    }

    fn buffer_mut(&mut self) -> &mut Buffer {
        match self.mode {
            Mode::Source => &mut self.source,
            Mode::Assembly => &mut self.asm,
        }
    }

    fn area(&self, app: &ViewerApp) -> Option<String> {
        let index = self.selected?;
        app.data()?.scripts.items.get(index).map(|s| s.area.clone())
    }
}

// ---------------------------------------------------------------------------
// loading
// ---------------------------------------------------------------------------

fn load_selection(app: &mut ViewerApp) {
    let Some(index) = app.panels.scripts.selected else { return };
    let Some(script) = app.data().and_then(|d| d.scripts.items.get(index)).cloned() else {
        return;
    };
    let source_path = script.source_path();
    let asm_path = Some(script.path.clone());
    let (source_text, source_missing) = match &source_path {
        Some(path) => (
            app.data.as_deref_mut().map(|d| d.scripts.text(path)),
            None,
        ),
        None => (
            None,
            Some("no script.decompiled.nut - run python tools/squirrel_decompile.py --all".to_string()),
        ),
    };
    let asm_text = app
        .data
        .as_deref_mut()
        .map(|d| d.scripts.text(&script.path));

    let panel = &mut app.panels.scripts;
    panel.source.open(source_path, source_text, source_missing);
    panel.asm.open(asm_path, asm_text, None);
    panel.loaded_index = Some(index);
    panel.errors.clear();
    panel.status.clear();
    panel.status_bad = false;
    panel.func_index = None;
    panel.native_index = None;
    panel.jump_to = None;
    panel.scroll_to = None;
    if let Some((area, line)) = panel.pending_open.take() {
        if area == script.area {
            panel.jump_to = Some(line);
            panel.scroll_to = Some(line);
        }
    }
}

// ---------------------------------------------------------------------------
// background build
// ---------------------------------------------------------------------------

fn start_job(app: &mut ViewerApp, kind: JobKind) {
    if app.panels.scripts.job.is_some() {
        return;
    }
    let Some(area) = app.panels.scripts.area(app) else { return };
    let tier = app.panels.scripts.mode.tier();
    let text = app.panels.scripts.buffer().text.clone();
    if text.is_empty() {
        app.panels.scripts.status = "nothing to build".into();
        app.panels.scripts.status_bad = true;
        return;
    }
    let root = app.dirs.root.clone();
    let edit_dir = root.join("build").join("script_edits").join(&area);
    if let Err(err) = std::fs::create_dir_all(&edit_dir) {
        app.panels.scripts.status = format!("cannot create {}: {err}", edit_dir.display());
        app.panels.scripts.status_bad = true;
        return;
    }
    let src = edit_dir.join("edit.nut");
    if let Err(err) = std::fs::write(&src, &text) {
        app.panels.scripts.status = format!("cannot write {}: {err}", src.display());
        app.panels.scripts.status_bad = true;
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    app.panels.scripts.job = Some(rx);
    app.panels.scripts.status = match kind {
        JobKind::Compile => "compiling\u{2026}".to_string(),
        JobKind::Save => "compiling and staging the pack\u{2026}".to_string(),
    };
    app.panels.scripts.status_bad = false;
    app.panels.scripts.errors.clear();

    std::thread::spawn(move || {
        let script = root.join("tools").join("script_build.py");
        let mut command = std::process::Command::new("python");
        command
            .arg(&script)
            .arg(if kind == JobKind::Save { "pack" } else { "compile" })
            .arg(&src)
            .arg("--area")
            .arg(&area)
            .arg("--tier")
            .arg(tier)
            .arg("--json")
            .current_dir(&root);
        if kind == JobKind::Save {
            command.arg("--mod").arg(root.join("mod"));
        }
        let job = match command.output() {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let parsed: Option<ToolResult> = stdout
                    .lines()
                    .rev()
                    .find(|line| line.trim_start().starts_with('{'))
                    .and_then(|line| serde_json::from_str(line).ok());
                match parsed {
                    Some(result) => Job::Built(result, kind),
                    None => Job::Failed(format!(
                        "the build tool produced no result.\n{}\n{}",
                        stdout.trim(),
                        String::from_utf8_lossy(&output.stderr).trim()
                    )),
                }
            }
            Err(err) => Job::Failed(format!(
                "could not run python ({err}). Build manually with:\n\
                 python tools/script_build.py {} {} --area {} --tier {}",
                if kind == JobKind::Save { "pack" } else { "compile" },
                src.display(),
                area,
                tier
            )),
        };
        let _ = tx.send(job);
    });
}

fn poll_job(app: &mut ViewerApp, ui: &egui::Ui) {
    let Some(rx) = &app.panels.scripts.job else { return };
    match rx.try_recv() {
        Ok(Job::Built(result, kind)) => {
            let panel = &mut app.panels.scripts;
            panel.job = None;
            if result.ok {
                panel.errors.clear();
                panel.status_bad = false;
                panel.status = if kind == JobKind::Save {
                    let size = if result.size > 0 { result.size } else { result.bytes };
                    format!(
                        "staged {}:{} -> {} ({} bytes)",
                        result.pack, result.member, result.mod_file, size
                    )
                } else if result.tier == "source" {
                    format!(
                        "compiled {} bytes: {} function(s) reused, {} recompiled",
                        result.bytes, result.reused, result.compiled
                    )
                } else {
                    format!("assembled {} bytes ({} functions)", result.bytes, result.functions)
                };
            } else {
                panel.status = if kind == JobKind::Save {
                    "save failed".to_string()
                } else {
                    "compile failed".to_string()
                };
                panel.status_bad = true;
                panel.errors = if result.errors.is_empty() {
                    vec!["the build tool reported a failure without a message".to_string()]
                } else {
                    result.errors
                };
            }
        }
        Ok(Job::Failed(message)) => {
            app.panels.scripts.job = None;
            app.panels.scripts.status_bad = true;
            app.panels.scripts.status = message;
        }
        Err(TryRecvError::Empty) => {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(120));
        }
        Err(TryRecvError::Disconnected) => {
            app.panels.scripts.job = None;
            app.panels.scripts.status_bad = true;
            app.panels.scripts.status = "the build job stopped without a result".into();
        }
    }
}

// ---------------------------------------------------------------------------
// syntax highlighting
// ---------------------------------------------------------------------------

#[cfg(test)]
fn line_offset(text: &str, line: usize) -> usize {
    let mut offset = 0;
    for (index, part) in text.split_inclusive('\n').enumerate() {
        if index + 1 >= line {
            return offset;
        }
        offset += part.len();
    }
    text.len()
}

fn error_line(message: &str) -> Option<usize> {
    message
        .strip_prefix("line ")
        .and_then(|rest| rest.split(':').next())
        .and_then(|value| value.trim().parse().ok())
}

// ---------------------------------------------------------------------------
// function list (falls back to scanning the text when the index is missing)
// ---------------------------------------------------------------------------

fn functions_from_text(text: &str, assembly: bool) -> Vec<FuncMeta> {
    let mut out = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        // source: `function Name(args) {`
        // listing: `function 'Name'('this', ...) /* ... */ {`
        let (name, params) = if let Some(rest) = trimmed.strip_prefix("function '") {
            let Some((name, tail)) = rest.split_once('\'') else { continue };
            let params = tail
                .trim_start_matches('(')
                .split_once(')')
                .map(|(p, _)| p.trim().to_string())
                .unwrap_or_default();
            (name.trim().to_string(), params)
        } else if let Some(rest) = trimmed.strip_prefix("function ") {
            let Some((name, tail)) = rest.split_once('(') else { continue };
            let params = tail
                .split_once(')')
                .map(|(p, _)| p.trim().to_string())
                .unwrap_or_default();
            (name.trim().to_string(), params)
        } else {
            continue;
        };
        if name.is_empty() || (assembly && name == "main") {
            continue;
        }
        out.push(FuncMeta {
            name,
            params,
            line: index + 1,
        });
    }
    out
}

fn side_functions(meta: Option<&AreaMeta>, text: &str, assembly: bool) -> Vec<FuncMeta> {
    // The index stores line numbers into script.decompiled.nut. In Assembly
    // mode the listing has its own line numbering, so parse the open text.
    if assembly {
        return functions_from_text(text, true);
    }
    match meta {
        Some(meta) if !meta.functions.is_empty() => meta.functions.clone(),
        _ => functions_from_text(text, false),
    }
}

// ---------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------

pub fn show(app: &mut ViewerApp, ui: &mut egui::Ui) {
    if !app.data().is_some_and(|d| d.scripts.ready) {
        ui.label(theme::dim_label("indexing scripts\u{2026}"));
        return;
    }
    if let Some(query) = app.panels.scripts.request.take() {
        app.panels.scripts.query = query.clone();
        app.panels.scripts.pending_select = Some(query);
        app.panels.scripts.dirty = true;
    }
    if app.panels.scripts.dirty {
        if let Some(data) = app.data.as_deref() {
            let panel = &mut app.panels.scripts;
            panel.list = data.scripts.search(&panel.query);
            panel.group_meta_missing = data.scripts.meta.is_none();
            panel.dirty = false;
            if let Some(name) = panel.pending_select.take() {
                if let Some(index) = panel
                    .list
                    .iter()
                    .copied()
                    .find(|i| data.scripts.items[*i].area == name)
                    .or_else(|| data.scripts.items.iter().position(|s| s.area == name))
                {
                    panel.selected = Some(index);
                }
            }
        }
    }
    // natives link to their C bindings: the code index gives signatures and Ctrl+click targets
    if let Some(data) = app.data.as_mut() {
        if !data.code.ready {
            data.code.ensure(&app.dirs);
        }
    }
    if app.panels.scripts.selected != app.panels.scripts.loaded_index {
        load_selection(app);
    }
    poll_job(app, ui);

    // Ctrl+B compile, Ctrl+S save to mod
    let (compile_key, save_key) = ui.input(|i| {
        (
            i.modifiers.command && i.key_pressed(egui::Key::B),
            i.modifiers.command && i.key_pressed(egui::Key::S),
        )
    });
    if compile_key {
        start_job(app, JobKind::Compile);
    }
    if save_key {
        start_job(app, JobKind::Save);
    }

    list_panel(app, ui);

    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(theme::BG_PANEL).inner_margin(egui::Margin::same(8)))
        .show(ui, |ui| {
            let Some(index) = app.panels.scripts.selected else {
                ui.label(theme::faint_label("Select a script pack."));
                return;
            };
            let Some(script) = app.data().and_then(|d| d.scripts.items.get(index)).cloned() else {
                return;
            };
            let meta = app
                .data()
                .and_then(|d| d.scripts.area_meta(&script.area))
                .cloned();
            let area = script.area.clone();

            header(app, ui, &script, meta.as_ref());
            toolbar(app, ui);
            if app.panels.scripts.group_meta_missing && app.panels.scripts.mode == Mode::Source {
                ui.label(theme::faint_label(
                    "script_index.json is missing: run `python tools/script_build.py index` \
                     for native summaries and cross-references.",
                ));
            }
            side_panel(app, ui, meta.as_ref(), &area);
            footer(app, ui);
            editor(app, ui, &area);
        });
}

fn list_panel(app: &mut ViewerApp, ui: &mut egui::Ui) {
    egui::Panel::left("script_list")
        .exact_size(300.0)
        .frame(egui::Frame::new().fill(theme::BG_PANEL).inner_margin(egui::Margin::same(8)))
        .show(ui, |ui| {
            ui.label(theme::heading("Scripts"));
            ui.label(theme::faint_label(
                "events \u{b7} cutscenes \u{b7} quests \u{b7} logic",
            ));
            if ui
                .add(
                    egui::TextEdit::singleline(&mut app.panels.scripts.query)
                        .hint_text("Search area, scene or category\u{2026}")
                        .desired_width(f32::INFINITY),
                )
                .changed()
            {
                app.panels.scripts.dirty = true;
            }
            let total = app.panels.scripts.list.len();
            let areas = app.data().map(|d| d.scripts.items.len()).unwrap_or(0);
            ui.label(theme::faint_label(format!(
                "{} of {} packs",
                human_count(total),
                human_count(areas)
            )));
            ui.separator();

            // category -> area rows. Categories come from the generated index
            // (organize_scripts.py names); without it, use the PACK prefix.
            let mut categories: Vec<(String, Vec<usize>)> = Vec::new();
            let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
            if let Some(data) = app.data.as_deref() {
                for &index in &app.panels.scripts.list {
                    let Some(script) = data.scripts.items.get(index) else { continue };
                    let category = data
                        .scripts
                        .area_meta(&script.area)
                        .map(|m| m.category.clone())
                        .filter(|c| !c.is_empty())
                        .unwrap_or_else(|| {
                            if script.area.contains("_cs_") {
                                "Cutscenes".into()
                            } else {
                                "General".into()
                            }
                        });
                    match seen.get(&category) {
                        Some(&at) => categories[at].1.push(index),
                        None => {
                            seen.insert(category.clone(), categories.len());
                            categories.push((category, vec![index]));
                        }
                    }
                }
            }
            categories.sort_by(|a, b| category_key(&a.0).cmp(&category_key(&b.0)));

            let selected = app.panels.scripts.selected;
            let mut clicked = None;
            egui::ScrollArea::vertical()
                .id_salt("script_tree")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (category, indices) in &categories {
                        egui::CollapsingHeader::new(
                            egui::RichText::new(format!("{category} ({})", indices.len())).size(12.0),
                        )
                        .id_salt(("script_cat", category))
                        .default_open(category == "Scenarios" || category == "General")
                        .show(ui, |ui| {
                            for &index in indices {
                                let Some(data) = app.data.as_deref() else { continue };
                                let Some(script) = data.scripts.items.get(index) else { continue };
                                let meta = data.scripts.area_meta(&script.area);
                                let title = meta
                                    .filter(|m| !m.title.is_empty())
                                    .map(|m| m.title.as_str())
                                    .unwrap_or(script.area.as_str());
                                let label = egui::RichText::new(crate::utils::elide(title, 34)).size(12.0);
                                let response = ui.selectable_label(selected == Some(index), label);
                                let events = meta.map(|m| m.functions.len()).unwrap_or(0);
                                response
                                    .clone()
                                    .on_hover_text(format!(
                                        "{}\n{}\n{} events · {}",
                                        script.area,
                                        meta.map(|m| m.description.as_str()).unwrap_or(""),
                                        human_count(events),
                                        human_size(script.size)
                                    ));
                                if response.clicked() {
                                    clicked = Some(index);
                                }
                            }
                        });
                    }
                });
            if let Some(index) = clicked {
                app.panels.scripts.selected = Some(index);
            }
        });
}

fn category_key(category: &str) -> (u8, String) {
    let order = [
        "Scenarios",
        "Cutscenes",
        "Boss_Battles",
        "Dungeons",
        "Overworld_Fields",
        "Fields",
        "Battles",
        "Tickington_Past_Worlds",
        "StreetPass_Yocchi_Quests",
        "General",
    ];
    let rank = order.iter().position(|c| *c == category).unwrap_or(order.len()) as u8;
    (rank, category.to_string())
}

fn header(app: &mut ViewerApp, ui: &mut egui::Ui, script: &crate::data::scripts::Script,
          meta: Option<&AreaMeta>) {
    let lines = app.panels.scripts.buffer().text.lines().count();
    let function_count = meta.map(|m| m.functions.len()).unwrap_or(0);
    let native_count = meta.map(|m| m.natives.len()).unwrap_or(0);
    ui.horizontal(|ui| {
        ui.label(theme::heading(
            meta.filter(|m| !m.title.is_empty())
                .map(|m| m.title.clone())
                .unwrap_or_else(|| script.area.clone()),
        ));
        ui.label(theme::dim_label(format!(
            "{}  \u{b7}  {}  \u{b7}  {} functions  \u{b7}  {} native calls  \u{b7}  {} lines",
            script.area,
            human_size(script.size),
            human_count(function_count),
            human_count(native_count),
            human_count(lines),
        )));
    });
    if let Some(meta) = meta {
        if !meta.description.is_empty() {
            ui.label(theme::faint_label(meta.description.clone()));
        }
    }
}

impl ScriptsPanel {
    /// Unsaved edits in either view of the open script.
    pub fn is_dirty(&self) -> bool {
        self.source.dirty() || self.asm.dirty()
    }
}

/// File > Save All: compile and stage the open script.
pub fn save_active(app: &mut ViewerApp) {
    if app.panels.scripts.job.is_none() && !app.panels.scripts.buffer().text.is_empty() {
        start_job(app, JobKind::Save);
    }
}

fn toolbar(app: &mut ViewerApp, ui: &mut egui::Ui) {
    let busy = app.panels.scripts.job.is_some();
    let dirty = app.panels.scripts.buffer().dirty();
    ui.horizontal(|ui| {
        let mut mode = app.panels.scripts.mode;
        ui.selectable_value(&mut mode, Mode::Source, "Squirrel source")
            .on_hover_text("Readable decompiled source; rebuilt by the Python compiler");
        ui.selectable_value(&mut mode, Mode::Assembly, "Assembly listing")
            .on_hover_text("Bit-exact annotated bytecode listing (always round-trips)");
        if mode != app.panels.scripts.mode {
            app.panels.scripts.mode = mode;
            app.panels.scripts.errors.clear();
            app.panels.scripts.status.clear();
            app.panels.scripts.status_bad = false;
            app.panels.scripts.func_index = None;
        }
        ui.separator();
        if app.panels.scripts.buffer().unavailable.is_some() {
            ui.label(theme::faint_label("source unavailable"));
        }
        if dirty {
            ui.label(egui::RichText::new("\u{25cf} modified").color(theme::WARN).size(11.0));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add_enabled(!busy && !app.panels.scripts.buffer().text.is_empty(),
                             egui::Button::new("Save to mod"))
                .on_hover_text("Compile and stage mod/romfs/<pack> (Ctrl+S)")
                .clicked()
            {
                start_job(app, JobKind::Save);
            }
            if ui
                .add_enabled(!busy && !app.panels.scripts.buffer().text.is_empty(),
                             egui::Button::new("Compile"))
                .on_hover_text("Compile to a .cnut and list errors (Ctrl+B)")
                .clicked()
            {
                start_job(app, JobKind::Compile);
            }
            if ui
                .add_enabled(dirty, egui::Button::new("Revert"))
                .on_hover_text("Discard edits in this view")
                .clicked()
            {
                let panel = &mut app.panels.scripts;
                panel.buffer_mut().revert();
                panel.errors.clear();
                panel.status = "reverted to the file on disk".into();
                panel.status_bad = false;
            }
            if ui.button("Find\u{2026}").on_hover_text("Find in this script (Ctrl+F, F3 next)").clicked() {
                let text = app.panels.scripts.find.clone();
                app.panels.scripts.pending_find = Some(text);
            }
            let (fwd, back) = (!app.panels.scripts.forward.is_empty(), !app.panels.scripts.back.is_empty());
            if ui.add_enabled(fwd, egui::Button::new("\u{2192}")).on_hover_text("Forward (Alt+Right)").clicked() {
                step(app, Nav::Forward);
            }
            if ui.add_enabled(back, egui::Button::new("\u{2190}")).on_hover_text("Back (Alt+Left, mouse back button)").clicked() {
                step(app, Nav::Back);
            }
            if busy {
                ui.spinner();
            }
            if let Some(path) = app.panels.scripts.buffer().path.clone() {
                if ui.button("Copy path").on_hover_text(path.display().to_string()).clicked() {
                    ui.ctx().copy_text(path.display().to_string());
                }
            }
        });
    });
    ui.separator();
}

fn side_panel(app: &mut ViewerApp, ui: &mut egui::Ui, meta: Option<&AreaMeta>, area: &str) {
    egui::Panel::right("script_side")
        .default_size(330.0)
        .resizable(true)
        .size_range(220.0..=620.0)
        .frame(egui::Frame::new().fill(theme::BG_PANEL).inner_margin(egui::Margin::same(6)))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut app.panels.scripts.side_tab, SideTab::Functions,
                                    format!("Functions ({})",
                                            meta.map(|m| m.functions.len()).unwrap_or(0)));
                ui.selectable_value(&mut app.panels.scripts.side_tab, SideTab::Natives,
                                    format!("Natives ({})", meta.map(|m| m.natives.len()).unwrap_or(0)));
                ui.selectable_value(&mut app.panels.scripts.side_tab, SideTab::Callers, "Callers");
            });
            ui.separator();
            match app.panels.scripts.side_tab {
                SideTab::Functions => functions_tab(app, ui, meta, area),
                SideTab::Natives => natives_tab(app, ui, meta),
                SideTab::Callers => callers_tab(app, ui, area),
            }
        });
}

fn functions_tab(app: &mut ViewerApp, ui: &mut egui::Ui, meta: Option<&AreaMeta>, area: &str) {
    let assembly = app.panels.scripts.mode == Mode::Assembly;
    let text = app.panels.scripts.buffer().text.clone();
    let functions = side_functions(meta, &text, assembly);
    let selected = app.panels.scripts.func_index;
    ui.label(theme::faint_label("Events and functions in this pack"));
    let mut clicked = None;
    let rows: Vec<usize> = (0..functions.len()).collect();
    let mut scroll_row = None;
    if let Some((row, nav_row)) = crate::ui::list_nav(ui.ctx(), &rows, selected.as_ref()) {
        clicked = Some(row);
        scroll_row = Some(nav_row);
    }
    crate::ui::show_rows_scrolled(
        ui,
        ("script_functions", area, assembly),
        18.0,
        2.0,
        functions.len(),
        scroll_row,
        |ui, range| {
            for row in range {
                let f = &functions[row];
                let text = egui::RichText::new(crate::utils::elide(
                    &format!("{}({})", f.name, f.params),
                    44,
                ))
                .monospace()
                .size(11.0);
                if ui.selectable_label(selected == Some(row), text).clicked() {
                    clicked = Some(row);
                }
            }
        },
    );
    if let Some(row) = clicked {
        let f = &functions[row];
        app.panels.scripts.func_index = Some(row);
        app.panels.scripts.jump_to = Some(f.line);
        app.panels.scripts.scroll_to = Some(f.line);
    }
}

fn natives_tab(app: &mut ViewerApp, ui: &mut egui::Ui, meta: Option<&AreaMeta>) {
    let Some(meta) = meta else {
        ui.label(theme::faint_label("No script_index.json entry for this pack."));
        return;
    };
    if meta.natives.is_empty() {
        ui.label(theme::faint_label("This script calls no native engine functions."));
        return;
    }
    ui.label(theme::faint_label("Native engine calls used by this script"));
    let selected = app.panels.scripts.native_index;
    let mut clicked = None;
    egui::ScrollArea::vertical()
        .id_salt(("script_natives", meta.title.clone()))
        .auto_shrink([false, false])
        .max_height(ui.available_height() - 150.0)
        .show(ui, |ui| {
            for (row, name) in meta.natives.iter().enumerate() {
                let info = app.data().and_then(|d| d.scripts.native(name));
                let summary = info.map(|i| i.summary.as_str()).unwrap_or("");
                let address = info.map(|i| i.address.as_str()).unwrap_or("");
                let text = egui::RichText::new(format!(
                    "{name}  {}",
                    crate::utils::elide(summary, 40)
                ))
                .size(11.0);
                let response = ui.selectable_label(selected == Some(row), text);
                response.clone().on_hover_text(format!("{name}\n{address}\n{summary}"));
                if response.clicked() {
                    clicked = Some(row);
                }
            }
        });
    if let Some(row) = clicked {
        app.panels.scripts.native_index = Some(row);
    }
    ui.separator();
    if let Some(row) = app.panels.scripts.native_index {
        if let Some(name) = meta.natives.get(row) {
            if let Some(info) = app.data().and_then(|d| d.scripts.native(name)) {
                ui.label(theme::accent(name.clone()));
                ui.label(theme::faint_label(info.address.clone()));
                ui.label(theme::dim_label(info.summary.clone()));
                if !info.documented_as.is_empty() {
                    ui.label(theme::faint_label(format!("native implementation: {}", info.documented_as)));
                }
            }
        }
    }
}

fn callers_tab(app: &mut ViewerApp, ui: &mut egui::Ui, area: &str) {
    let assembly = app.panels.scripts.mode == Mode::Assembly;
    let text = app.panels.scripts.buffer().text.clone();
    let funcs = if assembly {
        functions_from_text(&text, true)
    } else {
        match app.data().and_then(|d| d.scripts.area_meta(area)) {
            Some(meta) if !meta.functions.is_empty() => meta.functions.clone(),
            _ => functions_from_text(&text, false),
        }
    };
    if let Some(name) = app.panels.scripts.pending_callers.take() {
        if let Some(i) = funcs.iter().position(|f| f.name == name) {
            app.panels.scripts.func_index = Some(i);
        }
    }
    let index = app.panels.scripts.func_index;
    let Some(index) = index.filter(|i| *i < funcs.len()) else {
        ui.label(theme::faint_label("Select a function to see its callers."));
        return;
    };
    let func = &funcs[index];
    ui.label(theme::accent(format!("{}({})", func.name, func.params)));
    let source = &app.panels.scripts.source.text;
    if source.is_empty() {
        ui.label(theme::faint_label("open Squirrel source to see same-script callers"));
    } else {
        let local = local_callers(source, &func.name);
        if local.is_empty() {
            ui.label(theme::faint_label("no call sites in this script"));
        } else {
            ui.label(theme::faint_label(format!("{} call site(s) in this script:", local.len())));
            let mut clicked = None;
            egui::ScrollArea::vertical()
                .id_salt(("script_callers_local", func.name.clone()))
                .max_height(160.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (line, caller) in &local {
                        if ui
                            .add(egui::Label::new(theme::mono(format!("{line:>5}  {caller}")).size(11.0))
                                .sense(egui::Sense::click()))
                            .on_hover_text("jump to the call")
                            .clicked()
                        {
                            clicked = Some(*line);
                        }
                    }
                });
            if let Some(line) = clicked {
                if assembly {
                    // Source line numbers only line up with script.decompiled.nut,
                    // so switch there instead of jumping into the listing.
                    app.panels.scripts.mode = Mode::Source;
                }
                app.panels.scripts.jump_to = Some(line);
                app.panels.scripts.scroll_to = Some(line);
            }
        }
    }
    ui.separator();
    let xref = app.data().and_then(|d| d.scripts.xrefs(&func.name)).cloned();
    match xref {
        Some(info) => {
            ui.label(theme::faint_label(format!(
                "{} call site(s); the function is defined in {} pack(s)",
                human_count(info.count),
                human_count(info.defined_in)
            )));
            let mut open = None;
            egui::ScrollArea::vertical()
                .id_salt(("script_callers_other", func.name.clone()))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for row in &info.callers {
                        if row.script == area {
                            continue;
                        }
                        if ui
                            .add(egui::Label::new(
                                theme::mono(format!("{}  {}", row.script, row.caller)).size(11.0),
                            ).sense(egui::Sense::click()))
                            .on_hover_text("open that script")
                            .clicked()
                        {
                            open = Some(row.script.clone());
                        }
                    }
                    if info.count > info.callers.len() {
                        ui.label(theme::faint_label(format!(
                            "\u{2026} {} more (sample of {})",
                            info.count - info.callers.len(),
                            info.callers.len()
                        )));
                    }
                });
            if let Some(script) = open {
                app.panels.scripts.request = Some(script);
                app.panels.scripts.dirty = true;
            }
        }
        None => {
            ui.label(theme::faint_label("no cross-references recorded for this name"));
        }
    }
}

fn footer(app: &mut ViewerApp, ui: &mut egui::Ui) {
    let has_errors = !app.panels.scripts.errors.is_empty();
    let status = app.panels.scripts.status.clone();
    let bad = app.panels.scripts.status_bad;
    if !status.is_empty() || has_errors {
        egui::Panel::bottom("script_status")
            .resizable(false)
            .show(ui, |ui| {
                if !status.is_empty() {
                    ui.label(
                        egui::RichText::new(status)
                            .color(if bad { theme::ERR } else { theme::TEXT_DIM })
                            .size(11.5),
                    );
                }
                if has_errors {
                    let errors = app.panels.scripts.errors.clone();
                    let mut jump = None;
                    egui::ScrollArea::vertical()
                        .id_salt("script_errors")
                        .max_height(110.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for error in &errors {
                                let text = egui::RichText::new(error).color(theme::ERR).monospace().size(11.0);
                                if ui
                                    .add(egui::Label::new(text).sense(egui::Sense::click()))
                                    .on_hover_text("jump to the reported line")
                                    .clicked()
                                {
                                    jump = error_line(error);
                                }
                            }
                        });
                    if let Some(line) = jump {
                        app.panels.scripts.jump_to = Some(line);
                        app.panels.scripts.scroll_to = Some(line);
                    }
                }
            });
    }
}

fn editor_id(area: &str, mode: Mode) -> egui::Id {
    egui::Id::unique(("script_editor", area.to_string(), mode.tier()))
}

fn here(app: &ViewerApp) -> Option<(String, Mode, usize)> {
    let panel = &app.panels.scripts;
    let area = panel.area(app)?;
    Some((area, panel.mode, panel.caret.map(|c| c.0).unwrap_or(1)))
}

/// Remember the current place before a jump.
fn remember(app: &mut ViewerApp) {
    if let Some(h) = here(app) {
        let panel = &mut app.panels.scripts;
        if panel.back.last() != Some(&h) {
            panel.back.push(h);
            if panel.back.len() > 100 {
                panel.back.remove(0);
            }
        }
        panel.forward.clear();
    }
}

fn go(app: &mut ViewerApp, area: &str, mode: Mode, line: usize) {
    let same = app.panels.scripts.area(app).as_deref() == Some(area);
    let panel = &mut app.panels.scripts;
    panel.mode = mode;
    if same {
        panel.jump_to = Some(line);
    } else {
        panel.open_at(area, line, "");
    }
}

fn step(app: &mut ViewerApp, nav: Nav) {
    let h = here(app);
    let panel = &mut app.panels.scripts;
    let target = match nav {
        Nav::Back => panel.back.pop(),
        Nav::Forward => panel.forward.pop(),
    };
    let Some((area, mode, line)) = target else { return };
    if let Some(h) = h {
        match nav {
            Nav::Back => panel.forward.push(h),
            Nav::Forward => panel.back.push(h),
        }
    }
    go(app, &area, mode, line);
}

fn editor(app: &mut ViewerApp, ui: &mut egui::Ui, area: &str) {
    if let Some(missing) = app.panels.scripts.buffer().unavailable.clone() {
        ui.add_space(20.0);
        ui.label(egui::RichText::new(missing).color(theme::WARN));
        return;
    }
    let mode = app.panels.scripts.mode;
    let id = editor_id(area, mode);
    let listing = mode == Mode::Assembly;
    let lang = if listing { Lang::NutAsm } else { Lang::Nut };
    let jump = app.panels.scripts.jump_to.take().or(app.panels.scripts.scroll_to.take());
    app.panels.scripts.scroll_to = None;
    if let Some(line) = jump {
        code_view::reveal_line(ui.ctx(), id, &app.panels.scripts.buffer().text, line);
    }
    if let Some(query) = app.panels.scripts.pending_find.take() {
        code_view::find(ui.ctx(), id, &query);
    }
    let markers: Vec<Marker> = app
        .panels
        .scripts
        .errors
        .iter()
        .filter_map(|e| error_line(e).map(|line| Marker { line, color: theme::ERR, text: e.clone() }))
        .collect();

    // status strip
    let caret = app.panels.scripts.caret;
    egui::Panel::bottom(egui::Id::unique(("script_caret_bar", area.to_string())))
        .resizable(false)
        .frame(egui::Frame::new().fill(theme::BG_PANEL).inner_margin(egui::Margin::symmetric(6, 2)))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some((l, c)) = caret {
                    ui.label(theme::faint_label(format!("Ln {l}, Col {c}")));
                }
                ui.label(theme::faint_label(if listing { "Squirrel bytecode listing" } else { "Squirrel 2.2" }));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(theme::faint_label(
                        "Ctrl+Click / F12 definition \u{b7} Ctrl+F find \u{b7} Ctrl+G line \u{b7} Ctrl+/ comment \u{b7} Ctrl+D duplicate \u{b7} Alt+\u{2190} back",
                    ));
                });
            });
        });

    let mut text = std::mem::take(&mut app.panels.scripts.buffer_mut().text);
    let local = functions_from_text(&text, listing);
    let out = {
        let data = app.data.as_deref();
        let empty = crate::data::scripts::ScriptIndex::default();
        let scripts = data.map(|d| &d.scripts).unwrap_or(&empty);
        let code = data.map(|d| &d.code).filter(|c| c.ready);
        let symbols = NutSymbols { scripts, code, area, local: &local, listing };
        CodeView::new(id, lang, &symbols).markers(&markers).show_editable(ui, &mut text)
    };
    app.panels.scripts.buffer_mut().text = text;
    if out.caret.is_some() {
        app.panels.scripts.caret = out.caret;
    }
    if let Some(nav) = out.nav {
        step(app, nav);
    }
    match out.goto {
        Some(Target::Line(line)) => {
            remember(app);
            app.panels.scripts.jump_to = Some(line);
        }
        Some(Target::Script { area: other, line }) => {
            remember(app);
            // definitions from the index point into the readable source
            go(app, &other, Mode::Source, line);
        }
        Some(Target::Function(addr)) => {
            app.open_code(&format!("0x{addr:08X}"));
        }
        Some(Target::FunctionLine(addr, _)) => {
            app.open_code(&format!("0x{addr:08X}"));
        }
        Some(Target::File { .. }) | Some(Target::Range(..)) | None => {}
    }
    if let Some(word) = out.find_usages {
        // Find Usages for Squirrel is the Callers tab (this script + the cross-pack sample)
        app.panels.scripts.side_tab = SideTab::Callers;
        app.panels.scripts.pending_callers = Some(word);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_functions_are_listed_with_lines() {
        let text = "// header\nfunction StartEvent(func) {\n}\nfunction OnBeginScene() {}\n";
        let funcs = functions_from_text(text, false);
        assert_eq!(funcs.len(), 2);
        assert_eq!(funcs[0].name, "StartEvent");
        assert_eq!(funcs[0].params, "func");
        assert_eq!(funcs[0].line, 2);
        assert_eq!(funcs[1].line, 4);
    }

    #[test]
    fn assembly_functions_use_the_quoted_name() {
        let text = "function 'main'('this') /* stack=5 */ {\n  [   0] RETURN 255 0 0 0\n}\n\
                    function 'StartEvent'('this', 'func') {\n}\n";
        let funcs = functions_from_text(text, true);
        assert_eq!(funcs.len(), 1, "main is the script body, not an event");
        assert_eq!(funcs[0].name, "StartEvent");
        assert_eq!(funcs[0].params, "'this', 'func'");
        assert_eq!(funcs[0].line, 4);
    }

    #[test]
    fn line_and_error_helpers() {
        let text = "one\ntwo\nthree";
        assert_eq!(line_offset(text, 1), 0);
        assert_eq!(line_offset(text, 2), 4);
        assert_eq!(line_offset(text, 99), text.len());
        assert_eq!(error_line("line 42: unexpected '}'"), Some(42));
        assert_eq!(error_line("assembly failed: boom"), None);
    }

    #[test]
    fn buffer_dirty_tracks_edits() {
        let mut buffer = Buffer::default();
        buffer.open(None, Some("a <- 1;\n".into()), None);
        assert!(!buffer.dirty());
        buffer.text.push_str("b <- 2;\n");
        assert!(buffer.dirty());
        buffer.revert();
        assert!(!buffer.dirty());
    }

    #[test]
    fn categories_are_ordered_with_scenarios_first() {
        let mut names = vec!["General", "Cutscenes", "Scenarios", "Battles"];
        names.sort_by_key(|name| category_key(name));
        assert_eq!(names[0], "Scenarios");
        assert_eq!(names[1], "Cutscenes");
        assert_eq!(names[3], "General");
    }

    #[test]
    fn build_tool_json_parses() {
        // Exact shape printed by `python tools/script_build.py pack ... --json`.
        let json = r#"{"ok": true, "bytes": 5337, "tier": "source", "functions": 12,
            "reused": 12, "compiled": 0, "pack": "/script/a_000.pack",
            "member": "script.cnut", "mod_file": "mod\\romfs\\script\\a_000.pack",
            "size": 5416, "original_size": 5416, "sha256": "abc",
            "compiled_file": "build/script_edits/a_000/script.cnut"}"#;
        let result: ToolResult = serde_json::from_str(json).expect("panel must parse the tool");
        assert!(result.ok);
        assert_eq!(result.reused, 12);
        assert_eq!(result.compiled, 0);
        assert_eq!(result.member, "script.cnut");
    }

    #[test]
    fn build_tool_error_json_parses() {
        let json = r#"{"ok": false, "errors": ["line 12: expected '}'"], "tier": "source"}"#;
        let result: ToolResult = serde_json::from_str(json).expect("error result");
        assert!(!result.ok);
        assert_eq!(result.errors.len(), 1);
        assert_eq!(error_line(&result.errors[0]), Some(12));
    }
}
