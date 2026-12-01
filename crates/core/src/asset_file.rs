//! Loading Unity serialized files from disk, from split files, or from inside
//! AssetBundles.

use crate::error::{Error, Result};
use crate::guard::contain;
use crate::physical::{split_base, PhysicalReader, PhysicalSource};
use crate::scan::FileKind;
use rabex::files::bundlefile::{BundleFileReader, ExtractionConfig};
use rabex::files::serializedfile::{Endianness, ObjectInfo};
use rabex::files::unityfile::FileEntry;
use rabex::files::SerializedFile;
use rabex::objects::ClassId;
use rabex::tpk::{TpkFile, TpkTypeTreeBlob};
use rabex::typetree::typetree_cache::sync::TypeTreeCache;
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Upper bound for a single streamed resource read (`.resS` / `.resource`).
pub(crate) const MAX_RESOURCE_BYTES: u64 = 1024 * 1024 * 1024;

/// Upper bound for a single bundle entry we are willing to decompress.
const MAX_BUNDLE_ENTRY_BYTES: i64 = 2 * 1024 * 1024 * 1024;

/// Upper bound for an external `.tpk` file.
const MAX_TPK_BYTES: u64 = 512 * 1024 * 1024;

/// Upper bound for an object name read through the fast path.
const MAX_NAME_BYTES: usize = 4096;

/// Objects larger than this don't get their name via full deserialization
/// (only via the `m_Name`-first fast path), to keep inspection cheap.
const MAX_SLOW_NAME_OBJECT_BYTES: u32 = 256 * 1024;

type Provider = TypeTreeCache<TpkTypeTreeBlob>;

/// Source of type trees for files whose own type trees were stripped (the
/// normal case for player builds).
#[derive(Clone)]
pub struct TypeTreeDatabase {
    provider: Arc<Provider>,
    source: String,
}

impl std::fmt::Debug for TypeTreeDatabase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TypeTreeDatabase")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

impl Default for TypeTreeDatabase {
    fn default() -> Self {
        Self::embedded()
    }
}

impl TypeTreeDatabase {
    /// The TPK database embedded in `rabex` (shared, loaded once).
    pub fn embedded() -> Self {
        static EMBEDDED: OnceLock<Arc<Provider>> = OnceLock::new();
        let provider = EMBEDDED
            .get_or_init(|| Arc::new(TypeTreeCache::new(TpkTypeTreeBlob::embedded())))
            .clone();
        Self {
            provider,
            source: "embedded".into(),
        }
    }

    /// Load an AssetRipper `.tpk` type-tree package (LZ4, LZMA or Brotli).
    pub fn from_file(path: &Path) -> Result<Self> {
        let len = std::fs::metadata(path)
            .map_err(|e| Error::io(path, e))?
            .len();
        if len > MAX_TPK_BYTES {
            return Err(Error::malformed(format!(
                "{}: {len} bytes exceeds the {MAX_TPK_BYTES}-byte TPK limit",
                path.display()
            )));
        }
        let bytes = std::fs::read(path).map_err(|e| Error::io(path, e))?;
        Self::from_bytes(&bytes, path.display().to_string())
    }

    /// Parse a `.tpk` from memory.
    pub fn from_bytes(bytes: &[u8], source: String) -> Result<Self> {
        let blob = contain("TPK reader", || {
            let file =
                TpkFile::from_reader(&mut &bytes[..]).map_err(|e| Error::parse(&source, e))?;
            file.as_type_tree()
                .map_err(|e| Error::parse(&source, e))?
                .ok_or_else(|| {
                    Error::Unsupported(format!("{source}: TPK does not contain type trees"))
                })
        })?;
        Ok(Self {
            provider: Arc::new(TypeTreeCache::new(blob)),
            source,
        })
    }

    /// Where the database came from (`"embedded"` or a file path).
    pub fn source(&self) -> &str {
        &self.source
    }
}

