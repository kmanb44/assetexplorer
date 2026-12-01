//! Preview pane: decoding (on the worker thread) and per-type viewers.

use crate::audio::AudioPlayer;
use crate::wireframe::Wireframe;
use eframe::egui::{self, Color32, ColorImage, Rect, TextureHandle, TextureOptions};
use egui_model_viewer::{load_glb_bytes, ModelViewer};
use serde_json::Value;
use unity_explorer_core::export::{
    audio::{extract_audio, ExtractedAudio},
    dump::{object_json_preview, read_text_asset},
    gltf::write_glb,
    mesh::extract_mesh,
    sprite::decode_sprite,
    texture::{decode_texture, RgbaImage, TextureInfo},
    CLASS_AUDIOCLIP, CLASS_MESH, CLASS_SPRITE, CLASS_TEXTASSET, CLASS_TEXTURE2D,
};
use unity_explorer_core::scene::{
    export_scene_glb, SceneExportOptions, SceneExportStats, SceneGraph,
};
use unity_explorer_core::{Catalog, ObjectEntry};

/// Text larger than this is truncated in the viewer.
const MAX_TEXT_CHARS: usize = 1_000_000;

/// Decoded, type-specific preview content.
pub enum PreviewContent {
    Texture {
        info: TextureInfo,
        image: RgbaImage,
    },
    Mesh {
        glb: Vec<u8>,
        vertices: usize,
        triangles: usize,
        submeshes: usize,
        has_normals: bool,
        has_uvs: bool,
    },
    Audio(ExtractedAudio),
    /// An assembled GameObject subtree.
    Scene {
        glb: Vec<u8>,
        stats: SceneExportStats,
        textured: bool,
    },
    Text {
        text: String,
        total_bytes: usize,
        binary: bool,
    },
    /// No type-specific viewer (the JSON inspector still applies).
    None,
}

/// Everything decoded for one selected object.
pub struct Preview {
    pub entry: ObjectEntry,
    pub content: Result<PreviewContent, String>,
    pub json: Result<Value, String>,
    /// Wireframe edges of the 3D model (meshes and scenes only), prepared on
    /// the worker thread.
    pub model: Option<Wireframe>,
}

/// Build the wireframe overlay from a preview GLB. The GLB is parsed with the
/// viewer's own loader so positions match what it renders.
fn prepare_model(content: &Result<PreviewContent, String>) -> Option<Wireframe> {
    let glb = match content {
        Ok(PreviewContent::Mesh { glb, .. }) | Ok(PreviewContent::Scene { glb, .. }) => glb,
        _ => return None,
    };
    let mesh = load_glb_bytes(glb).ok()?;
    Some(Wireframe::from_mesh(&mesh))
}

/// Runs on a worker thread.
pub fn build_preview(catalog: &Catalog, entry: ObjectEntry) -> Preview {
    let Some(file) = catalog.files.get(entry.file_index) else {
        return Preview {
            entry,
            content: Err("object refers to an unknown file".into()),
            json: Err("object refers to an unknown file".into()),
            model: None,
        };
    };
    let id = entry.path_id;
    let content = match entry.class_id {
        CLASS_TEXTURE2D => decode_texture(file, id)
            .map(|(info, image)| PreviewContent::Texture { info, image })
            .map_err(|e| e.to_string()),
        CLASS_SPRITE => decode_sprite(file, catalog, id)
            .map(|(info, image)| PreviewContent::Texture { info, image })
            .map_err(|e| e.to_string()),
        CLASS_MESH => extract_mesh(file, id)
            .and_then(|g| {
                let glb = write_glb(&g)?;
                Ok(PreviewContent::Mesh {
                    glb,
                    vertices: g.positions.len(),
                    triangles: g.submeshes.iter().map(|s| s.len() / 3).sum(),
                    submeshes: g.submeshes.len(),
                    has_normals: g.normals.is_some(),
                    has_uvs: g.uvs.is_some(),
                })
            })
            .map_err(|e| e.to_string()),
        CLASS_AUDIOCLIP => extract_audio(file, id)
            .map(PreviewContent::Audio)
            .map_err(|e| e.to_string()),
        CLASS_TEXTASSET => read_text_asset(file, id)
            .map(|t| {
                let total_bytes = t.bytes.len();
                match t.as_text() {
                    Some(s) => PreviewContent::Text {
                        text: s.chars().take(MAX_TEXT_CHARS).collect(),
                        total_bytes,
                        binary: false,
                    },
                    None => PreviewContent::Text {
                        text: hex_dump(&t.bytes, 64 * 1024),
                        total_bytes,
                        binary: true,
                    },
                }
            })
            .map_err(|e| e.to_string()),
        _ => Ok(PreviewContent::None),
    };
    let json = object_json_preview(file, id).map_err(|e| e.to_string());
    let model = prepare_model(&content);
    Preview {
        entry,
        content,
        json,
        model,
    }
}

