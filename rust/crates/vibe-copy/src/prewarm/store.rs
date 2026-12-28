//! On-disk storage of prepared clones.
//!
//! ```text
//! <common git dir>/vibe-prewarm/
//!   lock                       held while a refill runs
//!   <key>/manifest             what the clone was made from
//!   <key>/tree/                the clone itself
//!   build-<key>/               being filled
//!   claim-<seconds>-<pid>-…/   taken by a `vibe start`, about to be renamed away
//!   trash-<pid>-…/             waiting to be deleted by the next refill
//! ```
//!
//! Several `vibe start` runs and a background refill may use the store at once.
//! There is no reader lock; every hand-over is one `rename` of a whole entry, so
//! a clone is either published or not, and only one process can take it. The
//! one rule that keeps deletion safe: a tree is only ever deleted under a name
//! nobody adopts from (`build-`, `trash-`).

use super::fingerprint::{hex, Fingerprint};
use crate::copy::strategies::CopyExecutor;
use crate::copy::symlink::normalize_relative;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use vibe_git::git::common_git_dir;
use vibe_native::tree_walk::visit_tree;

/// Name of the store inside the common git directory.
pub(crate) const DIRECTORY: &str = "vibe-prewarm";
const MANIFEST_HEADER: &str = "vibe-prewarm 1";

/// A claim is renamed away within milliseconds; one this old was abandoned by a
/// killed process.
const ABANDONED_CLAIM: Duration = Duration::from_secs(60 * 60);

/// The prepared clones of one repository, shared by all its worktrees.
#[derive(Debug, Clone)]
pub struct PrewarmStore {
    root: PathBuf,
}

/// Identifies the directory a clone was made from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Source {
    /// The worktree the directory belongs to.
    root: PathBuf,
    /// Normalized path below `root`, with `/` separators.
    relative: String,
}

impl Source {
    /// `None` for a path that would leave `root`, or that the line-based
    /// manifest cannot hold.
    fn new(root: &Path, relative: &str) -> Option<Self> {
        let relative = normalize(relative)?;
        let representable = |s: &str| !s.contains(['\n', '\r']);
        (representable(&relative) && root.to_str().is_some_and(representable)).then(|| Source {
            root: root.to_path_buf(),
            relative,
        })
    }

    fn path(&self) -> PathBuf {
        self.root.join(&self.relative)
    }

    fn key(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.root.as_os_str().as_encoded_bytes());
        hasher.update(b"\0");
        hasher.update(self.relative.as_bytes());
        hex(&hasher.finalize()[..16])
    }
}

/// How the store spells a directory: `./a//b/` and `a/b` are the same clone.
pub(super) fn normalize(relative: &str) -> Option<String> {
    normalize_relative(relative).map(|components| components.join("/"))
}

struct Manifest {
    source: Source,
    digest: String,
}

impl Manifest {
    fn read(entry: &Path) -> Option<Self> {
        let text = fs::read_to_string(entry.join("manifest")).ok()?;
        let mut lines = text.lines();
        if lines.next()? != MANIFEST_HEADER {
            return None;
        }
        let root = Path::new(lines.next()?);
        let source = Source::new(root, lines.next()?)?;
        let digest = lines.next()?.to_string();
        Some(Manifest { source, digest })
    }

    fn write(&self, entry: &Path) -> io::Result<()> {
        let Source { root, relative } = &self.source;
        let text = format!(
            "{MANIFEST_HEADER}\n{}\n{relative}\n{}\n",
            root.display(),
            self.digest
        );
        fs::write(entry.join("manifest"), text)
    }
}

impl PrewarmStore {
    /// The store for the repository `repo_root` belongs to, whether or not it
    /// exists yet. `None` outside a repository.
    pub fn for_repository(repo_root: &Path) -> Option<Self> {
        let root = common_git_dir(repo_root)?.join(DIRECTORY);
        Some(PrewarmStore { root })
    }

