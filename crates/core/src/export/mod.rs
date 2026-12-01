//! Asset exporters and batch export.

pub mod audio;
mod common;
pub mod dump;
pub mod fsb5;
pub mod gltf;
pub mod mesh;
pub mod sprite;
pub mod texture;

use crate::asset_file::{AssetFile, class_name};
use crate::error::{Error, Result};
use crate::inspect::{Catalog, ObjectEntry};
use crate::progress::Progress;
use common::sanitize_file_name;
use rayon::prelude::*;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Unity class IDs with dedicated exporters.
pub const CLASS_TEXTURE2D: i32 = 28;
pub const CLASS_MESH: i32 = 43;
pub const CLASS_SHADER: i32 = 48;
pub const CLASS_TEXTASSET: i32 = 49;
pub const CLASS_AUDIOCLIP: i32 = 83;
pub const CLASS_MONOBEHAVIOUR: i32 = 114;
pub const CLASS_SPRITE: i32 = 213;

/// Finds the file a PPtr's `m_FileID` refers to.
pub trait Resolver: Sync {
    /// The file that `file_id` (as stored in a PPtr inside `from`) names.
    /// `0` means `from` itself.
    fn resolve<'a>(&'a self, from: &'a AssetFile, file_id: i32) -> Option<&'a AssetFile>;
}

/// Resolves only same-file references (`m_FileID == 0`).
pub struct SingleFile;

impl Resolver for SingleFile {
    fn resolve<'a>(&'a self, from: &'a AssetFile, file_id: i32) -> Option<&'a AssetFile> {
        (file_id == 0).then_some(from)
    }
}

impl Resolver for Catalog {
    fn resolve<'a>(&'a self, from: &'a AssetFile, file_id: i32) -> Option<&'a AssetFile> {
        if file_id == 0 {
            return Some(from);
        }
        let name = from.external_file_name(file_id)?;
        self.files
            .iter()
            .find(|f| f.file_name().eq_ignore_ascii_case(name))
    }
}

/// What an exportable object becomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ExportKind {
    /// `Texture2D` → `.png`
    Texture,
    /// `AudioClip` → `.ogg` / `.wav`
    Audio,
    /// `Mesh` → `.glb`
    Mesh,
    /// `Sprite` → `.png` (cropped from its texture/atlas)
    Sprite,
    /// `TextAsset` → `.txt` / `.json` / `.bytes`
    Text,
    /// `Shader` → `.shader` (source) or `.shader.json` (TypeTree dump)
    Shader,
    /// Any object → `.json` TypeTree dump
    Json,
}

impl ExportKind {
    /// The dedicated exporter for a class ID, if there is one
    /// (`MonoBehaviour` dumps to JSON by default).
    pub fn for_class(class_id: i32) -> Option<Self> {
        match class_id {
            CLASS_TEXTURE2D => Some(ExportKind::Texture),
            CLASS_AUDIOCLIP => Some(ExportKind::Audio),
            CLASS_MESH => Some(ExportKind::Mesh),
            CLASS_SPRITE => Some(ExportKind::Sprite),
            CLASS_TEXTASSET => Some(ExportKind::Text),
            CLASS_SHADER => Some(ExportKind::Shader),
            CLASS_MONOBEHAVIOUR => Some(ExportKind::Json),
            _ => None,
        }
    }

    /// Exporter for a class under `options`.
    pub fn select(class_id: i32, options: &ExportOptions) -> Option<Self> {
        Self::for_class(class_id).or(options.json_for_other_classes.then_some(ExportKind::Json))
    }
}

/// Batch export settings.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExportOptions {
    /// Dump objects without a dedicated exporter (GameObject, Material, ...)
    /// to JSON instead of skipping them.
    pub json_for_other_classes: bool,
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
    /// The export was cancelled before finishing.
    pub cancelled: bool,
}

