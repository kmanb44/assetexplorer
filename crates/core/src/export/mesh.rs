//! `Mesh` → positions / normals / UVs / triangle lists.

use super::common::{f16_to_f32, FlexI64, FlexU64, StreamingInfo};
use crate::asset_file::AssetFile;
use crate::error::{Error, Result};
use serde::Deserialize;

/// Hard cap on vertices per mesh (Unity's 32-bit index limit is far above
/// anything real; this just bounds allocations from hostile counts).
const MAX_VERTICES: u64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct MeshData {
    m_Name: String,
    m_SubMeshes: Vec<SubMesh>,
    m_MeshCompression: Option<FlexI64>,
    m_IndexFormat: Option<FlexI64>,
    m_IndexBuffer: Vec<u8>,
    m_VertexData: Option<VertexData>,
    m_StreamData: Option<StreamingInfo>,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct SubMesh {
    firstByte: FlexU64,
    indexCount: FlexU64,
    topology: Option<FlexI64>,
    baseVertex: Option<FlexU64>,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct VertexData {
    m_VertexCount: FlexU64,
    m_Channels: Option<Vec<ChannelInfo>>,
    #[serde(rename = "m_DataSize")]
    data: Vec<u8>,
}

#[derive(Deserialize, Clone, Copy)]
struct ChannelInfo {
    stream: FlexU64,
    offset: FlexU64,
    format: FlexU64,
    dimension: FlexU64,
}

/// Geometry extracted from a Unity mesh, in **Unity's** conventions
/// (left-handed, UV origin bottom-left). The glTF writer converts.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshGeometry {
    pub name: String,
    pub positions: Vec<[f32; 3]>,
    pub normals: Option<Vec<[f32; 3]>>,
    pub uvs: Option<Vec<[f32; 2]>>,
    /// One triangle list per sub-mesh, indices into the vertex arrays.
    pub submeshes: Vec<Vec<u32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Component {
    F32,
    F16,
    UNorm8,
    SNorm8,
    UNorm16,
    SNorm16,
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
}

impl Component {
    fn size(self) -> u64 {
        match self {
            Component::UNorm8 | Component::SNorm8 | Component::U8 | Component::I8 => 1,
            Component::F16
            | Component::UNorm16
            | Component::SNorm16
            | Component::U16
            | Component::I16 => 2,
            Component::F32 | Component::U32 | Component::I32 => 4,
        }
    }

    fn read(self, b: &[u8]) -> Option<f32> {
        let u16le =
            |b: &[u8]| -> Option<u16> { Some(u16::from_le_bytes(b.get(..2)?.try_into().ok()?)) };
        let u32le =
            |b: &[u8]| -> Option<u32> { Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?)) };
        Some(match self {
            Component::F32 => f32::from_bits(u32le(b)?),
            Component::F16 => f16_to_f32(u16le(b)?),
            Component::UNorm8 => f32::from(*b.first()?) / 255.0,
            Component::SNorm8 => (f32::from(i8::from_le_bytes([*b.first()?])) / 127.0).max(-1.0),
            Component::UNorm16 => f32::from(u16le(b)?) / 65535.0,
            Component::SNorm16 => {
                (f32::from(i16::from_le_bytes(u16le(b)?.to_le_bytes())) / 32767.0).max(-1.0)
            }
            Component::U8 => f32::from(*b.first()?),
            Component::I8 => f32::from(i8::from_le_bytes([*b.first()?])),
            Component::U16 => f32::from(u16le(b)?),
            Component::I16 => f32::from(i16::from_le_bytes(u16le(b)?.to_le_bytes())),
            Component::U32 => u32le(b)? as f32,
            Component::I32 => i32::from_le_bytes(u32le(b)?.to_le_bytes()) as f32,
        })
    }
}

/// Map a channel format code to a component type, per Unity version.
fn component(format: u64, version: (u16, u16, u16)) -> Option<Component> {
    use Component::*;
    if version.0 >= 2019 {
        // VertexFormat (2019+)
        [
            F32, F16, UNorm8, SNorm8, UNorm16, SNorm16, U8, I8, U16, I16, U32, I32,
        ]
        .get(usize::try_from(format).ok()?)
        .copied()
    } else if version.0 >= 2017 {
        // VertexFormat2017 (2017.x – 2018.x)
        [
            F32, F16, UNorm8, UNorm8, SNorm8, UNorm16, SNorm16, U8, I8, U16, I16, U32, I32,
        ]
        .get(usize::try_from(format).ok()?)
        .copied()
    } else {
        // VertexChannelFormat (5.x)
        [F32, F16, UNorm8, U8, U32]
            .get(usize::try_from(format).ok()?)
            .copied()
    }
}

