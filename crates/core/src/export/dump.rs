//! Generic object dumps: TypeTree to JSON, and `TextAsset` payloads.

use crate::asset_file::AssetFile;
use crate::error::Result;
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::{Map, Number, Value};

/// A `serde_json::Value` that can also absorb binary strings (which
/// `serde_json::Value` itself rejects). Binary data becomes an array of
/// numbers when small, or a placeholder string when large.
struct Dump<const LIMIT: usize>(Value);

/// Byte strings up to this size are kept as arrays of numbers.
const MAX_INLINE_BYTES: usize = 4096;

impl<'de, const LIMIT: usize> Deserialize<'de> for Dump<LIMIT> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer.deserialize_any(DumpVisitor::<LIMIT>)
    }
}

struct DumpVisitor<const LIMIT: usize>;

impl<'de, const LIMIT: usize> Visitor<'de> for DumpVisitor<LIMIT> {
    type Value = Dump<LIMIT>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any TypeTree value")
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> std::result::Result<Dump<LIMIT>, E> {
        Ok(Dump(Value::Bool(v)))
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Dump<LIMIT>, E> {
        Ok(Dump(Value::Number(v.into())))
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Dump<LIMIT>, E> {
        Ok(Dump(Value::Number(v.into())))
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<Dump<LIMIT>, E> {
        // NaN/inf are not representable in JSON.
        Ok(Dump(
            Number::from_f64(v)
                .map(Value::Number)
                .unwrap_or_else(|| Value::String(v.to_string())),
        ))
    }
    fn visit_char<E: de::Error>(self, v: char) -> std::result::Result<Dump<LIMIT>, E> {
        Ok(Dump(Value::String(v.to_string())))
    }
    fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Dump<LIMIT>, E> {
        Ok(Dump(Value::String(v.to_owned())))
    }
    fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Dump<LIMIT>, E> {
        Ok(Dump(Value::String(v)))
    }
    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> std::result::Result<Dump<LIMIT>, E> {
        Ok(Dump(bytes_value(v)))
    }
    fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> std::result::Result<Dump<LIMIT>, E> {
        Ok(Dump(bytes_value(&v)))
    }
    fn visit_unit<E: de::Error>(self) -> std::result::Result<Dump<LIMIT>, E> {
        Ok(Dump(Value::Null))
    }
    fn visit_none<E: de::Error>(self) -> std::result::Result<Dump<LIMIT>, E> {
        Ok(Dump(Value::Null))
    }
    fn visit_some<D: Deserializer<'de>>(self, d: D) -> std::result::Result<Dump<LIMIT>, D::Error> {
        Dump::deserialize(d)
    }
    fn visit_newtype_struct<D: Deserializer<'de>>(
        self,
        d: D,
    ) -> std::result::Result<Dump<LIMIT>, D::Error> {
        Dump::deserialize(d)
    }
    fn visit_seq<A: SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> std::result::Result<Dump<LIMIT>, A::Error> {
        let mut out = Vec::new();
        while out.len() < LIMIT {
            match seq.next_element::<Dump<LIMIT>>()? {
                Some(Dump(v)) => out.push(v),
                None => return Ok(Dump(Value::Array(out))),
            }
        }
        // The sequence must still be consumed in full.
        let mut skipped: u64 = 0;
        while seq.next_element::<de::IgnoredAny>()?.is_some() {
            skipped += 1;
        }
        if skipped > 0 {
            out.push(Value::String(format!("... {skipped} more element(s)")));
        }
        Ok(Dump(Value::Array(out)))
    }
    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<Dump<LIMIT>, A::Error> {
        let mut out = Map::new();
        while let Some(Dump(key)) = map.next_key::<Dump<LIMIT>>()? {
            let key = match key {
                Value::String(s) => s,
                other => other.to_string(),
            };
            let Dump(value) = map.next_value::<Dump<LIMIT>>()?;
            out.insert(key, value);
        }
        Ok(Dump(Value::Object(out)))
    }
}

fn bytes_value(bytes: &[u8]) -> Value {
    if bytes.len() <= MAX_INLINE_BYTES {
        Value::Array(bytes.iter().map(|&b| Value::from(b)).collect())
    } else {
        Value::String(format!("<{} bytes of binary data>", bytes.len()))
    }
}

/// Deserialize any object into JSON using its TypeTree (complete).
pub fn object_json(file: &AssetFile, path_id: i64) -> Result<Value> {
    let info = file.object_info(path_id)?;
    let mut reader = file.open_reader()?;
    let Dump(value) = file.read_object::<Dump<{ usize::MAX }>>(info, &mut reader)?;
    Ok(value)
}

/// Elements kept per array by [`object_json_export`].
pub const EXPORT_ARRAY_LIMIT: usize = 1_000_000;

/// Dump for file export: arrays are cut at [`EXPORT_ARRAY_LIMIT`] elements
/// so a multi-megabyte binary blob cannot balloon memory (each JSON value
/// costs ~32 bytes).
pub fn object_json_export(file: &AssetFile, path_id: i64) -> Result<Value> {
    let info = file.object_info(path_id)?;
    let mut reader = file.open_reader()?;
    let Dump(value) = file.read_object::<Dump<EXPORT_ARRAY_LIMIT>>(info, &mut reader)?;
    Ok(value)
}

/// Elements kept per array by [`object_json_preview`].
pub const PREVIEW_ARRAY_LIMIT: usize = 1000;

/// Like [`object_json`] but arrays are cut to [`PREVIEW_ARRAY_LIMIT`]
/// elements (plus a "... N more" marker), bounding memory for display.
pub fn object_json_preview(file: &AssetFile, path_id: i64) -> Result<Value> {
    let info = file.object_info(path_id)?;
    let mut reader = file.open_reader()?;
    let Dump(value) = file.read_object::<Dump<PREVIEW_ARRAY_LIMIT>>(info, &mut reader)?;
    Ok(value)
}

/// Byte payload that accepts either a UTF-8 or a binary Unity string.
struct RawString(Vec<u8>);

impl<'de> Deserialize<'de> for RawString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = RawString;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a string or byte string")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<RawString, E> {
                Ok(RawString(v.as_bytes().to_vec()))
            }
            fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<RawString, E> {
                Ok(RawString(v.into_bytes()))
            }
            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> std::result::Result<RawString, E> {
                Ok(RawString(v.to_vec()))
            }
            fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> std::result::Result<RawString, E> {
                Ok(RawString(v))
            }
        }
        deserializer.deserialize_string(V)
    }
}