/// Subtrees up to this many nodes get textures in the 3D preview; larger
/// ones are previewed as geometry with material colors (much faster).
const PREVIEW_TEXTURED_NODES: usize = 64;

/// Runs on a worker thread: assemble the subtree under `node` as a preview.
pub fn build_scene_preview(
    catalog: &Catalog,
    graph: &SceneGraph,
    node: usize,
    entry: ObjectEntry,
) -> Preview {
    let textured = graph.subtree(node).len() <= PREVIEW_TEXTURED_NODES;
    let options = SceneExportOptions {
        embed_textures: textured,
    };
    let content = export_scene_glb(catalog, graph, &[node], &options)
        .map(|(glb, stats)| PreviewContent::Scene {
            glb,
            stats,
            textured,
        })
        .map_err(|e| e.to_string());
    let json = catalog
        .files
        .get(entry.file_index)
        .ok_or_else(|| "unknown file".to_owned())
        .and_then(|f| object_json_preview(f, entry.path_id).map_err(|e| e.to_string()));
    let model = prepare_model(&content);
    Preview {
        entry,
        content,
        json,
        model,
    }
}

fn hex_dump(bytes: &[u8], limit: usize) -> String {
    let mut out = String::new();
    for (row, chunk) in bytes[..bytes.len().min(limit)].chunks(16).enumerate() {
        out.push_str(&format!("{:08x}  ", row * 16));
        for b in chunk {
            out.push_str(&format!("{b:02x} "));
        }
        out.push_str(&"   ".repeat(16 - chunk.len()));
        out.push(' ');
        out.extend(chunk.iter().map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '.'
            }
        }));
        out.push('\n');
    }
    if bytes.len() > limit {
        out.push_str(&format!("... {} more bytes\n", bytes.len() - limit));
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PreviewTab {
    Preview,
    Properties,
}

/// GPU-side state for a texture preview.
pub struct TextureView {
    handle: TextureHandle,
    checker: TextureHandle,
    /// R, G, B, A visibility.
    channels: [bool; 4],
    scene_rect: Rect,
    /// Size the texture is displayed at (original image size).
    size: egui::Vec2,
    /// Downscale factor applied to fit the GPU's max texture size.
    downscale: usize,
}

impl TextureView {
    fn new(ctx: &egui::Context, image: &RgbaImage) -> Self {
        let max_side = ctx.input(|i| i.max_texture_side).max(256);
        let channels = [true; 4];
        let (color, downscale) = to_color_image(image, channels, max_side);
        let handle = ctx.load_texture("preview-texture", color, TextureOptions::NEAREST);
        let checker_img = ColorImage::new(
            [2, 2],
            vec![
                Color32::from_gray(200),
                Color32::from_gray(140),
                Color32::from_gray(140),
                Color32::from_gray(200),
            ],
        );
        let checker = ctx.load_texture(
            "preview-checker",
            checker_img,
            TextureOptions::NEAREST_REPEAT,
        );
        let size = egui::vec2(image.width as f32, image.height as f32);
        Self {
            handle,
            checker,
            channels,
            scene_rect: Rect::from_min_size(egui::Pos2::ZERO, size),
            size,
            downscale,
        }
    }

    fn update_channels(&mut self, ctx: &egui::Context, image: &RgbaImage) {
        let max_side = ctx.input(|i| i.max_texture_side).max(256);
        let (color, _) = to_color_image(image, self.channels, max_side);
        self.handle.set(color, TextureOptions::NEAREST);
    }
}

/// Build the displayed image: channel isolation and downscaling to fit.
fn to_color_image(image: &RgbaImage, channels: [bool; 4], max_side: usize) -> (ColorImage, usize) {
    let (w, h) = (image.width as usize, image.height as usize);
    let downscale = w.max(h).div_ceil(max_side).max(1);
    let (dw, dh) = (w.div_ceil(downscale), h.div_ceil(downscale));
    let only = {
        let on: Vec<usize> = (0..4).filter(|&c| channels[c]).collect();
        if on.len() == 1 {
            Some(on[0])
        } else {
            None
        }
    };
    let mut pixels = Vec::with_capacity(dw * dh);
    for y in 0..dh {
        for x in 0..dw {
            let (sx, sy) = ((x * downscale).min(w - 1), (y * downscale).min(h - 1));
            let i = (sy * w + sx) * 4;
            let px = image.pixels.get(i..i + 4).unwrap_or(&[0, 0, 0, 0]);
            let c = match only {
                // A single channel is shown as opaque grayscale.
                Some(ch) => Color32::from_gray(px[ch]),
                None => Color32::from_rgba_unmultiplied(
                    if channels[0] { px[0] } else { 0 },
                    if channels[1] { px[1] } else { 0 },
                    if channels[2] { px[2] } else { 0 },
                    if channels[3] { px[3] } else { 255 },
                ),
            };
            pixels.push(c);
        }
    }
    (ColorImage::new([dw, dh], pixels), downscale)
}

/// UI-side state of the preview pane.
pub struct PreviewPane {
    pub preview: Option<Preview>,
    pub loading: bool,
    tab: PreviewTab,
    texture: Option<TextureView>,
    audio: AudioPlayer,
    pub mesh_loaded: bool,
    /// Wireframe overlay on the 3D preview (toggled by right-click).
    wireframe: bool,
}

impl Default for PreviewPane {
    fn default() -> Self {
        Self {
            preview: None,
            loading: false,
            tab: PreviewTab::Preview,
            texture: None,
            audio: AudioPlayer::default(),
            mesh_loaded: false,
            wireframe: false,
        }
    }
}

/// Show the 3D viewer, toggle the wireframe on right-click, and draw it.
fn model_view(
    ui: &mut egui::Ui,
    viewer: &mut ModelViewer,
    wire: Option<&Wireframe>,
    wireframe: &mut bool,
) {
    ui.horizontal_wrapped(|ui| {
        if let Some(w) = wire {
            ui.toggle_value(wireframe, "Wireframe")
                .on_hover_text(format!("{} edges · or right-click the view", w.edge_count()));
        }
        ui.add(
            egui::Label::new(
                "Left-drag: orbit · Right/middle-drag: pan · Scroll: zoom · Double-click: reset · Right-click: wireframe",
            )
            .wrap(),
        );
    });
    if let (true, Some(w)) = (*wireframe, wire) {
        if w.truncated {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    "Wireframe shows the first {} edges only.",
                    crate::wireframe::MAX_EDGES
                ),
            );
        }
    }
    let response = viewer.show(ui).response;
    if response.secondary_clicked() {
        *wireframe = !*wireframe;
    }
    if let (true, Some(w)) = (*wireframe, wire) {
        let mvp = viewer.camera().view_projection_matrix();
        let painter = ui.painter_at(response.rect);
        w.paint(&painter, response.rect, mvp, ui.visuals().dark_mode);
    }
}

