//! Drive file + directory copies from glob-expanded patterns, with progress.
//!
//! Ported from `packages/core/src/utils/copy-runner.ts`. Files are copied
//! sequentially; directories are copied with a concurrency limit. The TS used
//! `Promise.all` over a shared index; here `copy_directories` spawns N worker
//! threads (`std::thread::scope`) pulling jobs from a shared `Mutex<VecDeque>`
//! (the `CopyExecutor`/`ProgressTracker` are `Send + Sync`), aggregating the
//! FIRST error like `Promise.all`. Per-FILE errors are caught + warned without
//! failing the whole op (TS parity for `copyFiles`).

use crate::copy::strategies::CopyExecutor;
use crate::copy::symlink::{normalize_relative, without_symlinked, SymlinkedPaths};
use crate::glob::{expand_copy_patterns, expand_directory_patterns};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use vibe_core::io::Io;
use vibe_core::output::{log_dry_run, sanitize_for_display, warn_log};
use vibe_core::progress::ProgressTracker;

const DEFAULT_COPY_CONCURRENCY: i64 = 4;
const MAX_COPY_CONCURRENCY: i64 = 32;

/// Resolve copy concurrency: `VIBE_COPY_CONCURRENCY` env → configured
/// concurrency (`copy.concurrency`) → default 4, clamped to 1..=32.
///
/// An invalid env value warns and uses the DEFAULT (not the configured value),
/// matching the TS `resolveCopyConcurrency`.
pub fn resolve_copy_concurrency(io: &impl Io, configured: Option<i64>) -> usize {
    if let Some(raw) = io.env("VIBE_COPY_CONCURRENCY") {
        match raw.trim().parse::<i64>() {
            Ok(n) if (1..=MAX_COPY_CONCURRENCY).contains(&n) => return n as usize,
            _ => {
                warn_log(
                    io,
                    &format!(
                        "Warning: Invalid VIBE_COPY_CONCURRENCY value '{raw}'. Must be an integer between 1 and {MAX_COPY_CONCURRENCY}. Using default: {DEFAULT_COPY_CONCURRENCY}"
                    ),
                );
                return DEFAULT_COPY_CONCURRENCY as usize;
            }
        }
    }

    if let Some(n) = configured {
        return n.clamp(1, MAX_COPY_CONCURRENCY) as usize;
    }

    DEFAULT_COPY_CONCURRENCY as usize
}

/// Drop the directories another entry in the same list already contains.
///
/// `dirs = ["a", "a/b"]` asks for one tree twice: cloning `a` puts `a/b` there
/// as part of it. The overlap is not merely redundant — `clonefile` refuses a
/// destination that already exists, so one of the two fails EEXIST (which one is
/// not fixed: the copies run concurrently, and a nested entry's `ensure_parent`
/// can materialise the ancestor's destination first). EEXIST is a SOFT error, so
/// [`crate::copy::strategies::CopyExecutor::copy_directory`] falls back to the
/// Standard recursive copy and rewrites file-by-file what the clone had just
/// placed. The result stays correct and nothing warns, which is why the cost is
/// invisible: measured on a 360MB / 17,789-file `node_modules`, `vibe start`
/// takes 3.0s with the overlap and 0.48s without it.
///
/// This is reached by ordinary config, not a contrived one. `dirs =
/// ["**/node_modules"]` expands to the root `node_modules` plus every nested one
/// npm and pnpm leave inside it, plus each workspace's own — 31 entries in this
/// repository, 27 of them contained in the root one.
///
/// Applied AFTER glob expansion for the same reason as [`without_symlinked`]: a
/// pattern only reveals the overlap once expanded.
///
/// Comparison is EXACT, deliberately, even though a case-insensitive volume
/// (the APFS and NTFS default, though both can be case-sensitive) makes `A/b`
/// and `a/b` one directory, an overlap this therefore misses. The two mistakes are not symmetric: failing to drop a
/// contained entry costs the redundant copy that happens today, while dropping
/// one that was NOT contained silently skips a directory the user asked for.
/// The safe direction is therefore to under-drop. Note this inverts
/// [`SymlinkedPaths`]'s choice, where folding case is the safe direction because
/// there an over-broad match skips a copy while an under-broad one writes
/// THROUGH the link into the origin repository.
///
/// An entry that cannot be normalized is kept rather than dropped, whatever made
/// it unnormalizable. The common case is a pattern naming the repository root —
/// anything built only from empty and `.` components (`""`, `"."`, `"./"`,
/// `"./."`, …) reduces to no components at all — but the set is not enumerated
/// here on purpose: a Windows drive-relative pattern (`C:foo`) is not absolute,
/// so it too can reach this filter and normalize to `None`.
///
/// Keeping them is the conservative choice in every case. Whatever the copy
/// layer does with such an entry today, it keeps doing; deciding their fate is
/// not this filter's business, and dropping one here would silently alter
/// behaviour that predates this change.
fn without_contained_by_siblings(dirs: &[String]) -> Vec<String> {
    let normalized: Vec<Option<Vec<String>>> = dirs.iter().map(|d| normalize_relative(d)).collect();

    dirs.iter()
        .enumerate()
        .filter(|(i, _)| {
            let Some(mine) = &normalized[*i] else {
                return true;
            };
            // Kept unless some OTHER entry contains this one. A strict
            // ancestor always wins; for two entries that normalize to the SAME
            // path the tie is broken by index so exactly one survives — dropping
            // on `<=` alone would discard both halves of the pair.
            //
            // The equal case is not hypothetical: `glob.rs` dedupes non-glob
            // patterns by their literal string, so `dirs = ["a", "./a"]` and
            // `["a", "a/"]` both reach here as two entries naming one directory,
            // and would otherwise hit the very EEXIST fallback this removes.
            !normalized.iter().enumerate().any(|(j, other)| {
                if *i == j {
                    return false;
                }
                let Some(other) = other else { return false };
                if other.len() == mine.len() {
                    return j < *i && other == mine;
                }
                other.len() < mine.len() && mine.starts_with(other.as_slice())
            })
        })
        .map(|(_, d)| d.clone())
        .collect()
}

