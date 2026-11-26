//! Application shell: sidebar navigation, header search, status bar, boot.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

use eframe::egui;
use eframe::egui_glow::CallbackFn;

use crate::data::areas::AreaIndex;
use crate::data::audio::AudioIndex;
use crate::data::code::CodeIndex;
use crate::data::dialogues::DialogueDb;
use crate::data::layouts::LayoutIndex;
use crate::data::models::ModelIndex;
use crate::data::scripts::ScriptIndex;
use crate::data::tables::TableIndex;
use crate::data::textures::TextureIndex;
use crate::render::gpu::GlRenderer;
use crate::theme;
use crate::ui::panels;
use crate::utils::{human_count, Dirs, ImageCache, Pool};

// ---------------------------------------------------------------------------
// data bundle
// ---------------------------------------------------------------------------
pub struct Data {
    pub textures: TextureIndex,
    pub models: ModelIndex,
    pub layouts: LayoutIndex,
    pub scripts: ScriptIndex,
    pub tables: TableIndex,
    pub audio: AudioIndex,
    pub code: CodeIndex,
    pub areas: AreaIndex,
    pub dialogues: DialogueDb,
}

/// One finished index, sent from the boot threads to the UI as soon as it is built.
pub enum BootMsg {
    Textures(TextureIndex),
    Models(ModelIndex),
    Layouts(LayoutIndex),
    Scripts(ScriptIndex),
    Tables(TableIndex),
    Audio(AudioIndex),
    Areas(AreaIndex),
}

/// Indexes built in the background: the six asset families plus map areas.
pub const BOOT_STEPS: usize = 7;

impl Data {
    /// Empty indexes; the UI is usable immediately and each section fills in
    /// as its index arrives (see [`Data::spawn_indexers`]).
    fn empty(dirs: &Dirs) -> Data {
        Data {
            textures: TextureIndex::default(),
            models: ModelIndex::default(),
            layouts: LayoutIndex::default(),
            scripts: ScriptIndex::default(),
            tables: TableIndex::default(),
            audio: AudioIndex::default(),
            // Code is large and only needed when the Code section is opened.
            code: CodeIndex::default(),
            areas: AreaIndex::default(),
            dialogues: DialogueDb::new(dirs.dialogue_db.clone()),
        }
    }

    /// Builds every index on its own thread and streams each one to the UI the
    /// moment it is done. Map areas cross-reference all the others, so they are
    /// built last from the boot thread's own copies.
    fn spawn_indexers(dirs: Dirs, tx: Sender<BootMsg>) {
        std::thread::Builder::new()
            .name("dqxi-boot".into())
            .spawn(move || {
                let (textures, models, scripts, audio) = std::thread::scope(|s| {
                    let textures = s.spawn(|| {
                        let mut index = TextureIndex::default();
                        index.ensure(&dirs);
                        let _ = tx.send(BootMsg::Textures(index.clone()));
                        index
                    });
                    let models = s.spawn(|| {
                        let mut index = ModelIndex::default();
                        index.ensure(&dirs);
                        let _ = tx.send(BootMsg::Models(index.clone()));
                        index
                    });
                    s.spawn(|| {
                        let mut index = LayoutIndex::default();
                        index.ensure(&dirs);
                        let _ = tx.send(BootMsg::Layouts(index));
                    });
                    let scripts = s.spawn(|| {
                        let mut index = ScriptIndex::default();
                        index.ensure(&dirs);
                        let _ = tx.send(BootMsg::Scripts(index.clone()));
                        index
                    });
                    s.spawn(|| {
                        let mut index = TableIndex::default();
                        index.ensure(&dirs);
                        let _ = tx.send(BootMsg::Tables(index));
                    });
                    let audio = s.spawn(|| {
                        let mut index = AudioIndex::default();
                        index.ensure(&dirs);
                        let _ = tx.send(BootMsg::Audio(index.clone()));
                        index
                    });
                    (
                        textures.join().unwrap_or_default(),
                        models.join().unwrap_or_default(),
                        scripts.join().unwrap_or_default(),
                        audio.join().unwrap_or_default(),
                    )
                });
                let mut dialogues = DialogueDb::new(dirs.dialogue_db.clone());
                let mut areas = AreaIndex::default();
                areas.ensure(&dirs, &textures, &scripts, &audio, &models, &mut dialogues);
                let _ = tx.send(BootMsg::Areas(areas));
            })
            .expect("boot thread");
    }

