//! What is checked out in a submodule is the submodule's own affair. An update of the
//! repository around it moves the commit that it records, and leaves the submodule's files
//! where they are, as `git merge` does; `git submodule update` moves them. So they are
//! neither work in the way of a merge nor a sign that one went wrong.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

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

/// What an abort may write, and what it leaves alone in submodules.
///
/// libgit2 clears the folder of a submodule whose commit is in conflict when it is told to
/// check out everything by force, with all that is in it. So the abort names its paths.
pub(super) struct AbortPaths {
    paths: Vec<Vec<u8>>,
    /// Of submodules that the merge added. Where one is empty, libgit2 does not put a file.
    added: Vec<PathBuf>,
}

impl AbortPaths {
    /// The paths that differ between `before` and `merge_head`, which are all that the merge
    /// wrote, without the folders of the submodules that `before` has.
    pub(super) fn of(
        repo: &git2::Repository,
        before: &git2::Tree<'_>,
        merge_head: &git2::Tree<'_>,
    ) -> ModelResult<Self> {
        let folder = workdir(repo)?;
        let had = submodules_of(before)?;
        let added = submodules_of(merge_head)?.into_keys();
        let added = added.filter(|path| !had.contains_key(path));
        let added = added.map(|path| folder.join(path)).collect();
        let kept: Vec<String> = had
            .into_keys()
            .filter(|path| has_entries(&folder.join(path)))
            .collect();
        let diff = repo
            .diff_tree_to_tree(Some(merge_head), Some(before), None)
            .map_err(git_error)?;
        let mut paths = BTreeSet::new();
        for delta in diff.deltas() {
            for side in [delta.old_file(), delta.new_file()] {
                paths.extend(side.path_bytes().map(<[u8]>::to_vec));
            }
        }
        paths.retain(|path| !kept.iter().any(|kept| overlap(path, kept.as_bytes())));
        Ok(Self {
            paths: paths.into_iter().collect(),
            added,
        })
    }

    /// Before the checkout.
    pub(super) fn remove_empty_folders(&self) {
        for folder in &self.added {
            // Fails if anything is in it, and then the checkout sees to it.
            let _ = std::fs::remove_dir(folder);
        }
    }

    /// Limits `checkout` to these paths. Without any there is nothing to check out, which
    /// libgit2 would take for everything.
    pub(super) fn limit(&self, checkout: &mut git2::build::CheckoutBuilder<'_>) -> bool {
        checkout.disable_pathspec_match(true);
        for path in &self.paths {
            checkout.path(path.as_slice());
        }
        !self.paths.is_empty()
    }
}

/// Whether the merge in progress at `path` can be aborted without a loss in a submodule. For
/// the time before the first member is rolled back; the abort of each looks again.
pub(crate) fn abort_loses_nothing(path: &Path, before: &str, merge_head: &str) -> ModelResult<()> {
    let id = |text| git2::Oid::from_str(text).map_err(git_error);
    // What is no repository here, as in a test without one, cannot be aborted either.
    let Ok(repo) = git2::Repository::open(path) else {
        return Ok(());
    };
    refuse_work_in_added_submodules(&repo, id(before)?, id(merge_head)?)
}

/// An abort removes the submodules that the merge added. Fails if one has anything that
/// would be lost with its folder.
pub(super) fn refuse_work_in_added_submodules(
    repo: &git2::Repository,
    before: git2::Oid,
    merge_head: git2::Oid,
) -> ModelResult<()> {
    let tree = |id| repo.find_commit(id).and_then(|commit| commit.tree());
    let had = submodules_of(&tree(before).map_err(git_error)?)?;
    let folder = workdir(repo)?;
    for (path, commit) in submodules_of(&tree(merge_head).map_err(git_error)?)? {
        let here = folder.join(&path);
        if had.contains_key(&path) || !has_entries(&here) || is_as_cloned(&here, commit) {
            continue;
        }
        return Err(ModelError::new(
            ErrorCode::MergeValidationFailed,
            format!(
                "the merge added the submodule '{path}', and its folder has work that an abort would delete; save the work, leave the folder empty, and abort again"
            ),
        ));
    }
    Ok(())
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