/// Encode one object into its output format, in memory.
///
/// Returns `(object name, file extension, bytes)`.
pub fn encode_object(
    file: &AssetFile,
    resolver: &dyn Resolver,
    path_id: i64,
    kind: ExportKind,
) -> Result<(String, &'static str, Vec<u8>)> {
    match kind {
        ExportKind::Texture => {
            let (info, image) = texture::decode_texture(file, path_id)?;
            Ok((info.name, "png", texture::encode_png(&image)?))
        }
        ExportKind::Sprite => {
            let (info, image) = sprite::decode_sprite(file, resolver, path_id)?;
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
        ExportKind::Text => {
            let text = dump::read_text_asset(file, path_id)?;
            let ext = text.extension();
            Ok((text.name, ext, text.bytes))
        }
        ExportKind::Shader => {
            let value = dump::object_json_export(file, path_id)?;
            let name = value["m_ParsedForm"]["m_Name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| value["m_Name"].as_str())
                .unwrap_or("shader")
                .to_owned();
            match value["m_Script"].as_str().filter(|s| !s.is_empty()) {
                Some(source) => Ok((name, "shader", source.as_bytes().to_vec())),
                None => Ok((name, "shader.json", pretty_json(&value)?)),
            }
        }
        ExportKind::Json => {
            let value = dump::object_json_export(file, path_id)?;
            let name = value["m_Name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    let class = file.class_id_of(path_id).unwrap_or(0);
                    class_name(class)
                });
            Ok((name, "json", pretty_json(&value)?))
        }
    }
}

fn pretty_json(value: &serde_json::Value) -> Result<Vec<u8>> {
    serde_json::to_vec_pretty(value).map_err(|e| Error::Encode {
        format: "JSON",
        detail: e.to_string(),
    })
}

/// Export one object (same-file references only, default options) to
/// `out_dir/<source file>/<ClassName>/<name>_<path_id>.<ext>`.
pub fn export_object(file: &AssetFile, path_id: i64, out_dir: &Path) -> Result<ExportedFile> {
    export_object_with(
        file,
        &SingleFile,
        path_id,
        out_dir,
        &ExportOptions::default(),
    )
}

/// [`export_object`] with a resolver for cross-file references and options.
pub fn export_object_with(
    file: &AssetFile,
    resolver: &dyn Resolver,
    path_id: i64,
    out_dir: &Path,
    options: &ExportOptions,
) -> Result<ExportedFile> {
    let class_id = file.object_info(path_id)?.m_ClassID.0;
    let kind = ExportKind::select(class_id, options).ok_or_else(|| {
        Error::Unsupported(format!("no exporter for class {}", class_name(class_id)))
    })?;
    let (name, ext, bytes) = encode_object(file, resolver, path_id, kind)?;

    let dir = out_dir
        .join(sanitize_file_name(file.file_name()))
        .join(class_name(class_id));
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

/// Export `entries` (typically [`Catalog::objects`], filtered) in parallel
/// with default options. Entries without an exporter are counted in
/// [`ExportReport::skipped`].
pub fn export_entries(catalog: &Catalog, entries: &[ObjectEntry], out_dir: &Path) -> ExportReport {
    export_entries_with(
        catalog,
        entries,
        out_dir,
        &ExportOptions::default(),
        &Progress::new(),
    )
}

/// [`export_entries`] with options, progress (one unit per exportable entry)
/// and cancellation. On cancellation, objects not yet started are left out and
/// [`ExportReport::cancelled`] is set.
pub fn export_entries_with(
    catalog: &Catalog,
    entries: &[ObjectEntry],
    out_dir: &Path,
    options: &ExportOptions,
    progress: &Progress,
) -> ExportReport {
    let (exportable, skipped): (Vec<&ObjectEntry>, Vec<&ObjectEntry>) = entries
        .iter()
        .partition(|e| ExportKind::select(e.class_id, options).is_some());
    progress.start_stage("Exporting", exportable.len() as u64);

    let results: Vec<std::result::Result<ExportedFile, ExportFailure>> = exportable
        .par_iter()
        .filter(|_| !progress.is_cancelled())
        .map(|entry| {
            let result = catalog
                .files
                .get(entry.file_index)
                .ok_or_else(|| Error::malformed("entry refers to unknown file"))
                .and_then(|file| {
                    export_object_with(file, catalog, entry.path_id, out_dir, options)
                });
            progress.advance();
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
        cancelled: progress.is_cancelled(),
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
