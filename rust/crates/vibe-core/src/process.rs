//! Process working-directory seam for command handlers.
//!
//! Injected (rather than calling `std::env::set_current_dir` / `current_dir`
//! directly) so `vibe rename`, `vibe clean`, and `vibe list` stay unit-testable
//! and so chdir-failure rollback paths can be exercised with a fake.

use crate::error::{Result, VibeError};

/// Change or query the process working directory.
pub trait ProcessControl {
    /// Change CWD to `path`, mapping any error to a [`VibeError`].
    fn chdir(&self, path: &str) -> Result<()>;

    /// The process's current working directory (as a string). Used by `rename`'s
    /// post-move detective check (security point 4b) to confirm the chdir landed
    /// in the expected directory before mutating refs.
    fn current_dir(&self) -> Result<String>;
}

/// Production [`ProcessControl`] over `std::env`.
pub struct RealProcessControl;

impl ProcessControl for RealProcessControl {
    fn chdir(&self, path: &str) -> Result<()> {
        std::env::set_current_dir(path).map_err(|e| {
            VibeError::FileSystem(format!("Failed to change directory to {path}: {e}"))
        })
    }

    fn current_dir(&self) -> Result<String> {
        std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(|e| VibeError::FileSystem(format!("cannot read current directory: {e}")))
    }
}
