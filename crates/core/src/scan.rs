//! Directory scanning: find the Unity data files worth indexing.

use crate::error::{Error, Result};
use rayon::prelude::*;
use serde::Serialize;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// The container format of a candidate file, judged from its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum FileKind {
    /// A Unity serialized file (`*.assets`, `level*`, `globalgamemanagers`).
    Serialized,
    /// A UnityFS AssetBundle (`*.bundle`).
    Bundle,
}

/// A file found by [`scan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScannedFile {
    pub path: PathBuf,
    pub kind: FileKind,
}

/// Classify a path by name. Returns `None` for files we don't index.
///
/// - `*.assets` (e.g. `sharedassets0.assets`, `resources.assets`)
/// - `level<N>` (scene files, *not* `level0.resS`)
/// - `globalgamemanagers` (but `globalgamemanagers.assets` matches `*.assets`)
/// - `*.bundle`
pub fn classify(path: &Path) -> Option<FileKind> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);

    match ext.as_deref() {
        Some("assets") => return Some(FileKind::Serialized),
        Some("bundle") => return Some(FileKind::Bundle),
        _ => {}
    }
    if lower == "globalgamemanagers" {
        return Some(FileKind::Serialized);
    }
    if let Some(rest) = lower.strip_prefix("level") {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Some(FileKind::Serialized);
        }
    }
    None
}

/// Recursively find indexable files under `root`.
///
/// If `root` is itself a file it is returned as long as it can be classified.
/// Directory entries that cannot be read (permissions, broken links) are
/// skipped. The result is sorted by path for deterministic output.
pub fn scan(root: &Path) -> Result<Vec<ScannedFile>> {
    let meta = std::fs::metadata(root).map_err(|e| Error::io(root, e))?;
    if meta.is_file() {
        return Ok(classify(root)
            .map(|kind| ScannedFile {
                path: root.to_path_buf(),
                kind,
            })
            .into_iter()
            .collect());
    }

    let mut files: Vec<ScannedFile> = WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .par_bridge()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            if !entry.file_type().is_file() {
                return None;
            }
            let kind = classify(entry.path())?;
            Some(ScannedFile {
                path: entry.into_path(),
                kind,
            })
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_unity_names() {
        let cases = [
            ("sharedassets0.assets", Some(FileKind::Serialized)),
            ("resources.assets", Some(FileKind::Serialized)),
            ("globalgamemanagers", Some(FileKind::Serialized)),
            ("globalgamemanagers.assets", Some(FileKind::Serialized)),
            ("level0", Some(FileKind::Serialized)),
            ("level12", Some(FileKind::Serialized)),
            ("characters.bundle", Some(FileKind::Bundle)),
            ("level0.resS", None),
            ("sharedassets0.assets.resS", None),
            ("sharedassets0.resource", None),
            ("levelx", None),
            ("level", None),
            ("UnityPlayer.dll", None),
        ];
        for (name, expected) in cases {
            assert_eq!(classify(Path::new(name)), expected, "{name}");
        }
    }
}