impl PreviewPane {
    /// Install a freshly decoded preview.
    pub fn set(&mut self, ctx: &egui::Context, preview: Preview, viewer: &mut ModelViewer) {
        self.audio.stop();
        self.texture = None;
        self.mesh_loaded = false;
        viewer.clear();
        match &preview.content {
            Ok(PreviewContent::Texture { image, .. }) => {
                self.texture = Some(TextureView::new(ctx, image));
            }
            Ok(PreviewContent::Mesh { glb, .. }) | Ok(PreviewContent::Scene { glb, .. }) => {
                viewer.load_bytes(glb.clone());
                self.mesh_loaded = true;
            }
            Ok(PreviewContent::Audio(audio)) => {
                self.audio.load(audio.bytes.clone(), audio.length_secs);
            }
            _ => {}
        }
        if matches!(preview.content, Ok(PreviewContent::None) | Err(_)) {
            self.tab = PreviewTab::Properties;
        } else if self.tab == PreviewTab::Properties && self.preview.is_none() {
            self.tab = PreviewTab::Preview;
        }
        self.preview = Some(preview);
        self.loading = false;
    }

    pub fn clear(&mut self, viewer: &mut ModelViewer) {
        self.audio.stop();
        self.preview = None;
        self.texture = None;
        self.mesh_loaded = false;
        self.loading = false;
        viewer.clear();
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, viewer: &mut ModelViewer) {
        let Some(preview) = &self.preview else {
            ui.centered_and_justified(|ui| {
                ui.label(if self.loading {
                    "Loading preview..."
                } else {
                    "Select an object to preview it."
                });
            });
            return;
        };

        let e = &preview.entry;
        ui.horizontal(|ui| {
            ui.heading(e.name.as_deref().unwrap_or("(unnamed)"));
            if self.loading {
                ui.spinner();
            }
        });
        ui.label(format!(
            "{} ({}) · PathID {} · {} bytes · {}",
            e.class_name,
            e.class_id,
            e.path_id,
            e.byte_size,
            crate::list::container_name(&e.source)
        ));
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, PreviewTab::Preview, "Preview");
            ui.selectable_value(
                &mut self.tab,
                PreviewTab::Properties,
                "Properties (TypeTree)",
            );
        });
        ui.separator();

        match self.tab {
            PreviewTab::Properties => match &preview.json {
                Ok(v) => {
                    egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                        json_tree(ui, "root", None, v, 0);
                    });
                }
                Err(err) => {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        format!("Cannot read properties: {err}"),
                    );
                }
            },
            PreviewTab::Preview => match &preview.content {
                Err(err) => {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        format!("Cannot preview: {err}"),
                    );
                }
                Ok(PreviewContent::None) => {
                    ui.label("No dedicated viewer for this type; see Properties.");
                }
                Ok(PreviewContent::Texture { info, image }) => {
                    if let Some(view) = &mut self.texture {
                        texture_ui(ui, view, info, image);
                    }
                }
                Ok(PreviewContent::Mesh {
                    vertices,
                    triangles,
                    submeshes,
                    has_normals,
                    has_uvs,
                    ..
                }) => {
                    ui.label(format!(
                        "{vertices} vertices · {triangles} triangles · {submeshes} sub-mesh(es) · normals: {} · UVs: {}",
                        yes_no(*has_normals),
                        yes_no(*has_uvs)
                    ));
                    if !viewer.has_renderer() {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            "3D preview needs the wgpu renderer.",
                        );
                    }
                    if let Some(err) = viewer.last_error() {
                        ui.colored_label(ui.visuals().error_fg_color, err.to_string());
                    }
                    model_view(ui, viewer, preview.model.as_ref(), &mut self.wireframe);
                }
                Ok(PreviewContent::Scene {
                    stats, textured, ..
                }) => {
                    ui.label(format!(
                        "{} node(s) · {} mesh(es) · {} material(s) · {} texture(s){}",
                        stats.nodes,
                        stats.meshes,
                        stats.materials,
                        stats.textures,
                        if *textured {
                            ""
                        } else {
                            " · textures skipped in preview (large subtree)"
                        }
                    ));
                    if !stats.warnings.is_empty() {
                        ui.collapsing(format!("{} warning(s)", stats.warnings.len()), |ui| {
                            for w in &stats.warnings {
                                ui.label(w);
                            }
                        });
                    }
                    if let Some(err) = viewer.last_error() {
                        ui.colored_label(ui.visuals().error_fg_color, err.to_string());
                    }
                    model_view(ui, viewer, preview.model.as_ref(), &mut self.wireframe);
                }
                Ok(PreviewContent::Audio(audio)) => {
                    ui.label(format!(
                        "{} · {} Hz · {} channel(s){}",
                        audio.container.extension().to_uppercase(),
                        audio.sample_rate,
                        audio.channels,
                        audio
                            .length_secs
                            .map(|l| format!(" · {l:.2} s"))
                            .unwrap_or_default()
                    ));
                    ui.add_space(6.0);
                    self.audio.ui(ui);
                }
                Ok(PreviewContent::Text {
                    text,
                    total_bytes,
                    binary,
                }) => {
                    ui.label(if *binary {
                        format!("Binary payload, {total_bytes} bytes (hex view)")
                    } else {
                        format!("{total_bytes} bytes of text")
                    });
                    egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                        let mut s = text.as_str();
                        ui.add(
                            egui::TextEdit::multiline(&mut s)
                                .code_editor()
                                .desired_width(f32::INFINITY),
                        );
                    });
                }
            },
        }
    }
}

