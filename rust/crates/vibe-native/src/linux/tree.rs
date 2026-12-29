//! Parallel directory copy.
//!
//! Replaces a `cp -r --reflink=auto` subprocess, which creates every file from
//! one thread. Measured on a 21,000-file `node_modules` with 4 cores: ext4
//! 346 ms → 119 ms, XFS 354 ms → 264 ms. Btrfs stays at `cp`'s speed because it
//! serialises file creation (see [`worker_count`]).
//!
//! # Security
//!
//! Source files are opened `O_NOFOLLOW` and re-checked with `fstat`, and
//! destination files are created `O_EXCL`, so neither side can be redirected by
//! a symlink swapped in mid-copy. An existing destination entry is replaced,
//! never written through.

use super::{file_type_of, unsupported, validate_path};
use crate::error::{CloneError, CloneResult};
use crate::tree_walk::visit_tree;
use nix::errno::Errno;
use nix::sys::statfs::{statfs, BTRFS_SUPER_MAGIC};
use nix::unistd::{lseek, Whence};
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

/// Beyond this, threads mostly wait for each other inside the filesystem.
const MAX_WORKERS: usize = 4;

/// Owner bits a directory needs while its contents are being created.
const OWNER_RWX: u32 = 0o700;

/// Copy the directory `src` to `dest`, merging into `dest` if it exists.
///
/// Files share extents where the filesystem supports it. Symlinks are recreated
/// verbatim; FIFOs, sockets and device nodes are handed to `cp`.
pub fn clone_directory(src: &Path, dest: &Path) -> CloneResult<()> {
    validate_path(src)?;
    validate_path(dest)?;
    match file_type_of(src)? {
        file_type if file_type.is_dir() => {}
        file_type => return Err(unsupported(file_type)),
    }

    // Directories whose real mode would lock us out of filling them.
    let restricted = Mutex::new(Vec::new());
    let root = (src.to_path_buf(), dest.to_path_buf());
    visit_tree(root, worker_count(dest), |(from, to), children| {
        copy_entries(&from, &to, children, &restricted)
    })
    .map_err(tree_copy_error)?;

    // Only after success: a failed copy is deleted or retried by the caller,
    // and both need write access.
    let restricted = restricted.into_inner().unwrap_or_else(|e| e.into_inner());
    // Parents were recorded first; locking one would hide its children.
    for (dir, mode) in restricted.into_iter().rev() {
        fs::set_permissions(&dir, Permissions::from_mode(mode))
            .map_err(|e| tree_copy_error(annotate(e, &dir)))?;
    }
    Ok(())
}

fn tree_copy_error(error: io::Error) -> CloneError {
    CloneError::TreeCopy {
        message: error.to_string(),
    }
}

/// How many threads should create files on the filesystem holding `dest`.
///
/// Btrfs takes one: every creation locks the same subvolume tree, and measured
/// on 21,000 files two workers are 10% and four are 55% slower than one.
fn worker_count(dest: &Path) -> usize {
    let existing = dest.ancestors().find(|p| p.exists());
    let on_btrfs = existing
        .and_then(|p| statfs(p).ok())
        .is_some_and(|fs| fs.filesystem_type() == BTRFS_SUPER_MAGIC);
    if on_btrfs {
        return 1;
    }
    std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_WORKERS))
}

fn annotate(error: io::Error, path: &Path) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

/// Create `dest` and copy the direct entries of `src` into it, queueing
/// subdirectories instead of recursing.
fn copy_entries(
    src: &Path,
    dest: &Path,
    subdirectories: &mut Vec<(PathBuf, PathBuf)>,
    restricted: &Mutex<Vec<(PathBuf, u32)>>,
) -> io::Result<()> {
    let mode = fs::symlink_metadata(src)
        .map_err(|e| annotate(e, src))?
        .mode()
        & 0o7777;
    let created = create_directory(dest, mode).map_err(|e| annotate(e, dest))?;
    if created && mode & OWNER_RWX != OWNER_RWX {
        restricted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((dest.to_path_buf(), mode));
    }
    for entry in fs::read_dir(src).map_err(|e| annotate(e, src))? {
        let entry = entry.map_err(|e| annotate(e, src))?;
        let file_type = entry.file_type()?;
        let from = entry.path();
        let to = dest.join(entry.file_name());
        if file_type.is_dir() {
            subdirectories.push((from, to));
            continue;
        }
        let copied = if file_type.is_file() {
            copy_file(&from, &to)
        } else if file_type.is_symlink() {
            fs::read_link(&from)
                .and_then(|target| replacing(&to, || std::os::unix::fs::symlink(&target, &to)))
        } else {
            copy_special(&from, &to)
        };
        copied.map_err(|e| annotate(e, &from))?;
    }
    Ok(())
}