/// Options for loading files.
#[derive(Debug, Clone, Default)]
pub struct LoadOptions {
    /// Type trees used when a file has none of its own.
    pub type_trees: TypeTreeDatabase,
}

enum Backing {
    /// Read lazily from disk (a plain file or split parts).
    Physical(PhysicalSource),
    /// Held in memory (decompressed bundle entry).
    Memory(Arc<[u8]>),
}

/// Reader over either backing store.
pub(crate) enum SourceReader<'a> {
    Physical(BufReader<PhysicalReader>),
    Memory(Cursor<&'a [u8]>),
}

impl SourceReader<'_> {
    /// Seek to an absolute position, keeping the read buffer when the target
    /// is close by (object names are read in offset order, so this turns
    /// thousands of small seeks into a handful of real reads).
    pub(crate) fn seek_to(&mut self, target: u64) -> std::io::Result<()> {
        match self {
            SourceReader::Physical(r) => {
                let current = r.stream_position()?;
                let delta = i64::try_from(target)
                    .ok()
                    .zip(i64::try_from(current).ok())
                    .and_then(|(t, c)| t.checked_sub(c));
                match delta {
                    Some(d) => r.seek_relative(d),
                    None => r.seek(SeekFrom::Start(target)).map(|_| ()),
                }
            }
            SourceReader::Memory(c) => {
                c.set_position(target);
                Ok(())
            }
        }
    }
}

impl Read for SourceReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            SourceReader::Physical(r) => r.read(buf),
            SourceReader::Memory(r) => r.read(buf),
        }
    }
}

impl Seek for SourceReader<'_> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        match self {
            SourceReader::Physical(r) => r.seek(pos),
            SourceReader::Memory(r) => r.seek(pos),
        }
    }
}

/// Lazily decompressed non-serialized entries (`.resS`, `.resource`) of the
/// bundle a file came from. Only the most recently used entry is cached.
struct BundleSource {
    physical: PhysicalSource,
    label: String,
    /// Short name → full entry path.
    resources: HashMap<String, String>,
    cache: Mutex<Option<(String, Arc<[u8]>)>>,
}

impl BundleSource {
    fn entry(&self, short_name: &str) -> Result<Option<Arc<[u8]>>> {
        let Some(full) = self.resources.get(short_name) else {
            return Ok(None);
        };
        if let Ok(cache) = self.cache.lock() {
            if let Some((name, bytes)) = cache.as_ref() {
                if name == full {
                    return Ok(Some(Arc::clone(bytes)));
                }
            }
        }
        let bytes: Arc<[u8]> = contain("bundle reader", || {
            let reader = BufReader::new(self.physical.open()?);
            let config = ExtractionConfig::default().assume_recent_unity();
            let mut bundle = BundleFileReader::from_reader(reader, &config)
                .map_err(|e| Error::parse(&self.label, e))?;
            let mut entry = bundle
                .seek_file(full)
                .ok_or_else(|| Error::ResourceNotFound(format!("{}/{full}", self.label)))?
                .map_err(|e| Error::parse(&self.label, e))?;
            let data = entry
                .read()
                .map_err(|e| Error::parse(format!("{}/{full}", self.label), e))?;
            Ok(Arc::from(data))
        })?;
        if let Ok(mut cache) = self.cache.lock() {
            *cache = Some((full.clone(), Arc::clone(&bytes)));
        }
        Ok(Some(bytes))
    }
}

/// One Unity serialized file, either standalone on disk or extracted from a
/// bundle.
pub struct AssetFile {
    label: String,
    origin: PathBuf,
    backing: Backing,
    serialized: SerializedFile,
    /// The bundle this file came from (for `.resS` lookup).
    bundle: Option<Arc<BundleSource>>,
    types: TypeTreeDatabase,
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

    /// Last path component of the label (what other files' externals use).
    pub fn file_name(&self) -> &str {
        self.label.rsplit(['/', '\\']).next().unwrap_or(&self.label)
    }

    /// The on-disk file this was loaded from (the bundle, for bundle entries;
    /// the logical un-split path, for split files).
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

