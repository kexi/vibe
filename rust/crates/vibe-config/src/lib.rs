//! Configuration parsing/merging, user settings, trust verification,
//! worktree path resolution, and MRU persistence for vibe.

pub mod config;
pub mod config_loader;
pub mod mru;
pub mod repo_info;
pub mod settings;
pub mod settings_io;
pub mod worktree_path;
