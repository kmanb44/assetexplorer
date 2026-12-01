//! Minimal binary glTF 2.0 (`.glb`) writer for [`MeshGeometry`].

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

/// Serialize `mesh` as a GLB file.
///
/// Converts from Unity's left-handed space to glTF's right-handed space by
/// mirroring X (positions and normals) and reversing triangle winding, and
/// flips V so the UV origin is top-left.
pub fn write_glb(mesh: &MeshGeometry) -> Result<Vec<u8>> {
    let n = mesh.positions.len();
    if n == 0 {
        return Err(encode_err("mesh has no vertices"));
    }
    if mesh.normals.as_ref().is_some_and(|v| v.len() != n)
        || mesh.uvs.as_ref().is_some_and(|v| v.len() != n)
    {
        return Err(encode_err("attribute arrays have different lengths"));
    }

    let mut bin: Vec<u8> = Vec::new();
    let mut views: Vec<Value> = Vec::new();
    let mut accessors: Vec<Value> = Vec::new();

    // POSITION
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    let start = bin.len();
    for p in &mesh.positions {
        let p = [-p[0], p[1], p[2]];
        if p.iter().any(|c| !c.is_finite()) {
            return Err(encode_err("non-finite vertex position"));
        }
        for i in 0..3 {
            min[i] = min[i].min(p[i]);
            max[i] = max[i].max(p[i]);
            bin.extend_from_slice(&p[i].to_le_bytes());
        }
    }
    let position = push_accessor(
        &mut views,
        &mut accessors,
        start,
        bin.len(),
        ARRAY_BUFFER,
        json!({ "componentType": FLOAT, "count": n, "type": "VEC3", "min": min, "max": max }),
    );

    // NORMAL (glTF requires unit length)
    let normal = match &mesh.normals {
        Some(normals) => {
            let start = bin.len();
            for nrm in normals {
                let v = [-nrm[0], nrm[1], nrm[2]];
                let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
                let unit = if len.is_finite() && len > 1e-8 {
                    [v[0] / len, v[1] / len, v[2] / len]
                } else {
                    [0.0, 0.0, 1.0]
                };
                for c in unit {
                    bin.extend_from_slice(&c.to_le_bytes());
                }
            }
            Some(push_accessor(
                &mut views,
                &mut accessors,
                start,
                bin.len(),
                ARRAY_BUFFER,
                json!({ "componentType": FLOAT, "count": n, "type": "VEC3" }),
            ))
        }
        None => None,
    };

    // TEXCOORD_0
    let texcoord = match &mesh.uvs {
        Some(uvs) => {
            let start = bin.len();
            for uv in uvs {
                let u = if uv[0].is_finite() { uv[0] } else { 0.0 };
                let v = if uv[1].is_finite() { 1.0 - uv[1] } else { 0.0 };
                bin.extend_from_slice(&u.to_le_bytes());
                bin.extend_from_slice(&v.to_le_bytes());
            }
            Some(push_accessor(
                &mut views,
                &mut accessors,
                start,
                bin.len(),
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
    for tris in &mesh.submeshes {
        if tris.is_empty() || tris.len() % 3 != 0 {
            continue;
        }
        let start = bin.len();
        let (mut lo, mut hi) = (u32::MAX, 0u32);
        for t in tris.as_chunks::<3>().0 {
            // Mirroring X flips handedness; reverse winding to keep faces outward.
            for &i in &[t[0], t[2], t[1]] {
                if usize::try_from(i).map_or(true, |i| i >= n) {
                    return Err(encode_err("triangle index out of range"));
                }
                lo = lo.min(i);
                hi = hi.max(i);
                bin.extend_from_slice(&i.to_le_bytes());
            }
        }
        let indices = push_accessor(
            &mut views,
            &mut accessors,
            start,
            bin.len(),
            ELEMENT_ARRAY_BUFFER,
            json!({ "componentType": UNSIGNED_INT, "count": tris.len(), "type": "SCALAR",
                    "min": [lo], "max": [hi] }),
        );
        primitives.push(json!({
            "attributes": Value::Object(attributes.clone()),
            "indices": indices,
            "mode": TRIANGLES,
        }));
    }
    if primitives.is_empty() {
        return Err(encode_err("mesh has no triangles"));
    }

    let name = if mesh.name.is_empty() {
        "mesh"
    } else {
        mesh.name.as_str()
    };
    let doc = json!({
        "asset": { "version": "2.0", "generator": concat!("unity-explorer ", env!("CARGO_PKG_VERSION")) },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0, "name": name }],
        "meshes": [{ "name": name, "primitives": primitives }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": views,
        "accessors": accessors,
    });

    let mut json_bytes = serde_json::to_vec(&doc).map_err(|e| encode_err(e.to_string()))?;
    pad_to_4(&mut json_bytes, b' ');
    pad_to_4(&mut bin, 0);

    let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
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
    out.extend_from_slice(&bin_len.to_le_bytes());
    out.extend_from_slice(&CHUNK_BIN.to_le_bytes());
    out.extend_from_slice(&bin);
    Ok(out)
}

fn push_accessor(
    views: &mut Vec<Value>,
    accessors: &mut Vec<Value>,
    start: usize,
    end: usize,
    target: u32,
    mut accessor: Value,
) -> usize {
    let view_index = views.len();
    views.push(json!({
        "buffer": 0,
        "byteOffset": start,
        "byteLength": end - start,
        "target": target,
    }));
    if let Value::Object(map) = &mut accessor {
        map.insert("bufferView".into(), json!(view_index));
    }
    accessors.push(accessor);
    accessors.len() - 1
}

fn pad_to_4(buf: &mut Vec<u8>, byte: u8) {
    while !buf.len().is_multiple_of(4) {
        buf.push(byte);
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

    fn triangle() -> MeshGeometry {
        MeshGeometry {
            name: "tri".into(),
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: Some(vec![[0.0, 0.0, 2.0]; 3]),
            uvs: Some(vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]),
            submeshes: vec![vec![0, 1, 2]],
        }
    }

    #[test]
    fn writes_valid_glb_container() {
        let glb = write_glb(&triangle()).expect("encodes");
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
        let doc: Value = serde_json::from_slice(&glb[20..20 + json_len]).expect("valid JSON");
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
}
