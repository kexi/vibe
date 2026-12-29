//! Expand copy patterns (exact paths + globs) to repo-relative file/dir paths.
//!
//! Ported from `packages/core/src/utils/glob.ts`, but HARDENED against the
//! committed-symlink escape the TS implementation is vulnerable to (致命的 #4 in
//! the design review). The TS used `fast-glob` and only checked that the matched
//! *string* did not start with `..`; a symlink committed inside the repo that
//! points at `/etc/passwd` would still be matched and copied. Here:
//!
//! - the walk uses `WalkDir::follow_links(false)` (never traverse INTO symlinks),
//! - each matched entry is `symlink_metadata`'d and SKIPPED if it is a symlink
//!   (reject symlink entries outright), and
//! - every kept entry is `canonicalize`d and checked to be contained within the
//!   canonical repo root (`starts_with`); an entry that escapes is skipped+warned.
//!
//! Pattern validation also uses `Path::is_absolute()` (which rejects Windows
//! drive letters, not just a leading `/`), plus `..`-traversal and null-byte
//! rejection. All output paths are repo-root-relative and deduplicated, with
//! `onlyFiles` semantics for [`expand_copy_patterns`] and `onlyDirectories` for
//! [`expand_directory_patterns`].

use crate::prewarm;
use globset::{Glob, GlobMatcher};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use vibe_core::io::Io;
use vibe_core::output::warn_log;
use walkdir::{DirEntry, WalkDir};

/// What kind of filesystem entries a pattern expansion keeps.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Files,
    Directories,
}

/// True if `pattern` contains any glob metacharacter (`* ? [ ] {`).
///
/// Matches the TS `isGlobPattern` regex `/[*?[\]{]/`.
fn is_glob_pattern(pattern: &str) -> bool {
    pattern
        .chars()
        .any(|c| matches!(c, '*' | '?' | '[' | ']' | '{'))
}

/// Validate a pattern (for exact-path or glob use). Returns `false` (caller
/// skips + warns) on an absolute path, a `..` traversal, or a null byte.
///
/// SECURITY: `Path::is_absolute()` rejects `C:\...` / `\\server\share` on
/// Windows in addition to a leading `/`, unlike the TS `startsWith("/")`.
fn is_safe_pattern(pattern: &str) -> bool {
    if Path::new(pattern).is_absolute() {
        return false;
    }
    if pattern.contains('\0') {
        return false;
    }
    // Any `..` path component is a traversal attempt.
    if Path::new(pattern)
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return false;
    }
    true
}

/// Whether `entry` is the repository's own `.git`, or the prepared clones in the
/// `.git` of a repository nested below it.
///
/// It is git's (and vibe's) bookkeeping, not part of the worktree: the new
/// worktree has a `.git` of its own, so nothing in it can or should be copied.
/// The rest of a nested `.git` does belong to the nested repository and is kept.
fn is_git_directory(entry: &DirEntry) -> bool {
    (entry.depth() == 1 && entry.file_name() == ".git")
        || entry
            .path()
            .ends_with(Path::new(".git").join(prewarm::DIRECTORY))
}

