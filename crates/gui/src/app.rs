//! Main application window.

use crate::list::{container_name, ListState, SortColumn};
use crate::preview::PreviewPane;
use crate::scene_ui::{SceneAction, SceneState};
use crate::worker::{Message, Worker};
use eframe::egui::{self, Align, Layout, Sense};
use egui_extras::{Column, TableBuilder};
use egui_model_viewer::ModelViewer;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use unity_explorer_core::export::{ExportFailure, ExportKind, ExportOptions};
use unity_explorer_core::scene::files_with_game_objects;
use unity_explorer_core::{
    class_counts, Catalog, LoadFailure, LoadOptions, ObjectEntry, TypeTreeDatabase,
};

const ROW_HEIGHT: f32 = 20.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Assets,
    Scene,
}

pub struct App {
    worker: Worker,
    root: Option<PathBuf>,
    catalog: Option<Arc<Catalog>>,
    entries: Vec<ObjectEntry>,
    counts: Vec<(String, usize)>,
    list: ListState,
    /// Selected entries (indices into `entries`).
    selection: BTreeSet<usize>,
    /// View position of the last plain/ctrl click, for shift-click ranges.
    anchor: Option<usize>,
    /// Entry shown in the preview pane.
    focused: Option<usize>,
    scroll_to: Option<usize>,
    preview: PreviewPane,
    viewer: ModelViewer,
    status: String,
    load_failures: Vec<LoadFailure>,
    export_failures: Vec<ExportFailure>,
    show_problems: bool,
    class_search: String,
    load_options: LoadOptions,
    mode: Mode,
    scene: SceneState,
    /// (file index, PathID) → index into `entries`.
    entry_index: HashMap<(usize, i64), usize>,
}

impl App {
    /// Explicitly selected objects without a dedicated exporter are dumped to
    /// JSON; "Export Filtered" only writes classes with real exporters.
    const SELECTED_OPTIONS: ExportOptions = ExportOptions {
        json_for_other_classes: true,
    };

    pub fn new(cc: &eframe::CreationContext<'_>, open: Option<PathBuf>) -> Self {
        let mut app = Self {
            worker: Worker::new(cc.egui_ctx.clone()),
            root: None,
            catalog: None,
            entries: Vec::new(),
            counts: Vec::new(),
            list: ListState::default(),
            selection: BTreeSet::new(),
            anchor: None,
            focused: None,
            scroll_to: None,
            preview: PreviewPane::default(),
            viewer: ModelViewer::new_optional(cc.wgpu_render_state.as_ref()),
            status: "Open a game data folder (File → Open Folder…) or drop one onto the window."
                .into(),
            load_failures: Vec::new(),
            export_failures: Vec::new(),
            show_problems: false,
            class_search: String::new(),
            load_options: LoadOptions::default(),
            mode: Mode::Assets,
            scene: SceneState::default(),
            entry_index: HashMap::new(),
        };
        if let Some(path) = open {
            app.open(path);
        }
        app
    }

    fn open(&mut self, path: PathBuf) {
        if self.worker.is_busy() {
            self.status = "Busy: cancel the current task first.".into();
            return;
        }
        self.worker.open(path, self.load_options.clone());
    }