    pub fn summary(&mut self) -> String {
        let mut bits = vec![
            format!("{} textures", human_count(self.textures.items.len())),
            format!("{} models", human_count(self.models.items.len())),
            format!("{} layout files", human_count(self.layouts.items.len())),
            format!("{} scripts", human_count(self.scripts.items.len())),
        ];
        bits.push(format!("{} tables", human_count(self.tables.items.len())));
        bits.push(format!("{} streams", human_count(self.audio.streams.len())));
        bits.push(format!("{} funcs", human_count(self.code.functions.len())));
        if self.dialogues.available() {
            let stats = self.dialogues.stats();
            bits.push(format!("{} dialogues", human_count(stats.sources)));
        }
        bits.push(format!("{} areas", human_count(self.areas.areas.len())));
        bits.join("  \u{b7}  ")
    }
}

// ---------------------------------------------------------------------------
// sections
// ---------------------------------------------------------------------------
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Section {
    Overview,
    Search,
    Textures,
    Models,
    Layouts,
    Scripts,
    Items,
    Monsters,
    Tables,
    Audio,
    Code,
    Dialogues,
    Maps,
    Editor,
    Playtest,
}

pub const SECTIONS: [Section; 15] = [
    Section::Overview,
    Section::Search,
    Section::Textures,
    Section::Models,
    Section::Layouts,
    Section::Scripts,
    Section::Items,
    Section::Monsters,
    Section::Tables,
    Section::Audio,
    Section::Code,
    Section::Dialogues,
    Section::Maps,
    Section::Editor,
    Section::Playtest,
];

/// Godot-style top-level workspaces; each groups the sections that belong together.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Workspace {
    Home,
    World,
    Assets,
    Data,
    Play,
}

pub const WORKSPACES: [Workspace; 5] = [Workspace::Home, Workspace::World, Workspace::Assets, Workspace::Data, Workspace::Play];

impl Workspace {
    pub fn title(self) -> &'static str {
        match self {
            Workspace::Home => "Home",
            Workspace::World => "World",
            Workspace::Assets => "Assets",
            Workspace::Data => "Data",
            Workspace::Play => "Play",
        }
    }

    pub fn sections(self) -> &'static [Section] {
        match self {
            Workspace::Home => &[Section::Overview, Section::Search],
            Workspace::World => &[Section::Editor],
            Workspace::Assets => &[Section::Models, Section::Textures, Section::Layouts, Section::Audio],
            Workspace::Data => &[Section::Items, Section::Monsters, Section::Tables, Section::Dialogues, Section::Scripts, Section::Code],
            Workspace::Play => &[Section::Playtest],
        }
    }
}

impl Section {
    pub fn workspace(self) -> Workspace {
        WORKSPACES
            .iter()
            .copied()
            .find(|w| w.sections().contains(&self))
            .unwrap_or(Workspace::Home)
    }

