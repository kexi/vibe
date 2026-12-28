//! Clones prepared ahead of time, so that `vibe start` only has to rename one.
//!
//! Cloning a directory costs time per file even with Copy-on-Write: a 21,000-file
//! `node_modules` takes about 270 ms with `clonefile` on APFS, and neither
//! threads nor finer-grained calls make that faster. Renaming a directory costs
//! the same whatever it contains, well under a millisecond.
//!
//! - [`Fingerprint`]: decides whether a prepared clone still equals its source.
//! - [`PrewarmStore`]: keeps at most one clone per source directory on disk.
//! - [`PrewarmSession`] and [`PrewarmedExecutor`]: put the clones to use while
//!   `vibe start` copies.

mod fingerprint;
mod session;
mod store;

pub use fingerprint::Fingerprint;
pub use session::{PrewarmSession, PrewarmedExecutor};
pub use store::PrewarmStore;

pub(crate) use store::DIRECTORY;