    fn handle_messages(&mut self, ctx: &egui::Context) {
        for message in self.worker.poll() {
            match message {
                Message::Opened { root, result } => match result {
                    Ok((catalog, entries)) => {
                        self.status = format!(
                            "{}: {} file(s), {} object(s){}",
                            root.display(),
                            catalog.files.len(),
                            entries.len(),
                            if catalog.failures.is_empty() {
                                String::new()
                            } else {
                                format!(", {} file(s) failed to load", catalog.failures.len())
                            }
                        );
                        self.load_failures = catalog.failures.clone();
                        self.counts = class_counts(&entries);
                        self.entry_index = entries
                            .iter()
                            .enumerate()
                            .map(|(i, e)| ((e.file_index, e.path_id), i))
                            .collect();
                        self.scene.reset(
                            files_with_game_objects(&catalog)
                                .into_iter()
                                .map(|(i, n)| (i, catalog.files[i].file_name().to_owned(), n))
                                .collect(),
                        );
                        self.entries = entries;
                        self.catalog = Some(catalog);
                        self.root = Some(root);
                        self.selection.clear();
                        self.anchor = None;
                        self.focused = None;
                        self.list.class_filter.clear();
                        self.list.mark_dirty();
                        self.preview.clear(&mut self.viewer);
                    }
                    Err(err) => self.status = format!("Could not open {}: {err}", root.display()),
                },
                Message::Preview { token, preview } => {
                    if token == self.worker.latest_preview_token() {
                        self.preview.set(ctx, *preview, &mut self.viewer);
                    }
                }
                Message::Exported { out_dir, report } => {
                    self.status = format!(
                        "{}Exported {} file(s) to {} ({} failed, {} without an exporter)",
                        if report.cancelled { "Cancelled. " } else { "" },
                        report.exported.len(),
                        out_dir.display(),
                        report.failed.len(),
                        report.skipped
                    );
                    if !report.failed.is_empty() {
                        self.show_problems = true;
                    }
                    self.export_failures = report.failed;
                }
                Message::SceneGraph { file_index, result } => {
                    if self.scene.file_index == Some(file_index) {
                        match result {
                            Ok(graph) => {
                                self.status = format!(
                                    "Hierarchy: {} node(s), {} root(s)",
                                    graph.nodes.len(),
                                    graph.roots.len()
                                );
                                self.scene.graph = Some(graph);
                            }
                            Err(e) => {
                                self.status = format!("Could not read hierarchy: {e}");
                                self.scene.file_index = None;
                            }
                        }
                    }
                }
                Message::SceneExported { path, result } => {
                    self.status = match result {
                        Ok(s) => format!(
                            "Wrote {} ({} nodes, {} meshes, {} materials, {} textures{})",
                            path.display(),
                            s.nodes,
                            s.meshes,
                            s.materials,
                            s.textures,
                            if s.warnings.is_empty() {
                                String::new()
                            } else {
                                format!(", {} warning(s)", s.warnings.len())
                            }
                        ),
                        Err(e) => format!("Scene export failed: {e}"),
                    };
                }
            }
        }
    }

    fn focus(&mut self, index: usize) {
        if self.focused == Some(index) {
            return;
        }
        self.focused = Some(index);
        if let (Some(catalog), Some(entry)) = (&self.catalog, self.entries.get(index)) {
            self.worker.preview(Arc::clone(catalog), entry.clone());
            self.preview.loading = true;
        }
    }

    fn start_export(&mut self, entries: Vec<ObjectEntry>, options: ExportOptions) {
        let Some(catalog) = self.catalog.clone() else {
            return;
        };
        if entries.is_empty() {
            self.status = "Nothing to export.".into();
            return;
        }
        if self.worker.is_busy() {
            self.status = "Busy: cancel the current task first.".into();
            return;
        }
        let exportable = entries
            .iter()
            .filter(|e| ExportKind::select(e.class_id, &options).is_some())
            .count();
        if exportable == 0 {
            self.status = "None of these objects have an exporter (select them and use Export Selected to dump JSON).".into();
            return;
        }
        if let Some(dir) = rfd::FileDialog::new()
            .set_title("Export to folder")
            .pick_folder()
        {
            self.worker.export(catalog, entries, dir, options);
        }
    }

    fn selected_entries(&self) -> Vec<ObjectEntry> {
        self.selection
            .iter()
            .filter_map(|&i| self.entries.get(i).cloned())
            .collect()
    }

