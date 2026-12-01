//! Indexing a build: load every file in parallel and list object metadata.

use crate::asset_file::{AssetFile, LoadOptions, class_name, load_with};
use crate::error::{Error, Result};
use crate::progress::Progress;
use crate::scan::scan;
use rayon::prelude::*;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Metadata of one object, as shown by `inspect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObjectEntry {
    /// Unity's per-file object identifier.
    pub path_id: i64,
    /// Numeric Unity class ID (e.g. 28 = Texture2D).
    pub class_id: i32,
    /// Class name (e.g. `Texture2D`), or `Class<N>` if unknown.
    pub class_name: String,
    /// `m_Name`, when the class has one and it could be read.
    pub name: Option<String>,
    /// Label of the serialized file holding the object.
    pub source: String,
    /// Size in bytes of the serialized object data (excluding streamed
    /// `.resS` / `.resource` payloads).
    pub byte_size: u32,
    /// Index into [`Catalog::files`].
    #[serde(skip)]
    pub file_index: usize,
}

/// A file that matched the scan patterns but could not be loaded.
#[derive(Debug, Clone, Serialize)]
pub struct LoadFailure {
    pub path: PathBuf,
    pub message: String,
}

/// All successfully loaded serialized files under a root path.
#[derive(Debug, Default)]
pub struct Catalog {
    pub files: Vec<AssetFile>,
    pub failures: Vec<LoadFailure>,
}

impl Catalog {
    /// Scan `root` (file or directory) and load every candidate in parallel.
    ///
    /// Individual files that fail to load are recorded in
    /// [`Catalog::failures`] instead of aborting the whole scan.
    pub fn open(root: &Path) -> Result<Catalog> {
        Self::open_with(root, &Progress::new())
    }

    /// [`Catalog::open`] with progress reporting and cancellation
    /// (returns [`Error::Cancelled`] if cancelled).
    pub fn open_with(root: &Path, progress: &Progress) -> Result<Catalog> {
        Self::open_with_options(root, &LoadOptions::default(), progress)
    }

    /// [`Catalog::open_with`] with explicit [`LoadOptions`] (e.g. an external
    /// `.tpk` type-tree database).
    pub fn open_with_options(
        root: &Path,
        options: &LoadOptions,
        progress: &Progress,
    ) -> Result<Catalog> {
        progress.start_stage("Scanning", 0);
        let scanned = scan(root)?;
        progress.start_stage("Loading files", scanned.len() as u64);
        let results: Vec<_> = scanned
            .par_iter()
            .map(|f| {
                if progress.is_cancelled() {
                    return (f.path.clone(), Err(Error::Cancelled));
                }
                let result = load_with(&f.path, f.kind, options);
                progress.advance();
                (f.path.clone(), result)
            })
            .collect();
        if progress.is_cancelled() {
            return Err(Error::Cancelled);
        }

        let mut catalog = Catalog::default();
        for (path, result) in results {
            match result {
                Ok(files) => catalog.files.extend(files),
                Err(e) => catalog.failures.push(LoadFailure {
                    path,
                    message: e.to_string(),
                }),
            }
        }
        Ok(catalog)
    }

    /// Resolve a PPtr `(file_id, path_id)` found in file `from` to
    /// `(file index, path_id)`. `file_id` 0 is the same file; others name an
    /// external file, matched by file name against the loaded files.
    pub fn resolve(&self, from: usize, file_id: i32, path_id: i64) -> Option<(usize, i64)> {
        if path_id == 0 {
            return None;
        }
        if file_id == 0 {
            return self.files.get(from).map(|_| (from, path_id));
        }
        let name = self.files.get(from)?.external_file_name(file_id)?;
        let index = self
            .files
            .iter()
            .position(|f| f.file_name().eq_ignore_ascii_case(name))?;
        Some((index, path_id))
    }

    /// Metadata for every object in every file (files processed in parallel).
    pub fn objects(&self) -> Vec<ObjectEntry> {
        self.files
            .par_iter()
            .enumerate()
            .flat_map_iter(|(index, file)| file_objects(file, index))
            .collect()
    }

    /// [`Catalog::objects`] with progress (one unit per file) and
    /// cancellation.
    pub fn objects_with(&self, progress: &Progress) -> Result<Vec<ObjectEntry>> {
        progress.start_stage("Reading object names", self.files.len() as u64);
        let entries = self
            .files
            .par_iter()
            .enumerate()
            .flat_map_iter(|(index, file)| {
                let entries = if progress.is_cancelled() {
                    Vec::new()
                } else {
                    file_objects(file, index)
                };
                progress.advance();
                entries
            })
            .collect();
        if progress.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(entries)
    }
}

/// Objects per parallel name-reading task within one file.
const NAME_CHUNK: usize = 4096;

/// Index one file: header data only, plus each object's `m_Name`. Large
/// files are split into chunks read in parallel, each with its own buffered
/// reader walking the objects in offset order.
fn file_objects(file: &AssetFile, file_index: usize) -> Vec<ObjectEntry> {
    let mut infos: Vec<_> = file.objects().collect();
    infos.sort_by_key(|i| i.m_Offset);
    let source = file.label().to_owned();
    let mut entries: Vec<ObjectEntry> = infos
        .par_chunks(NAME_CHUNK)
        .flat_map_iter(|chunk| {
            let mut reader = file.open_reader().ok();
            chunk
                .iter()
                .map(|info| {
                    let name = reader
                        .as_mut()
                        .and_then(|r| file.object_name(info, r))
                        .filter(|n| !n.is_empty());
                    ObjectEntry {
                        path_id: info.m_PathID,
                        class_id: info.m_ClassID.0,
                        class_name: class_name(info.m_ClassID.0),
                        name,
                        source: source.clone(),
                        byte_size: info.m_Size,
                        file_index,
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect();
    // Keep the file's own object order (PathID order) for stable listings.
    entries.sort_by_key(|e| e.path_id);
    entries
}

/// Object counts per class name, most common first (ties by name).
pub fn class_counts(entries: &[ObjectEntry]) -> Vec<(String, usize)> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for e in entries {
        *counts.entry(e.class_name.as_str()).or_default() += 1;
    }
    let mut out: Vec<(String, usize)> =
        counts.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Filter for object listings and exports.
#[derive(Debug, Clone, Default)]
pub struct ObjectFilter {
    /// Class name (case-insensitive) or numeric class ID.
    pub class: Option<String>,
    /// Case-insensitive substring of the object name.
    pub name: Option<String>,
}

impl ObjectFilter {
    pub fn matches(&self, entry: &ObjectEntry) -> bool {
        if let Some(class) = &self.class {
            let by_id = class.parse::<i32>().is_ok_and(|id| id == entry.class_id);
            if !by_id && !entry.class_name.eq_ignore_ascii_case(class) {
                return false;
            }
        }
        if let Some(needle) = &self.name {
            let needle = needle.to_lowercase();
            match &entry.name {
                Some(name) if name.to_lowercase().contains(&needle) => {}
                _ => return false,
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(class_id: i32, class_name: &str, name: Option<&str>) -> ObjectEntry {
        ObjectEntry {
            path_id: 1,
            class_id,
            class_name: class_name.to_owned(),
            name: name.map(str::to_owned),
            source: "x".to_owned(),
            byte_size: 0,
            file_index: 0,
        }
    }

    #[test]
    fn filter_by_class_and_name() {
        let tex = entry(28, "Texture2D", Some("Wall_Albedo"));
        let mesh = entry(43, "Mesh", None);
        let by_class = ObjectFilter {
            class: Some("texture2d".into()),
            name: None,
        };
        assert!(by_class.matches(&tex));
        assert!(!by_class.matches(&mesh));
        let by_id = ObjectFilter {
            class: Some("43".into()),
            name: None,
        };
        assert!(by_id.matches(&mesh));
        let by_name = ObjectFilter {
            class: None,
            name: Some("albedo".into()),
        };
        assert!(by_name.matches(&tex));
        assert!(!by_name.matches(&mesh));
    }

    #[test]
    fn counts_sorted() {
        let entries = vec![
            entry(43, "Mesh", None),
            entry(28, "Texture2D", None),
            entry(28, "Texture2D", None),
        ];
        assert_eq!(
            class_counts(&entries),
            vec![("Texture2D".to_owned(), 2), ("Mesh".to_owned(), 1)]
        );
    }
}