    pub fn title(self) -> &'static str {
        match self {
            Section::Overview => "Overview",
            Section::Search => "Search",
            Section::Textures => "Textures",
            Section::Models => "Models",
            Section::Layouts => "Layouts",
            Section::Scripts => "Scripts",
            Section::Items => "Items",
            Section::Monsters => "Monsters",
            Section::Tables => "Tables",
            Section::Audio => "Audio",
            Section::Code => "Code",
            Section::Dialogues => "Dialogues",
            Section::Maps => "Maps",
            Section::Editor => "Level Editor",
            Section::Playtest => "Export & Play",
        }
    }

    /// Draws the section's icon as vector shapes centred on `c` (about 14 px).
    /// Painted rather than typed: the egui fonts lack most symbol glyphs, which
    /// rendered as boxes.
    pub fn paint_icon(self, painter: &egui::Painter, c: egui::Pos2, color: egui::Color32) {
        use egui::{pos2, vec2, Rect, Shape, Stroke, StrokeKind};
        let stroke = Stroke::new(1.4, color);
        let r = |x0: f32, y0: f32, x1: f32, y1: f32| Rect::from_min_max(pos2(c.x + x0, c.y + y0), pos2(c.x + x1, c.y + y1));
        let line = |pts: &[(f32, f32)]| {
            Shape::line(pts.iter().map(|(x, y)| pos2(c.x + x, c.y + y)).collect(), stroke)
        };
        match self {
            Section::Overview => {
                for (x, y) in [(-6.0, -6.0), (1.0, -6.0), (-6.0, 1.0), (1.0, 1.0)] {
                    painter.rect_filled(r(x, y, x + 5.0, y + 5.0), 1.0, color);
                }
            }
            Section::Search => {
                painter.circle_stroke(pos2(c.x - 1.5, c.y - 1.5), 4.5, stroke);
                painter.add(line(&[(1.8, 1.8), (6.0, 6.0)]));
            }
            Section::Textures => {
                painter.rect_stroke(r(-6.5, -5.5, 6.5, 5.5), 1.5, stroke, StrokeKind::Inside);
                painter.add(line(&[(-5.0, 4.0), (-1.5, -0.5), (1.0, 2.0), (3.0, 0.0), (5.0, 4.0)]));
                painter.circle_filled(pos2(c.x + 2.5, c.y - 2.5), 1.2, color);
            }
            Section::Models => {
                // isometric cube
                painter.add(line(&[(0.0, -6.5), (6.0, -3.0), (6.0, 3.5), (0.0, 7.0), (-6.0, 3.5), (-6.0, -3.0), (0.0, -6.5)]));
                painter.add(line(&[(-6.0, -3.0), (0.0, 0.5), (6.0, -3.0)]));
                painter.add(line(&[(0.0, 0.5), (0.0, 7.0)]));
            }
            Section::Layouts => {
                painter.rect_stroke(r(-6.5, -6.0, 6.5, 6.0), 1.5, stroke, StrokeKind::Inside);
                painter.rect_filled(r(-4.5, -4.0, 4.5, -1.5), 0.5, color);
                painter.rect_filled(r(-4.5, 0.5, -0.5, 4.0), 0.5, color);
                painter.rect_filled(r(1.0, 0.5, 4.5, 4.0), 0.5, color);
            }
            Section::Scripts => {
                // page with text lines
                painter.add(line(&[(-5.0, -6.5), (2.0, -6.5), (5.0, -3.5), (5.0, 6.5), (-5.0, 6.5), (-5.0, -6.5)]));
                for y in [-2.5, 0.5, 3.5] {
                    painter.add(line(&[(-3.0, y), (3.0, y)]));
                }
            }
            Section::Items => {
                // potion flask / pouch
                painter.add(line(&[(-2.0, -6.0), (2.0, -6.0)]));
                painter.add(line(&[(-1.5, -6.0), (-1.5, -2.5), (-5.5, 2.0), (-4.5, 6.0), (4.5, 6.0), (5.5, 2.0), (1.5, -2.5), (1.5, -6.0)]));
                painter.add(line(&[(-3.5, 2.5), (3.5, 2.5)]));
            }
            Section::Monsters => {
                // slime silhouette with two eyes
                painter.add(line(&[(0.0, -6.5), (2.5, -2.5), (6.0, 1.5), (5.0, 5.5), (-5.0, 5.5), (-6.0, 1.5), (-2.5, -2.5), (0.0, -6.5)]));
                painter.circle_filled(pos2(c.x - 2.0, c.y + 1.5), 1.1, color);
                painter.circle_filled(pos2(c.x + 2.0, c.y + 1.5), 1.1, color);
            }
            Section::Tables => {
                painter.rect_stroke(r(-6.5, -5.5, 6.5, 5.5), 1.0, stroke, StrokeKind::Inside);
                painter.add(line(&[(-6.5, -1.8), (6.5, -1.8)]));
                painter.add(line(&[(-6.5, 1.8), (6.5, 1.8)]));
                painter.add(line(&[(-1.5, -5.5), (-1.5, 5.5)]));
            }
            Section::Audio => {
                painter.circle_filled(pos2(c.x - 3.5, c.y + 4.0), 2.4, color);
                painter.circle_filled(pos2(c.x + 4.0, c.y + 2.5), 2.4, color);
                painter.add(line(&[(-1.3, 4.0), (-1.3, -5.5), (6.2, -7.0), (6.2, 2.5)]));
            }
            Section::Code => {
                painter.add(line(&[(-2.5, -5.0), (-6.5, 0.0), (-2.5, 5.0)]));
                painter.add(line(&[(2.5, -5.0), (6.5, 0.0), (2.5, 5.0)]));
                painter.add(line(&[(1.0, -6.0), (-1.0, 6.0)]));
            }
            Section::Dialogues => {
                painter.rect_stroke(r(-6.5, -6.0, 6.5, 2.5), 3.0, stroke, StrokeKind::Inside);
                painter.add(Shape::convex_polygon(
                    vec![pos2(c.x - 3.5, c.y + 2.0), pos2(c.x + 0.5, c.y + 2.0), pos2(c.x - 3.5, c.y + 6.5)],
                    color,
                    Stroke::NONE,
                ));
            }
            Section::Maps => {
                // folded map
                painter.add(line(&[(-6.5, -4.5), (-2.0, -6.5), (2.0, -4.5), (6.5, -6.5), (6.5, 4.5), (2.0, 6.5), (-2.0, 4.5), (-6.5, 6.5), (-6.5, -4.5)]));
                painter.add(line(&[(-2.0, -6.5), (-2.0, 4.5)]));
                painter.add(line(&[(2.0, -4.5), (2.0, 6.5)]));
            }
            Section::Editor => {
                // pencil
                let body = [(-4.5, 6.5), (-6.5, 4.5), (3.0, -5.0), (5.0, -3.0)];
                painter.add(Shape::convex_polygon(
                    body.iter().map(|(x, y)| pos2(c.x + x, c.y + y)).collect(),
                    egui::Color32::TRANSPARENT,
                    stroke,
                ));
                painter.add(line(&[(-6.5, 4.5), (-7.0, 7.0), (-4.5, 6.5)]));
                painter.add(line(&[(1.5, -3.5), (3.5, -1.5)]));
                let _ = vec2(0.0, 0.0);
            }
            Section::Playtest => {
                // triangle + launch arrow: export and boot
                painter.add(egui::Shape::convex_polygon(
                    vec![pos2(c.x - 6.0, c.y - 6.5), pos2(c.x - 6.0, c.y + 1.0), pos2(c.x - 0.5, c.y - 2.8)],
                    color,
                    Stroke::NONE,
                ));
                painter.add(line(&[(0.5, 2.5), (6.0, 2.5)]));
                painter.add(line(&[(3.5, 0.0), (6.0, 2.5), (3.5, 5.0)]));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// application
// ---------------------------------------------------------------------------
pub struct ViewerApp {
    pub dirs: Dirs,
    pub pool: Pool,
    pub thumbs: ImageCache,
    pub preview: ImageCache,
    pub layout_tex: ImageCache,
    /// Game font glyph sheets (full size: glyphs are a few pixels each).
    pub font_tex: ImageCache,
    pub data: Option<Box<Data>>,
    pub boot_rx: Receiver<BootMsg>,
    pub boot_step: (usize, &'static str),
    pub boot_error: Option<String>,
    pub panels: panels::Panels,
    pub section: Section,
    pub status: String,
    pub search_text: String,
    pub renderer: Arc<Mutex<GlRenderer>>,
    pub renderer_error: Option<String>,
    pub focus_search: bool,
    pub tour: crate::ui::tour::Tour,
    pub shell: crate::ui::shell::Shell,
    /// resources opened since the shell last looked (it turns them into document tabs)
    pub opened: Vec<crate::ui::shell::Target>,
    /// the unsaved-changes dialog is up (window close was requested)
    pub quit_prompt: bool,
    /// the user confirmed leaving; the next close request goes through
    pub quit_ok: bool,
    /// game versions (retail / English patch), see tools/game_version.py
    pub versions: crate::data::versions::GameVersions,
    pub version_job: crate::ui::tool_job::ToolJob,
}

impl ViewerApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply(&cc.egui_ctx);
        let dirs = Dirs::detect();
        let root_for_versions = dirs.root.clone();
        let gl = cc
            .gl
            .clone()
            .expect("the DQXI Explorer & Editor needs the glow (OpenGL) backend");
        let renderer = GlRenderer::new(gl).expect("failed to initialise the OpenGL renderer");
        let (tx, boot_rx) = channel();
        Data::spawn_indexers(dirs.clone(), tx);
        let data = Some(Box::new(Data::empty(&dirs)));
        let thumbs = ImageCache::new(Some(176), 700, Some(dirs.thumbs.clone()));
        let section = match std::env::var("DQXI_START_SECTION").unwrap_or_default().as_str() {
            "search" => Section::Search,
            "textures" => Section::Textures,
            "models" => Section::Models,
            "layouts" => Section::Layouts,
            "scripts" => Section::Scripts,
            "items" => Section::Items,
            "monsters" => Section::Monsters,
            "tables" => Section::Tables,
            "audio" => Section::Audio,
            "code" => Section::Code,
            "dialogues" => Section::Dialogues,
            "maps" => Section::Maps,
            "editor" => Section::Editor,
            "playtest" => Section::Playtest,
            _ => Section::Overview,
        };
        let start_query = std::env::var("DQXI_START_QUERY").unwrap_or_default();
        let mut panels = panels::Panels::new();
        if !start_query.is_empty() {
            match section {
                Section::Models => panels.models.request(&start_query),
                Section::Textures => panels.textures.request(&start_query, None),
                Section::Layouts => panels.layouts.request(&start_query),
                Section::Scripts => panels.scripts.request(&start_query),
                Section::Tables => panels.tables.request(&start_query),
                Section::Audio => panels.audio.request(&start_query),
                Section::Code => panels.code.request(&start_query),
                Section::Dialogues => panels.dialogues.request(&start_query, None),
                Section::Maps => panels.maps.request(&start_query),
                Section::Monsters => panels.monsters.request(&start_query),
                Section::Editor => panels.editor.request(&start_query),
                Section::Playtest => {}
                _ => panels.search.request(&start_query),
            }
        }
        Self {
            thumbs,
            preview: ImageCache::new(None, 8, None),
            layout_tex: ImageCache::new(None, 240, None),
            font_tex: ImageCache::new(None, 8, None),
            dirs,
            pool: Pool::new(6),
            data,
            boot_rx,
            boot_step: (0, "starting"),
            boot_error: None,
            panels,
            section,
            status: "Ready \u{2014} building indexes in the background\u{2026}".into(),
            search_text: String::new(),
            renderer: Arc::new(Mutex::new(renderer)),
            renderer_error: None,
            focus_search: section == Section::Overview,
            shell: Default::default(),
            opened: Vec::new(),
            quit_prompt: false,
            quit_ok: false,
            versions: crate::data::versions::GameVersions::read(&root_for_versions),
            version_job: Default::default(),
            tour: crate::ui::tour::Tour {
                step: std::env::var("DQXI_TOUR").ok().filter(|v| v == "1").map(|_| 0),
            },
        }
    }

    pub fn data(&self) -> Option<&Data> {
        self.data.as_deref()
    }

    pub fn data_mut(&mut self) -> Option<&mut Data> {
        self.data.as_mut().map(|d| d.as_mut())
    }

    pub fn poll_boot(&mut self) {
        loop {
            let msg = match self.boot_rx.try_recv() {
                Ok(msg) => msg,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if self.boot_step.0 < BOOT_STEPS && self.boot_error.is_none() {
                        self.boot_error = Some("indexer stopped unexpectedly".into());
                    }
                    break;
                }
            };
            let Some(data) = self.data.as_deref_mut() else { break };
            let label = match msg {
                BootMsg::Textures(index) => {
                    data.textures = index;
                    "textures"
                }
                BootMsg::Models(index) => {
                    data.models = index;
                    "models"
                }
                BootMsg::Layouts(index) => {
                    data.layouts = index;
                    "layouts"
                }
                BootMsg::Scripts(index) => {
                    data.scripts = index;
                    "scripts"
                }
                BootMsg::Tables(index) => {
                    data.tables = index;
                    "tables"
                }
                BootMsg::Audio(index) => {
                    data.audio = index;
                    "audio"
                }
                BootMsg::Areas(index) => {
                    data.areas = index;
                    "map areas"
                }
            };
            self.boot_step = (self.boot_step.0 + 1, label);
            // global search results may now include the new family
            self.panels.search.dirty = true;
            if self.booted() {
                self.status = "Ready".into();
            }
        }
    }

    /// Switches the project to another game version (swaps the files on disk), then reloads.
    pub fn switch_version(&mut self, name: &str) {
        if self.version_job.running() || name == self.versions.active {
            return;
        }
        let label = self.versions.label(name);
        self.status = format!("switching to {label}\u{2026}");
        let root = self.dirs.root.clone();
        self.version_job
            .start(&root, &format!("switch to {label}"), "tools.game_version", vec!["use".into(), name.into()], None);
    }

    /// (Re)imports a patched version from its patch file, then switches to it.
    pub fn import_version(&mut self, name: &str) {
        if self.version_job.running() {
            return;
        }
        self.status = format!("importing {}\u{2026} (a few minutes)", self.versions.label(name));
        let root = self.dirs.root.clone();
        self.version_job.start(
            &root,
            &format!("import {name}"),
            "tools.game_version",
            vec!["import".into(), name.into(), "--use".into()],
            None,
        );
    }

    fn poll_version_job(&mut self) {
        let Some(result) = self.version_job.poll() else { return };
        self.versions = crate::data::versions::GameVersions::read(&self.dirs.root);
        if result.ok {
            self.reload_all();
            self.status = format!("{} \u{2014} now on {}", result.summary(), self.versions.active_label());
        } else {
            self.status = format!("{} failed: {}", self.version_job.label, result.summary());
        }
    }

    /// Drops every index and cached view and rebuilds them from disk (after a version switch).
    pub fn reload_all(&mut self) {
        let (tx, rx) = channel();
        Data::spawn_indexers(self.dirs.clone(), tx);
        self.boot_rx = rx;
        self.boot_step = (0, "starting");
        self.boot_error = None;
        self.data = Some(Box::new(Data::empty(&self.dirs)));
        self.panels = panels::Panels::new();
        self.opened.clear();
        self.thumbs = ImageCache::new(Some(176), 700, Some(self.dirs.thumbs.clone()));
        self.preview = ImageCache::new(None, 8, None);
        self.layout_tex = ImageCache::new(None, 240, None);
        self.font_tex = ImageCache::new(None, 8, None);
    }

    /// True once every background index has arrived.
    pub fn booted(&self) -> bool {
        self.boot_step.0 >= BOOT_STEPS
    }

    fn boot_label(&mut self) -> String {
        if let Some(err) = &self.boot_error {
            return format!("indexing failed: {err}");
        }
        if self.booted() {
            if let Some(data) = self.data.as_deref_mut() {
                return data.summary();
            }
        }
        let (step, label) = self.boot_step;
        if step == 0 {
            return format!("indexing\u{2026}  (0 / {BOOT_STEPS})");
        }
        format!("indexed {label}\u{2026}  ({step} / {BOOT_STEPS})")
    }

    // -- navigation ------------------------------------------------------
    pub fn go(&mut self, section: Section) {
        self.section = section;
    }

    pub fn open_textures(&mut self, query: &str, pack: Option<&str>) {
        self.panels.textures.request(query, pack);
        self.section = Section::Textures;
    }

    pub fn open_model(&mut self, name: &str) {
        self.panels.models.request(name);
        self.section = Section::Models;
    }

    pub fn open_layout(&mut self, query: &str) {
        self.panels.layouts.request(query);
        self.section = Section::Layouts;
    }

    pub fn open_scripts(&mut self, query: &str) {
        self.panels.scripts.request(query);
        self.section = Section::Scripts;
    }

    pub fn open_script_at(&mut self, area: &str, line: usize, symbol: &str) {
        self.panels.scripts.open_at(area, line, symbol);
        self.section = Section::Scripts;
    }

    pub fn open_tables(&mut self, query: &str) {
        self.panels.tables.request(query);
        self.section = Section::Tables;
    }

    pub fn open_monster(&mut self, row: usize) {
        self.panels.monsters.request(&row.to_string());
        self.section = Section::Monsters;
    }

    pub fn open_audio(&mut self, query: &str) {
        self.panels.audio.request(query);
        self.section = Section::Audio;
    }

    pub fn open_code(&mut self, query: &str) {
        self.panels.code.request(query);
        self.section = Section::Code;
    }

    pub fn open_dialogues(&mut self, query: &str, file: Option<&str>) {
        self.panels.dialogues.request(query, file);
        self.section = Section::Dialogues;
    }

    pub fn open_area(&mut self, area: &str) {
        // The old Maps browser is gone from the UI; a global search for the area code lists the
        // same textures, models, scripts, dialogues and audio with a jump button on each.
        self.open_search(area);
    }

    pub fn open_search(&mut self, query: &str) {
        self.panels.search.request(query);
        self.section = Section::Search;
    }

    // -- shell helpers -----------------------------------------------------
    pub fn boot_label_pub(&mut self) -> String {
        self.boot_label()
    }

    pub fn boot_progress(&self) -> f32 {
        self.boot_step.0.min(BOOT_STEPS) as f32 / BOOT_STEPS as f32
    }

    /// Next / previous section in workspace order (Ctrl+Tab).
    pub fn cycle_section(&mut self, forward: bool) {
        let all: Vec<Section> = WORKSPACES.iter().flat_map(|w| w.sections().iter().copied()).collect();
        let at = all.iter().position(|s| *s == self.section).unwrap_or(0);
        let to = if forward { (at + 1) % all.len() } else { (at + all.len() - 1) % all.len() };
        self.go(all[to]);
    }

    pub fn status_bar_ui(&mut self, ui: &mut egui::Ui, shell: &mut crate::ui::shell::Shell) {
        ui.horizontal(|ui| {
            ui.label(theme::dim_label(self.status.clone()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let unsaved = self.unsaved();
                if !unsaved.is_empty() {
                    ui.label(egui::RichText::new(format!("\u{25cf} {} unsaved", unsaved.len())).color(theme::ACCENT).size(12.0))
                        .on_hover_text(unsaved.join("\n"));
                }
                let output = if shell.show_output { "Output (hide)" } else { "Output (show)" };
                if ui.add(egui::Button::new(theme::faint_label(output)).frame(false)).on_hover_text("Ctrl+J").clicked() {
                    shell.show_output = !shell.show_output;
                }
                let right = if self.section == Section::Search {
                    self.panels.search.summary()
                } else if self.data.is_some() {
                    format!("{}  \u{b7}  {}", self.section.title(), self.section_detail())
                } else {
                    self.section.title().to_string()
                };
                ui.label(egui::RichText::new(right).color(theme::ACCENT).size(12.0));
            });
        });
    }

    fn section_detail(&mut self) -> String {
        if self.section == Section::Playtest {
            return self.panels.playtest.summary();
        }
        if self.section == Section::Editor {
            return format!("{} decoded maps", human_count(self.panels.editor.map_count()));
        }
        let Some(data) = self.data.as_deref_mut() else {
            return String::new();
        };
        let dialogues = data.dialogues.stats();
        match self.section {
            Section::Textures => format!("{} textures", human_count(data.textures.items.len())),
            Section::Models => format!(
                "{} models \u{b7} {} categories",
                human_count(data.models.items.len()),
                data.models.categories().len()
            ),
            Section::Layouts => format!("{} files", human_count(data.layouts.items.len())),
            Section::Scripts => format!("{} packs", human_count(data.scripts.items.len())),
            Section::Items => "Items & equipment (syscmn/item.json)".to_string(),
            Section::Monsters => "Monsters (enemy_base + enemy_battle)".to_string(),
            Section::Tables => format!("{} tables", human_count(data.tables.items.len())),
            Section::Audio => format!("{} streams", human_count(data.audio.streams.len())),
            Section::Code => format!("{} functions", human_count(data.code.functions.len())),
            Section::Dialogues => format!("{} entries", human_count(dialogues.sources)),
            Section::Maps => format!("{} areas", human_count(data.areas.areas.len())),
            Section::Editor => format!("{} decoded maps", human_count(data.areas.areas.len())),
            _ => String::new(),
        }
    }
}

impl eframe::App for ViewerApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_boot();
        self.poll_version_job();
        if !self.booted() && self.boot_error.is_none() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        if self.thumbs.poll(&ctx) | self.preview.poll(&ctx) | self.layout_tex.poll(&ctx) | self.font_tex.poll(&ctx) {
            // new images arrived; a repaint is already queued
        }

        // closing the window with edits that are not on disk asks first
        if ctx.input(|i| i.viewport().close_requested()) && !self.quit_ok {
            let unsaved = self.unsaved();
            if !unsaved.is_empty() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.quit_prompt = true;
            }
        }
        if self.quit_prompt {
            let unsaved = self.unsaved();
            egui::Window::new("Unsaved changes")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(&ctx, |ui| {
                    ui.label("These edits are not saved:");
                    for line in unsaved.iter().take(8) {
                        ui.label(theme::faint_label(line.clone()));
                    }
                    if unsaved.len() > 8 {
                        ui.label(theme::faint_label(format!("... and {} more", unsaved.len() - 8)));
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Save all and quit").clicked() {
                            self.save_all();
                            self.quit_ok = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if ui.button("Quit without saving").clicked() {
                            self.quit_ok = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if ui.button("Cancel").clicked() {
                            self.quit_prompt = false;
                        }
                    });
                });
        }

        // shortcuts
        if ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::F)) {
            self.focus_search = true;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F5)) {
            self.panels.refresh(self.section);
        }
        {
            let (next, prev) = ctx.input(|i| {
                let ctrl = i.modifiers.command;
                (
                    ctrl && !i.modifiers.shift && (i.key_pressed(egui::Key::Tab) || i.key_pressed(egui::Key::PageDown)),
                    ctrl && (i.key_pressed(egui::Key::PageUp) || (i.modifiers.shift && i.key_pressed(egui::Key::Tab))),
                )
            });
            if next || prev {
                self.cycle_section(next);
            }
        }
        for (index, section) in SECTIONS.iter().enumerate() {
            let key = match index {
                0 => egui::Key::Num1,
                1 => egui::Key::Num2,
                2 => egui::Key::Num3,
                3 => egui::Key::Num4,
                4 => egui::Key::Num5,
                5 => egui::Key::Num6,
                6 => egui::Key::Num7,
                7 => egui::Key::Num8,
                8 => egui::Key::Num9,
                _ => continue,
            };
            if ctx.input(|i| i.modifiers.command && i.key_pressed(key)) {
                self.go(*section);
            }
        }

        crate::ui::shell::show(self, ui);

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::same(8)))
            .show(ui, |ui| {
                self.central(ui);
            });
        self.tour.show(&ctx, &mut self.section);

        if let Some(renderer) = self.renderer.lock().ok().and_then(|r| r.error.clone()) {
            self.renderer_error = Some(renderer);
        }
        if self.thumbs.is_pending() {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
    }
}

