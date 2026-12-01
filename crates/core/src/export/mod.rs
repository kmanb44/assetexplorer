//! Asset exporters and batch export.

pub mod audio;
mod common;
pub mod gltf;
pub mod mesh;
pub mod texture;

use crate::asset_file::{class_name, AssetFile};
use crate::error::{Error, Result};
use crate::inspect::{Catalog, ObjectEntry};
use common::sanitize_file_name;
use rayon::prelude::*;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Unity class IDs we know how to export.
pub const CLASS_TEXTURE2D: i32 = 28;
pub const CLASS_MESH: i32 = 43;
pub const CLASS_AUDIOCLIP: i32 = 83;

/// What an exportable object becomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ExportKind {
    /// `Texture2D` → `.png`
    Texture,
    /// `AudioClip` → `.ogg` / `.wav`
    Audio,
    /// `Mesh` → `.glb`
    Mesh,
}

impl ExportKind {
    /// The exporter for a class ID, if there is one.
    pub fn for_class(class_id: i32) -> Option<Self> {
        match class_id {
            CLASS_TEXTURE2D => Some(ExportKind::Texture),
            CLASS_AUDIOCLIP => Some(ExportKind::Audio),
            CLASS_MESH => Some(ExportKind::Mesh),
            _ => None,
        }
    }
}

/// A file written by an export.
#[derive(Debug, Clone, Serialize)]
pub struct ExportedFile {
    pub path: PathBuf,
    pub kind: ExportKind,
    pub source: String,
    pub path_id: i64,
}

/// An object that could not be exported.
#[derive(Debug, Clone, Serialize)]
pub struct ExportFailure {
    pub source: String,
    pub path_id: i64,
    pub class_name: String,
    pub name: Option<String>,
    pub message: String,
}

/// Outcome of a batch export.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ExportReport {
    pub exported: Vec<ExportedFile>,
    pub failed: Vec<ExportFailure>,
    /// Objects whose class has no exporter.
    pub skipped: usize,
}

/// Encode one object into its output format, in memory.
///
/// Returns `(object name, file extension, bytes)`.
pub fn encode_object(
    file: &AssetFile,
    path_id: i64,
    kind: ExportKind,
) -> Result<(String, &'static str, Vec<u8>)> {
    match kind {
        ExportKind::Texture => {
            let (info, image) = texture::decode_texture(file, path_id)?;
            Ok((info.name, "png", texture::encode_png(&image)?))
        }
        ExportKind::Audio => {
            let clip = audio::extract_audio(file, path_id)?;
            Ok((clip.name, clip.container.extension(), clip.bytes))
        }
        ExportKind::Mesh => {
            let geometry = mesh::extract_mesh(file, path_id)?;
            let glb = gltf::write_glb(&geometry)?;
            Ok((geometry.name, "glb", glb))
        }
    }
}

/// Export one object to
/// `out_dir/<source file>/<ClassName>/<name>_<path_id>.<ext>`.
pub fn export_object(file: &AssetFile, path_id: i64, out_dir: &Path) -> Result<ExportedFile> {
    let class_id = file.object_info(path_id)?.m_ClassID.0;
    let kind = ExportKind::for_class(class_id).ok_or_else(|| {
        Error::Unsupported(format!("no exporter for class {}", class_name(class_id)))
    })?;
    let (name, ext, bytes) = encode_object(file, path_id, kind)?;

    let source_dir = sanitize_file_name(
        file.label()
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(file.label()),
    );
    let dir = out_dir.join(source_dir).join(class_name(class_id));
    std::fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
    let path = dir.join(format!("{}_{}.{}", sanitize_file_name(&name), path_id, ext));
    std::fs::write(&path, &bytes).map_err(|e| Error::io(&path, e))?;

    Ok(ExportedFile {
        path,
        kind,
        source: file.label().to_owned(),
        path_id,
    })
}

/// Export `entries` (typically [`Catalog::objects`], filtered) in parallel.
/// Entries without an exporter are counted in [`ExportReport::skipped`].
pub fn export_entries(catalog: &Catalog, entries: &[ObjectEntry], out_dir: &Path) -> ExportReport {
    let (exportable, skipped): (Vec<&ObjectEntry>, Vec<&ObjectEntry>) = entries
        .iter()
        .partition(|e| ExportKind::for_class(e.class_id).is_some());

    let results: Vec<std::result::Result<ExportedFile, ExportFailure>> = exportable
        .par_iter()
        .map(|entry| {
            let result = catalog
                .files
                .get(entry.file_index)
                .ok_or_else(|| Error::malformed("entry refers to unknown file"))
                .and_then(|file| export_object(file, entry.path_id, out_dir));
            result.map_err(|e| ExportFailure {
                source: entry.source.clone(),
                path_id: entry.path_id,
                class_name: entry.class_name.clone(),
                name: entry.name.clone(),
                message: e.to_string(),
            })
        })
        .collect();

    let mut report = ExportReport {
        skipped: skipped.len(),
        ..Default::default()
    };
    for r in results {
        match r {
            Ok(f) => report.exported.push(f),
            Err(f) => report.failed.push(f),
        }
    }
    report.exported.sort_by(|a, b| a.path.cmp(&b.path));
    report
}