/// Channel slots used by this Unity version: (position, normal, uv0).
fn channel_slots(version: (u16, u16, u16)) -> (usize, usize, usize) {
    if version.0 >= 2018 {
        (0, 1, 4)
    } else {
        (0, 1, 3)
    }
}

/// Extract geometry from the `Mesh` with `path_id`.
pub fn extract_mesh(file: &AssetFile, path_id: i64) -> Result<MeshGeometry> {
    let info = file.object_info(path_id)?;
    let mut reader = file.open_reader()?;
    let mesh: MeshData = file.read_object(info, &mut reader)?;
    let version = file.version_tuple();
    if version.0 < 5 {
        return Err(Error::Unsupported(format!(
            "meshes from Unity {}.{} (pre-5.0 vertex layout)",
            version.0, version.1
        )));
    }
    if mesh.m_MeshCompression.is_some_and(|c| c.0 != 0) {
        return Err(Error::Unsupported(format!(
            "compressed mesh '{}' (m_MeshCompression)",
            mesh.m_Name
        )));
    }
    let vertex_data = mesh
        .m_VertexData
        .ok_or_else(|| Error::malformed("mesh has no m_VertexData"))?;
    let channels = vertex_data
        .m_Channels
        .ok_or_else(|| Error::Unsupported("mesh VertexData without m_Channels".into()))?;
    let vertex_count = vertex_data.m_VertexCount.0;
    if vertex_count == 0 {
        return Err(Error::malformed(format!(
            "mesh '{}' has no vertices",
            mesh.m_Name
        )));
    }
    if vertex_count > MAX_VERTICES {
        return Err(Error::malformed(format!(
            "vertex count {vertex_count} exceeds limit"
        )));
    }

    let data = if !vertex_data.data.is_empty() {
        vertex_data.data
    } else {
        match &mesh.m_StreamData {
            Some(s) if s.size.0 > 0 && !s.path.is_empty() => {
                file.read_resource(&s.path, s.offset.0, s.size.0)?
            }
            _ => return Err(Error::malformed("mesh has no vertex data")),
        }
    };

    let layout = StreamLayout::compute(&channels, vertex_count, version)?;
    let (pos_slot, normal_slot, uv_slot) = channel_slots(version);

    let positions = layout
        .read_attribute::<3>(&data, &channels, pos_slot, vertex_count, version)?
        .ok_or_else(|| Error::malformed("mesh has no position channel"))?;
    let normals =
        layout.read_attribute::<3>(&data, &channels, normal_slot, vertex_count, version)?;
    let uvs = layout.read_attribute::<2>(&data, &channels, uv_slot, vertex_count, version)?;

    let use_u32 = mesh.m_IndexFormat.is_some_and(|f| f.0 == 1);
    let submeshes = mesh
        .m_SubMeshes
        .iter()
        .map(|sm| submesh_triangles(&mesh.m_IndexBuffer, sm, use_u32, vertex_count))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .filter(|tris| !tris.is_empty())
        .collect::<Vec<_>>();
    if submeshes.is_empty() {
        return Err(Error::Unsupported(format!(
            "mesh '{}' has no triangle sub-meshes",
            mesh.m_Name
        )));
    }

    Ok(MeshGeometry {
        name: mesh.m_Name,
        positions,
        normals,
        uvs,
        submeshes,
    })
}

struct StreamLayout {
    /// (byte offset of stream start, stride) per stream index.
    streams: Vec<(u64, u64)>,
}