    /// Whether a clone can be renamed to `dest`: only within one filesystem.
    #[cfg(unix)]
    pub fn can_move_to(&self, dest: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        // Neither path has to exist yet; they will be created on the filesystem
        // of their nearest existing ancestor.
        let device = |path: &Path| {
            path.ancestors()
                .find_map(|p| fs::metadata(p).ok())
                .map(|metadata| metadata.dev())
        };
        device(&self.root).is_some_and(|ours| device(dest) == Some(ours))
    }

    /// Prewarming needs unix metadata (see [`Fingerprint::of`]).
    #[cfg(not(unix))]
    pub fn can_move_to(&self, _dest: &Path) -> bool {
        false
    }

    /// The directories below `source_root` that have a prepared clone.
    pub fn prepared(&self, source_root: &Path) -> Vec<String> {
        self.entries()
            .filter(|(name, _)| is_key(name))
            .filter_map(|(_, path)| Manifest::read(&path))
            .filter(|manifest| manifest.source.root == source_root)
            .map(|manifest| manifest.source.relative)
            .collect()
    }

    /// Move the clone of `source_root/relative` to `dest` if it was made from
    /// exactly the `current` state. `dest` must not exist, its parent must.
    ///
    /// Returns whether `dest` is now in place. On `false` it is untouched and
    /// the caller copies as usual; an outdated clone is discarded.
    pub fn take(
        &self,
        source_root: &Path,
        relative: &str,
        current: &Fingerprint,
        dest: &Path,
    ) -> bool {
        let Some(source) = Source::new(source_root, relative) else {
            return false;
        };
        // A rename onto an empty directory would succeed and drop its metadata.
        // Asked first, so that a clone that cannot be used this time survives.
        if fs::symlink_metadata(dest).is_ok() {
            return false;
        }
        let claim = self.unique(&format!("claim-{}", seconds_since_epoch()));
        // From here on the entry is ours: a concurrent `take` fails right here.
        if fs::rename(self.root.join(source.key()), &claim).is_err() {
            return false;
        }
        let is_current = Manifest::read(&claim)
            .is_some_and(|m| m.source == source && m.digest == current.digest());
        let taken = is_current && fs::rename(claim.join("tree"), dest).is_ok();
        if taken {
            let _ = fs::remove_dir_all(&claim);
        } else {
            self.discard(&claim);
        }
        taken
    }

    /// Bring the store in line with `directories` of `source_root`: clone each
    /// one that has no up-to-date clone, and delete clones of others.
    ///
    /// Does nothing if another refill is running.
    pub fn refill(
        &self,
        source_root: &Path,
        directories: &[String],
        executor: &dyn CopyExecutor,
    ) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        let lock = File::create(self.root.join("lock"))?;
        if lock.try_lock().is_err() {
            return Ok(());
        }
        let sources: Vec<Source> = directories
            .iter()
            .filter_map(|relative| Source::new(source_root, relative))
            .collect();
        self.sweep(source_root, &sources);
        for source in &sources {
            // One unreadable directory must not keep the others from being ready.
            let _ = self.prepare(source, executor);
        }
        Ok(())
    }

    /// Clone `source` into the store unless an up-to-date clone is there.
    fn prepare(&self, source: &Source, executor: &dyn CopyExecutor) -> io::Result<()> {
        let path = source.path();
        if !fs::symlink_metadata(&path)?.is_dir() {
            return Ok(());
        }
        let before = settled_fingerprint(&path)?;
        let slot = self.root.join(source.key());
        if Manifest::read(&slot).is_some_and(|m| m.digest == before.digest()) {
            return Ok(());
        }

        let build = self.root.join(format!("build-{}", source.key()));
        fs::create_dir(&build)?;
        let tree = build.join("tree");
        let copied = executor
            .copy_directory(&path.to_string_lossy(), &tree.to_string_lossy())
            .map_err(io::Error::other);
        // Compared again because the source may have changed under the copy,
        // leaving a mixture that matches neither state.
        let is_exact = copied.is_ok() && Fingerprint::of(&path)? == before;
        if !is_exact {
            self.delete_unused();
            return copied;
        }
        Manifest {
            source: source.clone(),
            digest: before.digest().to_string(),
        }
        .write(&build)?;

        self.discard(&slot);
        fs::rename(&build, &slot)?;
        self.delete_unused();
        Ok(())
    }

    /// Delete leftovers and clones that are no longer wanted. Needs the lock:
    /// it is what makes a `build-` entry a leftover.
    fn sweep(&self, source_root: &Path, wanted: &[Source]) {
        for (name, path) in self.entries() {
            if is_abandoned_claim(&name) {
                self.discard(&path);
            }
            if !is_key(&name) {
                continue;
            }
            let keep = Manifest::read(&path).is_some_and(|m| {
                if m.source.root == source_root {
                    wanted.contains(&m.source)
                } else {
                    // Another worktree's clone, as long as that worktree exists.
                    m.source.root.is_dir()
                }
            });
            if !keep {
                self.discard(&path);
            }
        }
        self.delete_unused();
    }

    /// Take `entry` out of circulation. Deleting it is left to a refill, because
    /// that takes as long as the clone this store exists to avoid.
    fn discard(&self, entry: &Path) {
        let _ = fs::rename(entry, self.unique("trash"));
    }

    /// Delete everything nobody can adopt from.
    fn delete_unused(&self) {
        for (name, path) in self.entries() {
            if name.starts_with("build-") || name.starts_with("trash-") {
                let _ = remove_tree(&path);
            }
        }
    }

    fn entries(&self) -> impl Iterator<Item = (String, PathBuf)> {
        fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
    }

    /// A path in the store no other call or process uses.
    fn unique(&self, prefix: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        self.root
            .join(format!("{prefix}-{}-{count}-{nanos}", std::process::id()))
    }
}

