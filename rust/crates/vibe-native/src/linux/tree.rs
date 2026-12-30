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
//! a symlink swapped in mid-copy. An existing destination entry is left alone,
//! never written through.
//!
//! # Interrupted copies
//!
//! Since existing files are kept, a file cut short by Ctrl-C or a crash must not
//! pass for one. Writing every file under no name and linking it when complete
//! rules that out, but costs a fifth of the whole copy on Btrfs. So a directory
//! this copy creates gets a [`MARKER`] instead, for as long as the copy runs. The
//! next run finds it and completes what was cut short. A directory that was there
//! before has files that are not ours, so there the slower way is used.

use super::{file_type_of, unsupported, validate_path};
use crate::error::{CloneError, CloneResult};
use crate::tree_walk::visit_tree;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, AT_FDCWD};
use nix::sys::statfs::{statfs, BTRFS_SUPER_MAGIC};
use nix::unistd::{linkat, lseek, Whence};
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

/// Beyond this, threads mostly wait for each other inside the filesystem.
const MAX_WORKERS: usize = 4;

const COMPARE_BUFFER: usize = 64 * 1024;

/// Present in the top directory of a copy until it is complete.
const MARKER: &str = ".vibe-copy-incomplete";

/// What the destination directory was when the copy started.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Destination {
    Absent,
    Existing,
    /// Left behind by a copy that was killed.
    Interrupted,
}

impl Destination {
    fn of(dest: &Path) -> Self {
        if fs::symlink_metadata(dest).is_err() {
            Destination::Absent
        } else if fs::symlink_metadata(dest.join(MARKER)).is_ok() {
            Destination::Interrupted
        } else {
            Destination::Existing
        }
    }
}

/// Owner bits a directory needs while its contents are being created.
const OWNER_RWX: u32 = 0o700;

/// Copy the directory `src` to `dest`. If `dest` exists, only what is missing
/// there is added: the files in it may be the branch's own version or hold
/// edits, and both would be lost without a trace.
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
    let destination = Destination::of(dest);
    let root = (src.to_path_buf(), dest.to_path_buf());
    visit_tree(root, worker_count(dest), |(from, to), children| {
        let is_root = to == dest;
        copy_entries(&from, &to, is_root, destination, children, &restricted)
    })
    .map_err(tree_copy_error)?;
    if destination != Destination::Existing {
        let marker = dest.join(MARKER);
        fs::remove_file(&marker).map_err(|e| tree_copy_error(annotate(e, &marker)))?;
    }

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
    is_root: bool,
    destination: Destination,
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
    if is_root && destination == Destination::Absent {
        File::create_new(dest.join(MARKER)).map_err(|e| annotate(e, dest))?;
    }
    for entry in fs::read_dir(src).map_err(|e| annotate(e, src))? {
        let entry = entry.map_err(|e| annotate(e, src))?;
        // The source may itself be the result of an interrupted copy.
        if is_root && entry.file_name() == MARKER {
            continue;
        }
        let file_type = entry.file_type()?;
        let from = entry.path();
        let to = dest.join(entry.file_name());
        // A directory this copy created is empty, so there is nothing to ask.
        if !created && is_kept(&to, file_type.is_dir()) {
            let is_ours = destination == Destination::Interrupted
                && file_type.is_file()
                && is_cut_short(&from, &to).map_err(|e| annotate(e, &to))?;
            if !is_ours {
                continue;
            }
            fs::remove_file(&to).map_err(|e| annotate(e, &to))?;
        }
        if file_type.is_dir() {
            subdirectories.push((from, to));
            continue;
        }
        let copied = if file_type.is_file() {
            copy_file(&from, &to, destination)
        } else if file_type.is_symlink() {
            fs::read_link(&from).and_then(|target| std::os::unix::fs::symlink(target, &to))
        } else {
            copy_special(&from, &to)
        };
        match copied {
            // Created by someone else since `is_kept` looked: theirs stays too.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            result => result.map_err(|e| annotate(e, &from))?,
        }
    }
    Ok(())
}

