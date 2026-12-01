//! Binary glTF 2.0 (`.glb`) writer.
//!
//! [`write_glb`] writes a single mesh; [`GltfBuilder`] assembles scenes with
//! a node hierarchy, materials and embedded PNG textures.
//!
//! All geometry is converted from Unity's left-handed space to glTF's
//! right-handed space by mirroring X (positions, normals, node translations
//! and rotations) and reversing triangle winding; V is flipped so the UV
//! origin is top-left, matching top-row-first PNGs.

use super::mesh::MeshGeometry;
use crate::error::{Error, Result};
use serde_json::{json, Value};

const GLB_MAGIC: u32 = 0x4654_6C67; // "glTF"
const CHUNK_JSON: u32 = 0x4E4F_534A; // "JSON"
const CHUNK_BIN: u32 = 0x004E_4942; // "BIN\0"
const ARRAY_BUFFER: u32 = 34962;
const ELEMENT_ARRAY_BUFFER: u32 = 34963;
const FLOAT: u32 = 5126;
const UNSIGNED_INT: u32 = 5125;
const TRIANGLES: u32 = 4;

/// Serialize a single mesh as a GLB file (one node, no materials).
pub fn write_glb(mesh: &MeshGeometry) -> Result<Vec<u8>> {
    let mut b = GltfBuilder::new();
    let m = b.add_mesh(mesh, &[])?;
    let name = if mesh.name.is_empty() {
        "mesh"
    } else {
        &mesh.name
    };
    let node = b.add_node(name, Some(m), None);
    b.finish(&[node])
}

/// Unity-space local transform of a node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Trs {
    pub translation: [f32; 3],
    /// Quaternion `(x, y, z, w)`.
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

impl Default for Trs {
    fn default() -> Self {
        Self {
            translation: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
        }
    }
}

/// Incremental GLB writer.
#[derive(Default)]
pub struct GltfBuilder {
    bin: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
    meshes: Vec<Value>,
    materials: Vec<Value>,
    textures: Vec<Value>,
    images: Vec<Value>,
    nodes: Vec<Value>,
}