impl StreamLayout {
    /// Unity lays streams out back to back, each aligned to 16 bytes, with a
    /// stride equal to the sum of the sizes of the channels in that stream.
    fn compute(
        channels: &[ChannelInfo],
        vertex_count: u64,
        version: (u16, u16, u16),
    ) -> Result<Self> {
        let stream_count = channels
            .iter()
            .filter(|c| c.dimension.0 & 0xf != 0)
            .map(|c| c.stream.0)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| Error::malformed("stream index overflow"))?;
        if stream_count > 16 {
            return Err(Error::malformed(format!("{stream_count} vertex streams")));
        }
        let mut streams = Vec::new();
        let mut offset: u64 = 0;
        for s in 0..stream_count {
            let mut stride: u64 = 0;
            for c in channels.iter().filter(|c| c.stream.0 == s) {
                let dim = c.dimension.0 & 0xf;
                if dim == 0 {
                    continue;
                }
                let comp = component(c.format.0, version).ok_or_else(|| {
                    Error::Unsupported(format!("vertex channel format {}", c.format.0))
                })?;
                stride = stride
                    .checked_add(dim * comp.size())
                    .ok_or_else(|| Error::malformed("stride overflow"))?;
            }
            streams.push((offset, stride));
            offset = vertex_count
                .checked_mul(stride)
                .and_then(|n| n.checked_add(offset))
                .and_then(|n| n.checked_add(15))
                .map(|n| n & !15)
                .ok_or_else(|| Error::malformed("vertex data size overflow"))?;
        }
        Ok(StreamLayout { streams })
    }

    fn read_attribute<const N: usize>(
        &self,
        data: &[u8],
        channels: &[ChannelInfo],
        slot: usize,
        vertex_count: u64,
        version: (u16, u16, u16),
    ) -> Result<Option<Vec<[f32; N]>>> {
        let Some(ch) = channels.get(slot) else {
            return Ok(None);
        };
        let dim = ch.dimension.0 & 0xf;
        if dim == 0 {
            return Ok(None);
        }
        let comp = component(ch.format.0, version)
            .ok_or_else(|| Error::Unsupported(format!("vertex channel format {}", ch.format.0)))?;
        let &(stream_offset, stride) = usize::try_from(ch.stream.0)
            .ok()
            .and_then(|s| self.streams.get(s))
            .ok_or_else(|| Error::malformed("channel references unknown stream"))?;

        // Bounds-check the whole attribute up front: the last element must
        // end inside `data`.
        let used = (N as u64).min(dim) * comp.size();
        let last_end = vertex_count
            .checked_sub(1)
            .and_then(|v| v.checked_mul(stride))
            .and_then(|n| n.checked_add(stream_offset))
            .and_then(|n| n.checked_add(ch.offset.0))
            .and_then(|n| n.checked_add(used))
            .ok_or_else(|| Error::malformed("vertex attribute offset overflow"))?;
        if last_end > data.len() as u64 {
            return Err(Error::malformed(format!(
                "vertex data too short: attribute needs {last_end} bytes, have {}",
                data.len()
            )));
        }

        let count = usize::try_from(vertex_count).map_err(|_| Error::malformed("vertex count"))?;
        let mut out = Vec::with_capacity(count);
        for v in 0..vertex_count {
            let base = stream_offset + v * stride + ch.offset.0;
            let mut value = [0f32; N];
            for (i, slot_value) in value
                .iter_mut()
                .enumerate()
                .take(dim.min(N as u64) as usize)
            {
                let at = usize::try_from(base + i as u64 * comp.size())
                    .map_err(|_| Error::malformed("offset overflow"))?;
                let bytes = data
                    .get(at..)
                    .ok_or_else(|| Error::malformed("vertex read out of bounds"))?;
                *slot_value = comp
                    .read(bytes)
                    .ok_or_else(|| Error::malformed("vertex read out of bounds"))?;
            }
            out.push(value);
        }
        Ok(Some(out))
    }
}