/// Drop the files that copying one of `dirs` is about to bring along anyway.
///
/// Copying `node_modules/a.js` on its own creates `node_modules` in the
/// worktree, and a directory that exists can neither be cloned in one step nor
/// be replaced by a prepared clone (`copy.prewarm`). One such file therefore
/// makes the whole directory slow to copy, with nothing to show why.
///
/// `dirs` must be what will really be copied ([`resolve_directories`]). Against
/// the raw patterns, a file could be dropped in favour of a directory that is
/// itself skipped because it holds a `[copy] symlink` entry.
///
/// A file is only dropped when the result is the same without it:
///
/// - The directory does not exist in the worktree yet. Into an existing one, the
///   Linux copy only adds what is missing, so an edited file that git also
///   checked out (`[copy] modified`) arrives through the file copy or not at all.
/// - The source is a regular file, not reached through a symlink. The file copy
///   follows links while the directory copy recreates them, and for a path that
///   does not exist the file copy's warning is how a typo gets noticed.
///
/// Paths are compared exactly, for the reason given at
/// [`without_contained_by_siblings`]: a missed overlap only costs time.
pub fn without_carried_by_directories(
    files: Vec<String>,
    dirs: &[String],
    repo_root: &str,
    worktree_path: &str,
) -> Vec<String> {
    let new_dirs: HashSet<PathBuf> = dirs
        .iter()
        .filter_map(|dir| normalize_relative(dir))
        .map(PathBuf::from_iter)
        .filter(|dir| is_absent(&Path::new(worktree_path).join(dir)))
        .collect();
    if new_dirs.is_empty() {
        return files;
    }
    let Ok(canonical_root) = std::fs::canonicalize(repo_root) else {
        return files;
    };

    // Matches tend to share their parents, so each parent is resolved once.
    let mut real_parents: HashMap<PathBuf, bool> = HashMap::new();
    let mut is_carried = |file: &str| {
        let Some(relative) = normalize_relative(file).map(PathBuf::from_iter) else {
            return false;
        };
        let Some(parent) = relative.parent() else {
            return false;
        };
        if !parent.ancestors().any(|dir| new_dirs.contains(dir)) {
            return false;
        }
        let has_real_parent =
            *real_parents
                .entry(parent.to_path_buf())
                .or_insert_with_key(|parent| {
                    let expected = canonical_root.join(parent);
                    std::fs::canonicalize(&expected).is_ok_and(|real| real == expected)
                });
        // The path as written, so that `a.js/` stays the error it is.
        has_real_parent
            && std::fs::symlink_metadata(join(repo_root, file)).is_ok_and(|meta| meta.is_file())
    };
    files.into_iter().filter(|file| !is_carried(file)).collect()
}

/// Whether nothing at all is at `path`, not even a dangling symlink. An
/// unreadable path counts as present.
fn is_absent(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound)
}

/// Join two path segments with `/` (forward-slash join, like node `path.join`).
fn join(a: &str, b: &str) -> String {
    std::path::Path::new(a)
        .join(b)
        .to_string_lossy()
        .into_owned()
}

/// Copy files matching `patterns` from `repo_root` into `worktree_path`.
///
/// Sequential, glob-expanded, one progress task per file. A per-file failure is
/// warned and the task failed, but the overall op continues (TS parity).
///
/// `symlinked` are the entries a link was actually CREATED for (not the raw
/// config); anything expanding to one of them (or under one) is dropped AFTER
/// expansion, because a glob only reveals the overlap once expanded — see
/// [`without_symlinked`], applied in [`copy_resolved_files`].
#[allow(clippy::too_many_arguments)]
pub fn copy_files(
    io: &impl Io,
    executor: &impl CopyExecutor,
    tracker: &dyn ProgressTracker,
    patterns: &[String],
    symlinked: &SymlinkedPaths,
    repo_root: &str,
    worktree_path: &str,
    dry_run: bool,
) {
    let files = expand_copy_patterns(io, patterns, repo_root);
    copy_resolved_files(
        io,
        executor,
        tracker,
        &files,
        symlinked,
        repo_root,
        worktree_path,
        dry_run,
    );
}