impl GltfBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    fn align(&mut self) {
        while !self.bin.len().is_multiple_of(4) {
            self.bin.push(0);
        }
    }

    fn push_view(&mut self, start: usize, target: Option<u32>) -> usize {
        let mut view =
            json!({ "buffer": 0, "byteOffset": start, "byteLength": self.bin.len() - start });
        if let (Some(t), Value::Object(m)) = (target, &mut view) {
            m.insert("target".into(), json!(t));
        }
        self.views.push(view);
        self.views.len() - 1
    }

    fn push_accessor(&mut self, start: usize, target: u32, mut accessor: Value) -> usize {
        let view = self.push_view(start, Some(target));
        if let Value::Object(map) = &mut accessor {
            map.insert("bufferView".into(), json!(view));
        }
        self.accessors.push(accessor);
        self.accessors.len() - 1
    }

    /// Add a mesh. `materials[i]` is the material of sub-mesh `i` (missing or
    /// `None` = default material). Empty sub-meshes are skipped.
    pub fn add_mesh(&mut self, mesh: &MeshGeometry, materials: &[Option<usize>]) -> Result<usize> {
        let n = mesh.positions.len();
        if n == 0 {
            return Err(encode_err("mesh has no vertices"));
        }
        if mesh.normals.as_ref().is_some_and(|v| v.len() != n)
            || mesh.uvs.as_ref().is_some_and(|v| v.len() != n)
        {
            return Err(encode_err("attribute arrays have different lengths"));
        }

        // POSITION
        self.align();
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        let start = self.bin.len();
        for p in &mesh.positions {
            let p = [-p[0], p[1], p[2]];
            if p.iter().any(|c| !c.is_finite()) {
                return Err(encode_err("non-finite vertex position"));
            }
            for i in 0..3 {
                min[i] = min[i].min(p[i]);
                max[i] = max[i].max(p[i]);
                self.bin.extend_from_slice(&p[i].to_le_bytes());
            }
        }
        let position = self.push_accessor(
            start,
            ARRAY_BUFFER,
            json!({ "componentType": FLOAT, "count": n, "type": "VEC3", "min": min, "max": max }),
        );

        // NORMAL (glTF requires unit length)
        let normal = match &mesh.normals {
            Some(normals) => {
                let start = self.bin.len();
                for nrm in normals {
                    let v = [-nrm[0], nrm[1], nrm[2]];
                    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
                    let unit = if len.is_finite() && len > 1e-8 {
                        [v[0] / len, v[1] / len, v[2] / len]
                    } else {
                        [0.0, 0.0, 1.0]
                    };
                    for c in unit {
                        self.bin.extend_from_slice(&c.to_le_bytes());
                    }
                }
                Some(self.push_accessor(
                    start,
                    ARRAY_BUFFER,
                    json!({ "componentType": FLOAT, "count": n, "type": "VEC3" }),
                ))
            }
            None => None,
        };

        // TEXCOORD_0
        let texcoord = match &mesh.uvs {
            Some(uvs) => {
                let start = self.bin.len();
                for uv in uvs {
                    let u = if uv[0].is_finite() { uv[0] } else { 0.0 };
                    let v = if uv[1].is_finite() { 1.0 - uv[1] } else { 0.0 };
                    self.bin.extend_from_slice(&u.to_le_bytes());
                    self.bin.extend_from_slice(&v.to_le_bytes());
                }
                Some(self.push_accessor(
                    start,
                    ARRAY_BUFFER,
                    json!({ "componentType": FLOAT, "count": n, "type": "VEC2" }),
                ))
            }
            None => None,
        };

        let mut attributes = serde_json::Map::new();
        attributes.insert("POSITION".into(), json!(position));
        if let Some(i) = normal {
            attributes.insert("NORMAL".into(), json!(i));
        }
        if let Some(i) = texcoord {
            attributes.insert("TEXCOORD_0".into(), json!(i));
        }

        let mut primitives = Vec::new();
        for (sub, tris) in mesh.submeshes.iter().enumerate() {
            if tris.is_empty() || !tris.len().is_multiple_of(3) {
                continue;
            }
            let start = self.bin.len();
            let (mut lo, mut hi) = (u32::MAX, 0u32);
            for t in tris.as_chunks::<3>().0 {
                // Mirroring X flips handedness; reverse winding to keep faces outward.
                for &i in &[t[0], t[2], t[1]] {
                    if usize::try_from(i).map_or(true, |i| i >= n) {
                        return Err(encode_err("triangle index out of range"));
                    }
                    lo = lo.min(i);
                    hi = hi.max(i);
                    self.bin.extend_from_slice(&i.to_le_bytes());
                }
            }
            let indices = self.push_accessor(
                start,
                ELEMENT_ARRAY_BUFFER,
                json!({ "componentType": UNSIGNED_INT, "count": tris.len(), "type": "SCALAR",
                        "min": [lo], "max": [hi] }),
            );
            let mut prim = json!({
                "attributes": Value::Object(attributes.clone()),
                "indices": indices,
                "mode": TRIANGLES,
            });
            if let (Some(Some(mat)), Value::Object(m)) = (materials.get(sub), &mut prim) {
                m.insert("material".into(), json!(mat));
            }
            primitives.push(prim);
        }
        if primitives.is_empty() {
            return Err(encode_err("mesh has no triangles"));
        }
        let name = if mesh.name.is_empty() {
            "mesh"
        } else {
            mesh.name.as_str()
        };
        self.meshes
            .push(json!({ "name": name, "primitives": primitives }));
        Ok(self.meshes.len() - 1)
    }

    /// Embed a PNG and return its texture index.
    pub fn add_png_texture(&mut self, name: &str, png: &[u8]) -> usize {
        self.align();
        let start = self.bin.len();
        self.bin.extend_from_slice(png);
        let view = self.push_view(start, None);
        self.images
            .push(json!({ "name": name, "bufferView": view, "mimeType": "image/png" }));
        self.textures
            .push(json!({ "source": self.images.len() - 1, "sampler": 0 }));
        self.textures.len() - 1
    }

    /// Add a PBR material. `base_color` is linear RGBA.
    pub fn add_material(
        &mut self,
        name: &str,
        base_color: [f32; 4],
        texture: Option<usize>,
    ) -> usize {
        let mut pbr = json!({
            "baseColorFactor": base_color.map(|c| if c.is_finite() { c.clamp(0.0, 1.0) } else { 1.0 }),
            "metallicFactor": 0.0,
            "roughnessFactor": 1.0,
        });
        if let (Some(t), Value::Object(m)) = (texture, &mut pbr) {
            m.insert("baseColorTexture".into(), json!({ "index": t }));
        }
        let blend = base_color[3] < 1.0;
        let mut mat = json!({ "name": name, "pbrMetallicRoughness": pbr, "doubleSided": false });
        if let (true, Value::Object(m)) = (blend, &mut mat) {
            m.insert("alphaMode".into(), json!("BLEND"));
        }
        self.materials.push(mat);
        self.materials.len() - 1
    }

    /// Add a node (children are attached with [`GltfBuilder::set_children`]).
    /// `trs` is in Unity space and converted here.
    pub fn add_node(&mut self, name: &str, mesh: Option<usize>, trs: Option<Trs>) -> usize {
        let mut node = serde_json::Map::new();
        node.insert("name".into(), json!(name));
        if let Some(m) = mesh {
            node.insert("mesh".into(), json!(m));
        }
        if let Some(t) = trs {
            let [x, y, z] = t.translation;
            if [x, y, z].iter().all(|c| c.is_finite()) && t.translation != [0.0; 3] {
                node.insert("translation".into(), json!([-x, y, z]));
            }
            let [qx, qy, qz, qw] = t.rotation;
            let len = (qx * qx + qy * qy + qz * qz + qw * qw).sqrt();
            if len.is_finite() && len > 1e-8 && t.rotation != [0.0, 0.0, 0.0, 1.0] {
                node.insert(
                    "rotation".into(),
                    json!([qx / len, -qy / len, -qz / len, qw / len]),
                );
            }
            if t.scale.iter().all(|c| c.is_finite()) && t.scale != [1.0; 3] {
                node.insert("scale".into(), json!(t.scale));
            }
        }
        self.nodes.push(Value::Object(node));
        self.nodes.len() - 1
    }

    pub fn set_children(&mut self, node: usize, children: &[usize]) {
        if children.is_empty() {
            return;
        }
        if let Some(Value::Object(n)) = self.nodes.get_mut(node) {
            n.insert("children".into(), json!(children));
        }
    }

    /// Serialize everything with `roots` as the scene's root nodes.
    pub fn finish(mut self, roots: &[usize]) -> Result<Vec<u8>> {
        if self.nodes.is_empty() {
            return Err(encode_err("scene has no nodes"));
        }
        self.align();
        let mut doc = json!({
            "asset": { "version": "2.0", "generator": concat!("unity-explorer ", env!("CARGO_PKG_VERSION")) },
            "scene": 0,
            "scenes": [{ "nodes": roots }],
            "nodes": self.nodes,
        });
        let Value::Object(map) = &mut doc else {
            return Err(encode_err("internal: document is not an object"));
        };
        let mut put = |key: &str, v: Vec<Value>| {
            if !v.is_empty() {
                map.insert(key.into(), Value::Array(v));
            }
        };
        put("meshes", self.meshes);
        put("materials", self.materials);
        if !self.textures.is_empty() {
            put(
                "samplers",
                vec![
                    json!({ "magFilter": 9729, "minFilter": 9987, "wrapS": 10497, "wrapT": 10497 }),
                ],
            );
        }
        put("textures", self.textures);
        put("images", self.images);
        put("accessors", self.accessors);
        put("bufferViews", self.views);
        if !self.bin.is_empty() {
            map.insert("buffers".into(), json!([{ "byteLength": self.bin.len() }]));
        }

        let mut json_bytes = serde_json::to_vec(&doc).map_err(|e| encode_err(e.to_string()))?;
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(b' ');
        }
        let bin = self.bin;
        let has_bin = !bin.is_empty();
        let total = 12 + 8 + json_bytes.len() + if has_bin { 8 + bin.len() } else { 0 };
        let total = u32::try_from(total).map_err(|_| encode_err("GLB exceeds 4 GiB"))?;
        let json_len = u32::try_from(json_bytes.len()).map_err(|_| encode_err("JSON too large"))?;
        let bin_len = u32::try_from(bin.len()).map_err(|_| encode_err("buffer too large"))?;

        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&json_len.to_le_bytes());
        out.extend_from_slice(&CHUNK_JSON.to_le_bytes());
        out.extend_from_slice(&json_bytes);
        if has_bin {
            out.extend_from_slice(&bin_len.to_le_bytes());
            out.extend_from_slice(&CHUNK_BIN.to_le_bytes());
            out.extend_from_slice(&bin);
        }
        Ok(out)
    }
}

