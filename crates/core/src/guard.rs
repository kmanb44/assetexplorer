//! Panic containment for third-party parsers and decoders.
//!
//! `rabex` and `texture2ddecoder` contain a few code paths (`unimplemented!`,
//! unchecked slice indexing) that can panic on malformed input. Our contract is
//! that a malformed file produces an `Err`, never a panic, so every call into
//! those crates on untrusted data goes through [`contain`].

use crate::error::{Error, Result};
use std::panic::{catch_unwind, AssertUnwindSafe};

/// Run `f`, converting a panic into [`Error::Panicked`].
pub(crate) fn contain<T>(context: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_owned());
            Err(Error::Panicked {
                context: context.to_owned(),
                message,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_panic_to_error() {
        let result: Result<()> = contain("test", || panic!("boom"));
        match result {
            Err(Error::Panicked { message, .. }) => assert_eq!(message, "boom"),
            other => panic!("expected Panicked, got {other:?}"),
        }
    }

    #[test]
    fn passes_through_ok() {
        assert_eq!(contain("test", || Ok(5)).expect("closure returns Ok"), 5);
    }
}
