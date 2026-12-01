//! `Sprite` → PNG, cropped from its (atlas) texture.

use super::Resolver;
use super::common::{FlexI64, FlexU64};
use super::texture::{RgbaImage, TextureInfo, decode_texture};
use crate::asset_file::AssetFile;
use crate::error::{Error, Result};
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Deserialize, Clone, Copy, Default, Debug)]
pub(crate) struct PPtrData {
    #[serde(rename = "m_FileID")]
    pub file_id: FlexI64,
    #[serde(rename = "m_PathID")]
    pub path_id: FlexI64,
}

impl PPtrData {
    pub(crate) fn is_null(&self) -> bool {
        self.path_id.0 == 0
    }

    /// `(file, path_id)` this pointer refers to, if it can be resolved.
    pub(crate) fn resolve<'a>(
        &self,
        from: &'a AssetFile,
        resolver: &'a dyn Resolver,
    ) -> Option<(&'a AssetFile, i64)> {
        if self.is_null() {
            return None;
        }
        let file_id = i32::try_from(self.file_id.0).ok()?;
        resolver.resolve(from, file_id).map(|f| (f, self.path_id.0))
    }
}

#[derive(Deserialize, Clone, Copy, Default, Debug)]
struct Rectf {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Guid {
    #[serde(rename = "data[0]")]
    a: u32,
    #[serde(rename = "data[1]")]
    b: u32,
    #[serde(rename = "data[2]")]
    c: u32,
    #[serde(rename = "data[3]")]
    d: u32,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct SpriteRenderData {
    texture: PPtrData,
    textureRect: Rectf,
    settingsRaw: Option<FlexU64>,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct SpriteData {
    m_Name: String,
    m_RD: SpriteRenderData,
    m_SpriteAtlas: Option<PPtrData>,
    m_RenderDataKey: Option<(Guid, i64)>,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct SpriteAtlasData {
    texture: PPtrData,
    textureRect: Rectf,
    settingsRaw: Option<FlexU64>,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct SpriteAtlas {
    m_RenderDataMap: HashMap<(Guid, i64), SpriteAtlasData>,
}

/// Sprite packing rotation (`settingsRaw` bits 2..6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rotation {
    None,
    FlipHorizontal,
    FlipVertical,
    Rotate180,
    Rotate90,
}

impl Rotation {
    fn from_settings(raw: u64) -> Self {
        match (raw >> 2) & 0xf {
            1 => Rotation::FlipHorizontal,
            2 => Rotation::FlipVertical,
            3 => Rotation::Rotate180,
            4 => Rotation::Rotate90,
            _ => Rotation::None,
        }
    }
}

/// Decode the `Sprite` with `path_id` into its own image (top row first).
///
/// Uses the SpriteAtlas render data when the sprite is packed into an atlas.
/// Tight-packed sprites are exported as their bounding rectangle.
pub fn decode_sprite(
    file: &AssetFile,
    resolver: &dyn Resolver,
    path_id: i64,
) -> Result<(TextureInfo, RgbaImage)> {
    let info = file.object_info(path_id)?;
    let mut reader = file.open_reader()?;
    let sprite: SpriteData = file.read_object(info, &mut reader)?;

    let mut source = (
        sprite.m_RD.texture,
        sprite.m_RD.textureRect,
        sprite.m_RD.settingsRaw,
    );
    if let (Some(atlas_ptr), Some(key)) = (sprite.m_SpriteAtlas, sprite.m_RenderDataKey)
        && let Some((atlas_file, atlas_id)) = atlas_ptr.resolve(file, resolver)
    {
        let atlas_info = atlas_file.object_info(atlas_id)?;
        let mut atlas_reader = atlas_file.open_reader()?;
        let atlas: SpriteAtlas = atlas_file.read_object(atlas_info, &mut atlas_reader)?;
        if let Some(data) = atlas.m_RenderDataMap.get(&key) {
            source = (data.texture, data.textureRect, data.settingsRaw);
        }
    }
    let (texture_ptr, rect, settings) = source;
    let (tex_file, tex_id) = texture_ptr.resolve(file, resolver).ok_or_else(|| {
        Error::Unsupported(format!(
            "sprite '{}' references a texture in a file that is not loaded",
            sprite.m_Name
        ))
    })?;
    let (tex_info, atlas) = decode_texture(tex_file, tex_id)?;
    let mut image = crop(&atlas, rect)?;
    image = apply_rotation(
        image,
        Rotation::from_settings(settings.map(|s| s.0).unwrap_or(0)),
    );

    Ok((
        TextureInfo {
            name: sprite.m_Name,
            width: image.width,
            height: image.height,
            format: tex_info.format,
            format_name: tex_info.format_name,
        },
        image,
    ))
}

/// Crop `rect` (Unity texture space: origin bottom-left) out of a top-first
/// image.
fn crop(image: &RgbaImage, rect: Rectf) -> Result<RgbaImage> {
    let to_px = |v: f32| -> Result<u32> {
        if !v.is_finite() || v < 0.0 || v > 65536.0 {
            return Err(Error::malformed(format!("sprite rect value {v}")));
        }
        Ok(v.round() as u32)
    };
    let (x, y, w, h) = (
        to_px(rect.x)?,
        to_px(rect.y)?,
        to_px(rect.width)?,
        to_px(rect.height)?,
    );
    if w == 0 || h == 0 {
        return Err(Error::Unsupported("sprite has an empty rect".into()));
    }
    if x.checked_add(w).is_none_or(|r| r > image.width)
        || y.checked_add(h).is_none_or(|b| b > image.height)
    {
        return Err(Error::malformed(format!(
            "sprite rect {x},{y} {w}x{h} outside {}x{} texture",
            image.width, image.height
        )));
    }
    let top = image.height - y - h;
    let (iw, x, w) = (image.width as usize, x as usize, w as usize);
    let mut pixels = Vec::with_capacity(w * h as usize * 4);
    for row in top as usize..(top + h) as usize {
        let start = (row * iw + x) * 4;
        let line = image
            .pixels
            .get(start..start + w * 4)
            .ok_or_else(|| Error::malformed("sprite crop out of bounds"))?;
        pixels.extend_from_slice(line);
    }
    Ok(RgbaImage {
        width: w as u32,
        height: h,
        pixels,
    })
}

fn apply_rotation(image: RgbaImage, rotation: Rotation) -> RgbaImage {
    let (w, h) = (image.width as usize, image.height as usize);
    let px = |x: usize, y: usize| -> [u8; 4] {
        let i = (y * w + x) * 4;
        let mut out = [0u8; 4];
        out.copy_from_slice(&image.pixels[i..i + 4]);
        out
    };
    // Mapping from output (x, y) to source (x, y), plus output size.
    let (ow, oh): (usize, usize) = match rotation {
        Rotation::None => return image,
        Rotation::Rotate90 => (h, w),
        _ => (w, h),
    };
    let mut pixels = Vec::with_capacity(ow * oh * 4);
    for y in 0..oh {
        for x in 0..ow {
            let (sx, sy) = match rotation {
                Rotation::FlipHorizontal => (w - 1 - x, y),
                Rotation::FlipVertical => (x, h - 1 - y),
                Rotation::Rotate180 => (w - 1 - x, h - 1 - y),
                // Packed sprites stored rotated: undo with a 90° clockwise turn.
                Rotation::Rotate90 => (y, h - 1 - x),
                Rotation::None => (x, y),
            };
            pixels.extend_from_slice(&px(sx, sy));
        }
    }
    RgbaImage {
        width: ow as u32,
        height: oh as u32,
        pixels,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2x2 image, pixels tagged by their red channel: 1 2 / 3 4 (top row first).
    fn img() -> RgbaImage {
        RgbaImage {
            width: 2,
            height: 2,
            pixels: [1u8, 2, 3, 4]
                .iter()
                .flat_map(|&r| [r, 0, 0, 255])
                .collect(),
        }
    }

    fn reds(i: &RgbaImage) -> Vec<u8> {
        i.pixels.chunks(4).map(|p| p[0]).collect()
    }

    #[test]
    fn crops_from_bottom_left_origin() {
        // Bottom-left pixel (value 3) in Unity coordinates is (0,0).
        let c = crop(
            &img(),
            Rectf {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
        )
        .expect("in bounds");
        assert_eq!(reds(&c), vec![3]);
        let top_row = crop(
            &img(),
            Rectf {
                x: 0.0,
                y: 1.0,
                width: 2.0,
                height: 1.0,
            },
        )
        .expect("in bounds");
        assert_eq!(reds(&top_row), vec![1, 2]);
        assert!(
            crop(
                &img(),
                Rectf {
                    x: 1.0,
                    y: 0.0,
                    width: 2.0,
                    height: 1.0
                }
            )
            .is_err()
        );
        assert!(
            crop(
                &img(),
                Rectf {
                    x: f32::NAN,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0
                }
            )
            .is_err()
        );
    }

    #[test]
    fn rotations() {
        assert_eq!(
            reds(&apply_rotation(img(), Rotation::FlipHorizontal)),
            vec![2, 1, 4, 3]
        );
        assert_eq!(
            reds(&apply_rotation(img(), Rotation::FlipVertical)),
            vec![3, 4, 1, 2]
        );
        assert_eq!(
            reds(&apply_rotation(img(), Rotation::Rotate180)),
            vec![4, 3, 2, 1]
        );
        assert_eq!(
            reds(&apply_rotation(img(), Rotation::Rotate90)),
            vec![3, 1, 4, 2]
        );
        assert_eq!(Rotation::from_settings(4 << 2), Rotation::Rotate90);
    }
}