/// Whether `name` is a published clone rather than one of the prefixed entries.
fn is_key(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_abandoned_claim(name: &str) -> bool {
    name.strip_prefix("claim-")
        .and_then(|rest| rest.split('-').next()?.parse::<u64>().ok())
        .is_some_and(|claimed| {
            seconds_since_epoch().saturating_sub(claimed) > ABANDONED_CLAIM.as_secs()
        })
}

/// `remove_dir_all` that also gets rid of read-only directories, which a clone
/// inherits from its source and which would otherwise pile up here forever.
fn remove_tree(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            visit_tree(path.to_path_buf(), 1, |directory, subdirectories| {
                make_writable(&directory)?;
                for entry in fs::read_dir(&directory)? {
                    let entry = entry?;
                    if entry.file_type()?.is_dir() {
                        subdirectories.push(entry.path());
                    }
                }
                Ok(())
            })?;
            fs::remove_dir_all(path)
        }
        result => result,
    }
}

#[cfg(unix)]
fn make_writable(directory: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
}

/// Nothing is ever prepared here (see [`Fingerprint::of`]).
#[cfg(not(unix))]
fn make_writable(_directory: &Path) -> io::Result<()> {
    Ok(())
}

fn seconds_since_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A fingerprint that any later change is guaranteed to differ from.
fn settled_fingerprint(path: &Path) -> io::Result<Fingerprint> {
    let mut fingerprint = Fingerprint::of(path)?;
    if fingerprint.is_racy(SystemTime::now()) {
        std::thread::sleep(Fingerprint::settling_time());
        fingerprint = Fingerprint::of(path)?;
    }
    if fingerprint.is_racy(SystemTime::now()) {
        return Err(io::Error::other("the directory is being written to"));
    }
    Ok(fingerprint)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::copy::strategies::RealCopyExecutor;
    use crate::copy::types::{CopyResult, CopyStrategyKind};
    use crate::copy::{RealNativeClone, RealProbe};
    use vibe_test_support::{fs_fixture, Fixture};

    struct Repo {
        fx: Fixture,
        store: PrewarmStore,
    }

    impl Repo {
        fn new() -> Self {
            let fx = fs_fixture! {
                "repo/node_modules/a/index.js" => "a",
                "repo/node_modules/b/index.js" => "b",
                "repo/vendor/lib.js" => "lib",
            };
            fx.mkdir("repo/.git");
            let store = PrewarmStore::for_repository(&fx.join("repo")).unwrap();
            Repo { fx, store }
        }
        fn root(&self) -> PathBuf {
            self.fx.join("repo")
        }
        fn refill(&self, directories: &[&str]) {
            let directories: Vec<String> = directories.iter().map(|d| d.to_string()).collect();
            let executor = RealCopyExecutor::new(&RealNativeClone, &RealProbe);
            self.store
                .refill(&self.root(), &directories, &executor)
                .unwrap();
        }
        fn take(&self, relative: &str, dest: &str) -> bool {
            let current = Fingerprint::of(&self.root().join(relative)).unwrap();
            self.store
                .take(&self.root(), relative, &current, &self.fx.join(dest))
        }
        fn names(&self) -> Vec<String> {
            self.store.entries().map(|(name, _)| name).collect()
        }
        fn read(&self, path: &str) -> String {
            fs::read_to_string(self.fx.join(path)).unwrap()
        }
    }

    #[test]
    fn a_prepared_clone_is_taken_exactly_once() {
        let repo = Repo::new();
        assert!(!repo.take("node_modules", "first"), "nothing prepared yet");
        repo.refill(&["node_modules"]);
        assert_eq!(repo.store.prepared(&repo.root()), ["node_modules"]);

        assert!(repo.take("node_modules", "first"));
        assert_eq!(repo.read("first/a/index.js"), "a");
        assert_eq!(repo.read("first/b/index.js"), "b");

        assert!(!repo.take("node_modules", "second"));
        assert!(!repo.fx.join("second").exists());
        assert_eq!(repo.names(), ["lock"], "taking leaves nothing behind");
    }

    #[test]
    fn different_spellings_name_the_same_clone() {
        let repo = Repo::new();
        repo.refill(&["./node_modules/"]);
        assert!(repo.take("node_modules", "dest"));
    }

    #[test]
    fn a_clone_of_an_older_state_is_not_used() {
        let repo = Repo::new();
        repo.refill(&["node_modules"]);
        repo.fx.write("repo/node_modules/a/index.js", "A");
        assert!(!repo.take("node_modules", "dest"));
        assert!(!repo.fx.join("dest").exists());

        repo.refill(&["node_modules"]);
        assert!(repo.take("node_modules", "dest"));
        assert_eq!(repo.read("dest/a/index.js"), "A");
    }

    #[test]
    fn a_destination_on_another_filesystem_is_out_of_reach() {
        let repo = Repo::new();
        assert!(repo.store.can_move_to(&repo.fx.join("not/created/yet")));
        assert!(!repo.store.can_move_to(Path::new("/dev/null/x")));
    }

    #[test]
    fn an_existing_destination_is_left_alone() {
        let repo = Repo::new();
        repo.refill(&["node_modules"]);
        repo.fx.mkdir("dest");
        assert!(!repo.take("node_modules", "dest"));
        assert_eq!(fs::read_dir(repo.fx.join("dest")).unwrap().count(), 0);
        assert!(repo.take("node_modules", "elsewhere"), "the clone survives");
    }

    #[test]
    fn an_up_to_date_clone_is_not_made_again() {
        let repo = Repo::new();
        repo.refill(&["node_modules"]);
        let slot = repo
            .store
            .root
            .join(Source::new(&repo.root(), "node_modules").unwrap().key());
        let marker = slot.join("marker");
        fs::write(&marker, "").unwrap();
        repo.refill(&["node_modules"]);
        assert!(marker.exists());
    }

    /// Copies, then modifies the source: what a concurrent `pnpm install` does.
    struct ChangingSource;
    impl CopyExecutor for ChangingSource {
        fn copy_file(&self, _: &str, _: &str) -> CopyResult<()> {
            unreachable!()
        }
        fn copy_directory(&self, src: &str, dest: &str) -> CopyResult<()> {
            RealCopyExecutor::new(&RealNativeClone, &RealProbe).copy_directory(src, dest)?;
            fs::write(Path::new(src).join("late.js"), "").unwrap();
            Ok(())
        }
        fn directory_strategy(&self) -> CopyStrategyKind {
            CopyStrategyKind::Standard
        }
    }

    #[test]
    fn a_source_that_changes_during_the_copy_is_not_published() {
        let repo = Repo::new();
        let directories = ["node_modules".to_string()];
        repo.store
            .refill(&repo.root(), &directories, &ChangingSource)
            .unwrap();
        assert_eq!(repo.names(), ["lock"]);
    }

    #[test]
    fn clones_that_are_no_longer_wanted_are_deleted() {
        let repo = Repo::new();
        repo.refill(&["node_modules", "vendor"]);
        repo.refill(&["vendor"]);
        assert_eq!(repo.store.prepared(&repo.root()), ["vendor"]);
        assert_eq!(repo.names().len(), 2, "vendor and the lock");
    }

    #[test]
    fn another_worktrees_clones_live_as_long_as_the_worktree() {
        let repo = Repo::new();
        let executor = RealCopyExecutor::new(&RealNativeClone, &RealProbe);
        repo.fx.write("linked/dist/x", "");
        let linked = repo.fx.join("linked");
        let dist = ["dist".to_string()];
        repo.store.refill(&linked, &dist, &executor).unwrap();

        repo.refill(&["vendor"]);
        assert_eq!(repo.store.prepared(&linked), ["dist"]);

        fs::remove_dir_all(&linked).unwrap();
        repo.refill(&["vendor"]);
        assert!(repo.store.prepared(&linked).is_empty());
    }

    #[test]
    fn leftovers_of_killed_processes_are_deleted_but_a_live_claim_is_not() {
        let repo = Repo::new();
        let now = seconds_since_epoch();
        let live = format!("claim-{now}-1-0-0");
        for name in ["build-dead", "trash-1-0-0", "claim-1000-1-0-0", &live] {
            fs::create_dir_all(repo.store.root.join(name).join("tree")).unwrap();
        }
        repo.refill(&[]);
        let mut names = repo.names();
        names.sort();
        assert_eq!(names, [live, "lock".to_string()]);
    }

    #[test]
    fn a_clone_with_read_only_directories_can_be_deleted() {
        use std::os::unix::fs::PermissionsExt;
        let repo = Repo::new();
        let locked = repo.root().join("vendor/locked/deep");
        fs::create_dir_all(&locked).unwrap();
        fs::write(locked.join("file"), "").unwrap();
        let set_mode = |mode| {
            for dir in [&locked, locked.parent().unwrap()] {
                fs::set_permissions(dir, fs::Permissions::from_mode(mode)).unwrap();
            }
        };
        set_mode(0o555);
        repo.refill(&["vendor"]);
        let prepared = repo.store.prepared(&repo.root());
        repo.refill(&[]);
        set_mode(0o755);
        assert_eq!(prepared, ["vendor"]);
        assert_eq!(repo.names(), ["lock"]);
    }

    #[test]
    fn a_running_refill_is_not_joined_by_a_second_one() {
        let repo = Repo::new();
        repo.refill(&[]);
        let lock = File::open(repo.store.root.join("lock")).unwrap();
        lock.lock().unwrap();
        repo.refill(&["node_modules"]);
        assert!(repo.store.prepared(&repo.root()).is_empty());
    }

    #[test]
    fn concurrent_takers_never_share_a_clone() {
        let repo = Repo::new();
        repo.refill(&["node_modules"]);
        let taken = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for i in 0..8 {
                let (repo, taken) = (&repo, &taken);
                scope.spawn(move || {
                    if repo.take("node_modules", &format!("dest{i}")) {
                        taken.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
        assert_eq!(taken.into_inner(), 1);
    }

    #[test]
    fn a_directory_outside_the_worktree_is_ignored() {
        let repo = Repo::new();
        repo.fx.write("secret/key", "");
        std::os::unix::fs::symlink(repo.fx.join("secret"), repo.fx.join("repo/link")).unwrap();
        repo.refill(&["../secret", "link", "/etc"]);
        assert_eq!(repo.names(), ["lock"]);
    }
}
