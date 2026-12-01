//! Loading Unity serialized files from disk or from inside AssetBundles.

use crate::error::{Error, Result};
use crate::guard::contain;
use crate::scan::FileKind;
use rabex::files::bundlefile::{BundleFileReader, ExtractionConfig};
use rabex::files::serializedfile::{Endianness, ObjectInfo};
use rabex::files::SerializedFile;
use rabex::objects::ClassId;
use rabex::tpk::TpkTypeTreeBlob;
use rabex::typetree::typetree_cache::sync::TypeTreeCache;
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Upper bound for a single streamed resource read (`.resS` / `.resource`).
pub(crate) const MAX_RESOURCE_BYTES: u64 = 1024 * 1024 * 1024;

/// Upper bound for a single bundle entry we are willing to decompress.
const MAX_BUNDLE_ENTRY_BYTES: i64 = 2 * 1024 * 1024 * 1024;

/// Upper bound for an object name read through the fast path.
const MAX_NAME_BYTES: usize = 4096;

/// Objects larger than this don't get their name via full deserialization
/// (only via the `m_Name`-first fast path), to keep inspection cheap.
const MAX_SLOW_NAME_OBJECT_BYTES: u32 = 256 * 1024;

/// Shared type-tree provider (Unity builds usually strip type trees, so we
/// fall back on the TPK database embedded in `rabex`).
pub(crate) fn tpk() -> &'static TypeTreeCache<TpkTypeTreeBlob> {
    static TPK: OnceLock<TypeTreeCache<TpkTypeTreeBlob>> = OnceLock::new();
    TPK.get_or_init(|| TypeTreeCache::new(TpkTypeTreeBlob::embedded()))
}

enum Backing {
    /// Read lazily from the on-disk file at `AssetFile::origin`.
    Disk,
    /// Held in memory (decompressed bundle entry).
    Memory(Arc<[u8]>),
}

/// Reader over either backing store.
pub(crate) enum SourceReader<'a> {
    File(BufReader<File>),
    Memory(Cursor<&'a [u8]>),
}

impl Read for SourceReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            SourceReader::File(r) => r.read(buf),
            SourceReader::Memory(r) => r.read(buf),
        }
    }
}

impl Seek for SourceReader<'_> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        match self {
            SourceReader::File(r) => r.seek(pos),
            SourceReader::Memory(r) => r.seek(pos),
        }
    }
}

/// One Unity serialized file, either standalone on disk or extracted from a
/// bundle.
pub struct AssetFile {
    label: String,
    origin: PathBuf,
    backing: Backing,
    serialized: SerializedFile,
    /// Sibling entries of the bundle this file came from (for `.resS` lookup).
    bundle_entries: Option<Arc<HashMap<String, Arc<[u8]>>>>,
}

impl std::fmt::Debug for AssetFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssetFile")
            .field("label", &self.label)
            .field("origin", &self.origin)
            .field("objects", &self.serialized.objects().len())
            .finish_non_exhaustive()
    }
}

impl AssetFile {
    /// Human-readable identifier: the on-disk path, or `bundle/entry` for
    /// files inside a bundle.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The on-disk file this was loaded from (the bundle, for bundle entries).
    pub fn origin(&self) -> &Path {
        &self.origin
    }

    /// Unity version string recorded in the file, if any.
    pub fn unity_version(&self) -> Option<String> {
        self.serialized
            .m_UnityVersion
            .as_ref()
            .map(|v| v.to_string())
    }

    /// `(major, minor, build)` of the Unity version, `(0, 0, 0)` if unknown.
    pub(crate) fn version_tuple(&self) -> (u16, u16, u16) {
        self.serialized
            .m_UnityVersion
            .as_ref()
            .map(|v| v.version_tuple())
            .unwrap_or((0, 0, 0))
    }

    /// Number of objects in the file.
    pub fn object_count(&self) -> usize {
        self.serialized.objects().len()
    }

    pub(crate) fn objects(&self) -> impl Iterator<Item = &ObjectInfo> {
        self.serialized.objects()
    }

