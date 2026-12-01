//! Core library for AssetExplorer, a Unity game asset explorer and ripper.
//!
//! UI-agnostic: parsing, decoding and export logic only. Must never depend on
//! `egui` / `eframe`.
//!
//! Typical flow:
//! 1. [`Catalog::open`] scans a directory (see [`scan`]) and loads every
//!    serialized file / bundle in parallel.
//! 2. [`Catalog::objects`] lists object metadata ([`ObjectEntry`]).
//! 3. [`export::export_entries`] / [`export::export_object`] write PNG, OGG/WAV
//!    and GLB files.

mod asset_file;
mod error;
pub mod export;
mod guard;
mod inspect;
mod physical;
mod progress;
pub mod scan;
pub mod scene;
pub mod structure;

pub use asset_file::{class_name, load, load_with, AssetFile, LoadOptions, TypeTreeDatabase};
pub use error::{Error, Result};
pub use inspect::{class_counts, Catalog, LoadFailure, ObjectEntry, ObjectFilter};
pub use progress::{Progress, ProgressSnapshot};
pub use scan::{classify, scan, FileKind, ScannedFile};

/// Crate version, exposed so frontends can display it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::VERSION;

    #[test]
    fn version_is_set() {
        assert!(!VERSION.is_empty());
    }
}
