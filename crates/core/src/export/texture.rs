//! `Texture2D` → RGBA8 image → PNG.

use super::common::StreamingInfo;
use crate::asset_file::AssetFile;
use crate::error::{Error, Result};
use crate::guard::contain;
use serde::{Deserialize, Serialize};
use texture2ddecoder as t2d;

/// Largest width/height we accept (Unity's own maximum is 16384).
const MAX_DIMENSION: u32 = 16384;

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct Texture2DData {
    m_Name: String,
    m_Width: i32,
    m_Height: i32,
    m_TextureFormat: i32,
    #[serde(rename = "image data")]
    image_data: Vec<u8>,
    m_StreamData: Option<StreamingInfo>,
}

/// A decoded image: tightly packed RGBA8, **top row first**.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Descriptive metadata of a decoded texture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextureInfo {
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// Unity `TextureFormat` value.
    pub format: i32,
    pub format_name: &'static str,
}

/// Decode the `Texture2D` with `path_id` into an RGBA image (Y-flipped so
/// row 0 is the top of the picture).
pub fn decode_texture(file: &AssetFile, path_id: i64) -> Result<(TextureInfo, RgbaImage)> {
    let info = file.object_info(path_id)?;
    let mut reader = file.open_reader()?;
    let tex: Texture2DData = file.read_object(info, &mut reader)?;

    if tex.m_Width == 0 || tex.m_Height == 0 {
        return Err(Error::Unsupported(format!(
            "texture '{}' is empty ({}x{}); its pixels are generated at runtime",
            tex.m_Name, tex.m_Width, tex.m_Height
        )));
    }
    let width = u32::try_from(tex.m_Width)
        .ok()
        .filter(|w| (1..=MAX_DIMENSION).contains(w))
        .ok_or_else(|| Error::malformed(format!("invalid texture width {}", tex.m_Width)))?;
    let height = u32::try_from(tex.m_Height)
        .ok()
        .filter(|h| (1..=MAX_DIMENSION).contains(h))
        .ok_or_else(|| Error::malformed(format!("invalid texture height {}", tex.m_Height)))?;

    let data = if !tex.image_data.is_empty() {
        tex.image_data
    } else {
        match &tex.m_StreamData {
            Some(stream) if stream.size.0 > 0 && !stream.path.is_empty() => {
                file.read_resource(&stream.path, stream.offset.0, stream.size.0)?
            }
            _ => return Err(Error::malformed("texture has no image data")),
        }
    };

    let crunch_is_unity = file.version_tuple() >= (2017, 3, 0);
    let mut pixels = decode_pixels(&data, width, height, tex.m_TextureFormat, crunch_is_unity)?;
    flip_vertical(&mut pixels, width, height)?;

    Ok((
        TextureInfo {
            name: tex.m_Name,
            width,
            height,
            format: tex.m_TextureFormat,
            format_name: format_name(tex.m_TextureFormat),
        },
        RgbaImage {
            width,
            height,
            pixels,
        },
    ))
}

/// Encode an RGBA image as PNG.
pub fn encode_png(image: &RgbaImage) -> Result<Vec<u8>> {
    let expected = pixel_count(image.width, image.height)?
        .checked_mul(4)
        .ok_or_else(|| Error::malformed("image size overflow"))?;
    if image.pixels.len() != expected {
        return Err(Error::Encode {
            format: "PNG",
            detail: format!(
                "expected {expected} bytes of RGBA, got {}",
                image.pixels.len()
            ),
        });
    }
    let enc_err = |e: png::EncodingError| Error::Encode {
        format: "PNG",
        detail: e.to_string(),
    };
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(enc_err)?;
    writer.write_image_data(&image.pixels).map_err(enc_err)?;
    writer.finish().map_err(enc_err)?;
    Ok(out)
}

fn pixel_count(width: u32, height: u32) -> Result<usize> {
    let w = usize::try_from(width).map_err(|_| Error::malformed("width overflow"))?;
    let h = usize::try_from(height).map_err(|_| Error::malformed("height overflow"))?;
    w.checked_mul(h)
        .ok_or_else(|| Error::malformed("pixel count overflow"))
}