/// A `TextAsset`'s name and raw payload (`m_Script`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextAssetData {
    pub name: String,
    pub bytes: Vec<u8>,
}

impl TextAssetData {
    /// Payload as text, if it is valid UTF-8 (BOM stripped).
    pub fn as_text(&self) -> Option<&str> {
        let bytes = self
            .bytes
            .strip_prefix(b"\xEF\xBB\xBF")
            .unwrap_or(&self.bytes);
        std::str::from_utf8(bytes).ok()
    }

    /// File extension for export: `json` if it parses as JSON, `txt` for
    /// other UTF-8 text, `bytes` for binary payloads.
    pub fn extension(&self) -> &'static str {
        match self.as_text() {
            Some(t) if serde_json::from_str::<Value>(t).is_ok() => "json",
            Some(t) if !t.contains('\0') => "txt",
            _ => "bytes",
        }
    }
}

/// Read a `TextAsset`.
pub fn read_text_asset(file: &AssetFile, path_id: i64) -> Result<TextAssetData> {
    #[derive(Deserialize)]
    #[allow(non_snake_case)]
    struct TextAsset {
        m_Name: String,
        m_Script: RawString,
    }
    let info = file.object_info(path_id)?;
    let mut reader = file.open_reader()?;
    let asset: TextAsset = file.read_object(info, &mut reader)?;
    Ok(TextAssetData {
        name: asset.m_Name,
        bytes: asset.m_Script.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_asset_extension() {
        let t = |b: &[u8]| TextAssetData {
            name: String::new(),
            bytes: b.to_vec(),
        };
        assert_eq!(t(b"{\"a\": 1}").extension(), "json");
        assert_eq!(t(b"\xEF\xBB\xBFhello").extension(), "txt");
        assert_eq!(t(b"\xff\xfe\x00").extension(), "bytes");
    }

    #[test]
    fn dump_handles_bytes() {
        assert_eq!(bytes_value(&[1, 2]), serde_json::json!([1, 2]));
        assert!(bytes_value(&vec![0; MAX_INLINE_BYTES + 1]).is_string());
    }
}
