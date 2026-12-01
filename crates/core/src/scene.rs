//! Scene / prefab hierarchy: `GameObject` → `Transform` → `MeshFilter` /
//! `MeshRenderer` / `SkinnedMeshRenderer` → `Material` → `Texture2D`, and
//! assembled multi-mesh GLB export.

use crate::asset_file::AssetFile;
use crate::error::{Error, Result};
use crate::export::gltf::{GltfBuilder, Trs};
use crate::export::mesh::extract_mesh;
use crate::export::sprite::PPtrData;
use crate::export::texture::{decode_texture, encode_png};
use crate::inspect::Catalog;
use crate::progress::Progress;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet};

const CLASS_GAMEOBJECT: i32 = 1;
const CLASS_TRANSFORM: i32 = 4;
const CLASS_MESHRENDERER: i32 = 23;
const CLASS_MESHFILTER: i32 = 33;
const CLASS_SKINNEDMESHRENDERER: i32 = 137;
const CLASS_RECTTRANSFORM: i32 = 224;

/// Deepest hierarchy we walk (guards against reference cycles).
const MAX_DEPTH: usize = 512;

/// An object in a [`Catalog`]: file index + PathID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct ObjectRef {
    pub file_index: usize,
    pub path_id: i64,
}

/// One GameObject with its Transform and rendering components.
#[derive(Debug, Clone, Serialize)]
pub struct SceneNode {
    pub game_object: i64,
    pub transform: i64,
    pub name: String,
    pub active: bool,
    /// Unity-space local transform.
    pub translation: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub mesh: Option<ObjectRef>,
    pub materials: Vec<ObjectRef>,
    /// The mesh comes from a SkinnedMeshRenderer (exported in bind pose).
    pub skinned: bool,
}

/// The GameObject hierarchy of one serialized file (a scene or the prefabs
/// stored in an `.assets` file).
#[derive(Debug, Clone, Serialize)]
pub struct SceneGraph {
    pub file_index: usize,
    pub nodes: Vec<SceneNode>,
    pub roots: Vec<usize>,
}

impl SceneGraph {
    /// Node whose GameObject has `path_id`.
    pub fn node_by_game_object(&self, path_id: i64) -> Option<usize> {
        self.nodes.iter().position(|n| n.game_object == path_id)
    }

    /// Nodes in depth-first order under `root` (inclusive), cycle-safe.
    pub fn subtree(&self, root: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![(root, 0usize)];
        while let Some((n, depth)) = stack.pop() {
            if depth > MAX_DEPTH || !seen.insert(n) {
                continue;
            }
            let Some(node) = self.nodes.get(n) else {
                continue;
            };
            out.push(n);
            for &c in node.children.iter().rev() {
                stack.push((c, depth + 1));
            }
        }
        out
    }
}

#[derive(Deserialize, Clone, Copy, Default)]
struct Vec3 {
    x: f32,
    y: f32,
    z: f32,
}