/// Whether something at `dest` stays as it is. Only a directory that meets a
/// directory is entered, to add what is missing inside.
fn is_kept(dest: &Path, source_is_dir: bool) -> bool {
    fs::symlink_metadata(dest).is_ok_and(|existing| !(source_is_dir && existing.is_dir()))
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

/// Whether `copy` holds the beginning of `original` and nothing else, as a killed
/// copy leaves it. An edit made since then does not look like that.
fn is_cut_short(original: &Path, copy: &Path) -> io::Result<bool> {
    let meta = fs::symlink_metadata(copy)?;
    if !meta.is_file() || meta.len() >= fs::symlink_metadata(original)?.len() {
        return Ok(false);
    }
    let mut original = BufReader::with_capacity(COMPARE_BUFFER, open_source(original)?);
    let mut copy = BufReader::with_capacity(COMPARE_BUFFER, open_source(copy)?);
    loop {
        let ours = copy.fill_buf()?;
        if ours.is_empty() {
            return Ok(true);
        }
        let theirs = original.fill_buf()?;
        let len = ours.len().min(theirs.len());
        if len == 0 || ours[..len] != theirs[..len] {
            return Ok(false);
        }
        copy.consume(len);
        original.consume(len);
    }
}

fn open_source(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        // O_NONBLOCK: a FIFO swapped in since readdir must not hang the open.
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

fn copy_file(src: &Path, dest: &Path, destination: Destination) -> io::Result<()> {
    let mut from = open_source(src)?;
    let meta = from.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("changed type while being copied"));
    }
    let mode = meta.mode() & 0o7777;
    // Without a marker, half a file must never be visible.
    let unnamed = match destination {
        Destination::Absent => None,
        _ => create_unnamed(dest, mode)?,
    };
    if let Some(mut to) = unnamed {
        copy_contents(&mut from, &mut to, &meta)?;
        match give_name(&to, dest) {
            // No /proc to reach the unnamed file through.
            Err(e) if e.kind() == io::ErrorKind::NotFound => from.rewind()?,
            result => return result,
        }
    }
    let mut to = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(dest)?;
    let copied = copy_contents(&mut from, &mut to, &meta);
    if copied.is_err() {
        let _ = fs::remove_file(dest);
    }
    copied
}

/// A file on the filesystem of `dest` that has no name yet and vanishes if it
/// never gets one. `None` where that is not possible, such as on NFS.
fn create_unnamed(dest: &Path, mode: u32) -> io::Result<Option<File>> {
    let parent = dest.parent().unwrap_or(Path::new("."));
    let created = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_TMPFILE)
        .mode(mode)
        .open(parent);
    match created {
        // EISDIR and ENOENT are how a kernel without the flag refuses it.
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::EOPNOTSUPP | libc::EISDIR | libc::ENOENT | libc::EINVAL)
            ) =>
        {
            Ok(None)
        }
        result => result.map(Some),
    }
}

/// Fails with `AlreadyExists` rather than replacing anything at `dest`.
fn give_name(file: &File, dest: &Path) -> io::Result<()> {
    // Through /proc, because AT_EMPTY_PATH would need a capability.
    let unnamed = format!("/proc/self/fd/{}", file.as_raw_fd());
    linkat(
        AT_FDCWD,
        unnamed.as_str(),
        AT_FDCWD,
        dest,
        AtFlags::AT_SYMLINK_FOLLOW,
    )
    .map_err(Into::into)
}

fn copy_contents(from: &mut File, to: &mut File, meta: &Metadata) -> io::Result<()> {
    if is_sparse(meta) {
        return copy_data_ranges(from, to, meta.len());
    }
    // `copy_file_range(2)` underneath, which reflinks on Btrfs and XFS.
    io::copy(from, to).map(drop)
}

/// Whether the file has fewer blocks than its length needs. Small files are
/// exempt: ext4 and Btrfs store them inside the inode, using no blocks at all.
fn is_sparse(meta: &Metadata) -> bool {
    meta.len() > 64 * 1024 && meta.blocks() * 512 < meta.len()
}