    pub(crate) fn object_info(&self, path_id: i64) -> Result<&ObjectInfo> {
        self.serialized
            .get_object_info(path_id)
            .ok_or(Error::ObjectNotFound(path_id))
    }

    pub(crate) fn open_reader(&self) -> Result<SourceReader<'_>> {
        match &self.backing {
            Backing::Disk => {
                let file = File::open(&self.origin).map_err(|e| Error::io(&self.origin, e))?;
                Ok(SourceReader::File(BufReader::new(file)))
            }
            Backing::Memory(bytes) => Ok(SourceReader::Memory(Cursor::new(bytes))),
        }
    }

    /// Deserialize an object into `T` using its type tree.
    pub(crate) fn read_object<T: DeserializeOwned>(
        &self,
        info: &ObjectInfo,
        reader: &mut SourceReader<'_>,
    ) -> Result<T> {
        let what = || {
            format!(
                "{:?} (path ID {}) in {}",
                info.m_ClassID, info.m_PathID, self.label
            )
        };
        contain("object deserializer", || {
            self.serialized
                .read::<T>(info, tpk(), reader)
                .map_err(|e| Error::parse(what(), e))
        })
    }

    /// Best-effort object name (`m_Name`), `None` if the type has no name or
    /// reading it fails.
    pub(crate) fn object_name(
        &self,
        info: &ObjectInfo,
        reader: &mut SourceReader<'_>,
    ) -> Option<String> {
        let tt = contain("typetree lookup", || {
            self.serialized
                .get_typetree_for(info, tpk())
                .map(|tt| tt.into_owned())
                .map_err(|e| Error::parse("typetree", e))
        })
        .ok()?;

        let first = tt.children.first()?;
        if first.m_Name == "m_Name" && first.m_Type == "string" {
            return self.read_leading_string(info, reader).ok();
        }

        let has_name = tt.children.iter().any(|c| c.m_Name == "m_Name");
        if !has_name || info.m_Size > MAX_SLOW_NAME_OBJECT_BYTES {
            return None;
        }

        #[derive(serde::Deserialize)]
        #[allow(non_snake_case)]
        struct NameOnly {
            m_Name: String,
        }
        self.read_object::<NameOnly>(info, reader)
            .ok()
            .map(|n| n.m_Name)
    }

    /// Read a length-prefixed string at the very start of the object data.
    fn read_leading_string(
        &self,
        info: &ObjectInfo,
        reader: &mut SourceReader<'_>,
    ) -> Result<String> {
        let offset =
            u64::try_from(info.m_Offset).map_err(|_| Error::malformed("negative object offset"))?;
        reader.seek(SeekFrom::Start(offset))?;
        let mut len_bytes = [0u8; 4];
        reader.read_exact(&mut len_bytes)?;
        let len = match self.serialized.m_Header.m_Endianess {
            Endianness::Little => u32::from_le_bytes(len_bytes),
            Endianness::Big => u32::from_be_bytes(len_bytes),
        };
        let len = usize::try_from(len).map_err(|_| Error::malformed("name length overflow"))?;
        let max = usize::try_from(info.m_Size)
            .unwrap_or(usize::MAX)
            .saturating_sub(4)
            .min(MAX_NAME_BYTES);
        if len > max {
            return Err(Error::malformed(format!(
                "name length {len} exceeds limit {max}"
            )));
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    /// Read `size` bytes at `offset` from a streamed resource referenced by
    /// this file (`StreamingInfo.path` / `StreamedResource.m_Source`).
    pub(crate) fn read_resource(
        &self,
        resource_path: &str,
        offset: u64,
        size: u64,
    ) -> Result<Vec<u8>> {
        if size > MAX_RESOURCE_BYTES {
            return Err(Error::malformed(format!(
                "resource read of {size} bytes exceeds limit of {MAX_RESOURCE_BYTES}"
            )));
        }
        let size_usize =
            usize::try_from(size).map_err(|_| Error::malformed("resource size overflow"))?;
        let end = offset
            .checked_add(size)
            .ok_or_else(|| Error::malformed("resource offset + size overflows"))?;

        // Paths look like "sharedassets0.assets.resS" or
        // "archive:/CAB-abc/CAB-abc.resS"; only the final component matters.
        let file_name = resource_path
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::ResourceNotFound(resource_path.to_owned()))?;

        if let Some(entries) = &self.bundle_entries {
            if let Some(bytes) = entries.get(file_name) {
                let start =
                    usize::try_from(offset).map_err(|_| Error::malformed("offset overflow"))?;
                let end = usize::try_from(end).map_err(|_| Error::malformed("offset overflow"))?;
                return bytes.get(start..end).map(<[u8]>::to_vec).ok_or_else(|| {
                    Error::malformed(format!(
                        "resource range {start}..{end} outside {file_name} ({} bytes)",
                        bytes.len()
                    ))
                });
            }
        }

        let dir = self.origin.parent().unwrap_or(Path::new("."));
        let path = dir.join(file_name);
        let mut file =
            File::open(&path).map_err(|_| Error::ResourceNotFound(path.display().to_string()))?;
        let len = file.metadata().map_err(|e| Error::io(&path, e))?.len();
        if end > len {
            return Err(Error::malformed(format!(
                "resource range {offset}..{end} outside {} ({len} bytes)",
                path.display()
            )));
        }
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| Error::io(&path, e))?;
        let mut buf = vec![0u8; size_usize];
        file.read_exact(&mut buf).map_err(|e| Error::io(&path, e))?;
        Ok(buf)
    }
}

