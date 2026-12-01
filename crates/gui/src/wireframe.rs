//! Wireframe overlay for the 3D preview.
//!
//! `egui_model_viewer` has no wireframe mode, so the unique triangle edges
//! are projected with the viewer's own camera matrix and painted on top of
//! the rendered image with egui.

use eframe::egui::{self, Color32, Pos2, Rect, Shape, Stroke};
use egui_model_viewer::MeshData;
use egui_model_viewer::glam::{Mat4, Vec3, Vec4};
use std::collections::HashSet;

/// Edges beyond this are not drawn (keeps the UI responsive on huge scenes).
pub const MAX_EDGES: usize = 300_000;

pub struct Wireframe {
    positions: Vec<Vec3>,
    edges: Vec<[u32; 2]>,
    /// Some edges were dropped because of [`MAX_EDGES`].
    pub truncated: bool,
}

impl Wireframe {
    /// Collect the unique edges of every triangle (runs on a worker thread).
    /// Positions are already normalized the same way the viewer renders them.
    pub fn from_mesh(mesh: &MeshData) -> Self {
        let mut positions = Vec::new();
        let mut seen: HashSet<(u32, u32)> = HashSet::new();
        let mut edges = Vec::new();
        let mut truncated = false;
        'outer: for prim in &mesh.primitives {
            let Ok(base) = u32::try_from(positions.len()) else {
                truncated = true;
                break;
            };
            positions.extend(prim.vertices.iter().map(|v| Vec3::from(v.position)));
            for tri in prim.indices.as_chunks::<3>().0 {
                for (a, b) in [(tri[0], tri[1]), (tri[1], tri[2]), (tri[2], tri[0])] {
                    let (a, b) = (base.saturating_add(a), base.saturating_add(b));
                    let key = (a.min(b), a.max(b));
                    if seen.insert(key) {
                        if edges.len() >= MAX_EDGES {
                            truncated = true;
                            break 'outer;
                        }
                        edges.push([key.0, key.1]);
                    }
                }
            }
        }
        Self {
            positions,
            edges,
            truncated,
        }
    }

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    /// Paint the wireframe into `rect` as seen through `mvp`.
    pub fn paint(&self, painter: &egui::Painter, rect: Rect, mvp: Mat4, dark: bool) {
        // Dim the shaded render so the lines stand out.
        painter.rect_filled(
            rect,
            0.0,
            Color32::from_black_alpha(if dark { 170 } else { 110 }),
        );
        let projected: Vec<Option<Pos2>> = self
            .positions
            .iter()
            .map(|p| {
                let clip = mvp * Vec4::new(p.x, p.y, p.z, 1.0);
                if clip.w <= 1e-5 || !clip.is_finite() {
                    return None;
                }
                let ndc = clip / clip.w;
                Some(Pos2::new(
                    rect.left() + (ndc.x * 0.5 + 0.5) * rect.width(),
                    rect.top() + (0.5 - ndc.y * 0.5) * rect.height(),
                ))
            })
            .collect();
        let stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(110, 220, 255, 200));
        let shapes: Vec<Shape> = self
            .edges
            .iter()
            .filter_map(|&[a, b]| {
                let a = (*projected.get(a as usize)?)?;
                let b = (*projected.get(b as usize)?)?;
                // Skip edges entirely outside the viewport.
                let bounds = Rect::from_two_pos(a, b);
                bounds
                    .intersects(rect)
                    .then(|| Shape::line_segment([a, b], stroke))
            })
            .collect();
        painter.extend(shapes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_model_viewer::{ModelBounds, PrimitiveData, Vertex};

    fn vertex(x: f32, y: f32) -> Vertex {
        Vertex {
            position: [x, y, 0.0],
            normal: [0.0, 0.0, 1.0],
            color: [1.0; 4],
            tex_coord: [0.0; 2],
        }
    }

    #[test]
    fn shared_edges_are_deduplicated() {
        // Two triangles sharing one edge: 5 unique edges, not 6.
        let prim = PrimitiveData::new(
            vec![
                vertex(0.0, 0.0),
                vertex(1.0, 0.0),
                vertex(0.0, 1.0),
                vertex(1.0, 1.0),
            ],
            vec![0, 1, 2, 1, 3, 2],
        );
        let mesh = MeshData::new(vec![prim], Vec::new(), ModelBounds::default());
        let w = Wireframe::from_mesh(&mesh);
        assert_eq!(w.edge_count(), 5);
        assert!(!w.truncated);
    }
}
