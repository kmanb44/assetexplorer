//! Panic containment for third-party parsers and decoders.
//!
//! `rabex` and `texture2ddecoder` contain a few code paths (`unimplemented!`,
//! unchecked slice indexing) that can panic on malformed input. Our contract is
//! that a malformed file produces an `Err`, never a panic, so every call into
//! those crates on untrusted data goes through [`contain`].
//!
//! While inside [`contain`], the default "thread panicked at ..." message is
//! suppressed for that thread (the panic becomes an ordinary `Err`). Panics
//! anywhere else are reported by the previously installed hook as usual.

use crate::error::{Error, Result};
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Once;

thread_local! {
    static CONTAIN_DEPTH: Cell<u32> = const { Cell::new(0) };
}

fn install_quiet_hook() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if CONTAIN_DEPTH.with(Cell::get) == 0 {
                previous(info);
            }
        }));
    });
}

struct DepthGuard;

impl DepthGuard {
    fn enter() -> Self {
        CONTAIN_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
        DepthGuard
    }
}

impl Drop for DepthGuard {
    fn drop(&mut self) {
        CONTAIN_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// Run `f`, converting a panic into [`Error::Panicked`].
pub(crate) fn contain<T>(context: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    install_quiet_hook();
    let _depth = DepthGuard::enter();
    let outcome = catch_unwind(AssertUnwindSafe(f));
    // Bound to a local so the drop order relative to `_depth` is explicit
    // (and identical in every edition) rather than a tail-expression temporary.
    match outcome {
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
        assert_eq!(
            CONTAIN_DEPTH.with(Cell::get),
            0,
            "depth restored after panic"
        );
    }

    #[test]
    fn passes_through_ok() {
        assert_eq!(contain("test", || Ok(5)).expect("closure returns Ok"), 5);
    }

    #[test]
    fn nested_contain_restores_depth() {
        let r: Result<i32> = contain("outer", || {
            let inner: Result<()> = contain("inner", || panic!("inner boom"));
            assert!(inner.is_err());
            assert_eq!(CONTAIN_DEPTH.with(Cell::get), 1);
            Ok(1)
        });
        assert_eq!(r.expect("outer ok"), 1);
        assert_eq!(CONTAIN_DEPTH.with(Cell::get), 0);
    }
}