impl ViewerApp {
    fn central(&mut self, ui: &mut egui::Ui) {
        match self.section {
            Section::Overview => panels::overview::show(self, ui),
            Section::Search => panels::search::show(self, ui),
            Section::Textures => panels::textures::show(self, ui),
            Section::Models => panels::models::show(self, ui),
            Section::Layouts => panels::layouts::show(self, ui),
            Section::Scripts => panels::scripts::show(self, ui),
            Section::Items => panels::items::show(self, ui),
            Section::Monsters => panels::monsters::show(self, ui),
            Section::Tables => panels::tables::show(self, ui),
            Section::Audio => panels::audio::show(self, ui),
            Section::Code => panels::code::show(self, ui),
            Section::Dialogues => panels::dialogues::show(self, ui),
            Section::Maps => panels::maps::show(self, ui),
            Section::Editor => panels::editor::show(self, ui),
            Section::Playtest => panels::playtest::show(self, ui),
        }
    }
}

/// Helper used by panels that draw a GPU viewport, with an optional animated
/// vertex set (a nonzero serial plus a full GPU vertex array) drawn in place of
/// the uploaded vertices.
pub fn paint_mesh_viewport_posed(
    ui: &mut egui::Ui,
    renderer: Arc<Mutex<GlRenderer>>,
    camera: &crate::render::camera::Camera,
    opts: crate::render::gpu::RenderOptions,
    mesh: Option<(u64, Arc<crate::render::mesh::Mesh>)>,
    pose: Option<crate::data::rig::PoseFrame>,
) -> egui::Response {
    paint_mesh_viewport_scene(ui, renderer, camera, opts, mesh, pose, None, true)
}

