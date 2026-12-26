//! Command handlers: pure-ish logic returning an [`Outcome`].
//!
//! Each handler takes its injected side-effects (an [`Io`], a [`GitRunner`], a
//! [`RepoResolver`], etc.) and returns an [`Outcome`]. The single stdout write
//! for the eval'd `cd` contract is owned by the binary, NOT here — a handler
//! only *requests* a `cd` by returning `Outcome { cd_path: Some(..) }`. Human
//! output goes to stderr via the `Io`. This keeps the eval contract enforced at
//! exactly one point (with the newline guard) and the handlers unit-testable.

pub mod clean;
pub mod config;
pub mod doctor;
pub mod home;
pub mod jump;
pub mod list;
pub mod rename;
pub mod scratch;
pub mod shell_setup;
pub mod start;
pub mod trust;
pub mod untrust;
pub mod upgrade;
pub mod verify;

use crate::error::{Result, VibeError};
pub use crate::outcome::Outcome;
pub use crate::process::{ProcessControl, RealProcessControl};

/// Hook for the `jump → create` path, which depends on `vibe start`.
///
/// The production impl lives in the binary (`RealStart` in `vibe`), which runs
/// the real `start_command`. [`UnimplementedStart`] is a test double for
/// jump's unit tests.
pub trait StartCommand {
    /// Create a worktree for `branch_name` and return an [`Outcome`] (usually a
    /// `cd` into the new worktree).
    fn run(&self, branch_name: &str) -> Result<Outcome>;
}

/// Test double for the [`StartCommand`] seam.
///
/// Retained because the `jump` unit tests wire it as the [`StartCommand`] seam
/// (they assert jump's no-match path *delegates*, not that start runs). The
/// binary wires its `RealStart` so the real create path runs in production.
pub struct UnimplementedStart;

impl StartCommand for UnimplementedStart {
    fn run(&self, _branch_name: &str) -> Result<Outcome> {
        Err(VibeError::Argument(
            "create path requires 'vibe start' (use RealStart in production)".to_string(),
        ))
    }
}
