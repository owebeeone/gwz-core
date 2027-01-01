//! What is checked out in a submodule is the submodule's own affair. An update of the
//! repository around it moves the commit that it records, and leaves the submodule's files
//! where they are, as `git merge` does; `git submodule update` moves them. So they are
//! neither work in the way of a merge nor a sign that one went wrong.

use std::collections::BTreeSet;
use std::path::Path;

use super::{GitBackend, GitFileStatus, GitStatus};
use crate::model::ModelResult;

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
