use super::*;

pub(crate) fn open_repo(path: &Path) -> ModelResult<git2::Repository> {
    git2::Repository::open(path).map_err(|error| crate::git::git_error_at(path, error))
}

pub(crate) fn branch_ref_name(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

/// Creation-time filter neutralization (M5-8 A1 Decision Packet, Decision 1
/// Option B): pin `core.autocrlf=false` + `core.eol=lf` in the repo-local
/// config of a repository gwz just created, before any content has been
/// materialized. `repo.config()` writes into the highest-priority present
/// level, which on a fresh repository is `LOCAL(5)` — above every AMBIENT
/// level (`PROGRAMDATA(1) < SYSTEM(2) < XDG(3) < GLOBAL(4)`). So all
/// subsequent forward checkouts in a gwz-born repo are blob-exact regardless
/// of host filter config, and libgit2 `stash_save`'s internal filtered reset
/// becomes a filter no-op — closing both tripwired real-Windows exposures
/// for gwz-born repos (`GwzWindowsMatrix-Classification.md` standing residual
/// tripwire). Attribute-driven smudge (`eol=crlf`, `ident`, foreign
/// `filter=`) is deliberately untouched: it stays the frozen fail-closed
/// residual on every OS.
///
/// Precision, not "outranks everything": `WORKTREE(6)` and `APP(7)` DO outrank
/// `LOCAL`, so a repository that later enables `extensions.worktreeConfig`
/// could override this pin. That direction is fail-closed — re-smudging costs
/// availability (`Ambiguous`), never evidence correctness — and requires
/// deliberate user action after birth.
///
/// CREATION-TIME ONLY. The windows-matrix run-9 regression proved these keys
/// are safe to pin only at repo creation, before any filtered
/// materialization: flipping them mid-life turns already-smudged worktree
/// files into permanent manufactured dirt against their blobs. Never call
/// this on a repository that may already have materialized content.
pub(super) fn pin_creation_time_filter_neutralization(repo: &git2::Repository) -> ModelResult<()> {
    let mut config = repo.config().map_err(git_error)?;
    config.set_bool("core.autocrlf", false).map_err(git_error)?;
    config.set_str("core.eol", "lf").map_err(git_error)?;
    Ok(())
}

pub(crate) fn resolve_commit_oid(
    repo: &git2::Repository,
    ref_spec: &str,
) -> ModelResult<git2::Oid> {
    repo.revparse_single(ref_spec)
        .and_then(|object| object.peel_to_commit())
        .map(|commit| commit.id())
        .map_err(git_error)
}

pub(crate) fn ensure_no_integration_in_progress(repo: &git2::Repository) -> ModelResult<()> {
    let state = repo.state();
    if state != git2::RepositoryState::Clean {
        return Err(ModelError::new(
            ErrorCode::GitCommandFailed,
            format!("repository has an integration operation in progress: {state:?}"),
        ));
    }
    Ok(())
}

pub(super) fn parse_existing_commit(
    repo: &git2::Repository,
    value: &str,
) -> ModelResult<git2::Oid> {
    let width = match repo.object_format() {
        git2::ObjectFormat::Sha1 => 40,
        git2::ObjectFormat::Sha256 => 64,
    };
    if value.len() != width
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ModelError::new(
            ErrorCode::GitCommandFailed,
            "commit id is not a complete lowercase id in the repository object format",
        ));
    }
    let oid = git2::Oid::from_str_ext(value, repo.object_format()).map_err(git_error)?;
    repo.find_commit(oid).map_err(git_error)?;
    Ok(oid)
}

pub(crate) fn verify_merge_result(
    backend: &impl GitBackend,
    path: &Path,
    branch: &str,
    expected_commit: &str,
) -> ModelResult<()> {
    verify_merge_result_with(
        backend,
        path,
        branch,
        expected_commit,
        super::pull_update::WorktreeRule::RequireClean,
    )
}

/// `verify_merge_result` under an explicit worktree rule: pull's update keeps
/// untracked files, so only tracked changes count as drift there.
pub(super) fn verify_merge_result_with(
    backend: &impl GitBackend,
    path: &Path,
    branch: &str,
    expected_commit: &str,
    rule: super::pull_update::WorktreeRule,
) -> ModelResult<()> {
    let observed = backend.head(path)?;
    let status = backend.status(path)?;
    let dirty = match rule {
        super::pull_update::WorktreeRule::RequireClean => {
            status_dirty_outside_checked_artifact_private(&status)
        }
        super::pull_update::WorktreeRule::AllowUntracked => status.has_tracked_changes(),
    };
    if observed.branch.as_deref() != Some(branch)
        || observed.commit.as_deref() != Some(expected_commit)
        || dirty
        || open_repo(path)?.state() != git2::RepositoryState::Clean
    {
        return Err(ModelError::new(
            ErrorCode::GitCommandFailed,
            "post-merge branch, HEAD, worktree, or native state did not match",
        ));
    }
    Ok(())
}

