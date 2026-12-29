//! File/directory copy strategies, glob expansion, symlink creation, prewarmed
//! clones, and fast worktree removal for vibe.

pub mod copy;
pub mod copy_runner;
pub mod fast_remove;
pub mod git_copy;
pub mod glob;
pub mod prewarm;

pub use copy::{
    validate_path, CapabilityProbe, CopyError, CopyExecutor, CopyResult, CopyStrategyKind,
    NativeClone, RealCopyExecutor, RealNativeClone, RealProbe, RealSymlinkCreator, SymlinkCreator,
};
#[cfg(any(test, feature = "test-util"))]
pub use copy::{FakeCopyExecutor, FakeNative, FakeProbe, FakeSymlinkCreator};
#[cfg(any(test, feature = "test-util"))]
pub use fast_remove::FakeBackgroundSpawner;
pub use fast_remove::{fast_remove_directory, BackgroundSpawner, RealBackgroundSpawner};