/// Copy only the allocated ranges, so the holes in a disk image or database do
/// not turn into gigabytes of zeroes.
///
/// The length is set last: until then a killed copy is shorter than its source,
/// which is how [`is_cut_short`] recognizes it.
fn copy_data_ranges(from: &mut File, to: &mut File, len: u64) -> io::Result<()> {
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
    to.set_len(len)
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
    fn an_existing_destination_only_gains_what_is_missing() {
        // `[copy] dirs = [".vscode"]` with a tracked file inside: git has already
        // checked the directory out, and `cp -r` would nest `.vscode/.vscode`.
        let t = Tree::new();
        fs::create_dir(t.src().join("sub")).unwrap();
        for file in ["local", "tracked", "sub/local", "sub/tracked"] {
            fs::write(t.src().join(file), "origin").unwrap();
        }
        fs::create_dir_all(t.dest().join("sub")).unwrap();
        for file in ["tracked", "sub/tracked", "only-here"] {
            fs::write(t.dest().join(file), "worktree").unwrap();
        }

        t.clone().unwrap();

        let read = |file| fs::read_to_string(t.dest().join(file)).unwrap();
        for file in ["local", "sub/local"] {
            assert_eq!(read(file), "origin", "{file}");
        }
        for file in ["tracked", "sub/tracked", "only-here"] {
            assert_eq!(read(file), "worktree", "{file}");
        }
        assert!(!t.dest().join("src").exists());
    }

    #[test]
    fn an_existing_entry_of_another_type_is_kept() {
        let t = Tree::new();
        fs::write(t.src().join("file"), "origin").unwrap();
        fs::create_dir(t.src().join("dir")).unwrap();
        fs::write(t.src().join("dir/inside"), "origin").unwrap();
        symlink("file", t.src().join("link")).unwrap();
        fs::create_dir_all(t.dest().join("file")).unwrap();
        fs::write(t.dest().join("dir"), "worktree").unwrap();
        fs::create_dir(t.dest().join("link")).unwrap();

        t.clone().unwrap();

        assert!(t.dest().join("file").is_dir());
        assert_eq!(
            fs::read_to_string(t.dest().join("dir")).unwrap(),
            "worktree"
        );
        assert!(!t.dest().join("link").is_symlink());
    }

    #[test]
    fn symlinks_in_the_destination_are_kept_and_not_written_through() {
        let t = Tree::new();
        fs::write(t.src().join("file"), "new").unwrap();
        fs::create_dir(t.src().join("sub")).unwrap();
        fs::write(t.src().join("sub/new"), "new").unwrap();
        let outside = t.dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file"), "untouched").unwrap();
        fs::create_dir(t.dest()).unwrap();
        symlink(outside.join("file"), t.dest().join("file")).unwrap();
        symlink(&outside, t.dest().join("sub")).unwrap();

        t.clone().unwrap();

        assert_eq!(
            fs::read_to_string(outside.join("file")).unwrap(),
            "untouched"
        );
        assert!(!outside.join("new").exists());
        assert!(t.dest().join("file").is_symlink());
        assert!(t.dest().join("sub").is_symlink());
    }

    #[test]
    fn a_symlinked_destination_is_refused() {
        let t = Tree::new();
        fs::write(t.src().join("file"), "x").unwrap();
        let outside = t.dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, t.dest()).unwrap();

        assert!(t.clone().is_err());
        assert!(!outside.join("file").exists());
    }

    #[test]
    fn an_interrupted_copy_is_completed_without_losing_edits() {
        let t = Tree::new();
        for file in ["cut", "empty", "edited", "missing", "shortened"] {
            fs::write(t.src().join(file), "0123456789").unwrap();
        }
        fs::create_dir(t.dest()).unwrap();
        File::create(t.dest().join(MARKER)).unwrap();
        fs::write(t.dest().join("cut"), "01234").unwrap();
        fs::write(t.dest().join("empty"), "").unwrap();
        fs::write(t.dest().join("edited"), "012345678X and more").unwrap();
        fs::write(t.dest().join("shortened"), "0X").unwrap();

        t.clone().unwrap();

        let read = |file| fs::read_to_string(t.dest().join(file)).unwrap();
        for file in ["cut", "empty", "missing"] {
            assert_eq!(read(file), "0123456789", "{file}");
        }
        assert_eq!(read("edited"), "012345678X and more");
        assert_eq!(read("shortened"), "0X");
        assert!(!t.dest().join(MARKER).exists());
    }

    #[test]
    fn without_a_marker_the_beginning_of_a_file_is_a_version_of_its_own() {
        // Lines appended on `main` make the branch's version look cut short.
        let t = Tree::new();
        fs::write(t.src().join("tracked"), "one\ntwo\n").unwrap();
        fs::create_dir(t.dest()).unwrap();
        fs::write(t.dest().join("tracked"), "one\n").unwrap();
        t.clone().unwrap();
        let kept = fs::read_to_string(t.dest().join("tracked")).unwrap();
        assert_eq!(kept, "one\n");
    }

    #[test]
    fn the_marker_is_neither_left_behind_nor_copied() {
        let t = Tree::new();
        fs::write(t.src().join("file"), "x").unwrap();
        File::create(t.src().join(MARKER)).unwrap();
        for _ in ["new", "existing"] {
            t.clone().unwrap();
            let names: Vec<_> = fs::read_dir(t.dest())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(names, ["file"]);
        }
    }

    #[test]
    fn an_unfinished_file_is_never_visible() {
        let t = Tree::new();
        let dest = t.src().join("file");
        let Some(mut unfinished) = create_unnamed(&dest, 0o644).unwrap() else {
            return; // This filesystem cannot do it.
        };
        io::Write::write_all(&mut unfinished, b"half").unwrap();
        assert_eq!(fs::read_dir(t.src()).unwrap().count(), 0);
        give_name(&unfinished, &dest).unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "half");

        // Losing a race for the name must not replace the winner.
        let late = create_unnamed(&dest, 0o644).unwrap().unwrap();
        let error = give_name(&late, &dest).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&dest).unwrap(), "half");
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
    fn an_existing_fifo_is_kept() {
        let t = Tree::new();
        let made = Command::new("mkfifo").arg(t.src().join("pipe")).status();
        assert!(made.unwrap().success());
        fs::create_dir(t.dest()).unwrap();
        fs::write(t.dest().join("pipe"), "worktree").unwrap();
        t.clone().unwrap();
        let kept = fs::read_to_string(t.dest().join("pipe")).unwrap();
        assert_eq!(kept, "worktree");
    }

    #[test]
    fn a_failure_names_the_entry_it_stopped_at() {
        // The name fits next to `src`, but not below the longer destination.
        let t = Tree::new();
        let mut deep = t.dir.path().join("deep");
        while deep.as_os_str().len() < 3_900 {
            deep.push("d".repeat(100));
        }
        fs::create_dir_all(&deep).unwrap();
        let name = "f".repeat(250);
        fs::write(t.src().join(&name), "x").unwrap();
        let error = clone_directory(&t.src(), &deep.join("dest"))
            .unwrap_err()
            .to_string();
        assert!(error.contains(&format!("src/{name}")), "{error}");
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