/// Copy an ALREADY-RESOLVED list of repo-relative files.
///
/// Split out of [`copy_files`] for sources that are not patterns: git-derived
/// paths (`[copy] untracked` / `modified`) are literal filenames, and a filename
/// containing `[`, `{`, `*` or `?` would be misread as a glob if it went through
/// the pattern expander. Callers that mix both concatenate the expanded patterns
/// with their literal paths and call this once, so a single progress phase and a
/// single dedup pass cover everything.
///
/// The symlink exclusion lives HERE rather than in [`copy_files`] so it covers
/// the git-derived candidates too: a file `git status` reports under a directory
/// that was actually symlinked is already visible through the link, and copying
/// it would write THROUGH the link back into the origin repo.
#[allow(clippy::too_many_arguments)]
pub fn copy_resolved_files(
    io: &impl Io,
    executor: &impl CopyExecutor,
    tracker: &dyn ProgressTracker,
    files: &[String],
    symlinked: &SymlinkedPaths,
    repo_root: &str,
    worktree_path: &str,
    dry_run: bool,
) {
    let files = &without_symlinked(symlinked, files);
    if files.is_empty() {
        return;
    }

    if dry_run {
        log_dry_run(io, "Would copy files:");
        for file in files {
            // Sanitized because this list can contain git-derived filenames
            // (`[copy] untracked` / `modified`), i.e. names an attacker who can
            // land a file in the repo controls; a raw ESC or bidi override here
            // would rewrite the terminal around the dry-run report.
            log_dry_run(io, &format!("  - {}", sanitize_for_display(file)));
        }
        return;
    }

    let phase = tracker.add_phase("Copying files");
    // Why sanitize here when `progress::render_line` already does: the label is
    // also what a `RecordingTracker`-style consumer and the warning below print,
    // and the helper is idempotent, so keeping it makes this call site safe
    // independently of which renderer is installed. Only the LABEL is sanitized
    // — the src/dest paths below are built from the untouched `file`, so a name
    // containing a control character is still copied verbatim.
    let task_ids: Vec<_> = files
        .iter()
        .map(|f| tracker.add_task(phase, &sanitize_for_display(f)))
        .collect();

    for (i, file) in files.iter().enumerate() {
        let src = join(repo_root, file);
        let dest = join(worktree_path, file);
        tracker.start_task(task_ids[i]);
        match executor.copy_file(&src, &dest) {
            Ok(()) => tracker.complete_task(task_ids[i]),
            Err(e) => {
                // The error text is sanitized too, not just the label: the copy
                // strategies build their messages as `... failed: {src} -> {dest}:
                // {io_error}`, which re-embeds the very filename the label took
                // care to neutralize. Sanitizing only the label would leave the
                // escape sequence a few characters further along the same line.
                let msg = sanitize_for_display(&e.to_string());
                tracker.fail_task(task_ids[i], &msg);
                warn_log(
                    io,
                    &format!(
                        "Warning: Failed to copy {}: {msg}",
                        sanitize_for_display(file)
                    ),
                );
            }
        }
    }
}

/// Expand `[copy] dirs` to the directories that will be copied, each tree once.
///
/// `symlinked` are the `[copy] symlink` entries; see [`copy_files`] for why the
/// exclusion has to happen after expansion.
pub fn resolve_directories(
    io: &impl Io,
    patterns: &[String],
    symlinked: &SymlinkedPaths,
    repo_root: &str,
) -> Vec<String> {
    // Contained entries are dropped LAST: `without_symlinked` may remove the
    // very ancestor that would have covered a nested entry, and dropping the
    // nested one against an ancestor that is no longer being copied would leave
    // it uncopied altogether.
    without_contained_by_siblings(&without_symlinked(
        symlinked,
        // `!covers`: a match that `without_symlinked` is about to drop is not
        // copied, so its other subdirectories have to be looked for.
        &expand_directory_patterns(io, patterns, repo_root, &|dir| !symlinked.covers(dir)),
    ))
}

/// Copy directories matching `patterns`: [`resolve_directories`] followed by
/// [`copy_resolved_directories`].
#[allow(clippy::too_many_arguments)]
pub fn copy_directories<E, T>(
    io: &impl Io,
    executor: &E,
    tracker: &T,
    patterns: &[String],
    symlinked: &SymlinkedPaths,
    repo_root: &str,
    worktree_path: &str,
    dry_run: bool,
    concurrency: usize,
) -> Result<(), String>
where
    E: CopyExecutor + Sync,
    T: ProgressTracker + Sync,
{
    let dirs = resolve_directories(io, patterns, symlinked, repo_root);
    copy_resolved_directories(
        io,
        executor,
        tracker,
        &dirs,
        repo_root,
        worktree_path,
        dry_run,
        concurrency,
    )
}

