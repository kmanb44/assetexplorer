//! Core library for the Unity Asset Explorer & Ripper.
//!
//! UI-agnostic: parsing, decoding and export logic only. Must never depend on
//! `egui` / `eframe`.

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
