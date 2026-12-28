//! Detect whether a directory tree changed, without reading any file.
//!
//! The digest covers what `lstat` reports for every entry: name, type and mode,
//! size, inode, mtime and ctime. ctime is what makes this safe to rely on. The
//! kernel updates it on every content or metadata change and no system call can
//! set it, so an edit that restores the old size and mtime still shows.

use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};
use vibe_native::tree_walk::visit_tree;

/// `lstat` scales with threads up to about here on both APFS and Linux.
const MAX_WORKERS: usize = 8;

/// How long after a change a second one could still carry the same ctime.
/// Kernel timestamps may be as coarse as one 10 ms scheduler tick.
const TIMESTAMP_GRANULARITY: Duration = Duration::from_millis(100);

/// The state of a directory tree at one point in time.
#[derive(Debug, Clone)]
pub struct Fingerprint {
    digest: String,
    newest_change: SystemTime,
}

impl PartialEq for Fingerprint {
    fn eq(&self, other: &Self) -> bool {
        self.digest == other.digest
    }
}

impl Fingerprint {
    /// Fingerprint everything below `root`, and `root` itself.
    pub fn of(root: &Path) -> io::Result<Self> {
        let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_WORKERS));
        let root_state = EntryState::read(OsString::new(), &std::fs::symlink_metadata(root)?)?;
        let newest = Mutex::new(root_state.changed);
        let directories = Mutex::new(vec![(PathBuf::new(), digest_of(&[root_state]))]);

        visit_tree(PathBuf::new(), workers, |relative, subdirectories| {
            let mut entries = Vec::new();
            for entry in std::fs::read_dir(root.join(&relative))? {
                let entry = entry?;
                // `DirEntry::metadata` is an lstat: links are never followed.
                let metadata = entry.metadata()?;
                if metadata.is_dir() {
                    subdirectories.push(relative.join(entry.file_name()));
                }
                entries.push(EntryState::read(entry.file_name(), &metadata)?);
            }
            entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
            if let Some(changed) = entries.iter().map(|e| e.changed).max() {
                let mut newest = lock(&newest);
                *newest = changed.max(*newest);
            }
            lock(&directories).push((relative, digest_of(&entries)));
            Ok(())
        })?;

        let mut directories = directories.into_inner().unwrap_or_else(|e| e.into_inner());
        // Workers finish in any order. The root's own entry and its listing share
        // the empty path; comparing the digests too keeps even that pair stable.
        directories.sort_unstable();
        let mut hasher = Sha256::new();
        for (path, digest) in &directories {
            update_with_length(&mut hasher, path.as_os_str().as_encoded_bytes());
            hasher.update(digest);
        }
        Ok(Fingerprint {
            digest: hex(&hasher.finalize()),
            newest_change: newest.into_inner().unwrap_or_else(|e| e.into_inner()),
        })
    }

    /// Lowercase hex, stable across processes and vibe versions.
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// Whether a change made right after this fingerprint could go unnoticed,
    /// because it would get the same timestamp as the newest one recorded.
    pub fn is_racy(&self, now: SystemTime) -> bool {
        // An error means the newest change lies in the future (clock skew).
        now.duration_since(self.newest_change)
            .map_or(true, |age| age < TIMESTAMP_GRANULARITY)
    }

    /// How long to wait for [`Self::is_racy`] to turn false.
    pub fn settling_time() -> Duration {
        TIMESTAMP_GRANULARITY
    }
}

struct EntryState {
    name: OsString,
    fields: [u64; 7],
    changed: SystemTime,
}

impl EntryState {
    #[cfg(unix)]
    fn read(name: OsString, metadata: &std::fs::Metadata) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let nanos = Duration::from_nanos(metadata.ctime_nsec() as u64);
        let changed = match u64::try_from(metadata.ctime()) {
            Ok(seconds) => SystemTime::UNIX_EPOCH + Duration::from_secs(seconds) + nanos,
            Err(_) => SystemTime::UNIX_EPOCH,
        };
        Ok(EntryState {
            name,
            fields: [
                u64::from(metadata.mode()),
                // A directory's size is an implementation detail of its history.
                if metadata.is_dir() { 0 } else { metadata.len() },
                metadata.ino(),
                metadata.mtime() as u64,
                metadata.mtime_nsec() as u64,
                metadata.ctime() as u64,
                metadata.ctime_nsec() as u64,
            ],
            changed,
        })
    }

    /// Without a ctime an unchanged fingerprint would prove nothing.
    #[cfg(not(unix))]
    fn read(_name: OsString, _metadata: &std::fs::Metadata) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