/// Unity stores textures bottom row first; PNG wants top row first.
fn flip_vertical(pixels: &mut [u8], width: u32, height: u32) -> Result<()> {
    let row = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(4))
        .ok_or_else(|| Error::malformed("row size overflow"))?;
    let h = usize::try_from(height).map_err(|_| Error::malformed("height overflow"))?;
    if row == 0 || pixels.len() != row.saturating_mul(h) {
        return Err(Error::malformed("pixel buffer does not match dimensions"));
    }
    let (mut top, mut bottom) = (0usize, h.saturating_sub(1));
    while top < bottom {
        let (head, tail) = pixels.split_at_mut(bottom * row);
        let a = head
            .get_mut(top * row..(top + 1) * row)
            .ok_or_else(|| Error::malformed("row out of range"))?;
        let b = tail
            .get_mut(..row)
            .ok_or_else(|| Error::malformed("row out of range"))?;
        a.swap_with_slice(b);
        top += 1;
        bottom -= 1;
    }
    Ok(())
}

/// Human-readable name for a Unity `TextureFormat`.
pub fn format_name(format: i32) -> &'static str {
    match format {
        1 => "Alpha8",
        2 => "ARGB4444",
        3 => "RGB24",
        4 => "RGBA32",
        5 => "ARGB32",
        7 => "RGB565",
        9 => "R16",
        10 => "DXT1",
        11 => "DXT3",
        12 => "DXT5",
        13 => "RGBA4444",
        14 => "BGRA32",
        15 => "RHalf",
        16 => "RGHalf",
        17 => "RGBAHalf",
        18 => "RFloat",
        19 => "RGFloat",
        20 => "RGBAFloat",
        22 => "RGB9e5Float",
        24 => "BC6H",
        25 => "BC7",
        26 => "BC4",
        27 => "BC5",
        28 => "DXT1Crunched",
        29 => "DXT5Crunched",
        30 => "PVRTC_RGB2",
        31 => "PVRTC_RGBA2",
        32 => "PVRTC_RGB4",
        33 => "PVRTC_RGBA4",
        34 => "ETC_RGB4",
        35 => "ATC_RGB4",
        36 => "ATC_RGBA8",
        41 => "EAC_R",
        42 => "EAC_R_SIGNED",
        43 => "EAC_RG",
        44 => "EAC_RG_SIGNED",
        45 => "ETC2_RGB",
        46 => "ETC2_RGBA1",
        47 => "ETC2_RGBA8",
        48 | 54 | 66 => "ASTC_4x4",
        49 | 55 | 67 => "ASTC_5x5",
        50 | 56 | 68 => "ASTC_6x6",
        51 | 57 | 69 => "ASTC_8x8",
        52 | 58 | 70 => "ASTC_10x10",
        53 | 59 | 71 => "ASTC_12x12",
        62 => "RG16",
        63 => "R8",
        64 => "ETC_RGB4Crunched",
        65 => "ETC2_RGBA8Crunched",
        _ => "Unknown",
    }
}

type BlockDecoder = fn(&[u8], usize, usize, &mut [u32]) -> std::result::Result<(), &'static str>;