    /// Class ID of the object with `path_id`, if present.
    pub fn class_id_of(&self, path_id: i64) -> Option<i32> {
        self.serialized
            .get_object_info(path_id)
            .map(|i| i.m_ClassID.0)
    }

    /// File name referenced by external index `file_id` (1-based, as stored
    /// in PPtrs), reduced to its last path component.
    pub fn external_file_name(&self, file_id: i32) -> Option<&str> {
        let index = usize::try_from(file_id.checked_sub(1)?).ok()?;
        let path = &self.serialized.m_Externals.get(index)?.pathName;
        path.rsplit(['/', '\\']).next()
    }

    pub(crate) fn open_reader(&self) -> Result<SourceReader<'_>> {
        match &self.backing {
            Backing::Physical(p) => Ok(SourceReader::Physical(BufReader::with_capacity(
                64 * 1024,
                p.open()?,
            ))),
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
                .read::<T>(info, &*self.types.provider, reader)
                .map_err(|e| Error::parse(what(), e))
        })
    }

    /// The type tree describing the object `info`.
    pub(crate) fn type_tree(&self, info: &ObjectInfo) -> Result<rabex::typetree::TypeTreeNode> {
        contain("typetree lookup", || {
            self.serialized
                .get_typetree_for(info, &*self.types.provider)
                .map(|tt| tt.into_owned())
                .map_err(|e| Error::parse("typetree", e))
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
                .get_typetree_for(info, &*self.types.provider)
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
        reader.seek_to(offset)?;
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

        if let Some(bundle) = &self.bundle {
            if let Some(bytes) = bundle.entry(file_name)? {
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
        PhysicalSource::locate(&dir.join(file_name))?.read_range(offset, size)
    }
}

/// Human-readable class name for a Unity class ID.
pub fn class_name(class_id: i32) -> String {
    ClassId(class_id)
        .name()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Class{class_id}"))
}

/// Load every serialized file contained in `path` with default options.
///
/// A standalone serialized file yields one [`AssetFile`]; a bundle yields one
/// per serialized entry. `name.split0` loads the logical file `name`, read
/// across its parts.
pub fn load(path: &Path, kind: FileKind) -> Result<Vec<AssetFile>> {
    load_with(path, kind, &LoadOptions::default())
}

/// [`load`] with explicit [`LoadOptions`].
///
/// Only metadata is read here. Standalone and split serialized files stay on
/// disk; for bundles only the serialized entries are decompressed, and
/// resource entries (`.resS`) are decompressed on first use.
pub fn load_with(path: &Path, kind: FileKind, options: &LoadOptions) -> Result<Vec<AssetFile>> {
    let (logical, physical) = match split_base(path) {
        Some(base) => {
            let physical = PhysicalSource::split(&base)?;
            (base, physical)
        }
        None => (path.to_path_buf(), PhysicalSource::File(path.to_path_buf())),
    };
    match kind {
        FileKind::Serialized => load_serialized(&logical, physical, options).map(|f| vec![f]),
        FileKind::Bundle => load_bundle(&logical, physical, options),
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

fn load_serialized(
    logical: &Path,
    physical: PhysicalSource,
    options: &LoadOptions,
) -> Result<AssetFile> {
    let len = physical.len()?;
    let mut reader = physical.open()?;
    let mut head = [0u8; 48];
    let head_len = read_up_to(&mut reader, &mut head).map_err(|e| Error::io(logical, e))?;
    let declared = check_serialized_header(head.get(..head_len).unwrap_or(&[]))?;
    if declared != len {
        return Err(Error::malformed(format!(
            "{}: header declares {declared} bytes but file has {len}",
            logical.display()
        )));
    }
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|e| Error::io(logical, e))?;
    let mut reader = BufReader::with_capacity(64 * 1024, reader);
    let serialized = contain("serialized-file parser", || {
        SerializedFile::from_reader(&mut reader)
            .map_err(|e| Error::parse(logical.display().to_string(), e))
    })?;

    Ok(AssetFile {
        label: logical.display().to_string(),
        origin: logical.to_path_buf(),
        backing: Backing::Physical(physical),
        serialized,
        bundle: None,
        types: options.type_trees.clone(),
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

fn load_bundle(
    logical: &Path,
    physical: PhysicalSource,
    options: &LoadOptions,
) -> Result<Vec<AssetFile>> {
    let what = logical.display().to_string();
    let mut reader = physical.open()?;
    let mut magic = [0u8; 8];
    let n = read_up_to(&mut reader, &mut magic).map_err(|e| Error::io(logical, e))?;
    // rabex hits `unimplemented!()` for non-UnityFS signatures; check first.
    if magic.get(..n) != Some(b"UnityFS\0".as_slice()) {
        return Err(Error::Unsupported(format!(
            "{what}: not a UnityFS bundle (legacy UnityWeb/UnityRaw bundles are not supported)"
        )));
    }
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|e| Error::io(logical, e))?;

    // Decompress only the serialized entries (their metadata is needed to
    // list objects); remember the others for lazy access.
    let (serialized_entries, resources) = contain("bundle reader", || {
        let config = ExtractionConfig::default().assume_recent_unity();
        let mut bundle = BundleFileReader::from_reader(BufReader::new(reader), &config)
            .map_err(|e| Error::parse(&what, e))?;
        let entries: Vec<FileEntry> = bundle.files().to_vec();
        let mut serialized = Vec::new();
        let mut resources = HashMap::new();
        for entry in entries {
            if !(0..=MAX_BUNDLE_ENTRY_BYTES).contains(&entry.size) || entry.offset < 0 {
                return Err(Error::malformed(format!(
                    "{what}: entry {} has invalid size/offset",
                    entry.path
                )));
            }
            if !entry.is_serialized() {
                let short = entry
                    .path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&entry.path)
                    .to_owned();
                resources.insert(short, entry.path.clone());
                continue;
            }
            let mut file_ref = bundle
                .seek_file(&entry.path)
                .ok_or_else(|| Error::malformed(format!("{what}: entry {} vanished", entry.path)))?
                .map_err(|e| Error::parse(&what, e))?;
            let data: Arc<[u8]> = Arc::from(
                file_ref
                    .read()
                    .map_err(|e| Error::parse(format!("{what}/{}", entry.path), e))?,
            );
            serialized.push((entry.path, data));
        }
        Ok((serialized, resources))
    })?;

    let source = Arc::new(BundleSource {
        physical,
        label: what,
        resources,
        cache: Mutex::new(None),
    });

    let mut files = Vec::new();
    for (name, data) in serialized_entries {
        let label = format!("{}/{}", logical.display(), name);
        let serialized = contain("serialized-file parser", || {
            SerializedFile::from_reader(&mut Cursor::new(data.as_ref()))
                .map_err(|e| Error::parse(&label, e))
        })?;
        files.push(AssetFile {
            label,
            origin: logical.to_path_buf(),
            backing: Backing::Memory(data),
            serialized,
            bundle: Some(Arc::clone(&source)),
            types: options.type_trees.clone(),
        });
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ue-core-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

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
        let dir = temp_dir("bogus-bundle");
        let path = dir.join("bogus.bundle");
        std::fs::write(&path, b"UnityWeb\0garbage").expect("write temp file");
        assert!(load(&path, FileKind::Bundle).is_err());
        std::fs::write(&path, b"UnityFS\0\0\0\0\x07garbage").expect("write temp file");
        assert!(load(&path, FileKind::Bundle).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn garbage_tpk_is_an_error() {
        assert!(TypeTreeDatabase::from_bytes(b"not a tpk", "x".into()).is_err());
        assert!(TypeTreeDatabase::from_bytes(&[0u8; 64], "zeros".into()).is_err());
    }

    #[test]
    fn class_names() {
        assert_eq!(class_name(28), "Texture2D");
        assert_eq!(class_name(-12345), "Class-12345");
    }
}