/// Walk `repo_root` and collect repo-relative paths of `kind` matching `matcher`,
/// applying the symlink-entry rejection + canonical-containment guards.
///
/// `is_copied_whole` is asked about each kept DIRECTORY: `true` stops the walk
/// from descending into it (see [`expand_directory_patterns`]). It is never
/// asked about files.
#[allow(clippy::too_many_arguments)]
fn walk_matches(
    io: &impl Io,
    matcher: &GlobMatcher,
    repo_root: &Path,
    canonical_root: &Path,
    kind: EntryKind,
    is_copied_whole: &dyn Fn(&str) -> bool,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    // follow_links(false): never traverse INTO a symlinked directory (the walk
    // would otherwise descend through a committed symlink and enumerate files
    // outside the repo).
    let mut walk = WalkDir::new(repo_root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| !is_git_directory(entry));
    // `while let` rather than a `for`/`filter_map` chain: pruning needs the
    // iterator itself (`skip_current_dir`) from inside the loop body.
    while let Some(entry) = walk.next() {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        // The root itself never matches a relative pattern.
        let Ok(rel) = path.strip_prefix(repo_root) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }

        let rel_str = rel.to_string_lossy().into_owned();
        if !matcher.is_match(rel) {
            continue;
        }

        // SECURITY: reject symlink ENTRIES (not just symlinked parents). A
        // committed symlink whose name matches the pattern must not be copied.
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            warn_log(io, &format!("Warning: Skipping symlink entry: {rel_str}"));
            continue;
        }

        // onlyFiles / onlyDirectories filter.
        let matches_kind = match kind {
            EntryKind::Files => meta.is_file(),
            EntryKind::Directories => meta.is_dir(),
        };
        if !matches_kind {
            continue;
        }

        // SECURITY: canonicalize and confirm containment within the repo root.
        // This is the fix for the committed-symlink → outside-repo leak.
        let Ok(canon) = std::fs::canonicalize(path) else {
            continue;
        };
        if !canon.starts_with(canonical_root) {
            warn_log(
                io,
                &format!("Warning: Skipping entry outside repository: {rel_str}"),
            );
            continue;
        }

        // Asked after every guard above, so a rejected entry never prunes.
        // `file_type()` is what the walk itself saw: if the entry only became a
        // directory since, it was not entered and `skip_current_dir` would skip
        // the rest of its PARENT.
        let prune = kind == EntryKind::Directories
            && entry.file_type().is_dir()
            && is_copied_whole(&rel_str);
        if seen.insert(rel_str.clone()) {
            out.push(rel_str);
        }
        if prune {
            walk.skip_current_dir();
        }
    }
}

/// Shared implementation for both file and directory pattern expansion.
fn expand(
    io: &impl Io,
    patterns: &[String],
    repo_root: &str,
    kind: EntryKind,
    is_copied_whole: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let root = PathBuf::from(repo_root);
    // The repo root is trusted; if it cannot be canonicalized, containment cannot
    // be enforced, so we expand nothing (fail closed).
    let Ok(canonical_root) = std::fs::canonicalize(&root) else {
        return out;
    };

    for pattern in patterns {
        if is_glob_pattern(pattern) {
            if !is_safe_pattern(pattern) {
                warn_log(io, &format!("Warning: Skipping invalid pattern: {pattern}"));
                continue;
            }
            let Ok(glob) = Glob::new(pattern) else {
                warn_log(
                    io,
                    &format!("Warning: Failed to compile glob pattern: {pattern}"),
                );
                continue;
            };
            walk_matches(
                io,
                &glob.compile_matcher(),
                &root,
                &canonical_root,
                kind,
                is_copied_whole,
                &mut seen,
                &mut out,
            );
            continue;
        }

        // Exact path.
        if !is_safe_pattern(pattern) {
            warn_log(io, &format!("Warning: Skipping invalid pattern: {pattern}"));
            continue;
        }

        match kind {
            EntryKind::Files => {
                // Files: the TS treated a non-glob exact pattern as a path to copy
                // VERBATIM without an existence/type check (copyFiles surfaces a
                // per-file error later). We keep that, but still apply the safety
                // checks above so absolute/`..`/null patterns never get through.
                if seen.insert(pattern.clone()) {
                    out.push(pattern.clone());
                }
            }
            EntryKind::Directories => {
                // Dirs: the TS verified the exact path is actually a directory
                // before keeping it. Enforce containment via symlink_metadata +
                // canonicalize too (a non-glob exact dir could still be a symlink).
                let abs = root.join(pattern);
                let Ok(meta) = std::fs::symlink_metadata(&abs) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    warn_log(io, &format!("Warning: Skipping symlink entry: {pattern}"));
                    continue;
                }
                if !meta.is_dir() {
                    continue;
                }
                let Ok(canon) = std::fs::canonicalize(&abs) else {
                    continue;
                };
                if !canon.starts_with(&canonical_root) {
                    warn_log(
                        io,
                        &format!("Warning: Skipping entry outside repository: {pattern}"),
                    );
                    continue;
                }
                if seen.insert(pattern.clone()) {
                    out.push(pattern.clone());
                }
            }
        }
    }

    out
}

