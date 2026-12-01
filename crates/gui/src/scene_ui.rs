//! Scene Hierarchy tab: pick a file, browse its GameObject tree, preview and
//! export subtrees as GLB.

use eframe::egui::{self, collapsing_header::CollapsingState};
use std::collections::HashSet;
use std::sync::Arc;
use unity_explorer_core::scene::SceneGraph;

/// Deepest tree level rendered (guards against malformed cycles).
const MAX_UI_DEPTH: usize = 256;

#[derive(Default)]
pub struct SceneState {
    /// Files with GameObjects: (file index, display name, count).
    pub files: Vec<(usize, String, usize)>,
    pub file_index: Option<usize>,
    pub graph: Option<Arc<SceneGraph>>,
    pub selected: Option<usize>,
    pub embed_textures: bool,
}

/// What the user asked for this frame.
pub enum SceneAction {
    None,
    LoadFile(usize),
    Select(usize),
    ExportSubtree(usize),
    ExportAll,
}

impl SceneState {
    pub fn reset(&mut self, files: Vec<(usize, String, usize)>) {
        *self = SceneState {
            files,
            embed_textures: true,
            ..Default::default()
        };
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, busy: bool) -> SceneAction {
        let mut action = SceneAction::None;
        if self.files.is_empty() {
            ui.label("No file in this build contains GameObjects.");
            return action;
        }
        ui.horizontal(|ui| {
            ui.label("File:");
            let current = self
                .file_index
                .and_then(|i| self.files.iter().find(|(f, _, _)| *f == i))
                .map(|(_, n, c)| format!("{n} ({c} GameObjects)"))
                .unwrap_or_else(|| "Choose a scene or assets file…".into());
            egui::ComboBox::from_id_salt("scene-file")
                .selected_text(current)
                .width(320.0)
                .show_ui(ui, |ui| {
                    for (index, name, count) in &self.files {
                        let selected = self.file_index == Some(*index);
                        if ui
                            .selectable_label(selected, format!("{name} ({count} GameObjects)"))
                            .clicked()
                            && !selected
                        {
                            action = SceneAction::LoadFile(*index);
                        }
                    }
                });
        });
        let Some(graph) = self.graph.clone() else {
            if self.file_index.is_some() {
                ui.label("Reading hierarchy…");
            }
            return action;
        };
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.embed_textures, "Embed textures in exports");
            if ui
                .add_enabled(
                    !busy && self.selected.is_some(),
                    egui::Button::new("Export Selected Subtree…"),
                )
                .clicked()
            {
                if let Some(s) = self.selected {
                    action = SceneAction::ExportSubtree(s);
                }
            }
            if ui
                .add_enabled(!busy, egui::Button::new("Export Whole File…"))
                .clicked()
            {
                action = SceneAction::ExportAll;
            }
            ui.label(format!(
                "{} node(s), {} root(s)",
                graph.nodes.len(),
                graph.roots.len()
            ));
        });
        ui.separator();
        egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
            let mut seen = HashSet::new();
            for &root in &graph.roots {
                self.node_ui(ui, &graph, root, 0, &mut seen, &mut action);
            }
        });
        action
    }

    fn node_ui(
        &self,
        ui: &mut egui::Ui,
        graph: &SceneGraph,
        index: usize,
        depth: usize,
        seen: &mut HashSet<usize>,
        action: &mut SceneAction,
    ) {
        if depth > MAX_UI_DEPTH || !seen.insert(index) {
            return;
        }
        let Some(node) = graph.nodes.get(index) else {
            return;
        };
        let mut label = if node.name.is_empty() {
            "<unnamed>".to_owned()
        } else {
            node.name.clone()
        };
        if node.mesh.is_some() {
            label.push_str(if node.skinned {
                "  [skinned mesh]"
            } else {
                "  [mesh]"
            });
        }
        let mut text = egui::RichText::new(label);
        if !node.active {
            text = text.weak();
        }
        let selected = self.selected == Some(index);
        if node.children.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(ui.spacing().indent);
                if ui.selectable_label(selected, text).clicked() {
                    *action = SceneAction::Select(index);
                }
            });
            return;
        }
        let id = ui.make_persistent_id(("scene-node", graph.file_index, node.transform));
        CollapsingState::load_with_default_open(ui.ctx(), id, depth == 0 && graph.roots.len() <= 8)
            .show_header(ui, |ui| {
                if ui.selectable_label(selected, text).clicked() {
                    *action = SceneAction::Select(index);
                }
            })
            .body(|ui| {
                for &c in &node.children {
                    self.node_ui(ui, graph, c, depth + 1, seen, action);
                }
            });
    }
}