/// Decode mip level 0 of `data` into RGBA8 (bottom row first, as stored).
pub(crate) fn decode_pixels(
    data: &[u8],
    width: u32,
    height: u32,
    format: i32,
    crunch_is_unity: bool,
) -> Result<Vec<u8>> {
    let count = pixel_count(width, height)?;
    if let Some(pixels) = decode_raw(data, count, format)? {
        return Ok(pixels);
    }

    let decoder: Option<BlockDecoder> = match format {
        10 => Some(t2d::decode_bc1),
        11 => Some(t2d::decode_bc2),
        12 => Some(t2d::decode_bc3),
        24 => Some(t2d::decode_bc6_unsigned),
        25 => Some(t2d::decode_bc7),
        26 => Some(t2d::decode_bc4),
        27 => Some(t2d::decode_bc5),
        28 | 29 if crunch_is_unity => Some(t2d::decode_unity_crunch),
        28 | 29 => Some(t2d::decode_crunch),
        64 | 65 => Some(t2d::decode_unity_crunch),
        30 | 31 => Some(t2d::decode_pvrtc_2bpp),
        32 | 33 => Some(t2d::decode_pvrtc_4bpp),
        34 => Some(t2d::decode_etc1),
        35 => Some(t2d::decode_atc_rgb4),
        36 => Some(t2d::decode_atc_rgba8),
        41 => Some(t2d::decode_eacr),
        42 => Some(t2d::decode_eacr_signed),
        43 => Some(t2d::decode_eacrg),
        44 => Some(t2d::decode_eacrg_signed),
        45 => Some(t2d::decode_etc2_rgb),
        46 => Some(t2d::decode_etc2_rgba1),
        47 => Some(t2d::decode_etc2_rgba8),
        _ => None,
    };
    let astc_block = match format {
        48 | 54 | 66 => Some(4),
        49 | 55 | 67 => Some(5),
        50 | 56 | 68 => Some(6),
        51 | 57 | 69 => Some(8),
        52 | 58 | 70 => Some(10),
        53 | 59 | 71 => Some(12),
        _ => None,
    };
    if decoder.is_none() && astc_block.is_none() {
        return Err(Error::Unsupported(format!(
            "texture format {} ({format})",
            format_name(format)
        )));
    }

    let w = usize::try_from(width).map_err(|_| Error::malformed("width overflow"))?;
    let h = usize::try_from(height).map_err(|_| Error::malformed("height overflow"))?;
    let mut buf = vec![0u32; count];
    contain("texture decoder", || {
        let result = match (decoder, astc_block) {
            (Some(decode), _) => decode(data, w, h, &mut buf),
            (None, Some(block)) => t2d::decode_astc(data, w, h, block, block, &mut buf),
            (None, None) => Err("no decoder"),
        };
        result.map_err(|e| Error::malformed(format!("{}: {e}", format_name(format))))
    })?;

    // texture2ddecoder packs pixels as little-endian BGRA in a u32.
    let mut out = Vec::with_capacity(count.saturating_mul(4));
    for px in buf {
        let [b, g, r, a] = px.to_le_bytes();
        out.extend_from_slice(&[r, g, b, a]);
    }
    Ok(out)
}