/// Checked-mutation cleanliness: dirty state outside the checked-artifact
/// private areas. The legacy private area (`.gwz/checked-artifacts`) is
/// permanent product infrastructure — on Windows it retains a durability
/// anchor for the life of the repository — and the catalog's
/// (`.gwz/catalog-final`) is exact-managed product state; the two grounds are
/// stated at `checked_artifact_private_status_path` below. Checked
/// rollback/recovery preflights and post-verifications must not classify
/// their untracked residue as user work. Any staged, unstaged, or unresolved
/// entry (anywhere, including the private areas) and any untracked entry
/// outside the private areas remain dirt.
pub(crate) fn status_dirty_outside_checked_artifact_private(status: &GitStatus) -> bool {
    // `files` omits paths git2 cannot report as UTF-8; private-area names are
    // ASCII by construction, so every private untracked entry is counted and
    // any uncounted (non-UTF-8) untracked entry stays classified as dirt.
    let private_untracked = status
        .files
        .iter()
        .filter(|file| {
            file.worktree_status == "?" && checked_artifact_private_status_path(&file.path)
        })
        .count();
    status.staged > 0
        || status.unstaged > 0
        || status.unresolved > 0
        || status.untracked > private_untracked
}

/// Two exempt private areas, each under its own ground (R2-F R1.1,
/// 2026-09-01). The legacy writer's is exempt for the reason stated above — a
/// Windows durability anchor held for the life of the repository. The catalog's
/// (`CATALOG_PRIVATE_PATH`) is exempt on different footing, stated at its
/// declaration: exact-managed catalog state the user never authored, which can
/// never hold an anchor. Neither ground transfers to the other ([RC-P3-3]).
fn checked_artifact_private_status_path(path: &str) -> bool {
    [
        super::preservation_image::CHECKED_ARTIFACT_PRIVATE_PATH,
        super::preservation_image::CATALOG_PRIVATE_PATH,
    ]
    .into_iter()
    .any(|private| {
        path.strip_prefix(private)
            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('/'))
    })
}

/// Create `branch` at `oid` when missing. If it exists, require it already points
/// at `oid`; refusing to move an existing branch preserves the checkout_branch
/// orphan-safety behavior used by materialize branch restore.
pub(crate) fn ensure_branch_at_commit(
    repo: &git2::Repository,
    branch: &str,
    oid: git2::Oid,
) -> ModelResult<bool> {
    let ref_name = branch_ref_name(branch);
    match repo.find_reference(&ref_name) {
        Ok(existing) => {
            let existing_oid = existing.peel_to_commit().map_err(git_error)?.id();
            if existing_oid != oid {
                return Err(ModelError::new(
                    ErrorCode::DivergedMember,
                    format!(
                        "branch '{branch}' is at {existing_oid}, not the target {oid}; refusing to move it"
                    ),
                ));
            }
            Ok(false)
        }
        Err(err) if err.code() == git2::ErrorCode::NotFound => {
            let target = repo.find_commit(oid).map_err(git_error)?;
            repo.branch(branch, &target, false).map_err(git_error)?;
            Ok(true)
        }
        Err(err) => Err(git_error(err)),
    }
}

pub(crate) fn git_branch_record(
    branch: &git2::Branch<'_>,
    current: Option<&str>,
) -> ModelResult<GitBranch> {
    let name = branch
        .name()
        .map_err(git_error)?
        .ok_or_else(|| ModelError::new(ErrorCode::GitCommandFailed, "branch name is not UTF-8"))?
        .to_owned();
    let commit = branch
        .get()
        .peel_to_commit()
        .map_err(git_error)?
        .id()
        .to_string();
    Ok(GitBranch {
        is_current: current == Some(name.as_str()),
        name,
        commit,
    })
}

pub(crate) fn git_file_status(entry: &git2::StatusEntry<'_>) -> Option<GitFileStatus> {
    let status = entry.status();
    // git2 reports a rename entry under the OLD path; model it the way `git status` does —
    // current path = the new path, `original_path` = where it came from.
    let (path, original_path) = match rename_delta(entry, status) {
        Some((old, new)) => (new, Some(old)),
        None => (entry.path().ok()?.to_owned(), None),
    };
    Some(GitFileStatus {
        path,
        index_status: index_status_char(status).to_owned(),
        worktree_status: worktree_status_char(status).to_owned(),
        original_path,
    })
}

/// `(old_path, new_path)` when `entry` is a rename (staged or unstaged), else `None`.
pub(crate) fn rename_delta(
    entry: &git2::StatusEntry<'_>,
    status: git2::Status,
) -> Option<(String, String)> {
    if !status.intersects(git2::Status::INDEX_RENAMED | git2::Status::WT_RENAMED) {
        return None;
    }
    let delta = entry.head_to_index().or_else(|| entry.index_to_workdir())?;
    let old = delta.old_file().path()?.to_str()?.to_owned();
    let new = delta.new_file().path()?.to_str()?.to_owned();
    Some((old, new))
}
