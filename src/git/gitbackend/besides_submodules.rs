//! What is checked out in a submodule is the submodule's own affair. An update of the
//! repository around it moves the commit that it records, and leaves the submodule's files
//! where they are, as `git merge` does; `git submodule update` moves them. So they are
//! neither work in the way of a merge nor a sign that one went wrong.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{GitBackend, GitFileStatus, GitStatus, git_error};
use crate::model::{ErrorCode, ModelError, ModelResult};

/// The mode of a submodule in an index or a tree.
pub(super) const SUBMODULE: u32 = 0o160000;
const MODIFIED: &str = "M";
const UNTRACKED: &str = "?";
const UNCHANGED: &str = " ";

/// The status without what differs only inside submodules. A change of the commit that the
/// index records for one counts as any other, and so does one whose folder is gone.
pub(crate) fn status_besides_submodules<B: GitBackend + ?Sized>(
    backend: &B,
    path: &Path,
) -> ModelResult<GitStatus> {
    let mut status = backend.status(path)?;
    if !status.files.iter().any(may_be_submodule) {
        return Ok(status);
    }
    let index = backend.repository_index(path)?;
    let submodules: BTreeSet<&[u8]> = index
        .entries
        .iter()
        .filter(|entry| entry.mode == SUBMODULE)
        .map(|entry| entry.path.as_slice())
        .collect();
    for file in &mut status.files {
        let name = file.path.strip_suffix('/').unwrap_or(&file.path);
        if !may_be_submodule(file) || !submodules.contains(name.as_bytes()) {
            continue;
        }
        let count = match file.worktree_status.as_str() {
            MODIFIED => &mut status.unstaged,
            _ => &mut status.untracked,
        };
        *count = count.saturating_sub(1);
        file.worktree_status = UNCHANGED.to_owned();
    }
    status
        .files
        .retain(|file| file.index_status != UNCHANGED || file.worktree_status != UNCHANGED);
    status.is_dirty = status.has_tracked_changes() || status.untracked > 0;
    Ok(status)
}

/// While the commit of a submodule is in conflict, libgit2 also lists its folder as untracked.
fn may_be_submodule(file: &GitFileStatus) -> bool {
    file.worktree_status == MODIFIED
        || (file.worktree_status == UNTRACKED && file.path.ends_with('/'))
}

/// Whether the two differ only in what is checked out in a submodule.
pub(crate) fn differs_in_submodule(mode: u32, status: git2::Status) -> bool {
    mode == SUBMODULE && status == git2::Status::WT_MODIFIED
}

/// Before the forced checkout of an abort. While the commit of a submodule is in conflict,
/// libgit2 does not see a submodule, and clears its folder with all that is in it. So `index`,
/// in memory, gets the commits that `before` records. The folder where the merge put files in
/// place of a submodule is cleared as any other. Where the merge added a submodule that is
/// not checked out, its empty folder would be in the way of a file.
pub(super) fn show_submodules(
    repo: &git2::Repository,
    index: &mut git2::Index,
    before: &git2::Tree<'_>,
    merge_head: &git2::Tree<'_>,
) -> ModelResult<()> {
    let folder = workdir(repo)?;
    let had = submodules_of(before)?;
    for path in submodules_of(merge_head)?.into_keys() {
        if !had.contains_key(&path) {
            // Fails if anything is in it, and then the checkout sees to it.
            let _ = std::fs::remove_dir(folder.join(path));
        }
    }
    let merged: BTreeSet<Vec<u8>> = index.iter().map(|entry| entry.path).collect();
    for (path, commit) in had {
        let here = folder.join(&path);
        let below = format!("{path}/").into_bytes();
        let mut from_there = merged.range(below.clone()..);
        let replaced = from_there
            .next()
            .is_some_and(|path| path.starts_with(&below));
        if is_repository(&here) || (has_entries(&here) && !replaced) {
            index.add(&entry_of(path, commit)).map_err(git_error)?;
        }
    }
    Ok(())
}

fn entry_of(path: String, commit: git2::Oid) -> git2::IndexEntry {
    let never = git2::IndexTime::new(0, 0);
    git2::IndexEntry {
        ctime: never,
        mtime: never,
        dev: 0,
        ino: 0,
        mode: SUBMODULE,
        uid: 0,
        gid: 0,
        file_size: 0,
        id: commit,
        flags: 0,
        flags_extended: 0,
        path: path.into_bytes(),
    }
}

/// For the time before the first repository moves; the merge of each looks again.
pub(crate) fn merge_loses_nothing(path: &Path, before: &str, source: &str) -> ModelResult<()> {
    with_commits(path, before, source, refuse_loss_by_merge)
}

/// The same for the abort of a merge in progress, or the way back from a merge's result.
pub(crate) fn abort_loses_nothing(path: &Path, before: &str, merged: &str) -> ModelResult<()> {
    with_commits(path, before, merged, refuse_loss_by_abort)
}

fn with_commits(
    path: &Path,
    one: &str,
    other: &str,
    check: impl Fn(&git2::Repository, git2::Oid, git2::Oid) -> ModelResult<()>,
) -> ModelResult<()> {
    let id = |text| git2::Oid::from_str(text).map_err(git_error);
    // What is no repository here, as in a test without one, cannot be changed either.
    let Ok(repo) = git2::Repository::open(path) else {
        return Ok(());
    };
    check(&repo, id(one)?, id(other)?)
}

