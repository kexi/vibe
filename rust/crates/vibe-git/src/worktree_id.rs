//! A stable identifier for one worktree of a repository.
//!
//! `vibe rename` changes both the path and the branch of a worktree, and two
//! worktrees can share a HEAD, so none of those can answer "is this still the
//! worktree I saw earlier?". [`worktree_id`] can.
//!
//! # What the id is made of
//!
//! Every linked worktree owns an administrative directory,
//! `<common dir>/worktrees/<name>`, which `git worktree move` leaves in place.
//! Its NAME alone is not enough: once a worktree is removed, git hands the same
//! name to the next one created with the same directory basename, so
//! `vibe clean` followed by `vibe start` would yield the old id for a different
//! worktree. The name is therefore combined with the modification time of the
//! `commondir` file inside it, which git writes when the worktree is added and
//! never rewrites.
//!
//! Why not store a random id in the administrative directory: `vibe list` would
//! have to write to the repository, and worktrees created by other tools would
//! have no id until it did.
//!
//! # How it fails
//!
//! A copy or restore that does not preserve timestamps changes the id. That is
//! the safe direction: a client asks the user again instead of acting on the
//! wrong worktree.
//!
//! The unsafe direction needs a worktree removed and recreated under the same
//! name within one tick of the filesystem's clock. That takes a filesystem with
//! one- or two-second timestamps (HFS+, exFAT); APFS, ext4, XFS, Btrfs and NTFS
//! are far finer than the time `git worktree add` takes.

use crate::git::parse_gitdir;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use vibe_core::hash::hash_content;

/// The id of a repository's main worktree.
///
/// Fixed, because the main worktree has no administrative directory and there
/// is exactly one per repository. It cannot collide with a linked worktree's
/// id, which is always [`ID_LEN`] hex digits.
pub const MAIN_WORKTREE_ID: &str = "main";

/// Length of a linked worktree's id, in hex digits (64 bits).
const ID_LEN: usize = 16;

/// The id of the worktree git lists at `path`, or `None` when it cannot be
/// determined (the checkout or its administrative directory is gone, unreadable,
/// or no longer belongs to this path).
///
/// `is_main` says whether git lists this as the main worktree. It is passed in
/// rather than inferred so that a linked worktree whose directory was replaced
/// by an unrelated clone, which has a `.git` DIRECTORY like a main worktree
/// does, reads as unknown instead of as this repository's main worktree.
pub fn worktree_id(path: &Path, is_main: bool) -> Option<String> {
    let main_id = || is_main.then(|| MAIN_WORKTREE_ID.to_string());

    let dot_git = path.join(".git");
    let Ok(meta) = fs::metadata(&dot_git) else {
        // When the git directory lives outside the checkout (a submodule, or
        // `--separate-git-dir`), git lists the main worktree as the git
        // directory itself, which has a `HEAD` rather than a `.git`.
        return main_id().filter(|_| path.join("HEAD").is_file());
    };
    if meta.is_dir() {
        return main_id();
    }
    // Reading anything but a regular file, such as a FIFO, could block forever.
    if !meta.is_file() {
        return None;
    }

    // `join` keeps an absolute path as is, and resolves the relative ones git
    // writes under `worktree.useRelativePaths`.
    let admin_dir = path.join(parse_gitdir(fs::read_to_string(&dot_git).ok()?.trim())?);
    let created = fs::metadata(admin_dir.join("commondir"))
        .ok()?
        .modified()
        .ok()?;

    // The link must hold in both directions. After `rm -rf a && mv b a`, git
    // still lists `a` with a's branch while `a/.git` leads to b's administrative
    // directory; reporting b's id on that row would name the wrong worktree.
    let back_link = fs::read_to_string(admin_dir.join("gitdir")).ok()?;
    let back_link = admin_dir.join(back_link.trim_end_matches(['\r', '\n']));
    if fs::canonicalize(back_link).ok()? != fs::canonicalize(&dot_git).ok()? {
        return None;
    }

    Some(linked_worktree_id(
        admin_dir.file_name()?.to_str()?,
        created,
    ))
}