/// Human-readable class name for a Unity class ID.
pub fn class_name(class_id: i32) -> String {
    ClassId(class_id)
        .name()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Class{class_id}"))
}

/// Load every serialized file contained in `path`.
///
/// A standalone serialized file yields one [`AssetFile`]; a bundle yields one
/// per serialized entry.
pub fn load(path: &Path, kind: FileKind) -> Result<Vec<AssetFile>> {
    match kind {
        FileKind::Serialized => load_serialized(path).map(|f| vec![f]),
        FileKind::Bundle => load_bundle(path),
    }
}

/// Cheap sanity check of a serialized-file header, so we don't hand random
/// binaries (e.g. a renamed `.assets` that is really something else) to the
/// parser. Returns the declared file size.
fn check_serialized_header(head: &[u8]) -> Result<u64> {
    let be_u32 = |at: usize| -> Option<u32> {
        let bytes: [u8; 4] = head.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(u32::from_be_bytes(bytes))
    };
    let be_u64 = |at: usize| -> Option<u64> {
        let bytes: [u8; 8] = head.get(at..at.checked_add(8)?)?.try_into().ok()?;
        Some(u64::from_be_bytes(bytes))
    };
    let too_short = || Error::malformed("file too short for a serialized-file header");

    let version = be_u32(8).ok_or_else(too_short)?;
    if !(9..=50).contains(&version) {
        return Err(Error::Unsupported(format!(
            "serialized file format version {version}"
        )));
    }
    let declared = if version >= 22 {
        be_u64(24).ok_or_else(too_short)?
    } else {
        u64::from(be_u32(4).ok_or_else(too_short)?)
    };
    Ok(declared)
}

fn load_serialized(path: &Path) -> Result<AssetFile> {
    let mut file = File::open(path).map_err(|e| Error::io(path, e))?;
    let len = file.metadata().map_err(|e| Error::io(path, e))?.len();
    let mut head = [0u8; 48];
    let head_len = read_up_to(&mut file, &mut head).map_err(|e| Error::io(path, e))?;
    let declared = check_serialized_header(head.get(..head_len).unwrap_or(&[]))?;
    if declared != len {
        return Err(Error::malformed(format!(
            "{}: header declares {declared} bytes but file has {len}",
            path.display()
        )));
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|e| Error::io(path, e))?;
    let mut reader = BufReader::new(file);
    let serialized = contain("serialized-file parser", || {
        SerializedFile::from_reader(&mut reader)
            .map_err(|e| Error::parse(path.display().to_string(), e))
    })?;

    Ok(AssetFile {
        label: path.display().to_string(),
        origin: path.to_path_buf(),
        backing: Backing::Disk,
        serialized,
        bundle_entries: None,
    })
}