/// Create a directory, reporting whether it is new. An existing real directory
/// is merged into; anything else at `dest` (a symlink above all) is refused.
fn create_directory(dest: &Path, mode: u32) -> io::Result<bool> {
    match DirBuilder::new().mode(mode | OWNER_RWX).create(dest) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(dest)?.is_dir() {
                Ok(false)
            } else {
                Err(e)
            }
        }
        Err(e) => Err(e),
    }
}

/// Run `create`, and once more after removing a non-directory that is in the way.
fn replacing<T>(dest: &Path, create: impl Fn() -> io::Result<T>) -> io::Result<T> {
    match create() {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            fs::remove_file(dest)?;
            create()
        }
        result => result,
    }
}

fn copy_file(src: &Path, dest: &Path) -> io::Result<()> {
    let mut from = OpenOptions::new()
        .read(true)
        // O_NONBLOCK: a FIFO swapped in since readdir must not hang the open.
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(src)?;
    let meta = from.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("changed type while being copied"));
    }
    let mut to = replacing(dest, || {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(meta.mode() & 0o7777)
            .open(dest)
    })?;
    if is_sparse(&meta) {
        return copy_data_ranges(&mut from, &mut to, meta.len());
    }
    // `copy_file_range(2)` underneath, which reflinks on Btrfs and XFS.
    io::copy(&mut from, &mut to).map(drop)
}

/// Whether the file has fewer blocks than its length needs. Small files are
/// exempt: ext4 and Btrfs store them inside the inode, using no blocks at all.
fn is_sparse(meta: &Metadata) -> bool {
    meta.len() > 64 * 1024 && meta.blocks() * 512 < meta.len()
}

/// Copy only the allocated ranges, so the holes in a disk image or database do
/// not turn into gigabytes of zeroes.
fn copy_data_ranges(from: &mut File, to: &mut File, len: u64) -> io::Result<()> {
    to.set_len(len)?;
    let mut offset = 0;
    while offset < len {
        let start = match lseek(&*from, offset as i64, Whence::SeekData) {
            Ok(start) => start as u64,
            // Nothing but a hole up to the end of the file.
            Err(Errno::ENXIO) => break,
            Err(e) => return Err(e.into()),
        };
        let end = lseek(&*from, start as i64, Whence::SeekHole)? as u64;
        from.seek(SeekFrom::Start(start))?;
        to.seek(SeekFrom::Start(start))?;
        io::copy(&mut from.take(end - start), to)?;
        offset = end;
    }
    Ok(())
}