fn submesh_triangles(
    index_buffer: &[u8],
    sm: &SubMesh,
    use_u32: bool,
    vertex_count: u64,
) -> Result<Vec<u32>> {
    let topology = sm.topology.map(|t| t.0).unwrap_or(0);
    let index_size: u64 = if use_u32 { 4 } else { 2 };
    let start = sm.firstByte.0;
    let len = sm
        .indexCount
        .0
        .checked_mul(index_size)
        .ok_or_else(|| Error::malformed("index count overflow"))?;
    let end = start
        .checked_add(len)
        .ok_or_else(|| Error::malformed("index range overflow"))?;
    let bytes = usize::try_from(start)
        .ok()
        .zip(usize::try_from(end).ok())
        .and_then(|(s, e)| index_buffer.get(s..e))
        .ok_or_else(|| {
            Error::malformed(format!(
                "sub-mesh index range {start}..{end} outside index buffer ({} bytes)",
                index_buffer.len()
            ))
        })?;
    let base = sm.baseVertex.map(|b| b.0).unwrap_or(0);

    let raw: Vec<u64> = if use_u32 {
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u64::from(u32::from_le_bytes(*c)))
            .collect()
    } else {
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u64::from(u16::from_le_bytes(*c)))
            .collect()
    };
    let resolved = raw
        .into_iter()
        .map(|i| {
            let idx = i
                .checked_add(base)
                .filter(|&idx| idx < vertex_count)
                .ok_or_else(|| {
                    Error::malformed(format!(
                        "index {i} + base {base} >= vertex count {vertex_count}"
                    ))
                })?;
            u32::try_from(idx).map_err(|_| Error::malformed("index exceeds u32"))
        })
        .collect::<Result<Vec<u32>>>()?;

    Ok(match topology {
        // Triangles
        0 => {
            let mut tris = resolved;
            tris.truncate(tris.len() - tris.len() % 3);
            tris
        }
        // Triangle strip (deprecated but still found in old content)
        1 => strip_to_triangles(&resolved),
        // Quads
        2 => resolved
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|q| [q[0], q[1], q[2], q[0], q[2], q[3]])
            .collect(),
        // Lines, line strips, points: no surface to export.
        _ => Vec::new(),
    })
}

fn strip_to_triangles(strip: &[u32]) -> Vec<u32> {
    let mut out = Vec::new();
    for (i, w) in strip.windows(3).enumerate() {
        let (a, b, c) = (w[0], w[1], w[2]);
        if a == b || b == c || a == c {
            continue; // degenerate stitch
        }
        if i % 2 == 0 {
            out.extend_from_slice(&[a, b, c]);
        } else {
            out.extend_from_slice(&[a, c, b]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(stream: u64, offset: u64, format: u64, dimension: u64) -> ChannelInfo {
        ChannelInfo {
            stream: FlexU64(stream),
            offset: FlexU64(offset),
            format: FlexU64(format),
            dimension: FlexU64(dimension),
        }
    }

    #[test]
    fn stream_layout_matches_unity_2020() {
        // Layout observed in a Unity 2020.3 build: pos f32x3, normal f16x4
        // (dimension byte 52 -> 4), tangent f16x4, uv0 f16x2 = 28+4 = 32 B.
        let mut channels = vec![ch(0, 0, 0, 0); 14];
        channels[0] = ch(0, 0, 0, 3);
        channels[1] = ch(0, 12, 1, 52);
        channels[2] = ch(0, 20, 1, 4);
        channels[4] = ch(0, 28, 1, 2);
        let layout = StreamLayout::compute(&channels, 10, (2020, 3, 15)).expect("valid layout");
        assert_eq!(layout.streams, vec![(0, 32)]);
    }

    #[test]
    fn reads_attributes_and_rejects_short_data() {
        let channels = vec![ch(0, 0, 0, 3)];
        let mut data = Vec::new();
        for v in [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0] {
            data.extend_from_slice(&v.to_le_bytes());
        }
        let layout = StreamLayout::compute(&channels, 2, (2020, 1, 0)).expect("valid");
        let pos = layout
            .read_attribute::<3>(&data, &channels, 0, 2, (2020, 1, 0))
            .expect("in bounds")
            .expect("present");
        assert_eq!(pos, vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]);
        assert!(layout
            .read_attribute::<3>(&data[..20], &channels, 0, 2, (2020, 1, 0))
            .is_err());
    }

    #[test]
    fn index_bounds_are_checked() {
        let sm = SubMesh {
            firstByte: FlexU64(0),
            indexCount: FlexU64(3),
            topology: None,
            baseVertex: None,
        };
        let ib: Vec<u8> = [0u16, 1, 2].iter().flat_map(|i| i.to_le_bytes()).collect();
        assert_eq!(
            submesh_triangles(&ib, &sm, false, 3).expect("valid"),
            vec![0, 1, 2]
        );
        assert!(submesh_triangles(&ib, &sm, false, 2).is_err());
        assert!(submesh_triangles(&ib[..4], &sm, false, 3).is_err());
    }

    #[test]
    fn strips_convert() {
        assert_eq!(strip_to_triangles(&[0, 1, 2, 3]), vec![0, 1, 2, 1, 3, 2]);
    }
}