    fn filtered_entries(&mut self) -> Vec<ObjectEntry> {
        let view = self.list.view(&self.entries).to_vec();
        view.into_iter()
            .filter_map(|i| self.entries.get(i).cloned())
            .collect()
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("Open Folder…").clicked() {
                    ui.close();
                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                        self.open(dir);
                    }
                }
                if ui.button("Open File / Bundle…").clicked() {
                    ui.close();
                    if let Some(file) = rfd::FileDialog::new()
                        .add_filter("Unity files", &["assets", "bundle", "unity3d", "ab"])
                        .add_filter("All files", &["*"])
                        .pick_file()
                    {
                        self.open(file);
                    }
                }
                ui.separator();
                if ui.button("Load Type-Tree Database (.tpk)…").clicked() {
                    ui.close();
                    if let Some(file) = rfd::FileDialog::new()
                        .add_filter("AssetRipper type-tree package", &["tpk"])
                        .pick_file()
                    {
                        match TypeTreeDatabase::from_file(&file) {
                            Ok(db) => {
                                self.load_options.type_trees = db;
                                self.status = format!("Using type trees from {}", file.display());
                                if let Some(root) = self.root.clone() {
                                    self.open(root);
                                }
                            }
                            Err(e) => {
                                self.status = format!("Could not load {}: {e}", file.display())
                            }
                        }
                    }
                }
                let custom = self.load_options.type_trees.source() != "embedded";
                if ui
                    .add_enabled(custom, egui::Button::new("Use Embedded Type Trees"))
                    .clicked()
                {
                    ui.close();
                    self.load_options.type_trees = TypeTreeDatabase::embedded();
                    if let Some(root) = self.root.clone() {
                        self.open(root);
                    }
                }
                ui.separator();
                let has = self.catalog.is_some();
                if ui
                    .add_enabled(
                        has && !self.selection.is_empty(),
                        egui::Button::new("Export Selected…"),
                    )
                    .clicked()
                {
                    ui.close();
                    let entries = self.selected_entries();
                    self.start_export(entries, Self::SELECTED_OPTIONS);
                }
                if ui
                    .add_enabled(has, egui::Button::new("Export Filtered…"))
                    .clicked()
                {
                    ui.close();
                    let entries = self.filtered_entries();
                    self.start_export(entries, ExportOptions::default());
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("View", |ui| {
                if ui.button("Problems…").clicked() {
                    ui.close();
                    self.show_problems = true;
                }
                egui::widgets::global_theme_preference_buttons(ui);
            });
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if let Some(task) = &self.worker.task {
                let snap = task.progress.snapshot();
                ui.spinner();
                ui.label(&task.label);
                let text = if snap.total > 0 {
                    format!("{}: {}/{}", snap.stage, snap.done, snap.total)
                } else {
                    snap.stage.clone()
                };
                ui.add(
                    egui::ProgressBar::new(snap.fraction())
                        .desired_width(260.0)
                        .text(text),
                );
                if ui.button("Cancel").clicked() {
                    self.worker.cancel();
                }
            } else {
                ui.label(&self.status);
            }
            let problems = self.load_failures.len() + self.export_failures.len();
            if problems > 0 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.link(format!("{problems} problem(s)")).clicked() {
                        self.show_problems = true;
                    }
                });
            }
        });
    }

    fn class_sidebar(&mut self, ui: &mut egui::Ui) {
        ui.heading("Types");
        ui.add(egui::TextEdit::singleline(&mut self.class_search).hint_text("Filter types"));
        ui.horizontal(|ui| {
            if ui.small_button("All").clicked() {
                self.list.class_filter.clear();
                self.list.mark_dirty();
            }
            if ui.small_button("Exportable").clicked() {
                self.list.class_filter = self
                    .entries
                    .iter()
                    .filter(|e| ExportKind::for_class(e.class_id).is_some())
                    .map(|e| e.class_name.clone())
                    .collect();
                self.list.mark_dirty();
            }
        });
        ui.separator();
        let needle = self.class_search.to_lowercase();
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                for (class, count) in &self.counts {
                    if !needle.is_empty() && !class.to_lowercase().contains(&needle) {
                        continue;
                    }
                    let mut on = self.list.class_filter.contains(class);
                    if ui.checkbox(&mut on, format!("{class} ({count})")).changed() {
                        if on {
                            self.list.class_filter.insert(class.clone());
                        } else {
                            self.list.class_filter.remove(class);
                        }
                        self.list.mark_dirty();
                    }
                }
            });
    }

    fn search_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.list.search)
                    .hint_text(if self.list.regex_mode {
                        "Regex (name, container, PathID)"
                    } else {
                        "Search name, container, PathID"
                    })
                    .desired_width(320.0),
            );
            if resp.changed() {
                self.list.mark_dirty();
            }
            if ui
                .toggle_value(&mut self.list.regex_mode, ".* Regex")
                .changed()
            {
                self.list.mark_dirty();
            }
        });
        ui.horizontal_wrapped(|ui| {
            let busy = self.worker.is_busy();
            if ui
                .add_enabled(
                    !busy && !self.selection.is_empty(),
                    egui::Button::new("Export Selected…"),
                )
                .clicked()
            {
                let entries = self.selected_entries();
                self.start_export(entries, Self::SELECTED_OPTIONS);
            }
            if ui
                .add_enabled(
                    !busy && self.catalog.is_some(),
                    egui::Button::new("Export Filtered…"),
                )
                .clicked()
            {
                let entries = self.filtered_entries();
                self.start_export(entries, ExportOptions::default());
            }
            let shown = self.list.view(&self.entries).len();
            ui.label(format!("{shown} / {} objects", self.entries.len()));
            if !self.selection.is_empty() {
                ui.label(format!("· {} selected", self.selection.len()));
            }
        });
        if let Some(err) = &self.list.regex_error {
            ui.colored_label(ui.visuals().error_fg_color, format!("Invalid regex: {err}"));
        }
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        let mut clicked: Option<(usize, egui::Modifiers)> = None;
        let mut sort_clicked: Option<SortColumn> = None;
        let (sort, ascending) = (self.list.sort, self.list.ascending);
        let Self {
            list,
            entries,
            selection,
            focused,
            scroll_to,
            ..
        } = self;
        let view = list.view(entries);

        let mut builder = TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .sense(Sense::click())
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::initial(200.0).at_least(80.0).clip(true))
            .column(Column::initial(120.0).at_least(60.0).clip(true))
            .column(Column::initial(70.0).at_least(50.0))
            .column(Column::initial(140.0).at_least(60.0).clip(true))
            .column(Column::remainder().at_least(70.0))
            .min_scrolled_height(0.0);
        if let Some(pos) = scroll_to.take() {
            builder = builder.scroll_to_row(pos, None);
        }

        builder
            .header(ROW_HEIGHT + 4.0, |mut header| {
                for column in SortColumn::ALL {
                    header.col(|ui| {
                        let arrow = if column == sort {
                            if ascending {
                                " ⏶"
                            } else {
                                " ⏷"
                            }
                        } else {
                            ""
                        };
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new(format!("{}{arrow}", column.label()))
                                        .strong(),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            sort_clicked = Some(column);
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(ROW_HEIGHT, view.len(), |mut row| {
                    let pos = row.index();
                    let Some(&idx) = view.get(pos) else { return };
                    let Some(e) = entries.get(idx) else { return };
                    row.set_selected(selection.contains(&idx) || *focused == Some(idx));
                    // Cells are non-selectable labels so clicks reach the row.
                    row.col(|ui| {
                        cell(ui, e.name.as_deref().unwrap_or("—"));
                    });
                    row.col(|ui| {
                        cell(ui, &e.class_name);
                    });
                    row.col(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            cell(ui, human_size(u64::from(e.byte_size)));
                        });
                    });
                    row.col(|ui| {
                        cell(ui, container_name(&e.source)).on_hover_text(&e.source);
                    });
                    row.col(|ui| {
                        cell(ui, egui::RichText::new(e.path_id.to_string()).monospace());
                    });
                    if row.response().clicked() {
                        clicked = Some((pos, row.response().ctx.input(|i| i.modifiers)));
                    }
                });
            });

        if let Some(column) = sort_clicked {
            self.list.sort_by(column);
        }
        if let Some((pos, modifiers)) = clicked {
            self.click_row(pos, modifiers);
        }
    }

    fn click_row(&mut self, pos: usize, modifiers: egui::Modifiers) {
        let view = self.list.view(&self.entries).to_vec();
        let Some(&idx) = view.get(pos) else { return };
        if modifiers.shift {
            let anchor = self.anchor.unwrap_or(pos);
            let (lo, hi) = (anchor.min(pos), anchor.max(pos));
            if !modifiers.command {
                self.selection.clear();
            }
            self.selection.extend(view[lo..=hi].iter().copied());
        } else if modifiers.command {
            if !self.selection.remove(&idx) {
                self.selection.insert(idx);
            }
            self.anchor = Some(pos);
        } else {
            self.selection.clear();
            self.selection.insert(idx);
            self.anchor = Some(pos);
        }
        self.focus(idx);
    }

    /// Up/Down arrows move the focused row when no text field has focus.
    fn keyboard_nav(&mut self, ctx: &egui::Context) {
        if ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        let (down, up) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::ArrowUp),
            )
        });
        if !down && !up {
            return;
        }
        let view = self.list.view(&self.entries).to_vec();
        if view.is_empty() {
            return;
        }
        let current = self.focused.and_then(|f| view.iter().position(|&i| i == f));
        let next = match (current, down) {
            (None, _) => 0,
            (Some(p), true) => (p + 1).min(view.len() - 1),
            (Some(p), false) => p.saturating_sub(1),
        };
        self.scroll_to = Some(next);
        self.click_row(next, egui::Modifiers::NONE);
    }

    fn scene_action(&mut self, action: SceneAction) {
        let Some(catalog) = self.catalog.clone() else {
            return;
        };
        match action {
            SceneAction::None => {}
            SceneAction::LoadFile(index) => {
                if self.worker.is_busy() {
                    self.status = "Busy: cancel the current task first.".into();
                    return;
                }
                self.scene.file_index = Some(index);
                self.scene.graph = None;
                self.scene.selected = None;
                self.worker.scene_graph(catalog, index);
            }
            SceneAction::Select(node) => {
                let Some(graph) = self.scene.graph.clone() else {
                    return;
                };
                let Some(n) = graph.nodes.get(node) else {
                    return;
                };
                self.scene.selected = Some(node);
                let entry = self
                    .entry_index
                    .get(&(graph.file_index, n.game_object))
                    .and_then(|&i| self.entries.get(i).cloned())
                    .unwrap_or_else(|| ObjectEntry {
                        path_id: n.game_object,
                        class_id: 1,
                        class_name: "GameObject".into(),
                        name: Some(n.name.clone()),
                        source: catalog
                            .files
                            .get(graph.file_index)
                            .map(|f| f.label().to_owned())
                            .unwrap_or_default(),
                        byte_size: 0,
                        file_index: graph.file_index,
                    });
                self.focused = None;
                self.worker.scene_preview(catalog, graph, node, entry);
                self.preview.loading = true;
            }
            SceneAction::ExportSubtree(_) | SceneAction::ExportAll => {
                let Some(graph) = self.scene.graph.clone() else {
                    return;
                };
                let (roots, default_name) = match action {
                    SceneAction::ExportSubtree(n) => (
                        vec![n],
                        graph
                            .nodes
                            .get(n)
                            .map(|n| n.name.clone())
                            .unwrap_or_default(),
                    ),
                    _ => (
                        Vec::new(),
                        catalog
                            .files
                            .get(graph.file_index)
                            .map(|f| f.file_name().to_owned())
                            .unwrap_or_default(),
                    ),
                };
                let name = if default_name.is_empty() {
                    "scene".to_owned()
                } else {
                    default_name
                };
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("glTF binary", &["glb"])
                    .set_file_name(format!("{name}.glb"))
                    .save_file()
                {
                    self.worker.export_scene(
                        catalog,
                        graph,
                        roots,
                        path,
                        self.scene.embed_textures,
                    );
                }
            }
        }
    }

    fn problems_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_problems;
        egui::Window::new("Problems")
            .open(&mut open)
            .default_size([640.0, 360.0])
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        if self.load_failures.is_empty() && self.export_failures.is_empty() {
                            ui.label("No problems.");
                        }
                        if !self.load_failures.is_empty() {
                            ui.strong("Files that could not be loaded");
                            for f in &self.load_failures {
                                ui.label(format!("{}: {}", f.path.display(), f.message));
                            }
                            ui.separator();
                        }
                        if !self.export_failures.is_empty() {
                            ui.strong("Objects that could not be exported");
                            for f in &self.export_failures {
                                ui.label(format!(
                                    "{} {} '{}' (PathID {}): {}",
                                    container_name(&f.source),
                                    f.class_name,
                                    f.name.as_deref().unwrap_or("-"),
                                    f.path_id,
                                    f.message
                                ));
                            }
                        }
                    });
            });
        self.show_problems = open;
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.viewer.has_renderer() {
            if let Some(rs) = frame.wgpu_render_state() {
                self.viewer.init_renderer(rs);
            }
        }
        self.handle_messages(&ctx);
        if self.worker.is_busy() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        // Drag-and-drop of a folder or file.
        let dropped: Option<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone()));
        if let Some(path) = dropped {
            self.open(path);
        }
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());

        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        if self.mode == Mode::Assets {
            egui::Panel::left("types")
                .resizable(true)
                .default_size(210.0)
                .show(ui, |ui| self.class_sidebar(ui));
        }
        egui::Panel::right("preview")
            .resizable(true)
            .default_size(460.0)
            .min_size(280.0)
            .show(ui, |ui| self.preview.ui(ui, &mut self.viewer));
        egui::CentralPanel::default().show(ui, |ui| {
            if self.catalog.is_none() {
                ui.centered_and_justified(|ui| {
                    ui.heading(if self.worker.is_busy() {
                        "Indexing…"
                    } else {
                        "Open a folder (File → Open Folder…) or drop one here."
                    });
                });
                return;
            }
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.mode, Mode::Assets, "Assets");
                ui.selectable_value(&mut self.mode, Mode::Scene, "Scene Hierarchy");
            });
            ui.separator();
            match self.mode {
                Mode::Assets => {
                    self.search_bar(ui);
                    ui.separator();
                    self.table(ui);
                }
                Mode::Scene => {
                    let action = self.scene.ui(ui, self.worker.is_busy());
                    self.scene_action(action);
                }
            }
        });

        if self.mode == Mode::Assets {
            self.keyboard_nav(&ctx);
        }
        self.problems_window(&ctx);

        if hovering {
            let rect = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("drop"),
            ));
            painter.rect_filled(rect, 0.0, egui::Color32::from_black_alpha(160));
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Drop a game folder, .assets or .bundle to open it",
                egui::FontId::proportional(22.0),
                egui::Color32::WHITE,
            );
        }
    }
}

fn cell(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) -> egui::Response {
    ui.add(egui::Label::new(text).selectable(false).truncate())
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

#[cfg(test)]
mod tests {
    use super::human_size;

    #[test]
    fn sizes() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2048), "2.0 KB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MB");
    }
}
