//! `unity-explorer-gui`: desktop frontend over `unity-explorer-core`.
//!
//! Usage: `unity-explorer-gui [PATH]` (optionally opens PATH at start).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod about;
mod app;
mod audio;
mod classes;
mod list;
mod log;
mod preview;
mod scene_ui;
mod wireframe;
mod worker;

use eframe::egui;

fn main() -> eframe::Result {
    let open = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1400.0, 860.0])
            .with_min_inner_size([800.0, 500.0])
            .with_drag_and_drop(true)
            .with_title(format!(
                "Unity Asset Explorer {}",
                unity_explorer_core::VERSION
            )),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        "Unity Asset Explorer",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, open)))),
    )
}