/// Models to draw besides the main mesh: new ones to upload, and this frame's placements.
pub struct Instances {
    pub uploads: Vec<(String, Arc<crate::render::mesh::Mesh>)>,
    pub draws: Vec<(String, [f32; 16])>,
}

pub fn paint_mesh_viewport_scene(
    ui: &mut egui::Ui,
    renderer: Arc<Mutex<GlRenderer>>,
    camera: &crate::render::camera::Camera,
    opts: crate::render::gpu::RenderOptions,
    mesh: Option<(u64, Arc<crate::render::mesh::Mesh>)>,
    pose: Option<crate::data::rig::PoseFrame>,
    instances: Option<Instances>,
    keep_clear_texels: bool,
) -> egui::Response {
    let size = ui.available_size();
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
    let camera = *camera;
    ui.painter().add(egui::PaintCallback {
        rect,
        callback: Arc::new(CallbackFn::new(move |info, _painter| {
            let vp = info.viewport_in_pixels();
            let Ok(mut r) = renderer.lock() else { return };
            // the mesh is offered every frame; the renderer uploads it once, on a
            // frame that is actually painted (UI passes and paints are not 1:1)
            if let Some((id, mesh)) = &mesh {
                if *id != r.uploaded_id {
                    r.keep_clear_texels = keep_clear_texels;
                    match r.upload(*id, mesh) {
                        Ok(()) => r.error = None,
                        Err(e) => r.error = Some(e),
                    }
                }
            }
            if let Some(inst) = &instances {
                for (key, m) in &inst.uploads {
                    if !r.has_model(key) {
                        if let Err(e) = r.upload_model(key, m) {
                            eprintln!("upload_model {key}: {e}");
                        }
                        if std::env::var("DQXI_DEBUG_MODELS").is_ok() {
                            eprintln!("uploaded {key}: {} verts floats, {} idx, {} groups", m.vertices.len(), m.indices.len(), m.groups.len());
                        }
                    }
                }
                if std::env::var("DQXI_DEBUG_MODELS").is_ok() && !inst.draws.is_empty() {
                    eprintln!("draws {} first {:?}", inst.draws.len(), inst.draws[0].1);
                }
                r.set_instances(inst.draws.clone());
            } else {
                // the renderer is shared by every 3D view: a view without placed models
                // (Models, Maps) must not draw the level editor's last actors
                r.set_instances(Vec::new());
            }
            if let Some(p) = &pose {
                if p.serial != r.pose_serial {
                    r.update_vertices(p.serial, &p.vertices);
                }
                r.set_vis_overrides(Some(&p.vis));
            } else {
                r.set_vis_overrides(None);
            }
            r.paint([vp.left_px, vp.from_bottom_px, vp.width_px, vp.height_px], &camera, &opts);
        })),
    });
    response
}


