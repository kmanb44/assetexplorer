//! `Mesh` → positions / normals / UVs / triangle lists.

use super::common::{FlexI64, FlexU64, StreamingInfo, f16_to_f32};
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
    m_CompressedMesh: Option<CompressedMesh>,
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
    /// One triangle list per sub-mesh, indices into the vertex arrays (empty
    /// for non-triangle sub-meshes, so indices match the renderer's materials).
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
    let use_u32 = mesh.m_IndexFormat.is_some_and(|f| f.0 == 1);
    let compressed = mesh.m_MeshCompression.is_some_and(|c| c.0 != 0)
        && mesh
            .m_CompressedMesh
            .as_ref()
            .is_some_and(|c| c.m_Vertices.m_NumItems.0 > 0);
    if compressed {
        let cm = mesh
            .m_CompressedMesh
            .as_ref()
            .ok_or_else(|| Error::malformed("compressed mesh without m_CompressedMesh"))?;
        let unpacked = decompress(cm)?;
        let index_bytes = repack_indices(&unpacked.indices, use_u32)?;
        let vertex_count = unpacked.positions.len() as u64;
        let submeshes = collect_submeshes(
            &mesh.m_SubMeshes,
            &index_bytes,
            use_u32,
            vertex_count,
            &mesh.m_Name,
        )?;
        return Ok(MeshGeometry {
            name: mesh.m_Name,
            positions: unpacked.positions,
            normals: unpacked.normals,
            uvs: unpacked.uvs,
            submeshes,
        });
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

    let submeshes = collect_submeshes(
        &mesh.m_SubMeshes,
        &mesh.m_IndexBuffer,
        use_u32,
        vertex_count,
        &mesh.m_Name,
    )?;

    Ok(MeshGeometry {
        name: mesh.m_Name,
        positions,
        normals,
        uvs,
        submeshes,
    })
}

fn collect_submeshes(
    submeshes: &[SubMesh],
    index_buffer: &[u8],
    use_u32: bool,
    vertex_count: u64,
    name: &str,
) -> Result<Vec<Vec<u32>>> {
    // Empty (e.g. line/point) sub-meshes are kept as empty lists so that
    // sub-mesh `i` still lines up with renderer material `i`.
    let out = submeshes
        .iter()
        .map(|sm| submesh_triangles(index_buffer, sm, use_u32, vertex_count))
        .collect::<Result<Vec<_>>>()?;
    if out.iter().all(Vec::is_empty) {
        return Err(Error::Unsupported(format!(
            "mesh '{name}' has no triangle sub-meshes"
        )));
    }
    Ok(out)
}

/// Unity's `PackedBitVector`: `m_NumItems` values of `m_BitSize` bits each,
/// packed LSB-first; floats are quantized over `[m_Start, m_Start+m_Range]`.
#[derive(Deserialize, Default, Clone)]
#[allow(non_snake_case)]
struct PackedBitVector {
    m_NumItems: FlexU64,
    m_Range: Option<f32>,
    m_Start: Option<f32>,
    m_Data: Vec<u8>,
    m_BitSize: FlexU64,
}

impl PackedBitVector {
    /// Unpack `count` raw integers starting at item `start`.
    fn unpack_ints(&self, start: u64, count: u64) -> Result<Vec<u32>> {
        let bits = self.m_BitSize.0;
        if bits > 32 {
            return Err(Error::malformed(format!("PackedBitVector bit size {bits}")));
        }
        let end_item = start
            .checked_add(count)
            .filter(|&e| e <= self.m_NumItems.0)
            .ok_or_else(|| Error::malformed("PackedBitVector read past m_NumItems"))?;
        let needed_bits = end_item
            .checked_mul(bits)
            .ok_or_else(|| Error::malformed("PackedBitVector size overflow"))?;
        if needed_bits > (self.m_Data.len() as u64).saturating_mul(8) {
            return Err(Error::malformed("PackedBitVector data too short"));
        }
        if count > MAX_VERTICES * 4 {
            return Err(Error::malformed("PackedBitVector item count exceeds limit"));
        }
        let mut out = Vec::with_capacity(count as usize);
        let mut bit_pos = start * bits;
        for _ in 0..count {
            let mut value: u64 = 0;
            let mut got = 0u64;
            while got < bits {
                let byte = *self
                    .m_Data
                    .get((bit_pos / 8) as usize)
                    .ok_or_else(|| Error::malformed("PackedBitVector data too short"))?;
                let offset = bit_pos % 8;
                let take = (bits - got).min(8 - offset);
                let chunk = (u64::from(byte) >> offset) & ((1u64 << take) - 1);
                value |= chunk << got;
                got += take;
                bit_pos += take;
            }
            out.push(value as u32);
        }
        Ok(out)
    }

