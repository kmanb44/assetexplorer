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
    // Split files: `name.split0` stands for the reassembled `name`; the other
    // parts (`.split1`, ...) are not indexed on their own.
    if let Some(base) = name.strip_suffix(".split0") {
        return classify(Path::new(base));
    }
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

/// Extensions (lower-case) that may hold an AssetBundle under a name
/// [`classify`] doesn't recognize. Files with no extension are checked too
/// (Addressables and many games ship extensionless bundles).
const SNIFF_EXTENSIONS: [&str; 4] = ["unity3d", "ab", "assetbundle", "bytes"];

/// Classify by name, falling back to content: a file that may be a bundle
/// (no extension, or one of [`SNIFF_EXTENSIONS`]) is a bundle if it starts
/// with the UnityFS signature. Reads at most 8 bytes.
pub fn classify_or_sniff(path: &Path) -> Option<FileKind> {
    if let Some(kind) = classify(path) {
        return Some(kind);
    }
    let candidate = match path.extension().and_then(|e| e.to_str()) {
        None => true,
        Some(ext) => SNIFF_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()),
    };
    if !candidate {
        return None;
    }
    let mut magic = [0u8; 8];
    let mut f = std::fs::File::open(path).ok()?;
    std::io::Read::read_exact(&mut f, &mut magic).ok()?;
    (&magic == b"UnityFS\0").then_some(FileKind::Bundle)
}

/// Recursively find indexable files under `root`.
///
/// If `root` is itself a file it is returned as long as it can be classified.
/// Directory entries that cannot be read (permissions, broken links) are
/// skipped. The result is sorted by path for deterministic output.
pub fn scan(root: &Path) -> Result<Vec<ScannedFile>> {
    let meta = std::fs::metadata(root).map_err(|e| Error::io(root, e))?;
    if meta.is_file() {
        return Ok(classify_or_sniff(root)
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
            let kind = classify_or_sniff(entry.path())?;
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
    fn sniffs_extensionless_bundles() {
        let dir = std::env::temp_dir().join(format!("ue-sniff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).expect("temp dir");
        std::fs::write(dir.join("sub").join("villagers"), b"UnityFS\0rest").expect("write");
        std::fs::write(dir.join("textures.unity3d"), b"UnityFS\0rest").expect("write");
        std::fs::write(dir.join("notabundle"), b"MZ\x90\0").expect("write");
        std::fs::write(dir.join("short"), b"Unity").expect("write");
        std::fs::write(dir.join("plugin.dll"), b"UnityFS\0").expect("write");
        let found: Vec<String> = scan(&dir)
            .expect("scan")
            .into_iter()
            .map(|f| {
                assert_eq!(f.kind, FileKind::Bundle);
                f.path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect();
        assert_eq!(found, vec!["villagers", "textures.unity3d"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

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
            ("sharedassets1.assets.split0", Some(FileKind::Serialized)),
            ("level3.split0", Some(FileKind::Serialized)),
            ("level3.split1", None),
            ("sharedassets1.assets.resS.split0", None),
        ];
        for (name, expected) in cases {
            assert_eq!(classify(Path::new(name)), expected, "{name}");
        }
    }
}