/// Uncompressed formats. `Ok(None)` means "not a raw format".
fn decode_raw(data: &[u8], count: usize, format: i32) -> Result<Option<Vec<u8>>> {
    let bpp: usize = match format {
        1 | 63 => 1,
        2 | 7 | 9 | 13 | 15 | 62 => 2,
        3 => 3,
        4 | 5 | 14 | 16 | 18 => 4,
        19 => 8,
        17 => 8,
        20 => 16,
        _ => return Ok(None),
    };
    let needed = count
        .checked_mul(bpp)
        .ok_or_else(|| Error::malformed("image size overflow"))?;
    let src = data.get(..needed).ok_or_else(|| {
        Error::malformed(format!(
            "{}: need {needed} bytes, have {}",
            format_name(format),
            data.len()
        ))
    })?;

    let u16_at = |c: &[u8], i: usize| -> u16 {
        u16::from_le_bytes([
            c.get(i).copied().unwrap_or(0),
            c.get(i + 1).copied().unwrap_or(0),
        ])
    };
    let f32_at = |c: &[u8], i: usize| -> f32 {
        let mut b = [0u8; 4];
        if let Some(s) = c.get(i..i + 4) {
            b.copy_from_slice(s);
        }
        f32::from_le_bytes(b)
    };
    let unit = |v: f32| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };
    let half = |c: &[u8], i: usize| unit(super::common::f16_to_f32(u16_at(c, i)));
    let x4 = |v: u16| -> u8 { ((v & 0xf) as u8) * 17 };

    let mut out = Vec::with_capacity(count.saturating_mul(4));
    for c in src.chunks_exact(bpp) {
        let px: [u8; 4] = match format {
            1 => [255, 255, 255, c[0]],
            63 => [c[0], 0, 0, 255],
            2 => {
                let v = u16_at(c, 0);
                [x4(v >> 8), x4(v >> 4), x4(v), x4(v >> 12)]
            }
            13 => {
                let v = u16_at(c, 0);
                [x4(v >> 12), x4(v >> 8), x4(v >> 4), x4(v)]
            }
            7 => {
                let v = u16_at(c, 0);
                let r = ((v >> 11) & 0x1f) as u8;
                let g = ((v >> 5) & 0x3f) as u8;
                let b = (v & 0x1f) as u8;
                [
                    (r << 3) | (r >> 2),
                    (g << 2) | (g >> 4),
                    (b << 3) | (b >> 2),
                    255,
                ]
            }
            9 => [(u16_at(c, 0) >> 8) as u8, 0, 0, 255],
            62 => [c[0], c[1], 0, 255],
            3 => [c[0], c[1], c[2], 255],
            4 => [c[0], c[1], c[2], c[3]],
            5 => [c[1], c[2], c[3], c[0]],
            14 => [c[2], c[1], c[0], c[3]],
            15 => [half(c, 0), 0, 0, 255],
            16 => [half(c, 0), half(c, 2), 0, 255],
            17 => [half(c, 0), half(c, 2), half(c, 4), half(c, 6)],
            18 => [unit(f32_at(c, 0)), 0, 0, 255],
            19 => [unit(f32_at(c, 0)), unit(f32_at(c, 4)), 0, 255],
            20 => [
                unit(f32_at(c, 0)),
                unit(f32_at(c, 4)),
                unit(f32_at(c, 8)),
                unit(f32_at(c, 12)),
            ],
            _ => return Ok(None),
        };
        out.extend_from_slice(&px);
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flips_rows() {
        // 1x3 image, rows: R, G, B (bottom to top as stored).
        let mut px = vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255];
        flip_vertical(&mut px, 1, 3).expect("valid buffer");
        assert_eq!(px, vec![0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn raw_formats() {
        let argb = decode_pixels(&[9, 1, 2, 3], 1, 1, 5, true).expect("ARGB32 decodes");
        assert_eq!(argb, vec![1, 2, 3, 9]);
        let a8 = decode_pixels(&[7], 1, 1, 1, true).expect("Alpha8 decodes");
        assert_eq!(a8, vec![255, 255, 255, 7]);
        let rgb565 = decode_pixels(&0xF800u16.to_le_bytes(), 1, 1, 7, true).expect("RGB565");
        assert_eq!(rgb565, vec![255, 0, 0, 255]);
    }

    #[test]
    fn short_data_is_error() {
        assert!(decode_pixels(&[1, 2, 3], 2, 2, 4, true).is_err());
        assert!(decode_pixels(&[0; 4], 8, 8, 10, true).is_err());
        assert!(decode_pixels(&[0; 64], 8, 8, 9999, true).is_err());
        // Garbage crunch data must not panic.
        assert!(decode_pixels(&[0xAB; 64], 8, 8, 29, true).is_err());
    }

    #[test]
    fn dxt1_block_decodes() {
        // One BC1 block: color0 = white, color1 = black, all indices 0.
        let block = [0xFF, 0xFF, 0x00, 0x00, 0, 0, 0, 0];
        let px = decode_pixels(&block, 4, 4, 10, true).expect("BC1 decodes");
        assert_eq!(px.len(), 64);
        assert!(px.chunks(4).all(|p| p == [255, 255, 255, 255]));
    }

    #[test]
    fn png_roundtrip_header() {
        let img = RgbaImage {
            width: 2,
            height: 1,
            pixels: vec![0; 8],
        };
        let png = encode_png(&img).expect("encodes");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }
}