    /// Unpack `count` quantized floats starting at item `start`.
    fn unpack_floats(&self, start: u64, count: u64) -> Result<Vec<f32>> {
        let bits = self.m_BitSize.0;
        let max = if bits == 0 {
            1.0
        } else {
            ((1u64 << bits) - 1) as f64
        };
        let range = f64::from(self.m_Range.unwrap_or(0.0));
        let base = f64::from(self.m_Start.unwrap_or(0.0));
        Ok(self
            .unpack_ints(start, count)?
            .into_iter()
            .map(|x| (f64::from(x) * range / max + base) as f32)
            .collect())
    }
}

#[derive(Deserialize, Default, Clone)]
#[allow(non_snake_case)]
struct CompressedMesh {
    m_Vertices: PackedBitVector,
    #[serde(default)]
    m_UV: PackedBitVector,
    #[serde(default)]
    m_Normals: PackedBitVector,
    #[serde(default)]
    m_NormalSigns: PackedBitVector,
    #[serde(default)]
    m_Triangles: PackedBitVector,
    m_UVInfo: Option<FlexU64>,
}

struct Unpacked {
    positions: Vec<[f32; 3]>,
    normals: Option<Vec<[f32; 3]>>,
    uvs: Option<Vec<[f32; 2]>>,
    indices: Vec<u32>,
}

/// Decode `m_CompressedMesh` (positions, UV0, normals, triangle indices).
fn decompress(cm: &CompressedMesh) -> Result<Unpacked> {
    let vertex_count = cm.m_Vertices.m_NumItems.0 / 3;
    if vertex_count == 0 || vertex_count > MAX_VERTICES {
        return Err(Error::malformed(format!(
            "compressed mesh vertex count {vertex_count}"
        )));
    }
    let positions: Vec<[f32; 3]> = cm
        .m_Vertices
        .unpack_floats(0, vertex_count * 3)?
        .as_chunks::<3>()
        .0
        .to_vec();

    let uvs = if cm.m_UV.m_NumItems.0 == 0 {
        None
    } else {
        let info = cm.m_UVInfo.map(|i| i.0).unwrap_or(0);
        if info == 0 {
            // Older layout: UV0 then UV1, 2 floats each.
            Some(
                cm.m_UV
                    .unpack_floats(0, vertex_count * 2)?
                    .as_chunks::<2>()
                    .0
                    .to_vec(),
            )
        } else {
            // 4 bits per channel: bit 2 = present, bits 0-1 = dimension - 1.
            // UV0 is channel 0; it starts at item 0 when present.
            let bits0 = info & 0xf;
            if bits0 & 0x4 == 0 {
                None
            } else {
                let dim = 1 + (bits0 & 0x3);
                let values = cm.m_UV.unpack_floats(0, vertex_count * dim)?;
                Some(
                    values
                        .chunks_exact(dim as usize)
                        .map(|c| [c[0], c.get(1).copied().unwrap_or(0.0)])
                        .collect(),
                )
            }
        }
    };

    let normals = if cm.m_Normals.m_NumItems.0 == 0 {
        None
    } else {
        let xy = cm.m_Normals.unpack_floats(0, vertex_count * 2)?;
        let signs = cm.m_NormalSigns.unpack_ints(0, vertex_count)?;
        Some(
            xy.as_chunks::<2>()
                .0
                .iter()
                .zip(signs)
                .map(|(&[x, y], sign)| {
                    let zz = 1.0 - x * x - y * y;
                    let (x, y, z) = if zz >= 0.0 {
                        (x, y, zz.sqrt())
                    } else {
                        let len = (x * x + y * y).sqrt().max(f32::EPSILON);
                        (x / len, y / len, 0.0)
                    };
                    [x, y, if sign == 0 { -z } else { z }]
                })
                .collect(),
        )
    };

    let indices = cm.m_Triangles.unpack_ints(0, cm.m_Triangles.m_NumItems.0)?;
    Ok(Unpacked {
        positions,
        normals,
        uvs,
        indices,
    })
}