fn read_up_to(reader: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while let Some(rest) = buf.get_mut(filled..) {
        if rest.is_empty() {
            break;
        }
        match reader.read(rest)? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

fn load_bundle(path: &Path) -> Result<Vec<AssetFile>> {
    let bytes = std::fs::read(path).map_err(|e| Error::io(path, e))?;
    // rabex hits `unimplemented!()` for non-UnityFS signatures; check first.
    if !bytes.starts_with(b"UnityFS\0") {
        return Err(Error::Unsupported(format!(
            "{}: not a UnityFS bundle (legacy UnityWeb/UnityRaw bundles are not supported)",
            path.display()
        )));
    }

    let what = path.display().to_string();
    let entries: Vec<(String, bool, Arc<[u8]>)> = contain("bundle reader", || {
        let config = ExtractionConfig::default().assume_recent_unity();
        let bundle = BundleFileReader::from_reader(Cursor::new(bytes.as_slice()), &config)
            .map_err(|e| Error::parse(&what, e))?;
        bundle
            .files()
            .iter()
            .map(|entry| {
                if !(0..=MAX_BUNDLE_ENTRY_BYTES).contains(&entry.size) || entry.offset < 0 {
                    return Err(Error::malformed(format!(
                        "{what}: entry {} has invalid size/offset",
                        entry.path
                    )));
                }
                let data = bundle
                    .read_entry(entry)
                    .map_err(|e| Error::parse(format!("{what}/{}", entry.path), e))?;
                Ok((
                    entry.path.clone(),
                    entry.is_serialized(),
                    Arc::from(data.as_ref()),
                ))
            })
            .collect()
    })?;

    let by_name: Arc<HashMap<String, Arc<[u8]>>> = Arc::new(
        entries
            .iter()
            .map(|(name, _, data)| {
                let short = name.rsplit('/').next().unwrap_or(name).to_owned();
                (short, Arc::clone(data))
            })
            .collect(),
    );

    let mut files = Vec::new();
    for (name, is_serialized, data) in entries {
        if !is_serialized {
            continue;
        }
        let label = format!("{}/{}", path.display(), name);
        let serialized = contain("serialized-file parser", || {
            SerializedFile::from_reader(&mut Cursor::new(data.as_ref()))
                .map_err(|e| Error::parse(&label, e))
        })?;
        files.push(AssetFile {
            label,
            origin: path.to_path_buf(),
            backing: Backing::Memory(data),
            serialized,
            bundle_entries: Some(Arc::clone(&by_name)),
        });
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_garbage_header() {
        assert!(check_serialized_header(b"short").is_err());
        let mut head = [0u8; 48];
        head[8..12].copy_from_slice(&999u32.to_be_bytes());
        assert!(check_serialized_header(&head).is_err());
    }

    #[test]
    fn parses_v22_declared_size() {
        let mut head = [0u8; 48];
        head[8..12].copy_from_slice(&22u32.to_be_bytes());
        head[24..32].copy_from_slice(&1234u64.to_be_bytes());
        assert_eq!(check_serialized_header(&head).expect("valid header"), 1234);
    }

    #[test]
    fn non_unityfs_bundle_is_an_error_not_a_panic() {
        let dir = std::env::temp_dir().join(format!("ue-core-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("bogus.bundle");
        std::fs::write(&path, b"UnityWeb\0garbage").expect("write temp file");
        assert!(load(&path, FileKind::Bundle).is_err());
        std::fs::write(&path, b"UnityFS\0\0\0\0\x07garbage").expect("write temp file");
        assert!(load(&path, FileKind::Bundle).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn class_names() {
        assert_eq!(class_name(28), "Texture2D");
        assert_eq!(class_name(-12345), "Class-12345");
    }
}