/// Copy already-resolved directories with a concurrency limit.
///
/// Returns the FIRST per-directory error (aggregated like `Promise.all`), or
/// `Ok(())`. (Unlike `copy_files`, the TS `copyDirectories` lets a per-dir error
/// reject the batch — here we surface it so the caller can react.)
#[allow(clippy::too_many_arguments)]
pub fn copy_resolved_directories<E, T>(
    io: &impl Io,
    executor: &E,
    tracker: &T,
    dirs: &[String],
    repo_root: &str,
    worktree_path: &str,
    dry_run: bool,
    concurrency: usize,
) -> Result<(), String>
where
    E: CopyExecutor + Sync,
    T: ProgressTracker + Sync,
{
    if dirs.is_empty() {
        return Ok(());
    }

    if dry_run {
        log_dry_run(io, "Would copy directories:");
        for dir in dirs {
            log_dry_run(io, &format!("  - {}", sanitize_for_display(dir)));
        }
        return Ok(());
    }

    if io.env("VIBE_DEBUG").is_some() {
        warn_log(
            io,
            &format!("[vibe] Copy strategy: {}", executor.directory_strategy()),
        );
    }
    let phase = tracker.add_phase(&format!(
        "Copying directories ({})",
        executor.directory_strategy()
    ));
    let task_ids: Vec<_> = dirs
        .iter()
        .map(|d| tracker.add_task(phase, &sanitize_for_display(d)))
        .collect();

    // Shared job queue of (index, dir). Workers pull until empty. Per-dir
    // failures are recorded here (NOT logged in-thread) because the injected
    // `Io` (e.g. FakeIo) is not `Sync`; we emit the warnings on the main thread
    // after the scope joins.
    let queue: Mutex<VecDeque<(usize, String)>> =
        Mutex::new(dirs.iter().cloned().enumerate().collect());
    let failures: Mutex<Vec<(usize, String, String)>> = Mutex::new(Vec::new());

    let workers = concurrency.clamp(1, dirs.len());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let job = {
                    let mut q = queue.lock().expect("copy queue mutex poisoned");
                    q.pop_front()
                };
                let Some((i, dir)) = job else { break };

                let src = join(repo_root, &dir);
                let dest = join(worktree_path, &dir);
                tracker.start_task(task_ids[i]);
                match executor.copy_directory(&src, &dest) {
                    Ok(()) => tracker.complete_task(task_ids[i]),
                    Err(e) => {
                        // Sanitized for the same reason as in `copy_resolved_files`:
                        // the message embeds `src`/`dest`, i.e. a repo-derived name.
                        let msg = sanitize_for_display(&e.to_string());
                        tracker.fail_task(task_ids[i], &msg);
                        failures
                            .lock()
                            .expect("failures mutex poisoned")
                            .push((i, dir, msg));
                    }
                }
            });
        }
    });

    // Emit warnings in stable index order, and aggregate the first error (the
    // lowest-index failure) so the result is deterministic regardless of which
    // worker thread hit it first — matching `Promise.all`'s first-rejection.
    let mut failures = failures.into_inner().expect("failures mutex poisoned");
    failures.sort_by_key(|(i, _, _)| *i);
    for (_, dir, msg) in &failures {
        warn_log(
            io,
            &format!(
                "Warning: Failed to copy directory {}: {msg}",
                sanitize_for_display(dir)
            ),
        );
    }
    match failures.first() {
        Some((_, _, msg)) => Err(msg.clone()),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copy::strategies::FakeCopyExecutor;
    use crate::copy::types::{CopyError, CopyStrategyKind};
    use vibe_core::io::FakeIo;
    use vibe_core::progress::{NodeId, NullTracker};
    use vibe_test_support::{fake_root, Fixture};

    fn pats(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    // --- resolve_copy_concurrency precedence ---

    #[test]
    fn env_overrides_config() {
        let io = FakeIo::new().with_env("VIBE_COPY_CONCURRENCY", "16");
        assert_eq!(resolve_copy_concurrency(&io, Some(8)), 16);
    }

    #[test]
    fn invalid_env_warns_and_uses_default_not_config() {
        let io = FakeIo::new().with_env("VIBE_COPY_CONCURRENCY", "999");
        // Invalid env → DEFAULT (4), NOT the config value (8).
        assert_eq!(resolve_copy_concurrency(&io, Some(8)), 4);
        assert!(io.stderr_text().contains("Invalid VIBE_COPY_CONCURRENCY"));
    }

    #[test]
    fn config_used_when_no_env() {
        let io = FakeIo::new();
        assert_eq!(resolve_copy_concurrency(&io, Some(7)), 7);
    }

    #[test]
    fn default_when_nothing_set() {
        let io = FakeIo::new();
        assert_eq!(resolve_copy_concurrency(&io, None), 4);
    }

    // --- copy_files behavior ---

    #[test]
    fn copy_files_records_each_src_dest() {
        let fx = Fixture::new();
        fx.write(".env", "a");
        fx.write("config.toml", "b");
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Standard);
        let tracker = NullTracker;
        let worktree = fake_root("wt");
        copy_files(
            &io,
            &exec,
            &tracker,
            &pats(&[".env", "config.toml"]),
            &SymlinkedPaths::none(),
            fx.path().to_str().unwrap(),
            worktree.to_str().unwrap(),
            false,
        );
        let copies = exec.file_copies.lock().unwrap();
        assert_eq!(copies.len(), 2);
        assert!(copies[0].0.ends_with(".env"));
        // Built the same way the product builds it, so the assertion states the
        // destination rather than a separator convention.
        assert_eq!(copies[0].1, worktree.join(".env").to_string_lossy());
    }

    #[test]
    fn copy_files_per_file_error_does_not_abort() {
        let fx = Fixture::new();
        fx.write("good.txt", "a");
        fx.write("bad.txt", "b");
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Standard)
            .fail_on("bad.txt", CopyError::Failed("disk full".into()));
        let tracker = NullTracker;
        copy_files(
            &io,
            &exec,
            &tracker,
            &pats(&["good.txt", "bad.txt"]),
            &SymlinkedPaths::none(),
            fx.path().to_str().unwrap(),
            "/wt",
            false,
        );
        // Both were attempted; the failure was warned, not propagated.
        assert_eq!(exec.file_copies.lock().unwrap().len(), 2);
        assert!(io.stderr_text().contains("Failed to copy bad.txt"));
    }

    #[test]
    fn copy_files_dry_run_logs_and_skips() {
        let fx = Fixture::new();
        fx.write(".env", "a");
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Standard);
        let tracker = NullTracker;
        copy_files(
            &io,
            &exec,
            &tracker,
            &pats(&[".env"]),
            &SymlinkedPaths::none(),
            fx.path().to_str().unwrap(),
            "/wt",
            true,
        );
        assert!(exec.file_copies.lock().unwrap().is_empty());
        assert!(io.stderr_text().contains("[dry-run] Would copy files:"));
        assert!(io.stderr_text().contains("  - .env"));
    }

    // --- `[copy] symlink` exclusion happens AFTER glob expansion ---

    /// `dirs = [".*"]` does not compare equal to `symlink = [".cache"]`, but it
    /// EXPANDS to it. Copying it would run the strategy into the destination
    /// that was just symlinked at the origin's `.cache`, writing through the
    /// link and corrupting the shared directory.
    #[test]
    fn copy_directories_drops_a_glob_match_that_is_symlinked() {
        let fx = Fixture::new();
        fx.mkdir(".cache");
        fx.mkdir(".turbo");
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Clone);
        let res = copy_directories(
            &io,
            &exec,
            &NullTracker,
            &pats(&[".*"]),
            &SymlinkedPaths::from_patterns(&pats(&[".cache"]), false),
            fx.path().to_str().unwrap(),
            "/wt",
            false,
            4,
        );
        assert!(res.is_ok());
        let copied: Vec<String> = exec
            .dir_copies
            .lock()
            .unwrap()
            .iter()
            .map(|(src, _)| src.clone())
            .collect();
        assert!(
            copied.iter().all(|s| !s.ends_with(".cache")),
            "the symlinked directory must not be copied: {copied:?}"
        );
        assert!(
            copied.iter().any(|s| s.ends_with(".turbo")),
            "the other glob matches must still be copied: {copied:?}"
        );
    }

    /// The same hole on the file side: a file UNDER a shared directory would be
    /// copied through the link into the origin worktree.
    #[test]
    fn copy_files_drops_a_glob_match_under_a_symlinked_directory() {
        let fx = Fixture::new();
        fx.write(".cache/secret.json", "shared");
        fx.write("keep.json", "mine");
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Standard);
        copy_files(
            &io,
            &exec,
            &NullTracker,
            &pats(&["**/*.json"]),
            &SymlinkedPaths::from_patterns(&pats(&[".cache"]), false),
            fx.path().to_str().unwrap(),
            "/wt",
            false,
        );
        let copied: Vec<String> = exec
            .file_copies
            .lock()
            .unwrap()
            .iter()
            .map(|(src, _)| src.clone())
            .collect();
        assert!(
            copied.iter().all(|s| !s.contains(".cache")),
            "must not copy through the shared link: {copied:?}"
        );
        assert!(
            copied.iter().any(|s| s.ends_with("keep.json")),
            "unrelated matches must survive: {copied:?}"
        );
    }

    /// On a case-insensitive volume (APFS, NTFS) `dirs = [".cache"]` names the
    /// SAME directory entry as `symlink = [".Cache"]`, so the copy would land on
    /// the link and write through it into the origin. The exclusion must fold
    /// case exactly when the destination filesystem does.
    #[test]
    fn case_variant_spelling_is_excluded_on_a_case_insensitive_volume() {
        let fx = Fixture::new();
        fx.mkdir(".cache");
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Clone);
        let res = copy_directories(
            &io,
            &exec,
            &NullTracker,
            &pats(&[".cache"]),
            &SymlinkedPaths::from_patterns(&pats(&[".Cache"]), true),
            fx.path().to_str().unwrap(),
            "/wt",
            false,
            4,
        );
        assert!(res.is_ok());
        assert!(
            exec.dir_copies.lock().unwrap().is_empty(),
            "a case-variant spelling must not be copied through the link"
        );
    }

    /// The same pair on a case-SENSITIVE volume names two different directories,
    /// so the copy must still run — the fold is driven by the filesystem, not by
    /// a blanket rule that would silently drop legitimate copies on Linux.
    #[test]
    fn case_variant_spelling_is_copied_on_a_case_sensitive_volume() {
        let fx = Fixture::new();
        fx.mkdir(".cache");
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Clone);
        let res = copy_directories(
            &io,
            &exec,
            &NullTracker,
            &pats(&[".cache"]),
            &SymlinkedPaths::from_patterns(&pats(&[".Cache"]), false),
            fx.path().to_str().unwrap(),
            "/wt",
            false,
            4,
        );
        assert!(res.is_ok());
        assert_eq!(exec.dir_copies.lock().unwrap().len(), 1);
    }

    /// The git-derived candidates (`[copy] untracked` / `modified`) reach the
    /// runner as literal paths that never went through the glob expander, so the
    /// exclusion has to live in `copy_resolved_files` to see them at all. A file
    /// `git status` reports under a shared directory is already visible through
    /// the link; copying it would write through the link into the origin repo.
    #[test]
    fn resolved_git_derived_paths_under_a_symlinked_directory_are_dropped() {
        let fx = Fixture::new();
        fx.write(".cache/untracked.bin", "shared");
        fx.write("notes.txt", "mine");
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Standard);
        copy_resolved_files(
            &io,
            &exec,
            &NullTracker,
            &[".cache/untracked.bin".to_string(), "notes.txt".to_string()],
            &SymlinkedPaths::from_patterns(&pats(&[".cache"]), false),
            fx.path().to_str().unwrap(),
            "/wt",
            false,
        );
        let copied: Vec<String> = exec
            .file_copies
            .lock()
            .unwrap()
            .iter()
            .map(|(src, _)| src.clone())
            .collect();
        assert!(
            copied.iter().all(|s| !s.contains(".cache")),
            "a git-derived path under a created symlink must not be copied: {copied:?}"
        );
        assert!(
            copied.iter().any(|s| s.ends_with("notes.txt")),
            "unrelated git-derived paths must still be copied: {copied:?}"
        );
    }

    #[test]
    fn dry_run_neutralizes_control_characters_in_git_derived_names() {
        // `[copy] untracked` feeds real filenames straight into this list, so a
        // name carrying an ESC sequence or a bidi override must not reach the
        // terminal intact: it could clear the line or visually reverse the path.
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Standard);
        let tracker = NullTracker;
        let nasty = "evil\u{1b}[2K\u{202e}gnp.exe";
        copy_resolved_files(
            &io,
            &exec,
            &tracker,
            &[nasty.to_string()],
            &SymlinkedPaths::none(),
            "/repo",
            "/wt",
            true,
        );
        let out = io.stderr_text();
        assert!(
            !out.contains('\u{1b}') && !out.contains('\u{202e}'),
            "control characters reached the terminal: {out:?}"
        );
        assert!(out.contains("evil\u{fffd}[2K\u{fffd}gnp.exe"), "{out:?}");
    }

    #[test]
    fn copy_failure_warning_neutralizes_control_characters() {
        // No fixture: the fake executor never touches the filesystem, and a name
        // carrying an ESC byte cannot even be created on Windows (NTFS).
        let nasty = "bad\u{1b}[2Kname.txt";
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Standard)
            .fail_on(nasty, CopyError::Failed("disk full".into()));
        let tracker = NullTracker;
        copy_resolved_files(
            &io,
            &exec,
            &tracker,
            &[nasty.to_string()],
            &SymlinkedPaths::none(),
            "/repo",
            "/wt",
            false,
        );
        let out = io.stderr_text();
        assert!(
            out.contains("Failed to copy bad\u{fffd}[2Kname.txt"),
            "{out:?}"
        );
        assert!(!out.contains('\u{1b}'), "{out:?}");
        // The copy itself still used the real, unsanitized name.
        let copies = exec.file_copies.lock().unwrap();
        assert!(copies[0].0.contains(nasty), "{:?}", copies[0].0);
    }

    #[test]
    fn copy_failure_neutralizes_control_characters_inside_the_error_text() {
        // The real strategies phrase failures as `... failed: {src} -> {dest}: {e}`,
        // so the attacker-controlled filename appears a SECOND time inside the
        // error message. Sanitizing only the label would still let an ESC reach the
        // terminal, a few characters further along the same warning line.
        // No fixture, for the same Windows reason as the warning test above.
        let nasty = "bad\u{1b}[2Kname.txt";
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Standard).fail_on(
            nasty,
            CopyError::Failed(format!(
                "Standard copy failed: /repo/{nasty} -> /wt/{nasty}: No space left on device"
            )),
        );
        let tracker = RecordingTracker::default();
        copy_resolved_files(
            &io,
            &exec,
            &tracker,
            &[nasty.to_string()],
            &SymlinkedPaths::none(),
            "/repo",
            "/wt",
            false,
        );
        let out = io.stderr_text();
        assert!(
            !out.contains('\u{1b}'),
            "the error text leaked a control character: {out:?}"
        );
        // The message is still there and still names the file, just neutralized.
        assert!(
            out.contains("Standard copy failed: /repo/bad\u{fffd}[2Kname.txt"),
            "{out:?}"
        );
        // The same text is handed to the progress tracker, which renders it to the
        // terminal on its own, so it must be neutralized there too.
        let failures = tracker.failures.lock().unwrap();
        assert_eq!(failures.len(), 1);
        assert!(
            !failures[0].contains('\u{1b}'),
            "fail_task received an unsanitized message: {:?}",
            failures[0]
        );
    }

    /// A tracker that captures the message passed to `fail_task`, so a test can
    /// assert on what the live renderer would draw.
    #[derive(Default)]
    struct RecordingTracker {
        failures: Mutex<Vec<String>>,
    }

    impl ProgressTracker for RecordingTracker {
        fn add_phase(&self, _label: &str) -> NodeId {
            NodeId(0)
        }
        fn add_task(&self, _parent: NodeId, _label: &str) -> NodeId {
            NodeId(0)
        }
        fn start_task(&self, _id: NodeId) {}
        fn complete_task(&self, _id: NodeId) {}
        fn fail_task(&self, _id: NodeId, err: &str) {
            self.failures
                .lock()
                .expect("failures mutex poisoned")
                .push(err.to_string());
        }
        fn skip_task(&self, _id: NodeId) {}
        fn start(&self) {}
        fn finish(&self) {}
    }

    // --- copy_directories concurrency + error aggregation ---

    // --- contained-entry elimination ---

    #[test]
    fn a_directory_contained_by_another_entry_is_dropped() {
        // `a` already brings `a/b` and `a/b/c` with it. Copying them again is
        // not free: clonefile fails EEXIST on a destination that already exists,
        // and that soft error demotes the copy to the Standard recursive
        // fallback, which rewrites every file the clone had just placed.
        let kept = without_contained_by_siblings(&[
            "a".to_string(),
            "a/b".to_string(),
            "a/b/c".to_string(),
        ]);
        assert_eq!(kept, vec!["a".to_string()]);
    }

    #[test]
    fn siblings_and_partial_name_matches_are_all_kept() {
        // Containment is by PATH COMPONENT, not by string prefix: `node_modules2`
        // starts with `node_modules` as text but is a different directory, and
        // dropping it would silently skip a copy the user asked for.
        let kept = without_contained_by_siblings(&[
            "node_modules".to_string(),
            "node_modules2".to_string(),
            "packages/a".to_string(),
            "packages/b".to_string(),
        ]);
        assert_eq!(
            kept,
            vec![
                "node_modules".to_string(),
                "node_modules2".to_string(),
                "packages/a".to_string(),
                "packages/b".to_string(),
            ]
        );
    }

    #[test]
    fn a_glob_match_dropped_for_a_symlink_still_yields_its_other_subdirectories() {
        // The glob walk stops at directories that will be copied whole. `a` is
        // not one of them once `a/shared` is a link, so `a/own` has to be found
        // by descending — pruning at `a` would silently copy nothing.
        let fx = Fixture::new();
        fx.mkdir("a/shared");
        fx.mkdir("a/own");
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Clone);
        copy_directories(
            &FakeIo::new(),
            &exec,
            &NullTracker,
            &pats(&["a*"]),
            &SymlinkedPaths::from_patterns(&pats(&["a/shared"]), false),
            fx.path().to_str().unwrap(),
            "/wt",
            false,
            4,
        )
        .unwrap();
        let copies = exec.dir_copies.lock().unwrap();
        assert_eq!(copies.len(), 1, "only `a/own` is left to copy: {copies:?}");
        assert!(vibe_test_support::to_slash(&copies[0].0).ends_with("a/own"));
    }

    #[test]
    fn a_nested_entry_survives_when_a_symlink_removes_its_ancestor() {
        // The two filters must run symlink-first, and this pins WHY by composing
        // them in both orders over one input.
        //
        // `symlink = ["a/c"]` makes `without_symlinked` drop `a` — copying it
        // would write through the created link into the origin — while keeping
        // its sibling subtree `a/b`. Production order therefore ends at `a/b`,
        // which still gets copied.
        //
        // Reversed, containment runs first and drops `a/b` (contained by `a`),
        // then the symlink filter drops `a`, and NOTHING is copied: the user
        // asked for `a/b` and silently got no directory at all.
        let dirs = vec!["a".to_string(), "a/b".to_string()];
        let symlinked = SymlinkedPaths::from_patterns(&["a/c".to_string()], false);

        let production = without_contained_by_siblings(&without_symlinked(&symlinked, &dirs));
        assert_eq!(
            production,
            vec!["a/b".to_string()],
            "symlink-first must leave the nested entry to be copied"
        );

        let reversed = without_symlinked(&symlinked, &without_contained_by_siblings(&dirs));
        assert!(
            reversed.is_empty(),
            "containment-first loses the directory entirely — this is what the \
             ordering prevents, so if this ever becomes non-empty the two \
             filters no longer conflict and the ordering comment is stale"
        );
    }

    #[test]
    fn entries_that_normalize_to_the_same_directory_collapse_to_one() {
        // `glob.rs` dedupes non-glob patterns by their literal string, so these
        // pairs each arrive as two entries naming one directory — exactly the
        // EEXIST-then-fallback case this filter exists to remove. Exactly one
        // must survive: dropping both would skip the copy altogether.
        assert_eq!(
            without_contained_by_siblings(&["a".to_string(), "./a".to_string()]),
            vec!["a".to_string()]
        );
        assert_eq!(
            without_contained_by_siblings(&["./a".to_string(), "a".to_string()]),
            vec!["./a".to_string()],
            "the first spelling wins, so the survivor is stable rather than \
             depending on which form the user happened to write second"
        );
        assert_eq!(
            without_contained_by_siblings(&["a/b".to_string(), "a/./b".to_string()]),
            vec!["a/b".to_string()]
        );
    }

    #[test]
    fn case_differing_entries_are_both_kept() {
        // Exact comparison, deliberately. On a case-insensitive volume these
        // name one directory and the overlap is missed — costing the redundant
        // copy that happens today. The alternative errs the other way: on a
        // case-SENSITIVE volume folding case would drop a genuinely distinct
        // directory, and a silently missing directory is worse than a slow one.
        let kept = without_contained_by_siblings(&["a".to_string(), "A/b".to_string()]);
        assert_eq!(kept, vec!["a".to_string(), "A/b".to_string()]);
    }

    #[test]
    fn an_entry_that_cannot_be_normalized_is_passed_through_unchanged() {
        // What this pins is that the filter has no opinion of its own about an
        // entry it cannot normalize: whatever reaches it, reaches the copy layer
        // unaltered. These two particular spellings are stopped earlier by
        // `expand_directory_patterns`, but others are not (a Windows
        // drive-relative `C:foo` is not absolute), so the pass-through is a
        // property worth pinning rather than a vacuous one.
        let kept = without_contained_by_siblings(&["/abs".to_string(), "../up".to_string()]);
        assert_eq!(kept, vec!["/abs".to_string(), "../up".to_string()]);
    }

    #[test]
    fn copy_directories_copies_all_dirs() {
        let fx = Fixture::new();
        fx.mkdir("node_modules");
        fx.mkdir(".cache");
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Clone);
        let tracker = NullTracker;
        let res = copy_directories(
            &io,
            &exec,
            &tracker,
            &pats(&["node_modules", ".cache"]),
            &SymlinkedPaths::none(),
            fx.path().to_str().unwrap(),
            "/wt",
            false,
            4,
        );
        assert!(res.is_ok());
        assert_eq!(exec.dir_copies.lock().unwrap().len(), 2);
    }

    #[test]
    fn copy_directories_aggregates_first_error() {
        let fx = Fixture::new();
        fx.mkdir("ok_dir");
        fx.mkdir("bad_dir");
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Clone)
            .fail_on("bad_dir", CopyError::Failed("boom".into()));
        let tracker = NullTracker;
        let res = copy_directories(
            &io,
            &exec,
            &tracker,
            &pats(&["ok_dir", "bad_dir"]),
            &SymlinkedPaths::none(),
            fx.path().to_str().unwrap(),
            "/wt",
            // concurrency 1 makes ordering deterministic for the assertion.
            false,
            1,
        );
        assert_eq!(res, Err("boom".to_string()));
        assert!(io
            .stderr_text()
            .contains("Failed to copy directory bad_dir"));
    }

    // --- G-14: concurrency limit is honored ---

    #[test]
    fn copy_directories_honors_concurrency_limit() {
        use std::sync::atomic::Ordering;
        let fx = Fixture::new();
        // Eight directories so a too-loose limit would clearly exceed the cap.
        let names: Vec<String> = (0..8).map(|i| format!("dir{i}")).collect();
        for n in &names {
            fx.mkdir(n);
        }
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Clone).observing_concurrency();
        let tracker = NullTracker;
        let limit = 2;
        let res = copy_directories(
            &io,
            &exec,
            &tracker,
            &names,
            &SymlinkedPaths::none(),
            fx.path().to_str().unwrap(),
            "/wt",
            false,
            limit,
        );
        assert!(res.is_ok());
        assert_eq!(exec.dir_copies.lock().unwrap().len(), 8);
        // No more than `limit` directory copies ran simultaneously.
        let peak = exec.max_in_flight.load(Ordering::SeqCst);
        assert!(
            peak <= limit,
            "concurrency limit {limit} exceeded: peak in-flight was {peak}"
        );
        // And the limit was actually reached (proves it ran in parallel, not serial).
        assert!(
            peak >= 2,
            "expected parallelism up to the limit; peak was {peak}"
        );
    }

    #[test]
    fn copy_directories_dry_run_logs_and_skips() {
        let fx = Fixture::new();
        fx.mkdir("node_modules");
        let io = FakeIo::new();
        let exec = FakeCopyExecutor::new(CopyStrategyKind::Standard);
        let tracker = NullTracker;
        let res = copy_directories(
            &io,
            &exec,
            &tracker,
            &pats(&["node_modules"]),
            &SymlinkedPaths::none(),
            fx.path().to_str().unwrap(),
            "/wt",
            true,
            4,
        );
        assert!(res.is_ok());
        assert!(exec.dir_copies.lock().unwrap().is_empty());
        assert!(io
            .stderr_text()
            .contains("[dry-run] Would copy directories:"));
    }

    // --- files that a copied directory brings along ---

    /// Which of `files` are still copied one by one, next to `dirs`.
    fn kept(fx: &Fixture, files: &[&str], dirs: &[&str]) -> Vec<String> {
        fx.mkdir("wt");
        without_carried_by_directories(
            pats(files),
            &pats(dirs),
            fx.join("repo").to_str().unwrap(),
            fx.join("wt").to_str().unwrap(),
        )
    }

    #[test]
    fn files_inside_a_copied_directory_are_dropped() {
        let fx = Fixture::new();
        for file in ["dep/a.js", "dep/lib/b.js", "deps/c.js", "pkg/dep/d.js", "e"] {
            fx.write(format!("repo/{file}"), "x");
        }
        assert_eq!(
            kept(
                &fx,
                &[
                    "dep/a.js",
                    "./dep/lib/b.js",
                    "deps/c.js",
                    "pkg/dep/d.js",
                    "e"
                ],
                &["./dep/", "pkg/dep"],
            ),
            ["deps/c.js", "e"]
        );
    }

    /// Copying `a/b` does not bring `a/x` along, nor something named `a`.
    #[test]
    fn files_above_a_copied_directory_are_kept() {
        let fx = Fixture::new();
        fx.write("repo/a/b/c", "x");
        fx.write("repo/a/x", "x");
        assert_eq!(kept(&fx, &["a", "a/x"], &["a/b"]), ["a", "a/x"]);
    }

    /// The Linux copy keeps what an existing directory already holds, so an
    /// edited file that git checked out as well has to be copied by itself.
    #[test]
    fn files_are_kept_when_the_directory_is_already_in_the_worktree() {
        let fx = Fixture::new();
        fx.write("repo/tracked/a", "edited");
        fx.write("repo/new/b", "x");
        fx.write("wt/tracked/a", "committed");
        assert_eq!(
            kept(&fx, &["tracked/a", "new/b"], &["tracked", "new"]),
            ["tracked/a"]
        );
    }

    /// `dep` is not copied, because that would replace the shared `dep/cache`,
    /// so nothing but the file copy brings `dep/a.js` along.
    #[test]
    fn files_are_kept_when_a_symlink_entry_stops_the_directory_copy() {
        let fx = Fixture::new();
        fx.write("repo/dep/a.js", "x");
        fx.mkdir("repo/dep/cache");
        let dirs = resolve_directories(
            &FakeIo::new(),
            &pats(&["dep"]),
            &SymlinkedPaths::from_patterns(&pats(&["dep/cache"]), false),
            fx.join("repo").to_str().unwrap(),
        );
        let dirs: Vec<&str> = dirs.iter().map(String::as_str).collect();
        assert_eq!(kept(&fx, &["dep/a.js"], &dirs), ["dep/a.js"]);
    }

    /// The warning about a file that is not there is how a typo gets noticed.
    #[test]
    fn files_that_do_not_exist_are_kept_for_their_warning() {
        let fx = Fixture::new();
        fx.write("repo/dep/a.js", "x");
        fx.mkdir("repo/dep/lib");
        let files = ["dep/typo.js", "dep/lib", "dep/missing/a.js"];
        assert_eq!(kept(&fx, &files, &["dep"]), files);
    }

    #[test]
    fn a_differently_spelled_directory_does_not_drop_files() {
        let fx = Fixture::new();
        fx.write("repo/dep/a.js", "x");
        assert_eq!(kept(&fx, &["Dep/a.js"], &["dep"]), ["Dep/a.js"]);
    }

    /// The file copy follows a link, the directory copy recreates it.
    #[cfg(unix)]
    #[test]
    fn files_reached_through_a_symlink_are_kept() {
        use std::os::unix::fs::symlink;
        let fx = Fixture::new();
        fx.write("repo/dep/real/a.js", "x");
        symlink("real/a.js", fx.join("repo/dep/link.js")).unwrap();
        symlink("real", fx.join("repo/dep/linked")).unwrap();
        assert_eq!(
            kept(
                &fx,
                &["dep/link.js", "dep/linked/a.js", "dep/real/a.js"],
                &["dep"],
            ),
            ["dep/link.js", "dep/linked/a.js"]
        );
    }
}