/// Expand file copy patterns (exact + glob) to repo-relative file paths.
pub fn expand_copy_patterns(io: &impl Io, patterns: &[String], repo_root: &str) -> Vec<String> {
    expand(io, patterns, repo_root, EntryKind::Files, &|_| false)
}

/// Expand directory copy patterns (exact + glob) to repo-relative dir paths.
///
/// A glob match for which `is_copied_whole` returns `true` is not descended
/// into: copying it brings everything beneath it along, so nested matches would
/// only be discarded again by the caller. This is what keeps
/// `dirs = ["**/node_modules"]` proportional to the source tree instead of to
/// the installed packages: without it the walk stats every file it is about to
/// clone, which on APFS costs a third as much as the clone itself.
///
/// Why a predicate and not an unconditional prune: the caller may refuse to copy
/// a matched directory after all (it contains a `[copy] symlink` entry), and its
/// other subdirectories must then still be found.
///
/// The result may still contain nested entries (two patterns, or an exact
/// pattern inside a glob match); removing those stays the caller's job.
pub fn expand_directory_patterns(
    io: &impl Io,
    patterns: &[String],
    repo_root: &str,
    is_copied_whole: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    expand(
        io,
        patterns,
        repo_root,
        EntryKind::Directories,
        is_copied_whole,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibe_core::io::FakeIo;
    use vibe_test_support::{fake_root_str, to_slash, Fixture};

    fn pats(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn is_glob_pattern_detects_metacharacters() {
        assert!(is_glob_pattern("*.env"));
        assert!(is_glob_pattern("config/*.txt"));
        assert!(is_glob_pattern("a[bc]"));
        assert!(is_glob_pattern("a{b,c}"));
        assert!(!is_glob_pattern(".env"));
        assert!(!is_glob_pattern("node_modules"));
    }

    #[test]
    fn exact_file_patterns_pass_through_deduped() {
        let fx = Fixture::new();
        let io = FakeIo::new();
        let files = expand_copy_patterns(
            &io,
            &pats(&[".env", ".env", "config.toml"]),
            fx.path().to_str().unwrap(),
        );
        assert_eq!(files, vec![".env".to_string(), "config.toml".to_string()]);
    }

    #[test]
    fn glob_files_expand_to_relative_paths() {
        let fx = Fixture::new();
        fx.write(".env", "a");
        fx.write(".env.local", "b");
        fx.write("src/main.rs", "c");
        let io = FakeIo::new();
        let mut files = expand_copy_patterns(&io, &pats(&[".env*"]), fx.path().to_str().unwrap());
        files.sort();
        assert_eq!(files, vec![".env".to_string(), ".env.local".to_string()]);
    }

    #[test]
    fn directory_exact_pattern_must_be_a_directory() {
        let fx = Fixture::new();
        fx.mkdir("node_modules");
        fx.write("not_a_dir", "x");
        let io = FakeIo::new();
        let dirs = expand_directory_patterns(
            &io,
            &pats(&["node_modules", "not_a_dir"]),
            fx.path().to_str().unwrap(),
            &|_| true,
        );
        // not_a_dir is a file → dropped; node_modules kept.
        assert_eq!(dirs, vec!["node_modules".to_string()]);
    }

    #[test]
    fn directory_glob_expands_only_directories() {
        let fx = Fixture::new();
        fx.mkdir(".cache/a");
        fx.mkdir(".cache/b");
        fx.write(".cache/file.txt", "x");
        let io = FakeIo::new();
        let mut dirs: Vec<String> = expand_directory_patterns(
            &io,
            &pats(&[".cache/*"]),
            fx.path().to_str().unwrap(),
            &|_| true,
        )
        .iter()
        // Repo-relative results carry the host separator (`.cache\a` on
        // Windows); the identity under test is which entries matched, not
        // how they are punctuated.
        .map(to_slash)
        .collect();
        dirs.sort();
        assert_eq!(dirs, vec![".cache/a".to_string(), ".cache/b".to_string()]);
    }

    // --- pruning ---

    fn expand_dirs(fx: &Fixture, patterns: &[&str], prune: &dyn Fn(&str) -> bool) -> Vec<String> {
        let root = fx.path().to_str().unwrap();
        let mut dirs: Vec<String> =
            expand_directory_patterns(&FakeIo::new(), &pats(patterns), root, prune)
                .iter()
                .map(to_slash)
                .collect();
        dirs.sort();
        dirs
    }

    #[test]
    fn a_directory_copied_whole_is_not_descended_into() {
        let fx = Fixture::new();
        fx.mkdir("node_modules/dep/node_modules");
        fx.mkdir("packages/app/node_modules/dep/node_modules");
        assert_eq!(
            expand_dirs(&fx, &["**/node_modules"], &|_| true),
            ["node_modules", "packages/app/node_modules"],
        );
    }

    #[test]
    fn a_match_that_will_not_be_copied_whole_is_still_descended_into() {
        let fx = Fixture::new();
        fx.mkdir("a/shared");
        fx.mkdir("a/own");
        assert_eq!(
            expand_dirs(&fx, &["a", "a*"], &|dir| dir != "a"),
            ["a", "a/own", "a/shared"],
        );
    }

    // --- SECURITY: 致命的 #4 symlink-walk-escape ---

    #[cfg(unix)]
    #[test]
    fn symlink_inside_repo_pointing_outside_is_not_expanded() {
        use std::os::unix::fs::symlink;
        // A repo with a committed symlink `leak` → an outside secret file.
        let outside = Fixture::new();
        let secret = outside.write("secret.txt", "TOP SECRET");

        let repo = Fixture::new();
        repo.write("normal.env", "ok");
        symlink(&secret, repo.join("leak")).unwrap();

        let io = FakeIo::new();
        // A glob that WOULD match the symlink by name must NOT expand it.
        let files = expand_copy_patterns(&io, &pats(&["*"]), repo.path().to_str().unwrap());
        assert!(
            files.contains(&"normal.env".to_string()),
            "real file should still be copied: {files:?}"
        );
        assert!(
            !files.contains(&"leak".to_string()),
            "committed symlink escaping the repo must be rejected: {files:?}"
        );
        assert!(
            io.stderr_text().contains("Skipping symlink entry"),
            "should warn about the rejected symlink: {}",
            io.stderr_text()
        );
    }

    /// G-15: a symlink whose target is INSIDE the repo root is ALSO skipped.
    ///
    /// DELIBERATE divergence from the TS fast-glob (which follows symlinks by
    /// default): the Rust hardening (#4) rejects ALL symlink ENTRIES outright,
    /// regardless of where they point — even a perfectly safe in-repo target. This
    /// locks that behavior so a future "relax for in-repo targets" change is a
    /// conscious decision, not an accident.
    #[cfg(unix)]
    #[test]
    fn symlink_with_in_repo_target_is_also_skipped() {
        use std::os::unix::fs::symlink;
        let repo = Fixture::new();
        // A real file inside the repo, and a symlink (also inside the repo) that
        // points at it. The target never escapes the repo.
        repo.write("real.env", "ok");
        symlink(repo.join("real.env"), repo.join("link.env")).unwrap();

        let io = FakeIo::new();
        let mut files = expand_copy_patterns(&io, &pats(&["*.env"]), repo.path().to_str().unwrap());
        files.sort();
        // The real file is copied; the in-repo-target symlink is STILL skipped.
        assert_eq!(
            files,
            vec!["real.env".to_string()],
            "symlink with an in-repo target must also be skipped (intentional vs TS): {files:?}"
        );
        assert!(
            io.stderr_text().contains("Skipping symlink entry"),
            "should warn about the rejected in-repo symlink: {}",
            io.stderr_text()
        );
    }

    #[cfg(unix)]
    #[test]
    fn exact_symlink_dir_pattern_is_rejected() {
        use std::os::unix::fs::symlink;
        let outside = Fixture::new();
        let target_dir = outside.mkdir("real_dir");

        let repo = Fixture::new();
        symlink(&target_dir, repo.join("linked_dir")).unwrap();

        let io = FakeIo::new();
        let dirs = expand_directory_patterns(
            &io,
            &pats(&["linked_dir"]),
            repo.path().to_str().unwrap(),
            &|_| true,
        );
        assert!(dirs.is_empty(), "symlinked dir must be rejected: {dirs:?}");
    }

    #[test]
    fn absolute_pattern_is_skipped_with_warning() {
        let fx = Fixture::new();
        let io = FakeIo::new();
        // Absoluteness is host-defined: `/etc/passwd` is a RELATIVE path on
        // Windows (no drive prefix), so the pattern must carry the host's own
        // notion of "absolute" for the rejection under test to be exercised.
        let absolute = fake_root_str("etc/passwd");
        let files = expand_copy_patterns(&io, &pats(&[&absolute]), fx.path().to_str().unwrap());
        assert!(files.is_empty());
        assert!(io.stderr_text().contains("Skipping invalid pattern"));
    }

    #[test]
    fn parent_traversal_pattern_is_skipped() {
        let fx = Fixture::new();
        let io = FakeIo::new();
        let files =
            expand_copy_patterns(&io, &pats(&["../escape.txt"]), fx.path().to_str().unwrap());
        assert!(files.is_empty());
        assert!(io.stderr_text().contains("Skipping invalid pattern"));
    }

    #[test]
    fn null_byte_pattern_is_skipped() {
        let fx = Fixture::new();
        let io = FakeIo::new();
        let files = expand_copy_patterns(&io, &pats(&["bad\0name"]), fx.path().to_str().unwrap());
        assert!(files.is_empty());
    }

    #[test]
    fn absolute_glob_pattern_is_skipped() {
        let fx = Fixture::new();
        let io = FakeIo::new();
        // An absolute glob must be rejected too (defense vs `/etc/*`), using the
        // host's own notion of absolute — see the exact-path case above.
        let absolute_glob = fake_root_str("etc/*");
        let files =
            expand_copy_patterns(&io, &pats(&[&absolute_glob]), fx.path().to_str().unwrap());
        assert!(files.is_empty());
        assert!(io.stderr_text().contains("Skipping invalid pattern"));
    }

    #[test]
    fn globs_never_match_inside_the_git_directory() {
        let fx = Fixture::new();
        fx.write(".git/config", "");
        fx.write(".git/refs/heads/node_modules/x", "");
        fx.write("app/config", "");
        fx.write("app/node_modules/x", "");
        fx.write("app/.git/vibe-prewarm/0/tree/node_modules/x", "");
        let files = expand_copy_patterns(
            &FakeIo::new(),
            &pats(&["**/config"]),
            fx.path().to_str().unwrap(),
        );
        let files: Vec<String> = files.iter().map(to_slash).collect();
        assert_eq!(files, ["app/config"]);
        let dirs = expand_dirs(&fx, &["**/node_modules", ".g*"], &|_| true);
        assert_eq!(dirs, ["app/node_modules"]);
    }
}
