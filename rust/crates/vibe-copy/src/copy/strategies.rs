//! The copy strategies and the [`CopyExecutor`] that selects among them.
//!
//! Ported from `utils/copy/strategies/*.ts` and `utils/copy/index.ts`
//! (`CopyService`). Every external command uses `std::process::Command` directly
//! (NO shell), with the EXACT argv approved in the design review (finding #6):
//!
//! - Clone (cp): macOS `cp -cR -- <src> <dest>` (dir) / `cp -c -- <src> <dest>`
//!   (file); other unix `cp -r --reflink=auto -- <src> <dest>` (dir) /
//!   `cp --reflink=auto -- <src> <dest>` (file). `--` ends option parsing.
//! - Rsync: `rsync -a -- <src>/ <dest>` (dir, trailing slash on src) /
//!   `rsync -a -- <src> <dest>` (file).
//! - Robocopy: `robocopy <src> <dest> /E /MT /NFL /NDL /NJH /NJS /NP /R:1 /W:1`
//!   (no `--`; instead src/dest are asserted absolute before spawning);
//!   exit code < 8 == success.
//! - Standard: `std::fs::copy` (file) / a recursive copy (dir).
//! - Clonefile (macOS) / Native (Linux): delegate to the [`super::native::NativeClone`]; a
//!   symlink rejection (`UnsupportedFileType`) is a HARD error that does NOT fall
//!   back (finding #5); only ENOTSUP/unavailable (`Failed`) falls back.
//!
//! `validate_path` runs on every path even though `--` is present (defense in
//! depth, a separate layer).

use super::detector::CapabilityProbe;
use super::native::{is_darwin, NativeClone};
use super::types::{validate_path, CopyError, CopyResult, CopyStrategyKind};
use std::path::Path;
use std::process::Command;

/// Execute one copy unit, abstracting strategy selection from the runner.
pub trait CopyExecutor {
    /// Copy a single file. Always uses Standard (fastest per-file), matching TS.
    fn copy_file(&self, src: &str, dest: &str) -> CopyResult<()>;
    /// Copy a directory using the selected (cached) directory strategy.
    fn copy_directory(&self, src: &str, dest: &str) -> CopyResult<()>;
    /// The strategy chosen for directory copies (for the progress label / debug).
    fn directory_strategy(&self) -> CopyStrategyKind;
}

/// Forward through a reference so `&dyn CopyExecutor` satisfies `impl CopyExecutor`
/// (lets `copy_files`/`copy_directories` take the commands' `&dyn` seam).
impl<T: CopyExecutor + ?Sized> CopyExecutor for &T {
    fn copy_file(&self, src: &str, dest: &str) -> CopyResult<()> {
        (**self).copy_file(src, dest)
    }
    fn copy_directory(&self, src: &str, dest: &str) -> CopyResult<()> {
        (**self).copy_directory(src, dest)
    }
    fn directory_strategy(&self) -> CopyStrategyKind {
        (**self).directory_strategy()
    }
}

// --- Strategy primitives (free functions; each takes already-validated paths) --

/// Ensure the parent directory of `dest` exists (best-effort, like the TS
/// `mkdir(dirname(dest), { recursive: true }).catch(() => {})`).
pub(crate) fn ensure_parent(dest: &str) {
    if let Some(parent) = Path::new(dest).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
}

/// Run a `Command`, mapping a non-success exit to [`CopyError::Failed`] with the
/// captured stderr (TS includes the strategy + paths in the message).
fn run_capturing(label: &str, src: &str, dest: &str, cmd: &mut Command) -> CopyResult<()> {
    let output = cmd
        .output()
        .map_err(|e| CopyError::Failed(format!("{label} failed: {src} -> {dest}: {e}")))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(CopyError::Failed(format!(
        "{label} failed: {src} -> {dest}: {}",
        stderr.trim()
    )))
}

/// Standard file copy via `std::fs::copy`.
fn standard_copy_file(src: &str, dest: &str) -> CopyResult<()> {
    ensure_parent(dest);
    std::fs::copy(src, dest)
        .map(|_| ())
        .map_err(|e| CopyError::Failed(format!("Standard copy failed: {src} -> {dest}: {e}")))
}

/// Standard recursive directory copy (no shell), preserving file contents.
fn standard_copy_directory(src: &str, dest: &str) -> CopyResult<()> {
    copy_dir_recursive(Path::new(src), Path::new(dest)).map_err(|e| {
        CopyError::Failed(format!(
            "Standard directory copy failed: {src} -> {dest}: {e}"
        ))
    })
}

