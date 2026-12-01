//! Help → About window: version info, credits and licenses.

use eframe::egui;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Tab {
    #[default]
    Info,
    License,
    Credits,
}

#[derive(Default)]
pub struct About {
    pub open: bool,
    tab: Tab,
}

const MIT: &str = "\
MIT License

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the \"Software\"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.";

/// (crate, purpose, license)
const CREDITS: &[(&str, &str, &str)] = &[
    (
        "rabex",
        "Unity serialized files, bundles, type trees",
        "MIT",
    ),
    (
        "texture2ddecoder",
        "GPU texture formats (BC, ETC, ASTC, PVRTC…)",
        "MIT OR Apache-2.0",
    ),
    ("lewton", "Vorbis packet inspection", "MIT OR Apache-2.0"),
    (
        "fsbex",
        "FMOD Vorbis setup-header table",
        "MIT OR Apache-2.0",
    ),
    ("png", "PNG encoding", "MIT OR Apache-2.0"),
    (
        "rayon / walkdir",
        "Parallel scanning and export",
        "MIT OR Apache-2.0 / Unlicense OR MIT",
    ),
    (
        "egui / eframe / egui_extras",
        "User interface",
        "MIT OR Apache-2.0",
    ),
    ("egui_model_viewer", "3D mesh preview", "MIT OR Apache-2.0"),
    ("rodio", "Audio playback", "MIT OR Apache-2.0"),
    ("rfd", "Native file dialogs", "MIT"),
    (
        "serde / serde_json / regex / clap",
        "Data, search and CLI",
        "MIT OR Apache-2.0",
    ),
];

impl About {
    pub fn window(&mut self, ctx: &egui::Context) {
        let mut open = self.open;
        egui::Window::new("About Unity Asset Explorer")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([520.0, 420.0])
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.heading("Unity Asset Explorer");
                    ui.label(
                        egui::RichText::new(format!(
                            "v{}  ·  {} {}",
                            unity_explorer_core::VERSION,
                            std::env::consts::OS,
                            std::env::consts::ARCH
                        ))
                        .weak(),
                    );
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.tab, Tab::Info, "Info");
                    ui.selectable_value(&mut self.tab, Tab::License, "License");
                    ui.selectable_value(&mut self.tab, Tab::Credits, "Credits");
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| match self.tab {
                        Tab::Info => info(ui),
                        Tab::License => {
                            ui.label("Licensed under either of MIT or Apache-2.0, at your option.");
                            ui.hyperlink_to(
                                "Apache License 2.0",
                                "https://www.apache.org/licenses/LICENSE-2.0",
                            );
                            ui.add_space(6.0);
                            ui.label(egui::RichText::new(MIT).monospace().small());
                        }
                        Tab::Credits => {
                            ui.label("Built on these open-source crates:");
                            ui.add_space(4.0);
                            egui::Grid::new("credits").striped(true).show(ui, |ui| {
                                for (name, purpose, license) in CREDITS {
                                    ui.strong(*name);
                                    ui.label(*purpose);
                                    ui.label(egui::RichText::new(*license).weak());
                                    ui.end_row();
                                }
                            });
                        }
                    });
            });
        self.open = open;
    }
}

fn info(ui: &mut egui::Ui) {
    ui.label(
        "A fast, cross-platform tool for browsing and extracting assets from Unity \
         game builds: textures, sprites, audio, meshes, scenes, text assets, shaders \
         and raw TypeTree data.",
    );
    ui.add_space(6.0);
    egui::Grid::new("about-info").num_columns(2).show(ui, |ui| {
        ui.label("Version");
        ui.label(unity_explorer_core::VERSION);
        ui.end_row();
        ui.label("Unity versions");
        ui.label("5.x – 6000.x");
        ui.end_row();
        ui.label("Containers");
        ui.label("Serialized files, UnityFS bundles, split files, .resS / .resource");
        ui.end_row();
        ui.label("Exports");
        ui.label("PNG, OGG / WAV, GLB, TXT / JSON, .shader");
        ui.end_row();
    });
    ui.add_space(8.0);
    ui.label(
        egui::RichText::new(
            "Not affiliated with, sponsored or endorsed by Unity Technologies. \
             Only extract assets from games you own, and respect their licenses.",
        )
        .small()
        .weak(),
    );
}