/// Where `source` removed or replaced a submodule that `before` has, its folder goes with
/// all that is in it. Fails if that is more than a clone of the recorded commit.
pub(super) fn refuse_loss_by_merge(
    repo: &git2::Repository,
    before: git2::Oid,
    source: git2::Oid,
) -> ModelResult<()> {
    let theirs = tree_of(repo, source)?;
    let lost = lost_without(repo, &tree_of(repo, before)?, &theirs)?;
    if lost.is_empty() {
        return Ok(());
    }
    // A submodule that only this side has stays.
    let mut changed = BTreeSet::new();
    let bases = match repo.merge_bases(before, source) {
        Ok(bases) => bases
            .iter()
            .map(|id| tree_of(repo, *id).map(Some))
            .collect(),
        Err(error) if error.code() == git2::ErrorCode::NotFound => vec![Ok(None)],
        Err(error) => return Err(git_error(error)),
    };
    for base in bases {
        let diff = repo.diff_tree_to_tree(base?.as_ref(), Some(&theirs), None);
        for delta in diff.map_err(git_error)?.deltas() {
            for side in [delta.old_file(), delta.new_file()] {
                changed.extend(side.path_bytes().map(<[u8]>::to_vec));
            }
        }
    }
    let goes = |path: &String| changed.iter().any(|one| overlap(one, path.as_bytes()));
    match lost.into_iter().find(goes) {
        None => Ok(()),
        Some(path) => Err(ModelError::new(
            ErrorCode::DirtyMember,
            format!(
                "the merge would delete the folder of the submodule '{path}', which has work or a repository of its own; save it, leave the folder empty, and merge again"
            ),
        )),
    }
}

/// An abort removes the submodules that the merge added. Fails if one has anything that
/// would be lost with its folder.
pub(super) fn refuse_loss_by_abort(
    repo: &git2::Repository,
    before: git2::Oid,
    merged: git2::Oid,
) -> ModelResult<()> {
    let before = tree_of(repo, before)?;
    let folder = workdir(repo)?;
    let lost = lost_without(repo, &tree_of(repo, merged)?, &before)?;
    // The files of this side, if it has a folder there and no submodule is checked out.
    let own = |path: &&String| {
        let entry = before.get_path(Path::new(path.as_str()));
        entry.is_ok_and(|entry| entry.kind() == Some(git2::ObjectType::Tree))
            && !is_repository(&folder.join(path.as_str()))
    };
    match lost.iter().find(|path| !own(path)) {
        None => Ok(()),
        Some(path) => Err(ModelError::new(
            ErrorCode::MergeValidationFailed,
            format!(
                "the merge added the submodule '{path}', and its folder has work that an abort would delete; save the work, leave the folder empty, and abort again"
            ),
        )),
    }
}

/// The submodules that `from` has and `to` does not, and whose folders have more than what
/// a clone brings back.
fn lost_without(
    repo: &git2::Repository,
    from: &git2::Tree<'_>,
    to: &git2::Tree<'_>,
) -> ModelResult<Vec<String>> {
    let folder = workdir(repo)?;
    let stay = submodules_of(to)?;
    let lost = submodules_of(from)?.into_iter().filter(|(path, commit)| {
        let here = folder.join(path);
        !stay.contains_key(path) && has_entries(&here) && !is_as_cloned(&here, *commit)
    });
    Ok(lost.map(|(path, _)| path).collect())
}

fn tree_of(repo: &git2::Repository, commit: git2::Oid) -> ModelResult<git2::Tree<'_>> {
    let commit = repo.find_commit(commit).map_err(git_error)?;
    commit.tree().map_err(git_error)
}

fn is_repository(folder: &Path) -> bool {
    std::fs::symlink_metadata(folder.join(".git")).is_ok()
}

/// Whether the submodule at `here` has exactly the files of `commit`, and its repository is
/// elsewhere, so that nothing is lost with the folder. In doubt it is not.
fn is_as_cloned(here: &Path, commit: git2::Oid) -> bool {
    let of_submodule = || -> Result<bool, git2::Error> {
        let repo = git2::Repository::open(here)?;
        let mut all = git2::StatusOptions::new();
        all.include_untracked(true).include_ignored(true);
        let nested = repo.index()?.iter().any(|entry| entry.mode == SUBMODULE);
        Ok(!nested
            && repo.head()?.target() == Some(commit)
            && repo.statuses(Some(&mut all))?.is_empty())
    };
    here.join(".git").is_file() && of_submodule().unwrap_or(false)
}

/// With the commit that `tree` records for each.
fn submodules_of(tree: &git2::Tree<'_>) -> ModelResult<BTreeMap<String, git2::Oid>> {
    let mut index = git2::Index::new().map_err(git_error)?;
    index.read_tree(tree).map_err(git_error)?;
    let submodules = index.iter().filter(|entry| entry.mode == SUBMODULE);
    submodules
        .map(|entry| match String::from_utf8(entry.path) {
            Ok(path) => Ok((path, entry.id)),
            Err(_) => Err(ModelError::new(
                ErrorCode::MergeRecoveryRequired,
                "the name of a submodule is not valid UTF-8, which requires manual recovery",
            )),
        })
        .collect()
}

/// Whether one is the other, or lies in it, also on a disk that does not tell case apart.
fn overlap(one: &[u8], other: &[u8]) -> bool {
    let (short, long) = match one.len() < other.len() {
        true => (one, other),
        false => (other, one),
    };
    long[..short.len()].eq_ignore_ascii_case(short)
        && long.get(short.len()).is_none_or(|next| *next == b'/')
}

fn workdir(repo: &git2::Repository) -> ModelResult<&Path> {
    repo.workdir()
        .ok_or_else(|| ModelError::new(ErrorCode::GitCommandFailed, "the repository is bare"))
}

/// Also if it cannot be read: then it is not known to be empty.
fn has_entries(folder: &Path) -> bool {
    match std::fs::symlink_metadata(folder) {
        Ok(data) if data.is_dir() => {
            std::fs::read_dir(folder).map_or(true, |mut entries| entries.next().is_some())
        }
        _ => false,
    }
}