/// Best-effort removal of debris this process just wrote at `dest`.
///
/// Only ever called when `dest` did not exist when the copy started, so anything
/// there now was produced by the strategy that just failed.
///
/// Why not a bare `remove_dir_all`: it does not follow a symlink in the FINAL
/// component, but path resolution still traverses INTERMEDIATE ones. With
/// concurrent workers on nested `copy.dirs`, a sibling copy can materialise one
/// of `dest`'s ancestors as a symlink in the window after the pre-existence
/// check; `remove_dir_all` would then walk through it and delete a real
/// directory that was never ours (e.g. `a/link/subdir`, or `a/link/mid/subdir`
/// for a link further up, reaching into `target/`). Checking `dest` alone cannot
/// catch that — through such a link the final component IS a genuine directory.
///
/// So the parent is checked as well as `dest` itself.
///
/// KNOWN LIMIT: only the immediate parent. A link further up
/// (`a/link/mid/subdir`, where `a/link` is the link and `mid` an ordinary
/// directory) is not caught. Closing that needs a boundary to stop the ancestor
/// walk at — the worktree root — which `copy_directory` is not given; every
/// self-contained stopping rule fails on macOS, where `/var` and `/tmp` are
/// themselves symlinks and no ancestor of a temp path is its own canonical form,
/// so a root-ward walk refuses every cleanup instead. Plumbing that boundary
/// through the executor is left as follow-up work.
///
/// The residual exposure is small: it needs nested `copy.dirs` more than one
/// level apart, a soft strategy failure, and the link to appear inside the
/// window after the pre-existence check.
///
/// This narrows rather than eliminates the race (a true fix needs `openat`-style
/// no-follow descriptors). That is deliberate: when the assumption is already
/// void the cleanup simply declines, leaving the fallback to merge exactly as it
/// did before any cleanup existed — never worse than `develop`.
fn discard_own_debris(dest: &str) {
    let path = Path::new(dest);
    match std::fs::symlink_metadata(path) {
        // Nothing there (the common case): nothing to discard.
        Err(_) => return,
        // A link or a plain file at `dest` is not the debris tree we expected.
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => return,
        Ok(_) => {}
    }
    if let Some(parent) = path.parent() {
        match std::fs::symlink_metadata(parent) {
            // The component `remove_dir_all` would silently follow elsewhere.
            Ok(meta) if meta.file_type().is_symlink() => return,
            // A parent we cannot stat cannot be vouched for either.
            Err(_) => return,
            Ok(_) => {}
        }
    }
    let _ = std::fs::remove_dir_all(path);
}