#[derive(Deserialize, Clone, Copy)]
struct Quat {
    x: f32,
    y: f32,
    z: f32,
    w: f32,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct TransformData {
    m_GameObject: PPtrData,
    m_LocalRotation: Quat,
    m_LocalPosition: Vec3,
    m_LocalScale: Vec3,
    m_Children: Vec<PPtrData>,
}

#[derive(Deserialize)]
struct ComponentPair {
    component: PPtrData,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct GameObjectData {
    m_Component: Vec<ComponentPair>,
    m_Name: String,
    m_IsActive: Option<bool>,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct MeshFilterData {
    m_Mesh: PPtrData,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct RendererData {
    m_Materials: Vec<PPtrData>,
    m_Mesh: Option<PPtrData>,
}

/// Build the hierarchy of file `file_index`.
pub fn scene_graph(catalog: &Catalog, file_index: usize) -> Result<SceneGraph> {
    scene_graph_with(catalog, file_index, &Progress::new())
}

/// [`scene_graph`] with progress (one unit per Transform) and cancellation.
pub fn scene_graph_with(
    catalog: &Catalog,
    file_index: usize,
    progress: &Progress,
) -> Result<SceneGraph> {
    let file = catalog
        .files
        .get(file_index)
        .ok_or_else(|| Error::malformed("unknown file index"))?;
    let mut reader = file.open_reader()?;

    let transforms: Vec<_> = file
        .objects()
        .filter(|i| matches!(i.m_ClassID.0, CLASS_TRANSFORM | CLASS_RECTTRANSFORM))
        .collect();
    progress.start_stage("Reading hierarchy", transforms.len() as u64);

    let mut nodes = Vec::new();
    let mut by_transform: HashMap<i64, usize> = HashMap::new();
    let mut raw_children: Vec<Vec<PPtrData>> = Vec::new();
    for info in transforms {
        if progress.is_cancelled() {
            return Err(Error::Cancelled);
        }
        progress.advance();
        let Ok(t) = file.read_object::<TransformData>(info, &mut reader) else {
            continue;
        };
        let mut node = SceneNode {
            game_object: 0,
            transform: info.m_PathID,
            name: String::new(),
            active: true,
            translation: [
                t.m_LocalPosition.x,
                t.m_LocalPosition.y,
                t.m_LocalPosition.z,
            ],
            rotation: [
                t.m_LocalRotation.x,
                t.m_LocalRotation.y,
                t.m_LocalRotation.z,
                t.m_LocalRotation.w,
            ],
            scale: [t.m_LocalScale.x, t.m_LocalScale.y, t.m_LocalScale.z],
            parent: None,
            children: Vec::new(),
            mesh: None,
            materials: Vec::new(),
            skinned: false,
        };
        if t.m_GameObject.file_id.0 == 0 && !t.m_GameObject.is_null() {
            node.game_object = t.m_GameObject.path_id.0;
            fill_game_object(catalog, file_index, file, &mut reader, &mut node);
        }
        by_transform.insert(info.m_PathID, nodes.len());
        nodes.push(node);
        raw_children.push(t.m_Children);
    }

    // Link children (same-file references only; Transforms always are).
    for (index, children) in raw_children.iter().enumerate() {
        for c in children {
            if c.file_id.0 != 0 {
                continue;
            }
            let Some(&child) = by_transform.get(&c.path_id.0) else {
                continue;
            };
            if child == index || nodes.get(child).is_some_and(|n| n.parent.is_some()) {
                continue;
            }
            if let Some(n) = nodes.get_mut(child) {
                n.parent = Some(index);
            }
            if let Some(n) = nodes.get_mut(index) {
                n.children.push(child);
            }
        }
    }
    let roots = (0..nodes.len())
        .filter(|&i| nodes[i].parent.is_none())
        .collect();
    Ok(SceneGraph {
        file_index,
        nodes,
        roots,
    })
}

fn fill_game_object(
    catalog: &Catalog,
    file_index: usize,
    file: &AssetFile,
    reader: &mut crate::asset_file::SourceReader<'_>,
    node: &mut SceneNode,
) {
    let Ok(info) = file.object_info(node.game_object) else {
        return;
    };
    let Ok(go) = file.read_object::<GameObjectData>(info, reader) else {
        return;
    };
    node.name = go.m_Name;
    node.active = go.m_IsActive.unwrap_or(true);
    for pair in go.m_Component {
        let c = pair.component;
        if c.file_id.0 != 0 || c.is_null() {
            continue;
        }
        let Ok(ci) = file.object_info(c.path_id.0) else {
            continue;
        };
        let resolve = |p: &PPtrData| -> Option<ObjectRef> {
            let fid = i32::try_from(p.file_id.0).ok()?;
            let (fi, pid) = catalog.resolve(file_index, fid, p.path_id.0)?;
            Some(ObjectRef {
                file_index: fi,
                path_id: pid,
            })
        };
        match ci.m_ClassID.0 {
            CLASS_MESHFILTER => {
                if let Ok(mf) = file.read_object::<MeshFilterData>(ci, reader) {
                    node.mesh = node.mesh.or_else(|| resolve(&mf.m_Mesh));
                }
            }
            CLASS_MESHRENDERER | CLASS_SKINNEDMESHRENDERER => {
                if let Ok(r) = file.read_object::<RendererData>(ci, reader) {
                    node.materials = r.m_Materials.iter().filter_map(&resolve).collect();
                    if let Some(m) = r.m_Mesh.as_ref().and_then(&resolve) {
                        node.mesh = Some(m);
                        node.skinned = true;
                    }
                }
            }
            _ => {}
        }
    }
}

/// Material property name: a plain string (2018+) or `FastPropertyName`.
struct PropName(String);

impl<'de> Deserialize<'de> for PropName {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = PropName;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a property name")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<PropName, E> {
                Ok(PropName(v.to_owned()))
            }
            fn visit_string<E: serde::de::Error>(
                self,
                v: String,
            ) -> std::result::Result<PropName, E> {
                Ok(PropName(v))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut m: A,
            ) -> std::result::Result<PropName, A::Error> {
                let mut name = String::new();
                while let Some(k) = m.next_key::<String>()? {
                    if k == "name" {
                        name = m.next_value()?;
                    } else {
                        m.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(PropName(name))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct TexEnv {
    m_Texture: PPtrData,
}

#[derive(Deserialize, Clone, Copy)]
struct ColorRgba {
    r: f32,
    g: f32,
    b: f32,
    a: f32,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct SavedProperties {
    m_TexEnvs: Vec<(PropName, TexEnv)>,
    m_Colors: Vec<(PropName, ColorRgba)>,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct MaterialData {
    m_Name: String,
    m_SavedProperties: SavedProperties,
}

/// Base-color texture slots, in preference order (Built-in, URP, HDRP).
const BASE_TEXTURES: [&str; 3] = ["_MainTex", "_BaseMap", "_BaseColorMap"];
const BASE_COLORS: [&str; 2] = ["_Color", "_BaseColor"];

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Options for [`export_scene_glb`].
#[derive(Debug, Clone, Copy)]
pub struct SceneExportOptions {
    /// Decode base-color textures and embed them as PNG (slow for large
    /// scenes; geometry and material colors are exported either way).
    pub embed_textures: bool,
}

impl Default for SceneExportOptions {
    fn default() -> Self {
        Self {
            embed_textures: true,
        }
    }
}

/// Summary of an assembled export.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SceneExportStats {
    pub nodes: usize,
    pub meshes: usize,
    pub materials: usize,
    pub textures: usize,
    /// Problems that were skipped (missing meshes, undecodable textures...).
    pub warnings: Vec<String>,
}

struct Assembler<'a> {
    catalog: &'a Catalog,
    builder: GltfBuilder,
    meshes: HashMap<(ObjectRef, Vec<Option<usize>>), Option<usize>>,
    materials: HashMap<ObjectRef, Option<usize>>,
    textures: HashMap<ObjectRef, Option<usize>>,
    stats: SceneExportStats,
    options: SceneExportOptions,
}

impl Assembler<'_> {
    fn file(&self, r: ObjectRef) -> Option<&AssetFile> {
        self.catalog.files.get(r.file_index)
    }

    fn texture(&mut self, r: ObjectRef) -> Option<usize> {
        if let Some(&t) = self.textures.get(&r) {
            return t;
        }
        let result = self
            .file(r)
            .ok_or_else(|| Error::malformed("unknown file"))
            .and_then(|f| decode_texture(f, r.path_id))
            .and_then(|(info, image)| Ok((info.name, encode_png(&image)?)));
        let t = match result {
            Ok((name, png)) => {
                self.stats.textures += 1;
                Some(self.builder.add_png_texture(&name, &png))
            }
            Err(e) => {
                self.stats
                    .warnings
                    .push(format!("texture {}: {e}", r.path_id));
                None
            }
        };
        self.textures.insert(r, t);
        t
    }

    fn material(&mut self, r: ObjectRef) -> Option<usize> {
        if let Some(&m) = self.materials.get(&r) {
            return m;
        }
        let data = self
            .file(r)
            .ok_or_else(|| Error::malformed("unknown file"))
            .and_then(|f| {
                let info = f.object_info(r.path_id)?;
                let mut reader = f.open_reader()?;
                f.read_object::<MaterialData>(info, &mut reader)
            });
        let m = match data {
            Ok(mat) => {
                let color = BASE_COLORS
                    .iter()
                    .find_map(|n| {
                        mat.m_SavedProperties
                            .m_Colors
                            .iter()
                            .find(|(k, _)| k.0 == *n)
                    })
                    .map(|(_, c)| {
                        [
                            srgb_to_linear(c.r),
                            srgb_to_linear(c.g),
                            srgb_to_linear(c.b),
                            c.a,
                        ]
                    })
                    .unwrap_or([1.0; 4]);
                let tex_ref = BASE_TEXTURES.iter().find_map(|n| {
                    let (_, env) = mat
                        .m_SavedProperties
                        .m_TexEnvs
                        .iter()
                        .find(|(k, _)| k.0 == *n)?;
                    let fid = i32::try_from(env.m_Texture.file_id.0).ok()?;
                    let (fi, pid) =
                        self.catalog
                            .resolve(r.file_index, fid, env.m_Texture.path_id.0)?;
                    Some(ObjectRef {
                        file_index: fi,
                        path_id: pid,
                    })
                });
                let texture = tex_ref
                    .filter(|_| self.options.embed_textures)
                    .and_then(|t| self.texture(t));
                self.stats.materials += 1;
                Some(self.builder.add_material(&mat.m_Name, color, texture))
            }
            Err(e) => {
                self.stats
                    .warnings
                    .push(format!("material {}: {e}", r.path_id));
                None
            }
        };
        self.materials.insert(r, m);
        m
    }

    fn mesh(&mut self, node: &SceneNode) -> Option<usize> {
        let mesh_ref = node.mesh?;
        let mats: Vec<Option<usize>> = node
            .materials
            .clone()
            .into_iter()
            .map(|m| self.material(m))
            .collect();
        let key = (mesh_ref, mats.clone());
        if let Some(&m) = self.meshes.get(&key) {
            return m;
        }
        let result = self
            .file(mesh_ref)
            .ok_or_else(|| Error::malformed("unknown file"))
            .and_then(|f| extract_mesh(f, mesh_ref.path_id))
            .and_then(|g| self.builder.add_mesh(&g, &mats));
        let m = match result {
            Ok(m) => {
                self.stats.meshes += 1;
                Some(m)
            }
            Err(e) => {
                self.stats
                    .warnings
                    .push(format!("mesh {} on '{}': {e}", mesh_ref.path_id, node.name));
                None
            }
        };
        self.meshes.insert(key, m);
        m
    }
}

/// Export the subtrees under `roots` (node indices; empty = all roots) as one
/// GLB with node hierarchy, materials and embedded base-color textures.
pub fn export_scene_glb(
    catalog: &Catalog,
    graph: &SceneGraph,
    roots: &[usize],
    options: &SceneExportOptions,
) -> Result<(Vec<u8>, SceneExportStats)> {
    let roots: Vec<usize> = if roots.is_empty() {
        graph.roots.clone()
    } else {
        roots.to_vec()
    };
    let mut a = Assembler {
        catalog,
        builder: GltfBuilder::new(),
        meshes: HashMap::new(),
        materials: HashMap::new(),
        textures: HashMap::new(),
        stats: SceneExportStats::default(),
        options: *options,
    };

    // Assign glTF node indices in DFS order, then wire children.
    let mut gl_index: HashMap<usize, usize> = HashMap::new();
    let mut order = Vec::new();
    for &r in &roots {
        for n in graph.subtree(r) {
            if gl_index.contains_key(&n) {
                continue;
            }
            let Some(node) = graph.nodes.get(n) else {
                continue;
            };
            let mesh = a.mesh(node);
            let trs = Trs {
                translation: node.translation,
                rotation: node.rotation,
                scale: node.scale,
            };
            let name = if node.name.is_empty() {
                "GameObject"
            } else {
                &node.name
            };
            let idx = a.builder.add_node(name, mesh, Some(trs));
            gl_index.insert(n, idx);
            order.push(n);
        }
    }
    for &n in &order {
        let Some(node) = graph.nodes.get(n) else {
            continue;
        };
        let children: Vec<usize> = node
            .children
            .iter()
            .filter_map(|c| gl_index.get(c).copied())
            .collect();
        if let Some(&idx) = gl_index.get(&n) {
            a.builder.set_children(idx, &children);
        }
    }
    let scene_roots: Vec<usize> = roots
        .iter()
        .filter_map(|r| gl_index.get(r).copied())
        .collect();
    if scene_roots.is_empty() {
        return Err(Error::malformed(
            "nothing to export: no nodes under the given roots",
        ));
    }
    a.stats.nodes = order.len();
    let stats = a.stats;
    let glb = a.builder.finish(&scene_roots)?;
    Ok((glb, stats))
}

/// Files that contain GameObjects, with their counts (for choosing a scene).
pub fn files_with_game_objects(catalog: &Catalog) -> Vec<(usize, usize)> {
    catalog
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            (
                i,
                f.objects()
                    .filter(|o| o.m_ClassID.0 == CLASS_GAMEOBJECT)
                    .count(),
            )
        })
        .filter(|(_, n)| *n > 0)
        .collect()
}

/// Indented text rendering of the hierarchy (for the CLI).
pub fn format_tree(graph: &SceneGraph, roots: &[usize]) -> String {
    let roots: Vec<usize> = if roots.is_empty() {
        graph.roots.clone()
    } else {
        roots.to_vec()
    };
    let mut out = String::new();
    let mut seen = HashSet::new();
    fn walk(g: &SceneGraph, n: usize, depth: usize, seen: &mut HashSet<usize>, out: &mut String) {
        if depth > MAX_DEPTH || !seen.insert(n) {
            return;
        }
        let Some(node) = g.nodes.get(n) else { return };
        let mut tags = Vec::new();
        if node.mesh.is_some() {
            tags.push(if node.skinned {
                "skinned mesh".to_owned()
            } else {
                "mesh".to_owned()
            });
        }
        if !node.materials.is_empty() {
            tags.push(format!("{} material(s)", node.materials.len()));
        }
        if !node.active {
            tags.push("inactive".to_owned());
        }
        out.push_str(&format!(
            "{}{} (GameObject {}){}\n",
            "  ".repeat(depth),
            if node.name.is_empty() {
                "<unnamed>"
            } else {
                &node.name
            },
            node.game_object,
            if tags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", tags.join(", "))
            }
        ));
        for &c in &node.children {
            walk(g, c, depth + 1, seen, out);
        }
    }
    for r in roots {
        walk(graph, r, 0, &mut seen, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, children: Vec<usize>, parent: Option<usize>) -> SceneNode {
        SceneNode {
            game_object: 0,
            transform: 0,
            name: name.into(),
            active: true,
            translation: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            parent,
            children,
            mesh: None,
            materials: Vec::new(),
            skinned: false,
        }
    }

    #[test]
    fn subtree_is_cycle_safe() {
        // 0 -> 1 -> 2 -> 0 (cycle)
        let g = SceneGraph {
            file_index: 0,
            nodes: vec![
                node("a", vec![1], None),
                node("b", vec![2], Some(0)),
                node("c", vec![0], Some(1)),
            ],
            roots: vec![0],
        };
        assert_eq!(g.subtree(0), vec![0, 1, 2]);
        assert!(format_tree(&g, &[]).contains("    c"));
    }

    #[test]
    fn srgb_conversion() {
        assert!((srgb_to_linear(1.0) - 1.0).abs() < 1e-6);
        assert!((srgb_to_linear(0.5) - 0.214).abs() < 1e-3);
    }
}
