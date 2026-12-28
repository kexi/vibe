//! `[copy] prewarm`: connects `vibe start` to vibe-copy's prepared clones.

use std::path::Path;
use vibe_config::config::VibeConfig;
use vibe_copy::copy::strategies::CopyExecutor;
use vibe_copy::fast_remove::BackgroundSpawner;
use vibe_copy::prewarm::{PrewarmSession, PrewarmStore};
use vibe_core::error::{Result, VibeError};
use vibe_core::io::Io;
use vibe_core::output::{verbose_log, OutputOptions};
use vibe_core::Outcome;

/// Hidden subcommand that refills the store in a process of its own.
pub const SUBCOMMAND: &str = "__prewarm";

pub(crate) fn is_enabled(config: &VibeConfig) -> bool {
    config.copy.as_ref().and_then(|c| c.prewarm) == Some(true)
}

/// Start checking the clones prepared for `source_root`. `None` when they could
/// not be moved to `worktree_path` anyway.
pub(crate) fn begin(
    io: &impl Io,
    source_root: &str,
    worktree_path: &str,
    opts: OutputOptions,
) -> Option<PrewarmSession> {
    let source_root = Path::new(source_root);
    let store = PrewarmStore::for_repository(source_root)?;
    if !store.can_move_to(Path::new(worktree_path)) {
        verbose_log(
            io,
            "Ignoring [copy] prewarm: the worktree is not on the same filesystem as the repository",
            opts,
        );
        return None;
    }
    Some(PrewarmSession::begin(store, source_root))
}

/// Prepare clones of `directories` for the next start, and delete clones of any
/// other directory of `source_root`, without making this start wait for it.
pub(crate) fn refill_in_background(
    spawner: &dyn BackgroundSpawner,
    source_root: &str,
    directories: &[String],
) {
    let Some(vibe) = std::env::current_exe().ok() else {
        return;
    };
    let vibe = vibe.to_string_lossy();
    let mut argv = vec![&*vibe, SUBCOMMAND, "--", source_root];
    argv.extend(directories.iter().map(String::as_str));
    spawner.spawn_detached(&argv);
}

/// Delete what an earlier start prepared, now that prewarming is turned off.
pub(crate) fn delete_prepared(spawner: &dyn BackgroundSpawner, source_root: &str) {
    let has_clones = PrewarmStore::for_repository(Path::new(source_root))
        .is_some_and(|store| !store.prepared(Path::new(source_root)).is_empty());
    if has_clones {
        refill_in_background(spawner, source_root, &[]);
    }
}

/// `vibe __prewarm <source root> [directory]...`
pub fn prewarm_command(
    executor: &dyn CopyExecutor,
    source_root: &str,
    directories: &[String],
) -> Result<Outcome> {
    let source_root = Path::new(source_root);
    let store = PrewarmStore::for_repository(source_root).ok_or_else(|| {
        VibeError::Argument(format!("Not a git repository: {}", source_root.display()))
    })?;
    store
        .refill(source_root, directories, executor)
        .map_err(|e| VibeError::FileSystem(format!("Failed to prepare clones: {e}")))?;
    Ok(Outcome::none())
}