/// Recreate a FIFO, socket or device node with `cp`, which knows how.
fn copy_special(src: &Path, dest: &Path) -> io::Result<()> {
    let output = Command::new("cp")
        .args(["-r", "--"])
        .args([src, dest])
        .stdin(Stdio::null())
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(io::Error::other(
        String::from_utf8_lossy(&output.stderr).trim().to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, FileTypeExt};
    use tempfile::TempDir;

    struct Tree {
        dir: TempDir,
    }

    impl Tree {
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            fs::create_dir(dir.path().join("src")).unwrap();
            Tree { dir }
        }
        fn src(&self) -> PathBuf {
            self.dir.path().join("src")
        }
        fn dest(&self) -> PathBuf {
            self.dir.path().join("dest")
        }
        fn clone(&self) -> CloneResult<()> {
            clone_directory(&self.src(), &self.dest())
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    #[test]
    fn copies_nested_files_links_and_modes() {
        let t = Tree::new();
        for i in 0..50 {
            let dir = t.src().join(format!("d{i}/nested"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("file"), format!("content {i}")).unwrap();
        }
        let tool = t.src().join("d0/tool");
        fs::write(&tool, "#!/bin/sh").unwrap();
        fs::set_permissions(&tool, Permissions::from_mode(0o755)).unwrap();
        symlink("../does-not-exist", t.src().join("d0/link")).unwrap();

        t.clone().unwrap();

        for i in 0..50 {
            let file = t.dest().join(format!("d{i}/nested/file"));
            assert_eq!(fs::read_to_string(file).unwrap(), format!("content {i}"));
        }
        assert_eq!(mode(&t.dest().join("d0/tool")), 0o755);
        assert_eq!(
            fs::read_link(t.dest().join("d0/link")).unwrap(),
            Path::new("../does-not-exist")
        );
    }

    #[test]
    fn a_read_only_directory_is_filled_and_stays_read_only() {
        let t = Tree::new();
        let locked = t.src().join("locked");
        fs::create_dir_all(locked.join("sub")).unwrap();
        fs::write(locked.join("sub/file"), "x").unwrap();
        fs::set_permissions(&locked, Permissions::from_mode(0o555)).unwrap();

        let result = t.clone();
        let copied = mode(&t.dest().join("locked"));
        // Unlock both before asserting, or TempDir cannot clean up on failure.
        for dir in [locked, t.dest().join("locked")] {
            fs::set_permissions(dir, Permissions::from_mode(0o755)).unwrap();
        }

        result.unwrap();
        assert_eq!(copied, 0o555);
        assert!(t.dest().join("locked/sub/file").exists());
    }

    #[test]
    fn an_existing_destination_is_merged_into() {
        // `[copy] dirs = [".vscode"]` with a tracked file inside: git has already
        // checked the directory out, and `cp -r` would nest `.vscode/.vscode`.
        let t = Tree::new();
        fs::write(t.src().join("local"), "local").unwrap();
        fs::write(t.src().join("tracked"), "edited").unwrap();
        fs::create_dir(t.dest()).unwrap();
        fs::write(t.dest().join("tracked"), "committed").unwrap();

        t.clone().unwrap();

        assert_eq!(fs::read_to_string(t.dest().join("local")).unwrap(), "local");
        assert_eq!(
            fs::read_to_string(t.dest().join("tracked")).unwrap(),
            "edited"
        );
        assert!(!t.dest().join("src").exists());
    }

    #[test]
    fn a_symlink_in_the_destination_is_replaced_not_written_through() {
        let t = Tree::new();
        fs::write(t.src().join("file"), "new").unwrap();
        fs::create_dir(t.dest()).unwrap();
        let outside = t.dir.path().join("outside");
        fs::write(&outside, "untouched").unwrap();
        symlink(&outside, t.dest().join("file")).unwrap();

        t.clone().unwrap();

        assert_eq!(fs::read_to_string(&outside).unwrap(), "untouched");
        assert_eq!(fs::read_to_string(t.dest().join("file")).unwrap(), "new");
    }

    #[test]
    fn a_symlinked_destination_directory_is_refused() {
        let t = Tree::new();
        fs::create_dir(t.src().join("sub")).unwrap();
        fs::write(t.src().join("sub/file"), "x").unwrap();
        fs::create_dir(t.dest()).unwrap();
        let outside = t.dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, t.dest().join("sub")).unwrap();

        assert!(t.clone().is_err());
        assert!(!outside.join("file").exists());
    }

    #[test]
    fn holes_are_preserved() {
        let t = Tree::new();
        let len = 64 * 1024 * 1024;
        let mut file = File::create(t.src().join("image")).unwrap();
        file.set_len(len).unwrap();
        file.seek(SeekFrom::Start(len / 2)).unwrap();
        io::Write::write_all(&mut file, b"data").unwrap();
        drop(file);

        t.clone().unwrap();

        let copy = fs::read(t.dest().join("image")).unwrap();
        assert_eq!(copy.len() as u64, len);
        assert_eq!(&copy[len as usize / 2..][..4], b"data");
        let allocated = fs::metadata(t.dest().join("image")).unwrap().blocks() * 512;
        assert!(allocated < len / 2, "{allocated} bytes allocated");
    }

    #[test]
    fn a_fifo_is_recreated_without_blocking() {
        let t = Tree::new();
        let made = Command::new("mkfifo").arg(t.src().join("pipe")).status();
        assert!(made.unwrap().success());
        t.clone().unwrap();
        let copied = fs::symlink_metadata(t.dest().join("pipe")).unwrap();
        assert!(copied.file_type().is_fifo());
    }

    #[test]
    fn a_failure_names_the_entry_it_stopped_at() {
        let t = Tree::new();
        // A file cannot replace a directory of the same name.
        fs::write(t.src().join("clash"), "x").unwrap();
        fs::create_dir_all(t.dest().join("clash/occupied")).unwrap();
        let error = t.clone().unwrap_err().to_string();
        assert!(error.contains("src/clash"), "{error}");
    }

    #[test]
    fn a_symlinked_source_is_a_hard_error() {
        let t = Tree::new();
        let link = t.dir.path().join("link");
        symlink(t.src(), &link).unwrap();
        let result = clone_directory(&link, &t.dest());
        assert!(matches!(
            result,
            Err(CloneError::UnsupportedFileType {
                file_type: "symlink"
            })
        ));
    }
}