fn digest_of(entries: &[EntryState]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for entry in entries {
        update_with_length(&mut hasher, entry.name.as_encoded_bytes());
        for field in entry.fields {
            hasher.update(field.to_le_bytes());
        }
    }
    hasher.finalize().into()
}

/// Length-prefixed, so `["ab", "c"]` and `["a", "bc"]` hash differently.
fn update_with_length(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs::{self, File, FileTimes, Permissions};
    use std::os::unix::fs::{symlink, PermissionsExt};
    use vibe_test_support::{fs_fixture, Fixture};

    fn tree() -> Fixture {
        let fx = fs_fixture! {
            "a/one.js" => "1",
            "a/b/two.js" => "2",
            "c/three.js" => "3",
        };
        symlink("one.js", fx.join("a/link")).unwrap();
        fx
    }

    /// The fingerprint must differ after `change`, and be stable before it.
    #[track_caller]
    fn assert_detected(change: impl Fn(&Fixture)) {
        let fx = tree();
        let before = Fingerprint::of(fx.path()).unwrap();
        assert_eq!(before, Fingerprint::of(fx.path()).unwrap());
        // Step past the timestamp granularity, as the store does.
        std::thread::sleep(Duration::from_millis(20));
        change(&fx);
        assert_ne!(before, Fingerprint::of(fx.path()).unwrap());
    }

    #[test]
    fn additions_removals_and_renames_are_detected() {
        assert_detected(|fx| drop(fx.write("a/b/new.js", "")));
        assert_detected(|fx| drop(fx.mkdir("c/empty")));
        assert_detected(|fx| fs::remove_file(fx.join("a/b/two.js")).unwrap());
        assert_detected(|fx| fs::rename(fx.join("c"), fx.join("d")).unwrap());
    }

    #[test]
    fn an_edit_that_restores_size_and_mtime_is_detected() {
        assert_detected(|fx| {
            let path = fx.join("a/b/two.js");
            let mtime = fs::metadata(&path).unwrap().modified().unwrap();
            fs::write(&path, "X").unwrap();
            let times = FileTimes::new().set_modified(mtime);
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_times(times)
                .unwrap();
        });
    }

    #[test]
    fn mode_and_link_target_changes_are_detected() {
        assert_detected(|fx| {
            fs::set_permissions(fx.join("c/three.js"), Permissions::from_mode(0o755)).unwrap();
        });
        assert_detected(|fx| {
            fs::remove_file(fx.join("a/link")).unwrap();
            symlink("two.js", fx.join("a/link")).unwrap();
        });
        assert_detected(|fx| {
            fs::set_permissions(fx.path(), Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(fx.path(), Permissions::from_mode(0o755)).unwrap();
        });
    }

    #[test]
    fn a_change_behind_a_symlink_is_not_part_of_the_tree() {
        let outside = fs_fixture! { "file" => "1" };
        let fx = tree();
        symlink(outside.path(), fx.join("outside")).unwrap();
        let before = Fingerprint::of(fx.path()).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        outside.write("file", "2");
        assert_eq!(before, Fingerprint::of(fx.path()).unwrap());
    }

    #[test]
    fn a_fresh_or_future_change_is_racy_until_it_settles() {
        let fx = tree();
        let print = Fingerprint::of(fx.path()).unwrap();
        let changed = print.newest_change;
        assert!(print.is_racy(changed));
        assert!(print.is_racy(changed - Duration::from_secs(1)));
        assert!(!print.is_racy(changed + Fingerprint::settling_time()));
    }

    #[test]
    fn a_missing_root_is_an_error() {
        assert!(Fingerprint::of(Path::new("/nonexistent/vibe")).is_err());
    }
}
