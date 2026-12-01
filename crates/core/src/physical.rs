//! Physical file access: plain files and Unity split files
//! (`name.split0`, `name.split1`, ...) read as one stream without
//! concatenating them in memory.

use crate::error::{Error, Result};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where a logical file's bytes live on disk.
#[derive(Debug, Clone)]
pub(crate) enum PhysicalSource {
    File(PathBuf),
    /// Parts in order with their lengths.
    Split(Arc<[(PathBuf, u64)]>),
}

impl PhysicalSource {
    /// Plain file at `path`, or its split parts if only those exist.
    pub(crate) fn locate(path: &Path) -> Result<Self> {
        if path.is_file() {
            return Ok(PhysicalSource::File(path.to_path_buf()));
        }
        Self::split(path)
    }

    /// The split parts of logical file `base` (`base.split0`, ...).
    pub(crate) fn split(base: &Path) -> Result<Self> {
        let parts = split_parts(base);
        if parts.is_empty() {
            return Err(Error::ResourceNotFound(base.display().to_string()));
        }
        let with_len = parts
            .into_iter()
            .map(|p| {
                let len = std::fs::metadata(&p).map_err(|e| Error::io(&p, e))?.len();
                Ok((p, len))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(PhysicalSource::Split(with_len.into()))
    }

    pub(crate) fn len(&self) -> Result<u64> {
        match self {
            PhysicalSource::File(p) => Ok(std::fs::metadata(p).map_err(|e| Error::io(p, e))?.len()),
            PhysicalSource::Split(parts) => parts
                .iter()
                .try_fold(0u64, |acc, (_, l)| acc.checked_add(*l))
                .ok_or_else(|| Error::malformed("split size overflow")),
        }
    }

    pub(crate) fn open(&self) -> Result<PhysicalReader> {
        match self {
            PhysicalSource::File(p) => Ok(PhysicalReader::File(
                File::open(p).map_err(|e| Error::io(p, e))?,
            )),
            PhysicalSource::Split(parts) => {
                Ok(PhysicalReader::Split(SplitReader::new(Arc::clone(parts))))
            }
        }
    }

    /// Read exactly `size` bytes at `offset`.
    pub(crate) fn read_range(&self, offset: u64, size: u64) -> Result<Vec<u8>> {
        let len = self.len()?;
        let end = offset
            .checked_add(size)
            .ok_or_else(|| Error::malformed("range overflow"))?;
        if end > len {
            return Err(Error::malformed(format!(
                "range {offset}..{end} outside {} ({len} bytes)",
                self.display()
            )));
        }
        let n = usize::try_from(size).map_err(|_| Error::malformed("size overflow"))?;
        let mut reader = self.open()?;
        reader.seek(SeekFrom::Start(offset))?;
        let mut buf = vec![0u8; n];
        reader.read_exact(&mut buf)?;
        Ok(buf)
    }

    pub(crate) fn display(&self) -> String {
        match self {
            PhysicalSource::File(p) => p.display().to_string(),
            PhysicalSource::Split(parts) => parts
                .first()
                .map(|(p, _)| p.display().to_string())
                .unwrap_or_default(),
        }
    }
}

/// Existing `base.split0`, `base.split1`, ... in order (empty if none).
pub(crate) fn split_parts(base: &Path) -> Vec<PathBuf> {
    let Some(name) = base.file_name().and_then(|n| n.to_str()) else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    for i in 0..10_000 {
        let part = base.with_file_name(format!("{name}.split{i}"));
        if !part.is_file() {
            break;
        }
        parts.push(part);
    }
    parts
}

/// `foo.assets.split0` → `foo.assets`; `None` for anything else.
pub(crate) fn split_base(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let base = name.strip_suffix(".split0")?;
    (!base.is_empty()).then(|| path.with_file_name(base))
}

pub(crate) enum PhysicalReader {
    File(File),
    Split(SplitReader),
}

impl Read for PhysicalReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            PhysicalReader::File(f) => f.read(buf),
            PhysicalReader::Split(s) => s.read(buf),
        }
    }
}

impl Seek for PhysicalReader {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        match self {
            PhysicalReader::File(f) => f.seek(pos),
            PhysicalReader::Split(s) => s.seek(pos),
        }
    }
}

/// `Read + Seek` over the concatenation of split parts. Parts are opened on
/// demand, one at a time.
pub(crate) struct SplitReader {
    parts: Arc<[(PathBuf, u64)]>,
    pos: u64,
    total: u64,
    /// Open part: (index, file, position within that part).
    current: Option<(usize, File, u64)>,
}

impl SplitReader {
    fn new(parts: Arc<[(PathBuf, u64)]>) -> Self {
        let total = parts.iter().map(|(_, l)| *l).sum();
        Self {
            parts,
            pos: 0,
            total,
            current: None,
        }
    }

    /// (part index, offset within part) for logical position `pos`.
    fn locate(&self, pos: u64) -> Option<(usize, u64)> {
        let mut start = 0u64;
        for (i, (_, len)) in self.parts.iter().enumerate() {
            if pos < start + len {
                return Some((i, pos - start));
            }
            start += len;
        }
        None
    }
}

impl Read for SplitReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() || self.pos >= self.total {
            return Ok(0);
        }
        let Some((index, within)) = self.locate(self.pos) else {
            return Ok(0);
        };
        let reuse = matches!(&self.current, Some((i, _, p)) if *i == index && *p == within);
        if !reuse {
            let (path, _) = &self.parts[index];
            let mut f = File::open(path)?;
            f.seek(SeekFrom::Start(within))?;
            self.current = Some((index, f, within));
        }
        let part_len = self.parts[index].1;
        let max = usize::try_from(part_len - within)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let Some((_, file, part_pos)) = self.current.as_mut() else {
            return Ok(0);
        };
        let n = file.read(&mut buf[..max])?;
        *part_pos += n as u64;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for SplitReader {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.total.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        }
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek out of range")
        })?;
        self.pos = target;
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_reader_reads_across_parts() {
        let dir = std::env::temp_dir().join(format!("ue-physical-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("f.split0"), b"abc").expect("write");
        std::fs::write(dir.join("f.split1"), b"").expect("write");
        std::fs::write(dir.join("f.split2"), b"defg").expect("write");
        let src = PhysicalSource::locate(&dir.join("f")).expect("split found");
        assert_eq!(src.len().expect("len"), 7);
        assert_eq!(src.read_range(1, 4).expect("in range"), b"bcde");
        assert!(src.read_range(5, 4).is_err());
        let mut r = src.open().expect("opens");
        let mut all = Vec::new();
        r.read_to_end(&mut all).expect("reads");
        assert_eq!(all, b"abcdefg");
        r.seek(SeekFrom::End(-2)).expect("seeks");
        let mut tail = Vec::new();
        r.read_to_end(&mut tail).expect("reads");
        assert_eq!(tail, b"fg");
        assert_eq!(
            split_base(Path::new("d/level0.split0")),
            Some(PathBuf::from("d/level0"))
        );
        assert_eq!(split_base(Path::new("d/level0.split1")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