/// Combine an administrative directory's name and creation time into an id.
///
/// Hashed so that the id reads as opaque: publishing `<name>-<time>` would
/// invite clients to parse it, and the name keeps the ORIGINAL directory
/// basename after a rename, which is misleading to show.
fn linked_worktree_id(admin_name: &str, created: SystemTime) -> String {
    let (sign, offset) = match created.duration_since(UNIX_EPOCH) {
        Ok(after) => ("", after),
        Err(before) => ("-", before.duration()),
    };
    let mut id = hash_content(format!("{admin_name}\0{sign}{}", offset.as_nanos()).as_bytes());
    id.truncate(ID_LEN);
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    /// Lay out a linked worktree by hand: an administrative directory with a
    /// `commondir` stamped `created`, and a checkout whose `.git` is `gitdir`.
    fn linked(root: &Path, admin: &str, checkout: &str, gitdir: &str, created: SystemTime) {
        let admin_dir = root.join("repo/.git/worktrees").join(admin);
        fs::create_dir_all(&admin_dir).unwrap();
        let commondir = admin_dir.join("commondir");
        fs::write(&commondir, "../..\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&commondir)
            .unwrap()
            .set_modified(created)
            .unwrap();
        let checkout = root.join(checkout);
        fs::create_dir_all(&checkout).unwrap();
        let dot_git = checkout.join(".git");
        fs::write(&dot_git, format!("gitdir: {gitdir}\n")).unwrap();
        let back_link = format!("{}\n", dot_git.display());
        fs::write(admin_dir.join("gitdir"), back_link).unwrap();
    }

    #[test]
    fn a_moved_checkout_keeps_its_id() {
        let tmp = tempfile::tempdir().unwrap();
        let gitdir = tmp.path().join("repo/.git/worktrees/wt");
        linked(tmp.path(), "wt", "wt", gitdir.to_str().unwrap(), at(100));
        let before = worktree_id(&tmp.path().join("wt"), false).unwrap();
        // Re-linking under the new path is what `git worktree move` does.
        fs::remove_dir_all(tmp.path().join("wt")).unwrap();
        linked(tmp.path(), "wt", "moved", gitdir.to_str().unwrap(), at(100));

        assert_eq!(before.len(), ID_LEN);
        assert_eq!(
            worktree_id(&tmp.path().join("moved"), false),
            Some(before),
            "the id must not depend on the checkout's path"
        );
    }

    #[test]
    fn a_relative_gitdir_yields_the_same_id_as_an_absolute_one() {
        let tmp = tempfile::tempdir().unwrap();
        let gitdir = tmp.path().join("repo/.git/worktrees/wt");
        linked(tmp.path(), "wt", "wt", gitdir.to_str().unwrap(), at(100));
        let absolute = worktree_id(&tmp.path().join("wt"), false);
        linked(tmp.path(), "wt", "wt", "../repo/.git/worktrees/wt", at(100));
        let back_link = tmp.path().join("repo/.git/worktrees/wt/gitdir");
        fs::write(back_link, "../../../../wt/.git\n").unwrap();

        assert!(absolute.is_some());
        assert_eq!(worktree_id(&tmp.path().join("wt"), false), absolute);
    }

    #[test]
    fn a_reused_admin_name_and_a_shared_creation_time_both_change_the_id() {
        let id = linked_worktree_id("wt", at(100));
        assert_ne!(id, linked_worktree_id("wt", at(101)), "recreated");
        assert_ne!(id, linked_worktree_id("other", at(100)), "same instant");
        // Pinned: ids are stored by clients, so the derivation must not drift
        // between releases.
        assert_eq!(id, "f6f667a18aaf4a07");
        // A pre-epoch timestamp must neither panic nor alias its mirror image.
        assert_ne!(
            id,
            linked_worktree_id("wt", UNIX_EPOCH - Duration::from_secs(100))
        );
    }

    #[test]
    fn a_checkout_moved_over_another_one_has_no_id() {
        let tmp = tempfile::tempdir().unwrap();
        let gitdir = tmp.path().join("repo/.git/worktrees/b");
        linked(tmp.path(), "b", "b", gitdir.to_str().unwrap(), at(100));
        assert!(worktree_id(&tmp.path().join("b"), false).is_some());

        fs::rename(tmp.path().join("b"), tmp.path().join("a")).unwrap();
        assert_eq!(worktree_id(&tmp.path().join("a"), false), None);
    }

    #[test]
    fn a_main_worktree_has_the_fixed_id() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("plain/.git")).unwrap();
        fs::create_dir_all(tmp.path().join("modules/sub")).unwrap();
        fs::write(
            tmp.path().join("modules/sub/HEAD"),
            "ref: refs/heads/main\n",
        )
        .unwrap();

        for checkout in ["plain", "modules/sub"] {
            let path = tmp.path().join(checkout);
            assert_eq!(worktree_id(&path, true).as_deref(), Some(MAIN_WORKTREE_ID));
            // The same layout where git lists a LINKED worktree means something
            // else now lives at that path.
            assert_eq!(worktree_id(&path, false), None);
        }
    }

    #[test]
    fn a_missing_checkout_or_admin_directory_has_no_id() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("wt")).unwrap();
        assert_eq!(worktree_id(&tmp.path().join("gone"), true), None);
        assert_eq!(worktree_id(&tmp.path().join("wt"), true), None);

        for content in ["gitdir: ../gone\n", "not a gitdir line\n", ""] {
            fs::write(tmp.path().join("wt/.git"), content).unwrap();
            assert_eq!(worktree_id(&tmp.path().join("wt"), true), None);
        }
    }
}
