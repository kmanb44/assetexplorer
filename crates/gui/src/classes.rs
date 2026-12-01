//! "Asset Classes" tab: every class used in the loaded files, grouped by
//! Unity version, with its type-tree field layout. Useful for modding and
//! for writing tools that read these objects.

use eframe::egui;
use std::collections::BTreeMap;
use std::sync::Arc;
use unity_explorer_core::structure::ClassStructure;

#[derive(Default)]
pub struct ClassesState {
    pub data: Option<Arc<Vec<ClassStructure>>>,
    pub loading: bool,
    pub selected: Option<usize>,
    search: String,
}

impl ClassesState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// The class list (central panel).
    pub fn list_ui(&mut self, ui: &mut egui::Ui) {
        let Some(data) = self.data.clone() else {
            ui.centered_and_justified(|ui| {
                if self.loading {
                    ui.spinner();
                } else {
                    ui.label("Class structures are read when this tab opens.");
                }
            });
            return;
        };
        ui.add(
            egui::TextEdit::singleline(&mut self.search)
                .hint_text("Filter by name or ID")
                .desired_width(260.0),
        );
        ui.separator();
        let needle = self.search.to_lowercase();
        let mut by_version: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (i, c) in data.iter().enumerate() {
            if needle.is_empty()
                || c.class_name.to_lowercase().contains(&needle)
                || c.class_id.to_string() == needle
            {
                by_version.entry(&c.unity_version).or_default().push(i);
            }
        }
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                for (version, items) in by_version {
                    egui::CollapsingHeader::new(format!(
                        "Unity {version}  ({} classes)",
                        items.len()
                    ))
                    .default_open(true)
                    .show(ui, |ui| {
                        egui::Grid::new(("classes", version))
                            .striped(true)
                            .num_columns(3)
                            .show(ui, |ui| {
                                for i in items {
                                    let Some(c) = data.get(i) else { continue };
                                    ui.label(
                                        egui::RichText::new(c.class_id.to_string()).monospace(),
                                    );
                                    if ui
                                        .selectable_label(self.selected == Some(i), &c.class_name)
                                        .clicked()
                                    {
                                        self.selected = Some(i);
                                    }
                                    ui.label(
                                        egui::RichText::new(format!("{} objects", c.object_count))
                                            .weak(),
                                    );
                                    ui.end_row();
                                }
                            });
                    });
                }
            });
    }

    /// The selected class's layout (right panel).
    pub fn tree_ui(&self, ui: &mut egui::Ui) {
        let selected = self
            .selected
            .and_then(|i| self.data.as_ref().and_then(|d| d.get(i)));
        let Some(c) = selected else {
            ui.centered_and_justified(|ui| {
                ui.label("Select a class to see its field layout.");
            });
            return;
        };
        ui.horizontal(|ui| {
            ui.heading(format!("{} ({})", c.class_name, c.class_id));
            if ui.small_button("Copy").clicked() {
                ui.ctx().copy_text(c.tree.clone());
            }
        });
        ui.label(
            egui::RichText::new(format!(
                "Unity {} · each line: type  name  byte size (-1 = variable)",
                c.unity_version
            ))
            .weak(),
        );
        ui.separator();
        egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
            ui.add(egui::Label::new(egui::RichText::new(&c.tree).monospace()).extend());
        });
    }
}
