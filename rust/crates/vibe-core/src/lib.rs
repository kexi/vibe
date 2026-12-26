//! Core foundational library for the vibe git worktree CLI.
//!
//! Holds the shared L1 primitives (errors, I/O abstraction, output formatting,
//! progress UI, path validation, process control, atomic writes, hashing,
//! clock/duration/timestamp, fuzzy matching, prompt) that the L2 domain crates
//! and `vibe-commands` build upon.

pub mod ansi;
pub mod atomic;
pub mod clock;
pub mod config_path;
pub mod duration;
pub mod error;
pub mod fuzzy;
pub mod hash;
pub mod io;
pub mod outcome;
pub mod output;
pub mod path_validation;
pub mod process;
pub mod progress;
pub mod prompt;
pub mod timestamp;

pub use error::{format_error_message, Result, Severity, VibeError};
pub use io::{Io, RealIo};
pub use outcome::Outcome;
pub use process::{ProcessControl, RealProcessControl};