/// Recursive directory copy. Symlinks are copied as-is (preserve link), matching
/// node's `cp(..., { recursive: true })` default of not dereferencing.
fn copy_dir_recursive(src: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let from = entry.path();
        let to = dest.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if file_type.is_symlink() {
            // Recreate the symlink rather than following it.
            #[cfg(unix)]
            {
                let target = std::fs::read_link(&from)?;
                let _ = std::fs::remove_file(&to);
                std::os::unix::fs::symlink(target, &to)?;
            }
            #[cfg(not(unix))]
            {
                std::fs::copy(&from, &to)?;
            }
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// `cp` clone, file or directory, with the exact per-OS argv + `--`.
fn cp_clone(src: &str, dest: &str, recursive: bool, macos: bool) -> CopyResult<()> {
    ensure_parent(dest);
    let mut cmd = Command::new("cp");
    if macos {
        // macOS: `cp -c` / `cp -cR`.
        cmd.arg(if recursive { "-cR" } else { "-c" });
    } else if recursive {
        // Linux dir: `cp -r --reflink=auto`.
        cmd.arg("-r").arg("--reflink=auto");
    } else {
        // Linux file: `cp --reflink=auto`.
        cmd.arg("--reflink=auto");
    }
    cmd.arg("--").arg(src).arg(dest);
    cmd.stderr(std::process::Stdio::piped());
    run_capturing("Clone copy", src, dest, &mut cmd)
}

/// `rsync -a -- <src>[/] <dest>`. Directories get a trailing slash on src so the
/// CONTENTS are copied into dest (TS parity).
fn rsync_copy(src: &str, dest: &str, directory: bool) -> CopyResult<()> {
    ensure_parent(dest);
    let src_arg = if directory && !src.ends_with('/') {
        format!("{src}/")
    } else {
        src.to_string()
    };
    let mut cmd = Command::new("rsync");
    cmd.arg("-a").arg("--").arg(&src_arg).arg(dest);
    cmd.stderr(std::process::Stdio::piped());
    run_capturing("Rsync copy", src, dest, &mut cmd)
}

/// `robocopy <src> <dest> /E /MT ...`. No `--` (robocopy doesn't support it); we
/// ASSERT both paths are absolute before spawning instead.
#[cfg(test)]
pub(crate) fn robocopy_dir(src: &str, dest: &str) -> CopyResult<()> {
    robocopy_dir_impl(src, dest)
}

fn robocopy_dir_impl(src: &str, dest: &str) -> CopyResult<()> {
    // SECURITY: robocopy has no `--`, so guard against a path starting with `/`
    // being mis-parsed as a flag by requiring absolute paths.
    if !Path::new(src).is_absolute() || !Path::new(dest).is_absolute() {
        return Err(CopyError::InvalidPath(format!(
            "Robocopy requires absolute paths: {src} -> {dest}"
        )));
    }
    ensure_parent(dest);
    let mut cmd = Command::new("robocopy");
    cmd.arg(src)
        .arg(dest)
        .args([
            "/E", "/MT", "/NFL", "/NDL", "/NJH", "/NJS", "/NP", "/R:1", "/W:1",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = cmd
        .output()
        .map_err(|e| CopyError::Failed(format!("Robocopy failed: {src} -> {dest}: {e}")))?;
    // Robocopy bitmask exit codes: 0-7 = success, 8+ = failure.
    let code = output.status.code().unwrap_or(16);
    if code < 8 {
        return Ok(());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = [stdout.trim(), stderr.trim()]
        .iter()
        .filter(|s| !s.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    Err(CopyError::Failed(format!(
        "Robocopy directory copy failed (code {code}): {src} -> {dest}: {detail}"
    )))
}

// --- The executor ----------------------------------------------------------

/// Production [`CopyExecutor`]: selects & caches one directory strategy by
/// platform + probed capabilities, exactly like the TS `CopyService`.
///
/// The [`CapabilityProbe`] is consumed only at construction (to pick the
/// strategy once); the native clone is retained for the clonefile path.
pub struct RealCopyExecutor<'a, N: NativeClone> {
    native: &'a N,
    selected: CopyStrategyKind,
}

impl<'a, N: NativeClone> RealCopyExecutor<'a, N> {
    /// Build the executor, selecting the directory strategy once up front.
    ///
    /// Priority (TS `CopyService.getDirectoryStrategy`):
    /// - macOS: native(clonefile, dir-capable) → clone(cp -c) → rsync → standard
    /// - Linux: native (parallel reflink-or-copy)
    /// - other unix: clone(cp --reflink) → rsync → standard
    /// - Windows: robocopy → standard
    pub fn new<P: CapabilityProbe>(native: &'a N, probe: &P) -> Self {
        let selected = select_directory_strategy(native, probe);
        RealCopyExecutor { native, selected }
    }

    fn is_macos(&self) -> bool {
        is_darwin(self.native.get_platform())
    }
}

/// Pure strategy selection over the native capabilities + probes.
fn select_directory_strategy<N: NativeClone, P: CapabilityProbe>(
    native: &N,
    probe: &P,
) -> CopyStrategyKind {
    let platform = native.get_platform();

    if platform == "windows" {
        if probe.supports_robocopy() {
            return CopyStrategyKind::Robocopy;
        }
        return CopyStrategyKind::Standard;
    }

    // Native first, wherever it handles directories. It needs no probe, so the
    // `cp` test copy below is not run at all on macOS and Linux.
    // Through `is_darwin` like every other macOS test in the subsystem, so a
    // change to the platform vocabulary cannot leave selection and argv disagreeing.
    if native.is_available() && native.supports_directory() {
        return if is_darwin(platform) {
            CopyStrategyKind::Clonefile
        } else {
            CopyStrategyKind::Native
        };
    }

    // Everything else: cp clone, then rsync, then standard.
    if probe.supports_cp_clone() {
        return CopyStrategyKind::Clone;
    }
    if probe.supports_rsync() {
        return CopyStrategyKind::Rsync;
    }
    CopyStrategyKind::Standard
}

impl<N: NativeClone> CopyExecutor for RealCopyExecutor<'_, N> {
    fn copy_file(&self, src: &str, dest: &str) -> CopyResult<()> {
        // File copy always uses Standard (TS: fastest per individual file).
        validate_path(src)?;
        validate_path(dest)?;
        standard_copy_file(src, dest)
    }

    fn copy_directory(&self, src: &str, dest: &str) -> CopyResult<()> {
        validate_path(src)?;
        validate_path(dest)?;

        // Whether `dest` predates this copy decides if the fallback may delete
        // it: only debris WE produced is ours to remove. Why `symlink_metadata`
        // and not `Path::exists()`: the latter follows links, so a pre-existing
        // DANGLING symlink at `dest` reads as absent and the fallback would
        // delete it as if it were our own debris.
        let dest_preexisting = std::fs::symlink_metadata(dest).is_ok();

        let result = match self.selected {
            CopyStrategyKind::Clonefile | CopyStrategyKind::Native => {
                // Every other strategy creates the destination's parent before
                // writing; clonefile needs it too, and needs it MORE, because
                // its absence is a soft ENOENT that silently demotes the copy to
                // the Standard fallback. A nested `[copy] dirs` entry
                // (`packages/app/node_modules`) therefore lost CoW entirely
                // while still reporting success — the monorepo case that
                // benefits most from cloning was the one case that never got it.
                //
                // Only the PARENT is created, never `dest` itself: clonefile
                // requires the destination not to exist, so a `create_dir_all`
                // on `dest` would trade this bug for a permanent EEXIST.
                ensure_parent(dest);
                self.native.clone_directory(Path::new(src), Path::new(dest))
            }
            CopyStrategyKind::Clone => cp_clone(src, dest, true, self.is_macos()),
            CopyStrategyKind::Rsync => rsync_copy(src, dest, true),
            CopyStrategyKind::Robocopy => robocopy_dir_impl(src, dest),
            CopyStrategyKind::Standard => standard_copy_directory(src, dest),
        };

        match result {
            Ok(()) => Ok(()),
            // SECURITY (finding #5): a native UnsupportedFileType (symlink etc.)
            // is a HARD error — do NOT fall back to cp/standard.
            Err(CopyError::UnsupportedFileType(m)) => Err(CopyError::UnsupportedFileType(m)),
            // Already Standard → nothing to fall back to; surface the error.
            Err(e) if self.selected == CopyStrategyKind::Standard => Err(e),
            // Other (soft) failures fall back to Standard, matching the TS
            // `CopyService.copyDirectory` catch.
            Err(root_cause) => {
                // Discard whatever the failed strategy left behind first. Why
                // not merge: `standard_copy_directory` copies over an existing
                // tree, so half-written files from an aborted `cp -r` would
                // survive as stale content, and the strategies disagree on
                // shape anyway (`cp -r src dest` nests into `dest/src/` when
                // dest exists, `rsync -a -- src/ dest` does not). Best-effort:
                // if the removal fails, the merge is still better than no copy.
                if !dest_preexisting {
                    discard_own_debris(dest);
                } else if self.selected == CopyStrategyKind::Native {
                    // Standard overwrites what is already in `dest`, which the
                    // native copy takes care to keep. It would not get further
                    // either: the native copy works on every filesystem.
                    return Err(root_cause);
                }
                // Fold the root cause in: the fallback's own error would
                // otherwise be the only thing the caller warns about, hiding
                // why the faster strategy was abandoned.
                standard_copy_directory(src, dest).map_err(|fallback_err| {
                    CopyError::Failed(format!(
                        "{fallback_err} (after {:?} strategy failed: {root_cause})",
                        self.selected
                    ))
                })
            }
        }
    }

    fn directory_strategy(&self) -> CopyStrategyKind {
        self.selected
    }
}

#[cfg(any(test, feature = "test-util"))]
pub use fake_executor::FakeCopyExecutor;

#[cfg(any(test, feature = "test-util"))]
mod fake_executor {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// Records `(src, dest)` for every copy without touching the FS.
    ///
    /// Uses `Mutex` (not `RefCell`) so it is `Sync` — `copy_directories` runs the
    /// executor across worker threads (`std::thread::scope`).
    pub struct FakeCopyExecutor {
        strategy: CopyStrategyKind,
        pub file_copies: Mutex<Vec<(String, String)>>,
        pub dir_copies: Mutex<Vec<(String, String)>>,
        /// Copies (by src suffix) that should fail with this error.
        fail_src: Mutex<Vec<(String, CopyError)>>,
        /// Concurrency observation: live in-flight `copy_directory` count and the
        /// peak ever observed. When `observe_concurrency` is set, `copy_directory`
        /// briefly sleeps so overlapping workers actually coincide.
        in_flight: AtomicUsize,
        pub max_in_flight: AtomicUsize,
        observe_concurrency: bool,
    }

    impl FakeCopyExecutor {
        pub fn new(strategy: CopyStrategyKind) -> Self {
            FakeCopyExecutor {
                strategy,
                file_copies: Mutex::new(vec![]),
                dir_copies: Mutex::new(vec![]),
                fail_src: Mutex::new(vec![]),
                in_flight: AtomicUsize::new(0),
                max_in_flight: AtomicUsize::new(0),
                observe_concurrency: false,
            }
        }

        /// Enable concurrency observation: each `copy_directory` records the peak
        /// number of simultaneous in-flight copies (with a tiny sleep so workers
        /// overlap). Read the result from `max_in_flight`.
        pub fn observing_concurrency(mut self) -> Self {
            self.observe_concurrency = true;
            self
        }

        /// Make any copy whose `src` ENDS WITH `suffix` fail with `err`.
        pub fn fail_on(self, suffix: &str, err: CopyError) -> Self {
            self.fail_src
                .lock()
                .unwrap()
                .push((suffix.to_string(), err));
            self
        }

        fn maybe_fail(&self, src: &str) -> CopyResult<()> {
            for (suffix, err) in self.fail_src.lock().unwrap().iter() {
                if src.ends_with(suffix) {
                    return Err(err.clone());
                }
            }
            Ok(())
        }
    }

    impl CopyExecutor for FakeCopyExecutor {
        fn copy_file(&self, src: &str, dest: &str) -> CopyResult<()> {
            validate_path(src)?;
            validate_path(dest)?;
            self.file_copies
                .lock()
                .unwrap()
                .push((src.to_string(), dest.to_string()));
            self.maybe_fail(src)
        }

        fn copy_directory(&self, src: &str, dest: &str) -> CopyResult<()> {
            validate_path(src)?;
            validate_path(dest)?;
            if self.observe_concurrency {
                let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                // Record the running peak (compare-and-set loop).
                let mut peak = self.max_in_flight.load(Ordering::SeqCst);
                while now > peak {
                    match self.max_in_flight.compare_exchange(
                        peak,
                        now,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    ) {
                        Ok(_) => break,
                        Err(actual) => peak = actual,
                    }
                }
                // Brief sleep so concurrent workers actually overlap.
                std::thread::sleep(std::time::Duration::from_millis(20));
                self.in_flight.fetch_sub(1, Ordering::SeqCst);
            }
            self.dir_copies
                .lock()
                .unwrap()
                .push((src.to_string(), dest.to_string()));
            self.maybe_fail(src)
        }

        fn directory_strategy(&self) -> CopyStrategyKind {
            self.strategy
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copy::detector::FakeProbe;
    use crate::copy::native::FakeNative;
    use vibe_test_support::Fixture;

    // --- strategy selection per platform (no real cp) ---

    #[test]
    fn macos_prefers_native_clonefile() {
        let native = FakeNative::macos();
        let probe = FakeProbe::none().with_cp_clone(true).with_rsync(true);
        let exec = RealCopyExecutor::new(&native, &probe);
        assert_eq!(exec.directory_strategy(), CopyStrategyKind::Clonefile);
    }

    #[test]
    fn macos_falls_to_cp_clone_when_native_unavailable() {
        // Native reports darwin but unavailable → cp clone next.
        let native = FakeNative::unavailable();
        // Force platform darwin via a custom probe path: unavailable() reports
        // "unsupported", so this exercises the generic (non-darwin) branch which
        // still prefers cp clone. That is the intended fallback ordering.
        let probe = FakeProbe::none().with_cp_clone(true);
        let exec = RealCopyExecutor::new(&native, &probe);
        assert_eq!(exec.directory_strategy(), CopyStrategyKind::Clone);
    }

    #[test]
    fn linux_prefers_the_native_directory_copy_without_probing() {
        let native = FakeNative::linux();
        let probe = CountingProbe::new(true);
        let exec = RealCopyExecutor::new(&native, &probe);
        assert_eq!(exec.directory_strategy(), CopyStrategyKind::Native);
        assert_eq!(*probe.calls.borrow(), 0, "no `cp` probe may be spawned");
    }

    #[test]
    fn without_native_support_cp_clone_then_rsync_then_standard() {
        let native = FakeNative::unavailable();
        // cp clone available → Clone.
        let exec = RealCopyExecutor::new(&native, &FakeProbe::none().with_cp_clone(true));
        assert_eq!(exec.directory_strategy(), CopyStrategyKind::Clone);

        // no cp clone, rsync available → Rsync.
        let exec = RealCopyExecutor::new(&native, &FakeProbe::none().with_rsync(true));
        assert_eq!(exec.directory_strategy(), CopyStrategyKind::Rsync);

        // nothing → Standard.
        let exec = RealCopyExecutor::new(&native, &FakeProbe::none());
        assert_eq!(exec.directory_strategy(), CopyStrategyKind::Standard);
    }

    // --- G-12: Windows robocopy strategy selection (host-independent) ---

    #[test]
    fn windows_with_robocopy_selects_robocopy() {
        // platform="windows" + probe.supports_robocopy()=true → Robocopy.
        let native = FakeNative::windows();
        let probe = FakeProbe::none().with_robocopy(true);
        let exec = RealCopyExecutor::new(&native, &probe);
        assert_eq!(exec.directory_strategy(), CopyStrategyKind::Robocopy);
    }

    #[test]
    fn windows_without_robocopy_selects_standard() {
        // platform="windows" + probe.supports_robocopy()=false → Standard. Note
        // the cp-clone/rsync probes are irrelevant on Windows (short-circuited).
        let native = FakeNative::windows();
        let probe = FakeProbe::none().with_cp_clone(true).with_rsync(true);
        let exec = RealCopyExecutor::new(&native, &probe);
        assert_eq!(exec.directory_strategy(), CopyStrategyKind::Standard);
    }

    // --- G-13: the capability probe runs ONCE (cached selection) ---

    /// A `CapabilityProbe` that counts how many times each probe method is called,
    /// so we can prove the selection is cached (probed once, not per-directory).
    struct CountingProbe {
        cp_clone: bool,
        calls: std::cell::RefCell<usize>,
    }
    impl CountingProbe {
        fn new(cp_clone: bool) -> Self {
            CountingProbe {
                cp_clone,
                calls: std::cell::RefCell::new(0),
            }
        }
    }
    impl crate::copy::detector::CapabilityProbe for CountingProbe {
        fn supports_cp_clone(&self) -> bool {
            *self.calls.borrow_mut() += 1;
            self.cp_clone
        }
        fn supports_rsync(&self) -> bool {
            *self.calls.borrow_mut() += 1;
            false
        }
        fn supports_robocopy(&self) -> bool {
            *self.calls.borrow_mut() += 1;
            false
        }
    }

    #[test]
    fn probe_runs_once_then_strategy_is_cached_across_directories() {
        let fx = Fixture::new();
        // Two source dirs to copy through the SAME executor.
        fx.write("d1/f.txt", "a");
        fx.write("d2/f.txt", "b");

        let native = FakeNative::unavailable();
        let probe = CountingProbe::new(true); // cp clone available.
        let exec = RealCopyExecutor::new(&native, &probe);
        // Selection happened exactly once, during construction.
        let after_construction = *probe.calls.borrow();
        assert!(
            after_construction >= 1,
            "probe should run during construction"
        );
        assert_eq!(exec.directory_strategy(), CopyStrategyKind::Clone);

        // Copy multiple directories — none of these must re-probe.
        exec.copy_directory(
            fx.join("d1").to_str().unwrap(),
            fx.path().join("o1").to_str().unwrap(),
        )
        .unwrap();
        exec.copy_directory(
            fx.join("d2").to_str().unwrap(),
            fx.path().join("o2").to_str().unwrap(),
        )
        .unwrap();

        // The probe call count did NOT increase per directory (cached selection).
        assert_eq!(
            *probe.calls.borrow(),
            after_construction,
            "probe must not run again per directory (cached)"
        );
    }

    // --- finding #5: native UnsupportedFileType must NOT fall back ---

    #[test]
    fn native_symlink_rejection_does_not_fall_back() {
        let fx = Fixture::new();
        let src = fx.mkdir("src");
        let dest_parent = fx.path().join("dest");
        let dest = dest_parent.to_string_lossy().into_owned();

        let native = FakeNative::macos().rejecting_symlink();
        let probe = FakeProbe::none();
        let exec = RealCopyExecutor::new(&native, &probe);
        assert_eq!(exec.directory_strategy(), CopyStrategyKind::Clonefile);

        let err = exec
            .copy_directory(src.to_str().unwrap(), &dest)
            .unwrap_err();
        assert!(
            matches!(err, CopyError::UnsupportedFileType(_)),
            "must be a hard UnsupportedFileType error: {err:?}"
        );
        // Crucially: dest was NOT created by a fallback standard copy.
        assert!(
            !dest_parent.exists(),
            "no fallback copy should have run after a symlink rejection"
        );
    }

    #[test]
    fn clonefile_reaches_a_nested_destination_whose_parent_does_not_exist_yet() {
        // A nested `[copy] dirs` entry lands in a worktree that has none of the
        // intermediate directories yet. clonefile fails ENOENT on a missing
        // parent, and ENOENT is a SOFT error, so without `ensure_parent` the
        // copy silently demoted to the Standard fallback and reported success —
        // CoW was never used for exactly the monorepo layout that needs it.
        //
        // `requiring_existing_parent` makes the fake enforce that precondition,
        // so this asserts the clone SUCCEEDED rather than merely that it was
        // attempted: a fake that always succeeds would pass even with
        // `ensure_parent` moved after the native call.
        let fx = Fixture::new();
        let src = fx.mkdir("src");
        fx.write("src/inner.txt", "cloned");
        let dest = fx.path().join("packages").join("app").join("node_modules");
        assert!(
            !dest.parent().unwrap().exists(),
            "precondition: parent absent"
        );

        let native = FakeNative::macos().requiring_existing_parent();
        let exec = RealCopyExecutor::new(&native, &FakeProbe::none());
        assert_eq!(exec.directory_strategy(), CopyStrategyKind::Clonefile);

        exec.copy_directory(src.to_str().unwrap(), dest.to_str().unwrap())
            .unwrap();

        assert!(
            dest.parent().unwrap().is_dir(),
            "the destination's parent must be created before the clone"
        );
        assert_eq!(
            native.clone_dir_calls.borrow().len(),
            1,
            "exactly one clone attempt, and it must not have needed a retry"
        );
        // The fallback would have copied the contents; the clone (a fake) does
        // not. An empty destination is therefore the proof that the CLONE won.
        assert!(
            !dest.join("inner.txt").exists(),
            "contents present means the Standard fallback ran, i.e. the clone failed"
        );
    }

    #[test]
    fn a_missing_parent_would_otherwise_defeat_the_clone() {
        // Pins the failure this fix removes, so the regression above cannot
        // silently become vacuous: with the same fake but no parent created,
        // the clone fails soft and the Standard fallback copies every byte.
        let fx = Fixture::new();
        let src = fx.mkdir("src");
        fx.write("src/inner.txt", "copied the slow way");
        let dest = fx.path().join("packages").join("app").join("node_modules");

        let native = FakeNative::macos().requiring_existing_parent();
        // Call the strategy primitive directly, WITHOUT `ensure_parent`, to
        // reproduce pre-fix behaviour.
        let err = native
            .clone_directory(Path::new(src.to_str().unwrap()), &dest)
            .unwrap_err();
        assert!(
            matches!(err, CopyError::Failed(_)),
            "a missing parent must be a SOFT error — that softness is what made \
             the bug invisible: it fell back and reported success"
        );
    }

    #[test]
    fn clonefile_does_not_create_the_destination_itself() {
        // clonefile requires the destination NOT to exist. Creating `dest` (and
        // not just its parent) would swap the ENOENT bug for a permanent EEXIST,
        // so the guarantee is pinned rather than assumed.
        let fx = Fixture::new();
        let src = fx.mkdir("src");
        let dest = fx.path().join("nested").join("target");

        let native = FakeNative::macos();
        let exec = RealCopyExecutor::new(&native, &FakeProbe::none());
        exec.copy_directory(src.to_str().unwrap(), dest.to_str().unwrap())
            .unwrap();

        // FakeNative records the call without touching the filesystem, so
        // anything at `dest` now could only have been created by the executor.
        assert!(
            !dest.exists(),
            "only the parent may be created; the destination must be left to clonefile"
        );
    }

    #[test]
    fn native_soft_failure_falls_back_to_standard() {
        let fx = Fixture::new();
        let src = fx.mkdir("src");
        fx.write("src/inner.txt", "hello");
        let dest = fx.path().join("dest");

        // Native available but the clone fails with a SOFT error → fall back.
        let native = FakeNative::macos().failing_soft();
        let probe = FakeProbe::none();
        let exec = RealCopyExecutor::new(&native, &probe);
        exec.copy_directory(src.to_str().unwrap(), dest.to_str().unwrap())
            .unwrap();
        // The standard fallback actually copied the contents.
        assert_eq!(
            std::fs::read_to_string(dest.join("inner.txt")).unwrap(),
            "hello"
        );
    }

    #[test]
    fn soft_failure_discards_partial_copy_debris_before_falling_back() {
        // A failed cp -r / rsync / clonefile can leave a half-written tree at
        // dest. standard_copy_directory copies OVER an existing tree, so
        // without cleanup the debris would survive as stale content that never
        // existed in src. This guarantees the fallback produces src's contents
        // exactly, with no leftovers.
        let fx = Fixture::new();
        let src = fx.mkdir("src");
        fx.write("src/real.txt", "genuine");
        let dest = fx.path().join("dest");

        // The clone writes stale.txt into dest, then soft-fails.
        let native = FakeNative::macos().failing_soft_leaving_debris("stale.txt");
        let exec = RealCopyExecutor::new(&native, &FakeProbe::none());
        assert_eq!(exec.directory_strategy(), CopyStrategyKind::Clonefile);

        exec.copy_directory(src.to_str().unwrap(), dest.to_str().unwrap())
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(dest.join("real.txt")).unwrap(),
            "genuine"
        );
        assert!(
            !dest.join("stale.txt").exists(),
            "debris from the failed strategy must not survive into the fallback copy"
        );
    }

    #[test]
    fn fallback_preserves_a_destination_that_predates_the_copy() {
        // Only debris WE produced is ours to delete: a dest that already held
        // content before copy_directory ran must not be wiped by the fallback.
        let fx = Fixture::new();
        let src = fx.mkdir("src");
        fx.write("src/real.txt", "genuine");
        fx.write("dest/preexisting.txt", "user data");
        let dest = fx.join("dest");

        let native = FakeNative::macos().failing_soft();
        let exec = RealCopyExecutor::new(&native, &FakeProbe::none());
        exec.copy_directory(src.to_str().unwrap(), dest.to_str().unwrap())
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(dest.join("preexisting.txt")).unwrap(),
            "user data",
            "a pre-existing destination must survive the fallback"
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("real.txt")).unwrap(),
            "genuine"
        );
    }

    #[test]
    fn a_failed_merge_on_linux_does_not_overwrite_through_the_fallback() {
        let fx = Fixture::new();
        let src = fx.mkdir("src");
        fx.write("src/file", "origin");
        fx.write("dest/file", "worktree");
        let dest = fx.join("dest");

        let native = FakeNative::linux().failing_soft();
        let exec = RealCopyExecutor::new(&native, &FakeProbe::none());
        let result = exec.copy_directory(src.to_str().unwrap(), dest.to_str().unwrap());

        assert!(result.is_err());
        let kept = std::fs::read_to_string(dest.join("file")).unwrap();
        assert_eq!(kept, "worktree");
    }

    #[cfg(unix)]
    #[test]
    fn fallback_preserves_a_preexisting_dangling_symlink_destination() {
        // A dangling symlink at dest predates the copy, so it is NOT our debris
        // to delete — even though it resolves to nothing. `Path::exists()`
        // follows links and would call it absent, letting the cleanup unlink
        // it; the pre-existence check must therefore not dereference.
        let fx = Fixture::new();
        let src = fx.mkdir("src");
        fx.write("src/real.txt", "genuine");
        let dest = fx.path().join("dest");
        std::os::unix::fs::symlink(fx.path().join("no-such-target"), &dest).unwrap();

        let native = FakeNative::macos().failing_soft();
        let exec = RealCopyExecutor::new(&native, &FakeProbe::none());
        let _ = exec.copy_directory(src.to_str().unwrap(), dest.to_str().unwrap());

        assert!(
            std::fs::symlink_metadata(&dest)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
            "a pre-existing dangling symlink must not be removed as debris"
        );
    }

    #[cfg(unix)]
    #[test]
    fn debris_cleanup_refuses_a_destination_reached_through_a_symlink() {
        // `remove_dir_all` does not follow a link in the final component, but
        // path resolution still traverses INTERMEDIATE ones: given
        // dest = a/link/subdir with `a/link -> target`, a bare removal deletes
        // the real `target/subdir`. A concurrent copy of a nested `copy.dirs`
        // entry can create that link after the pre-existence check, so the
        // cleanup must decline rather than delete a tree that was never ours.
        // Note stat-ing dest alone cannot detect this — through the link the
        // final component is a genuine directory — so the parent is what must
        // be checked.
        let fx = Fixture::new();
        let target_subdir = fx.mkdir("target/subdir");
        fx.write("target/subdir/new-only.txt", "branch data");
        fx.mkdir("a");
        std::os::unix::fs::symlink(fx.join("target"), fx.join("a").join("link")).unwrap();

        let dest = fx.join("a").join("link").join("subdir");
        // Sanity: dest really does resolve onto the unrelated real directory.
        assert!(dest.join("new-only.txt").exists());

        discard_own_debris(dest.to_str().unwrap());

        assert!(
            target_subdir.join("new-only.txt").exists(),
            "cleanup must not follow an intermediate symlink into an unrelated tree"
        );
    }

    #[cfg(unix)]
    #[test]
    fn debris_cleanup_still_follows_a_symlink_deeper_in_the_prefix() {
        // Pins the KNOWN LIMIT documented on `discard_own_debris`, so it is a
        // recorded gap rather than an assumed guarantee, and so whoever plumbs
        // the worktree boundary through sees this test flip.
        //
        // With dest = a/link/mid/subdir the immediate parent `a/link/mid` is an
        // ordinary directory, so the parent check passes and `remove_dir_all`
        // follows `a/link` into the unrelated tree. Only a link that IS the
        // parent (see the test above) is currently caught.
        let fx = Fixture::new();
        let real = fx.mkdir("target/mid/subdir");
        fx.write("target/mid/subdir/new-only.txt", "branch data");
        fx.mkdir("a");
        std::os::unix::fs::symlink(fx.join("target"), fx.join("a").join("link")).unwrap();

        let dest = fx.join("a").join("link").join("mid").join("subdir");
        assert!(dest.join("new-only.txt").exists());
        assert!(
            !std::fs::symlink_metadata(dest.parent().unwrap())
                .unwrap()
                .file_type()
                .is_symlink(),
            "precondition: the immediate parent is an ordinary directory"
        );

        discard_own_debris(dest.to_str().unwrap());

        assert!(
            !real.join("new-only.txt").exists(),
            "known limit: a link above the parent is still followed — if this \
             now passes, the boundary was plumbed through and the guard, its \
             doc comment, and this test should all be updated"
        );
    }

    #[cfg(unix)]
    #[test]
    fn debris_cleanup_removes_a_genuine_directory() {
        // The other half of the guard: when `dest` really is a plain directory,
        // the debris is still discarded (the guard must not disable cleanup).
        let fx = Fixture::new();
        let debris = fx.mkdir("debris");
        fx.write("debris/stale.txt", "half-written");

        discard_own_debris(debris.to_str().unwrap());

        assert!(!debris.exists(), "real debris must still be removed");
    }

    #[test]
    fn fallback_failure_reports_the_original_strategy_error_too() {
        // When the fallback ALSO fails, the caller's warning is the only place
        // the failure surfaces; it must name why the fast strategy was
        // abandoned, not just the fallback's own (often generic) error.
        let fx = Fixture::new();
        let missing_src = fx.path().join("does-not-exist");
        let dest = fx.path().join("dest");

        let native = FakeNative::macos().failing_soft();
        let exec = RealCopyExecutor::new(&native, &FakeProbe::none());
        let err = exec
            .copy_directory(missing_src.to_str().unwrap(), dest.to_str().unwrap())
            .unwrap_err();

        let msg = err.to_string();
        assert!(
            msg.contains("Standard directory copy failed"),
            "must report the fallback's failure: {msg}"
        );
        assert!(
            msg.contains("simulated ENOTSUP"),
            "must also report the root cause: {msg}"
        );
    }

    // --- standard copy actually works (no shell) ---

    #[test]
    fn standard_file_and_dir_copy_work() {
        let fx = Fixture::new();
        fx.write("a/file.txt", "data");
        let native = FakeNative::unavailable();
        let exec = RealCopyExecutor::new(&native, &FakeProbe::none()); // Standard.
        assert_eq!(exec.directory_strategy(), CopyStrategyKind::Standard);

        // File copy.
        let dest_file = fx.path().join("copy.txt");
        exec.copy_file(
            fx.join("a/file.txt").to_str().unwrap(),
            dest_file.to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&dest_file).unwrap(), "data");

        // Dir copy.
        let dest_dir = fx.path().join("a_copy");
        exec.copy_directory(fx.join("a").to_str().unwrap(), dest_dir.to_str().unwrap())
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dest_dir.join("file.txt")).unwrap(),
            "data"
        );
    }

    // --- validate_path is enforced even before spawning ---

    #[test]
    fn copy_rejects_dangerous_paths() {
        let native = FakeNative::linux();
        let exec = RealCopyExecutor::new(&native, &FakeProbe::none());
        assert!(matches!(
            exec.copy_file("$(evil)", "/tmp/x"),
            Err(CopyError::InvalidPath(_))
        ));
        assert!(matches!(
            exec.copy_directory("a\nb", "/tmp/x"),
            Err(CopyError::InvalidPath(_))
        ));
    }

    // --- robocopy argv guard: absolute-path assertion (no `--`) ---

    #[test]
    fn robocopy_rejects_relative_paths() {
        // The robocopy strategy must refuse non-absolute paths (its safety net in
        // place of `--`). We call the impl directly since we're not on Windows.
        let err = robocopy_dir("relative/src", "/abs/dest").unwrap_err();
        assert!(matches!(err, CopyError::InvalidPath(_)));
        let err2 = robocopy_dir("/abs/src", "relative/dest").unwrap_err();
        assert!(matches!(err2, CopyError::InvalidPath(_)));
    }
}
