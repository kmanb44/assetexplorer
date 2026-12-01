//! Progress reporting and cooperative cancellation for long operations.
//!
//! The core API stays synchronous; a frontend that runs work on a background
//! thread shares a [`Progress`] (usually in an `Arc`) to show a progress bar
//! and to request cancellation.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Shared progress counter with a cancellation flag.
#[derive(Debug, Default)]
pub struct Progress {
    done: AtomicU64,
    total: AtomicU64,
    cancelled: AtomicBool,
    stage: Mutex<String>,
}

/// Point-in-time view of a [`Progress`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressSnapshot {
    pub stage: String,
    pub done: u64,
    pub total: u64,
}

impl ProgressSnapshot {
    /// Completed fraction in `0.0..=1.0` (0 when the total is unknown).
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.done as f64 / self.total as f64).clamp(0.0, 1.0) as f32
        }
    }
}

impl Progress {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start a new stage with `total` units of work.
    pub fn start_stage(&self, stage: &str, total: u64) {
        if let Ok(mut s) = self.stage.lock() {
            stage.clone_into(&mut s);
        }
        self.total.store(total, Ordering::Relaxed);
        self.done.store(0, Ordering::Relaxed);
    }

    /// Mark one unit of work as done.
    pub fn advance(&self) {
        self.done.fetch_add(1, Ordering::Relaxed);
    }

    /// Request cancellation. Operations stop at the next item boundary.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> ProgressSnapshot {
        ProgressSnapshot {
            stage: self.stage.lock().map(|s| s.clone()).unwrap_or_default(),
            done: self.done.load(Ordering::Relaxed),
            total: self.total.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_stage_and_fraction() {
        let p = Progress::new();
        p.start_stage("Loading", 4);
        p.advance();
        let s = p.snapshot();
        assert_eq!(s.stage, "Loading");
        assert_eq!((s.done, s.total), (1, 4));
        assert!((s.fraction() - 0.25).abs() < f32::EPSILON);
        assert!(!p.is_cancelled());
        p.cancel();
        assert!(p.is_cancelled());
    }
}