fn yes_no(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}

fn texture_ui(ui: &mut egui::Ui, view: &mut TextureView, info: &TextureInfo, image: &RgbaImage) {
    ui.horizontal(|ui| {
        ui.label(format!(
            "{}×{} · {} ({})",
            info.width, info.height, info.format_name, info.format
        ));
        if view.downscale > 1 {
            ui.label(format!("(shown at 1/{} resolution)", view.downscale));
        }
        ui.separator();
        let mut changed = false;
        for (i, label) in ["R", "G", "B", "A"].iter().enumerate() {
            changed |= ui.toggle_value(&mut view.channels[i], *label).changed();
        }
        if changed {
            if !view.channels.iter().any(|&c| c) {
                view.channels = [true; 4];
            }
            view.update_channels(ui.ctx(), image);
        }
        ui.separator();
        if ui.button("Fit").clicked() {
            view.scene_rect = Rect::from_min_size(egui::Pos2::ZERO, view.size);
        }
    });
    ui.label("Scroll to zoom, drag to pan.");

    let size = view.size;
    let (handle, checker) = (view.handle.id(), view.checker.id());
    egui::Frame::canvas(ui.style()).show(ui, |ui| {
        egui::Scene::new()
            .zoom_range(0.01..=64.0)
            .show(ui, &mut view.scene_rect, |ui| {
                let rect = Rect::from_min_size(egui::Pos2::ZERO, size);
                let tiles = egui::pos2(size.x / 16.0, size.y / 16.0);
                ui.painter().image(
                    checker,
                    rect,
                    Rect::from_min_max(egui::Pos2::ZERO, tiles),
                    Color32::WHITE,
                );
                ui.painter().image(
                    handle,
                    rect,
                    Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
                ui.allocate_rect(rect, egui::Sense::hover());
            });
    });
}

/// Arrays longer than this are shown in collapsible chunks.
const JSON_CHUNK: usize = 100;

/// Collapsible JSON tree. Children are only laid out when expanded, so large
/// documents stay cheap.
fn json_tree(ui: &mut egui::Ui, id: &str, key: Option<&str>, value: &Value, depth: usize) {
    let label = |summary: String| match key {
        Some(k) => format!("{k}: {summary}"),
        None => summary,
    };
    match value {
        Value::Object(map) => {
            let header = label(format!("{{{} field(s)}}", map.len()));
            if depth == 0 {
                for (k, v) in map {
                    json_tree(ui, &format!("{id}/{k}"), Some(k), v, depth + 1);
                }
            } else {
                egui::CollapsingHeader::new(header)
                    .id_salt(id)
                    .default_open(depth < 1)
                    .show(ui, |ui| {
                        for (k, v) in map {
                            json_tree(ui, &format!("{id}/{k}"), Some(k), v, depth + 1);
                        }
                    });
            }
        }
        Value::Array(items) => {
            egui::CollapsingHeader::new(label(format!("[{} item(s)]", items.len())))
                .id_salt(id)
                .default_open(false)
                .show(ui, |ui| {
                    if items.len() <= JSON_CHUNK {
                        for (i, v) in items.iter().enumerate() {
                            json_tree(ui, &format!("{id}/{i}"), Some(&i.to_string()), v, depth + 1);
                        }
                    } else {
                        for (c, chunk) in items.chunks(JSON_CHUNK).enumerate() {
                            let start = c * JSON_CHUNK;
                            egui::CollapsingHeader::new(format!(
                                "[{}..{}]",
                                start,
                                start + chunk.len()
                            ))
                            .id_salt(format!("{id}#{c}"))
                            .show(ui, |ui| {
                                for (i, v) in chunk.iter().enumerate() {
                                    let idx = start + i;
                                    json_tree(
                                        ui,
                                        &format!("{id}/{idx}"),
                                        Some(&idx.to_string()),
                                        v,
                                        depth + 1,
                                    );
                                }
                            });
                        }
                    }
                });
        }
        scalar => {
            let text = match scalar {
                Value::String(s) => format!("{s:?}"),
                other => other.to_string(),
            };
            ui.label(egui::RichText::new(label(text)).monospace());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_isolation_and_downscale() {
        let image = RgbaImage {
            width: 2,
            height: 2,
            pixels: vec![10, 20, 30, 40, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        };
        let (img, ds) = to_color_image(&image, [false, true, false, false], 4096);
        assert_eq!(ds, 1);
        assert_eq!(img.pixels[0], Color32::from_gray(20));
        let (small, ds) = to_color_image(&image, [true; 4], 1);
        assert_eq!(ds, 2);
        assert_eq!(small.size, [1, 1]);
    }

    #[test]
    fn hex_dump_format() {
        let d = hex_dump(b"AB\x00", 1024);
        assert!(d.starts_with("00000000  41 42 00"));
        assert!(d.trim_end().ends_with("AB."));
    }
}
