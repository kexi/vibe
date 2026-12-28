//! Use of the [`PrewarmStore`] during one `vibe start`.

use super::fingerprint::Fingerprint;
use super::store::PrewarmStore;
use crate::copy::strategies::{ensure_parent, CopyExecutor};
use crate::copy::types::{validate_path, CopyResult, CopyStrategyKind};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;

type Fingerprints = HashMap<String, Fingerprint>;

/// The prepared clones of one source worktree, checked in the background.
///
/// Checking reads the metadata of every file, about 30 ms for 21,000 of them on
/// APFS. Starting before `git worktree add` hides that behind work that has to
/// happen anyway.
pub struct PrewarmSession {
    store: PrewarmStore,
    source_root: PathBuf,
    check: Mutex<Option<JoinHandle<Fingerprints>>>,
    current: OnceLock<Fingerprints>,
}

impl PrewarmSession {
    /// Start checking the clones prepared for `source_root`.
    ///
    /// Changes made to the source from now on may be missing from an adopted
    /// clone, exactly as they may be from a copy that has already started.
    pub fn begin(store: PrewarmStore, source_root: &Path) -> Self {
        let root = source_root.to_path_buf();
        let prepared = store.prepared(source_root);
        let check = std::thread::spawn(move || {
            prepared
                .into_iter()
                .filter_map(|relative| {
                    let current = Fingerprint::of(&root.join(&relative)).ok()?;
                    Some((relative, current))
                })
                .collect()
        });
        PrewarmSession {
            store,
            source_root: source_root.to_path_buf(),
            check: Mutex::new(Some(check)),
            current: OnceLock::new(),
        }
    }

    pub fn source_root(&self) -> &Path {
        &self.source_root
    }

    /// Put the prepared clone of `src` at `dest`, if there is a current one.
    fn adopt(&self, src: &Path, dest: &str) -> bool {
        let Some(relative) = self.relative(src) else {
            return false;
        };
        let current = self.current.get_or_init(|| {
            // A panicked check means no clone is known to be current.
            lock(&self.check)
                .take()
                .and_then(|handle| handle.join().ok())
                .unwrap_or_default()
        });
        let Some(fingerprint) = current.get(&relative) else {
            return false;
        };
        ensure_parent(dest);
        self.store
            .take(&self.source_root, &relative, fingerprint, Path::new(dest))
    }

    /// `src` below the source root, spelled the way the store spells it.
    fn relative(&self, src: &Path) -> Option<String> {
        let relative = src.strip_prefix(&self.source_root).ok()?.to_str()?;
        super::store::normalize(relative)
    }
}

/// A [`CopyExecutor`] that adopts prepared clones and copies everything else.
pub struct PrewarmedExecutor<'a> {
    session: &'a PrewarmSession,
    fallback: &'a (dyn CopyExecutor + Sync),
    requested: Mutex<Vec<String>>,
    adopted: Mutex<Vec<String>>,
}

impl<'a> PrewarmedExecutor<'a> {
    pub fn new(session: &'a PrewarmSession, fallback: &'a (dyn CopyExecutor + Sync)) -> Self {
        PrewarmedExecutor {
            session,
            fallback,
            requested: Mutex::default(),
            adopted: Mutex::default(),
        }
    }

    /// Every directory this run copied or adopted, relative to the source root:
    /// what the next run will want to find prepared.
    pub fn requested(&self) -> Vec<String> {
        sorted(&self.requested)
    }

    /// The directories that did not have to be copied.
    pub fn adopted(&self) -> Vec<String> {
        sorted(&self.adopted)
    }
}

/// Workers finish in any order; report in a stable one.
fn sorted(names: &Mutex<Vec<String>>) -> Vec<String> {
    let mut names = lock(names).clone();
    names.sort_unstable();
    names
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl CopyExecutor for PrewarmedExecutor<'_> {
    fn copy_file(&self, src: &str, dest: &str) -> CopyResult<()> {
        self.fallback.copy_file(src, dest)
    }

    fn copy_directory(&self, src: &str, dest: &str) -> CopyResult<()> {
        validate_path(src)?;
        validate_path(dest)?;
        let relative = self.session.relative(Path::new(src));
        lock(&self.requested).extend(relative.clone());
        if self.session.adopt(Path::new(src), dest) {
            lock(&self.adopted).extend(relative);
            return Ok(());
        }
        self.fallback.copy_directory(src, dest)
    }

    fn directory_strategy(&self) -> CopyStrategyKind {
        self.fallback.directory_strategy()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::copy::strategies::RealCopyExecutor;
    use crate::copy::{FakeCopyExecutor, RealNativeClone, RealProbe};
    use vibe_test_support::{fs_fixture, Fixture};

    fn prepared_repo() -> (Fixture, PrewarmStore) {
        let fx = fs_fixture! {
            "repo/packages/app/node_modules/x.js" => "x",
            "repo/vendor/lib.js" => "lib",
        };
        fx.mkdir("repo/.git");
        let store = PrewarmStore::for_repository(&fx.join("repo")).unwrap();
        let directories = ["packages/app/node_modules".to_string()];
        let executor = RealCopyExecutor::new(&RealNativeClone, &RealProbe);
        store
            .refill(&fx.join("repo"), &directories, &executor)
            .unwrap();
        (fx, store)
    }

    fn copy(fx: &Fixture, executor: &PrewarmedExecutor, relative: &str) {
        let src = fx.join("repo").join(relative);
        let dest = fx.join("worktree").join(relative);
        executor
            .copy_directory(src.to_str().unwrap(), dest.to_str().unwrap())
            .unwrap();
    }

    #[test]
    fn a_prepared_directory_is_adopted_and_the_rest_is_copied() {
        let (fx, store) = prepared_repo();
        let fallback = FakeCopyExecutor::new(CopyStrategyKind::Standard);
        let session = PrewarmSession::begin(store, &fx.join("repo"));
        let executor = PrewarmedExecutor::new(&session, &fallback);

        copy(&fx, &executor, "./packages/app/node_modules");
        copy(&fx, &executor, "vendor");

        // The nested parent did not exist in the worktree yet.
        assert!(fx.join("worktree/packages/app/node_modules/x.js").exists());
        assert_eq!(executor.adopted(), ["packages/app/node_modules"]);
        assert_eq!(
            executor.requested(),
            ["packages/app/node_modules", "vendor"]
        );
        let copied = fallback.dir_copies.lock().unwrap();
        assert_eq!(copied.len(), 1);
        assert!(copied[0].0.ends_with("vendor"));
    }

    #[test]
    fn a_source_changed_before_the_session_is_copied() {
        let (fx, store) = prepared_repo();
        fx.write("repo/packages/app/node_modules/new.js", "");
        let fallback = FakeCopyExecutor::new(CopyStrategyKind::Standard);
        let session = PrewarmSession::begin(store, &fx.join("repo"));
        let executor = PrewarmedExecutor::new(&session, &fallback);
        copy(&fx, &executor, "packages/app/node_modules");
        assert!(executor.adopted().is_empty());
        assert_eq!(fallback.dir_copies.lock().unwrap().len(), 1);
    }

    #[test]
    fn dangerous_paths_are_rejected_before_anything_else() {
        let (fx, store) = prepared_repo();
        let fallback = FakeCopyExecutor::new(CopyStrategyKind::Standard);
        let session = PrewarmSession::begin(store, &fx.join("repo"));
        let executor = PrewarmedExecutor::new(&session, &fallback);
        assert!(executor.copy_directory("$(evil)", "/tmp/x").is_err());
        assert!(executor.requested().is_empty());
    }
}