/// Turn unpacked index values back into the byte layout sub-meshes address
/// (`firstByte` counts 2- or 4-byte indices).
fn repack_indices(indices: &[u32], use_u32: bool) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(indices.len() * if use_u32 { 4 } else { 2 });
    for &i in indices {
        if use_u32 {
            out.extend_from_slice(&i.to_le_bytes());
        } else {
            let v = u16::try_from(i).map_err(|_| Error::malformed("16-bit index out of range"))?;
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    Ok(out)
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
        assert!(
            layout
                .read_attribute::<3>(&data[..20], &channels, 0, 2, (2020, 1, 0))
                .is_err()
        );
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

    /// Pack values LSB-first, `bits` each (inverse of `unpack_ints`).
    fn pack(values: &[u32], bits: u64) -> PackedBitVector {
        let mut data = vec![0u8; (values.len() as u64 * bits).div_ceil(8) as usize];
        let mut pos = 0u64;
        for &v in values {
            for b in 0..bits {
                if (u64::from(v) >> b) & 1 == 1 {
                    data[(pos / 8) as usize] |= 1 << (pos % 8);
                }
                pos += 1;
            }
        }
        PackedBitVector {
            m_NumItems: FlexU64(values.len() as u64),
            m_Range: None,
            m_Start: None,
            m_Data: data,
            m_BitSize: FlexU64(bits),
        }
    }

    #[test]
    fn packed_bit_vector_roundtrip() {
        for bits in [1u64, 3, 7, 8, 11, 16, 20, 32] {
            let max = if bits == 32 {
                u32::MAX
            } else {
                (1u32 << bits) - 1
            };
            let values: Vec<u32> = (0..37u32)
                .map(|i| i.wrapping_mul(2_654_435_761) & max)
                .collect();
            let pv = pack(&values, bits);
            assert_eq!(
                pv.unpack_ints(0, values.len() as u64).expect("ok"),
                values,
                "bits={bits}"
            );
            assert_eq!(
                pv.unpack_ints(5, 3).expect("ok"),
                values[5..8],
                "offset, bits={bits}"
            );
        }
        let pv = pack(&[1, 2], 8);
        assert!(pv.unpack_ints(1, 2).is_err(), "past m_NumItems");
        let mut short = pack(&[1, 2, 3], 16);
        short.m_Data.truncate(3);
        assert!(short.unpack_ints(0, 3).is_err(), "data too short");
    }

    #[test]
    fn packed_floats_quantize() {
        let mut pv = pack(&[0, 255, 51], 8);
        pv.m_Range = Some(2.0);
        pv.m_Start = Some(-1.0);
        let f = pv.unpack_floats(0, 3).expect("ok");
        assert!((f[0] + 1.0).abs() < 1e-6 && (f[1] - 1.0).abs() < 1e-6);
        assert!((f[2] - (51.0 * 2.0 / 255.0 - 1.0)).abs() < 1e-6);
    }

    #[test]
    fn decompresses_synthetic_mesh() {
        // One triangle: positions quantized to {0, 1} over range 1.
        let mut verts = pack(&[0, 0, 0, 1, 0, 0, 0, 1, 0], 1);
        verts.m_Range = Some(1.0);
        verts.m_Start = Some(0.0);
        let mut normals = pack(&[1, 1, 1, 1, 1, 1], 1); // x=y=0.5 -> z=sqrt(0.5)
        normals.m_Range = Some(1.0);
        normals.m_Start = Some(-0.5);
        let cm = CompressedMesh {
            m_Vertices: verts,
            m_UV: PackedBitVector::default(),
            m_Normals: normals,
            m_NormalSigns: pack(&[1, 0, 1], 1),
            m_Triangles: pack(&[0, 1, 2], 2),
            m_UVInfo: None,
        };
        let u = decompress(&cm).expect("decompresses");
        assert_eq!(
            u.positions,
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]
        );
        assert_eq!(u.indices, vec![0, 1, 2]);
        let n = u.normals.expect("normals present");
        assert!((n[0][2] - 0.5f32.sqrt()).abs() < 1e-5);
        assert!(n[1][2] < 0.0, "sign bit 0 flips z");
        assert!(u.uvs.is_none());
        let bytes = repack_indices(&u.indices, false).expect("fits u16");
        let sm = SubMesh {
            firstByte: FlexU64(0),
            indexCount: FlexU64(3),
            topology: None,
            baseVertex: None,
        };
        assert_eq!(
            submesh_triangles(&bytes, &sm, false, 3).expect("ok"),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn strips_convert() {
        assert_eq!(strip_to_triangles(&[0, 1, 2, 3]), vec![0, 1, 2, 1, 3, 2]);
    }
}
