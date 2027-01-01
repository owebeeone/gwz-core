//! Reads of one repository. `gwz-git` does them; here they get the types of this crate,
//! and their errors lose what may not be shown.

use std::path::Path;

use gwz_git::{ErrorKind, ObjectId, Repository, StatusOptions};

use super::*;

pub(super) fn is_repository(_backend: &Git2Backend, path: &Path) -> ModelResult<bool> {
    Repository::is_repository(path).map_err(|error| failed(&error, path))
}

pub(super) fn repository_paths(
    _backend: &Git2Backend,
    path: &Path,
) -> ModelResult<GitRepositoryPaths> {
    let repository = open(path)?;
    Ok(GitRepositoryPaths {
        worktree: repository.work_dir().map(Path::to_path_buf),
        git_dir: repository.git_dir().to_path_buf(),
        common_dir: repository.common_dir().to_path_buf(),
    })
}

pub(super) fn repository_index(
    _backend: &Git2Backend,
    path: &Path,
) -> ModelResult<GitIndexSnapshot> {
    let index = read(path, Repository::index_snapshot)?;
    let entries = index.entries.into_iter().map(|entry| GitIndexEntry {
        object_id: entry.id.as_bytes().to_vec(),
        path: entry.path,
        mode: entry.mode,
        flags: entry.flags,
        flags_extended: entry.flags_extended,
        ctime: entry.ctime,
        mtime: entry.mtime,
        stat: entry.stat,
    });
    Ok(GitIndexSnapshot {
        path: index.path,
        entries: entries.collect(),
    })
}

pub(super) fn head(_backend: &Git2Backend, path: &Path) -> ModelResult<GitHeadState> {
    let head = read(path, Repository::head)?;
    Ok(GitHeadState {
        branch: head.branch,
        commit: head.commit.map(|commit| commit.to_string()),
        is_detached: head.is_detached,
    })
}

pub(super) fn tag_list(_backend: &Git2Backend, path: &Path) -> ModelResult<Vec<String>> {
    read(path, Repository::tag_names)
}

pub(super) fn remotes(_backend: &Git2Backend, path: &Path) -> ModelResult<Vec<GitRemote>> {
    let remotes = read(path, Repository::remotes)?;
    let remotes = remotes.into_iter().map(|remote| GitRemote {
        name: remote.name,
        url: Some(remote.url),
        push_url: remote.push_url,
    });
    Ok(remotes.collect())
}

pub(super) fn status(backend: &Git2Backend, path: &Path) -> ModelResult<GitStatus> {
    status_with_options(backend, path, GitStatusOptions::default())
}

pub(super) fn status_with_options(
    _backend: &Git2Backend,
    path: &Path,
    options: GitStatusOptions,
) -> ModelResult<GitStatus> {
    let options = StatusOptions::new().with_ignored(options.include_ignored);
    let status = read(path, |repository| repository.status(&options))?;
    let files = status.files.into_iter().map(|file| GitFileStatus {
        path: file.path,
        index_status: column(file.index_status),
        worktree_status: column(file.worktree_status),
        original_path: file.original_path,
    });
    Ok(GitStatus {
        is_dirty: status.is_dirty,
        staged: status.staged,
        unstaged: status.unstaged,
        untracked: status.untracked,
        ignored: status.ignored,
        unresolved: status.unresolved,
        files: files.collect(),
    })
}

pub(super) fn commit_exists(_backend: &Git2Backend, path: &Path, oid: &str) -> ModelResult<bool> {
    let repository = open(path)?;
    match id(&repository, oid) {
        Ok(id) => done(path, repository.commit_exists(id)),
        Err(_) => Ok(false),
    }
}

pub(super) fn read_file_at_commit(
    _backend: &Git2Backend,
    path: &Path,
    commit: &str,
    relative_path: &str,
) -> ModelResult<Option<Vec<u8>>> {
    let repository = open(path)?;
    let commit = id(&repository, commit)?;
    done(path, repository.blob_at(commit, relative_path))
}

pub(super) fn is_ancestor(
    _backend: &Git2Backend,
    path: &Path,
    ancestor: &str,
    descendant: &str,
) -> ModelResult<bool> {
    let (repository, ancestor, descendant) = with_two(path, ancestor, descendant)?;
    done(path, repository.is_ancestor(ancestor, descendant))
}

pub(super) fn ahead_behind(
    _backend: &Git2Backend,
    path: &Path,
    local: &str,
    upstream: &str,
) -> ModelResult<GitAheadBehind> {
    let (repository, local, upstream) = with_two(path, local, upstream)?;
    let counted = done(path, repository.ahead_behind(local, upstream))?;
    Ok(GitAheadBehind {
        ahead: counted.ahead,
        behind: counted.behind,
    })
}

pub(super) fn merge_base(
    _backend: &Git2Backend,
    path: &Path,
    left: &str,
    right: &str,
) -> ModelResult<Option<String>> {
    let (repository, left, right) = with_two(path, left, right)?;
    let base = done(path, repository.merge_base(left, right))?;
    Ok(base.map(|base| base.to_string()))
}

pub(super) fn changed_paths_between(
    _backend: &Git2Backend,
    path: &Path,
    old_commit: &str,
    new_commit: &str,
) -> ModelResult<Vec<String>> {
    let (repository, old, new) = with_two(path, old_commit, new_commit)?;
    done(path, repository.changed_paths(old, new))
}

fn open(path: &Path) -> ModelResult<Repository> {
    done(path, Repository::open_exact(path))
}

fn read<T>(
    path: &Path,
    read: impl FnOnce(&Repository) -> Result<T, gwz_git::Error>,
) -> ModelResult<T> {
    done(path, read(&open(path)?))
}

fn with_two(path: &Path, one: &str, other: &str) -> ModelResult<(Repository, ObjectId, ObjectId)> {
    let repository = open(path)?;
    let (one, other) = (id(&repository, one)?, id(&repository, other)?);
    Ok((repository, one, other))
}

fn id(repository: &Repository, text: &str) -> ModelResult<ObjectId> {
    let id = ObjectId::parse_hex(repository.object_format(), text);
    done(repository.git_dir(), id)
}

fn done<T>(path: &Path, result: Result<T, gwz_git::Error>) -> ModelResult<T> {
    result.map_err(|error| failed(&error, path))
}

/// The error of `gwz-git` about the repository at `path`, without what may not be shown.
pub(super) fn failed(error: &gwz_git::Error, path: &Path) -> ModelError {
    let code = match error.kind() {
        ErrorKind::InvalidPath => ErrorCode::InvalidRequest,
        _ => ErrorCode::GitCommandFailed,
    };
    let message = gwz_repo_inspect::safe_message(error.message(), Some(path));
    ModelError::new(code, message)
}

fn column(status: char) -> String {
    status.to_string()
}