fn encode_err(detail: impl Into<String>) -> Error {
    Error::Encode {
        format: "glTF",
        detail: detail.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::FRAC_1_SQRT_2;

    fn triangle() -> MeshGeometry {
        MeshGeometry {
            name: "tri".into(),
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: Some(vec![[0.0, 0.0, 2.0]; 3]),
            uvs: Some(vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]),
            submeshes: vec![vec![0, 1, 2]],
        }
    }

    fn parse(glb: &[u8]) -> Value {
        assert_eq!(&glb[0..4], b"glTF");
        assert_eq!(
            u32::from_le_bytes(glb[4..8].try_into().expect("4 bytes")),
            2
        );
        assert_eq!(
            u32::from_le_bytes(glb[8..12].try_into().expect("4 bytes")) as usize,
            glb.len()
        );
        let json_len = u32::from_le_bytes(glb[12..16].try_into().expect("4 bytes")) as usize;
        assert_eq!(&glb[16..20], b"JSON");
        serde_json::from_slice(&glb[20..20 + json_len]).expect("valid JSON")
    }

    #[test]
    fn writes_valid_glb_container() {
        let glb = write_glb(&triangle()).expect("encodes");
        let doc = parse(&glb);
        let json_len = u32::from_le_bytes(glb[12..16].try_into().expect("4 bytes")) as usize;
        assert_eq!(doc["asset"]["version"], "2.0");
        assert_eq!(doc["accessors"][0]["min"], json!([-1.0, 0.0, 0.0]));
        assert_eq!(&glb[24 + json_len..28 + json_len], b"BIN\0");
        // 3*12 pos + 3*12 normals + 3*8 uv + 3*4 idx = 108
        assert_eq!(doc["buffers"][0]["byteLength"], 108);
    }

    #[test]
    fn rejects_out_of_range_index() {
        let mut m = triangle();
        m.submeshes = vec![vec![0, 1, 7]];
        assert!(write_glb(&m).is_err());
    }

    #[test]
    fn scene_with_hierarchy_material_and_texture() {
        let mut b = GltfBuilder::new();
        let tex = b.add_png_texture("t", b"\x89PNG fake");
        let mat = b.add_material("m", [1.0, 0.5, 0.25, 1.0], Some(tex));
        let mut m = triangle();
        m.submeshes.push(Vec::new()); // empty sub-mesh is skipped
        let mesh = b.add_mesh(&m, &[Some(mat)]).expect("mesh");
        let child = b.add_node(
            "child",
            Some(mesh),
            Some(Trs {
                translation: [1.0, 2.0, 3.0],
                rotation: [0.0, FRAC_1_SQRT_2, 0.0, FRAC_1_SQRT_2],
                scale: [2.0; 3],
            }),
        );
        let root = b.add_node("root", None, None);
        b.set_children(root, &[child]);
        let doc = parse(&b.finish(&[root]).expect("finishes"));
        assert_eq!(doc["scenes"][0]["nodes"], json!([1]));
        assert_eq!(doc["nodes"][1]["children"], json!([0]));
        assert_eq!(doc["nodes"][0]["translation"], json!([-1.0, 2.0, 3.0]));
        let r = doc["nodes"][0]["rotation"].as_array().expect("rotation");
        assert!(
            (r[1].as_f64().expect("y") + f64::from(FRAC_1_SQRT_2)).abs() < 1e-5,
            "Y negated"
        );
        assert_eq!(
            doc["meshes"][0]["primitives"].as_array().map(Vec::len),
            Some(1)
        );
        assert_eq!(doc["meshes"][0]["primitives"][0]["material"], 0);
        assert_eq!(
            doc["materials"][0]["pbrMetallicRoughness"]["baseColorTexture"]["index"],
            0
        );
        assert_eq!(doc["images"][0]["mimeType"], "image/png");
        assert!(doc["images"][0].get("uri").is_none());
        assert!(
            doc["bufferViews"][0].get("target").is_none(),
            "image views have no target"
        );
    }
}
