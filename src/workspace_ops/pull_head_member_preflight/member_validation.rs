use std::path::Path;

use crate::artifact::{LockArtifact, ManifestArtifact, ManifestMember, ResolvedMemberArtifact};
use crate::git::{
    CallContext, GitBackend, GitPullUpdate, RemoteGit, check, listed, refuse_collisions,
};
use crate::model::{ErrorCode, ModelError, ModelResult};
use crate::operation::{EventEmitter, par_map_per_host, resolve_jobs, resolve_per_host};

use super::super::pull_head_plan::PullHeadPlan;
use super::member_preflight::{
    pull_fetch_remote_name, pull_head_member_preflight, pull_remote_host,
};

#[allow(clippy::too_many_arguments)]
pub(crate) fn pull_head_preflight<B>(
    backend: &B,
    call: &CallContext,
    root: &Path,
    manifest: &ManifestArtifact,
    lock: &LockArtifact,
    selected: &[String],
    policy: Option<&crate::OperationPolicy>,
    emitter: Option<&EventEmitter<'_>>,
) -> ModelResult<Vec<PullHeadPlan>>
where
    B: GitBackend + RemoteGit + GitPullUpdate + Sync,
{
    let global = resolve_jobs(policy.and_then(|policy| policy.concurrency));
    let per_host = resolve_per_host(policy.and_then(|policy| policy.max_connections_per_host));

    // Q1: probe every member's remote with non-mutating `ls_remote` and BARRIER before any
    // fetch. A batch rejected here — unreachable remote, missing branch, dirty, or
    // unmaterialized member — has advanced no remote-tracking refs. (Divergence needs the
    // fetched objects, so a diverged-member rejection in the fetch pass below may already
    // have fetched — that residual is acknowledged, not prevented.)
    par_map_per_host(
        selected.to_vec(),
        global,
        per_host,
        |member_id| {
            manifest
                .members
                .iter()
                .find(|member| member.id == *member_id)
                .and_then(|member| pull_remote_host(member, policy))
        },
        |member_id| pull_validate_member(backend, call, root, manifest, lock, member_id, policy),
    )
    .into_iter()
    .collect::<ModelResult<Vec<()>>>()?;

    let results = par_map_per_host(
        selected.to_vec(),
        global,
        per_host,
        |member_id| {
            manifest
                .members
                .iter()
                .find(|member| member.id == *member_id)
                .and_then(|member| pull_remote_host(member, policy))
        },
        |member_id| {
            check(call)?;
            pull_head_member_preflight(
                backend, call, root, manifest, lock, member_id, policy, emitter,
            )
        },
    );
    let cancelled = results
        .iter()
        .filter_map(|result| result.as_ref().err())
        .find(|error| error.code == ErrorCode::Cancelled);
    match cancelled {
        Some(error) => {
            let fetched: Vec<_> = results
                .iter()
                .flatten()
                .map(|plan| plan.state.path.clone())
                .collect();
            Err(listed(error.clone(), FETCHED_ONLY, &fetched))
        }
        None => results.into_iter().collect(),
    }
}

/// How a cancelled pull introduces the members it has fetched.
pub(super) const FETCHED_ONLY: &str = "No repository was updated. Already fetched";

/// Validate a member for pull WITHOUT fetching (Q1): confirm it is materialized, passes the
/// dirty guard, and — via non-mutating `ls_remote` — that its remote is reachable and
/// advertises the target branch. Local-only / no-fetch-remote members are valid no-ops.
pub(crate) fn pull_validate_member<B>(
    backend: &B,
    call: &CallContext,
    root: &Path,
    manifest: &ManifestArtifact,
    lock: &LockArtifact,
    member_id: String,
    policy: Option<&crate::OperationPolicy>,
) -> ModelResult<()>
where
    B: GitBackend + RemoteGit,
{
    let member = manifest
        .members
        .iter()
        .find(|member| member.id == member_id)
        .ok_or_else(|| ModelError::new(ErrorCode::MemberNotFound, "member not found"))?;
    let state = lock.members.get(&member_id).ok_or_else(|| {
        ModelError::new(
            ErrorCode::LockNotFound,
            format!("lock record missing for member '{member_id}'"),
        )
    })?;
    if member
        .desired
        .as_ref()
        .and_then(|desired| desired.local_only)
        == Some(true)
    {
        return Ok(());
    }
    let member_root = root.join(&state.path);
    if !backend.is_repository(&member_root)? {
        return Err(ModelError::new(
            ErrorCode::MemberNotFound,
            format!("member '{member_id}' is not materialized"),
        ));
    }
    let sync = policy
        .and_then(|policy| policy.sync)
        .unwrap_or(crate::SyncBehavior::FfOnly);
    let status = backend.status(&member_root)?;
    pull_dirty_guard(sync, &status, policy, &member_id)?;
    let Some(remote) = pull_fetch_remote_name(member, policy) else {
        return Ok(());
    };
    let branch = pull_branch(member, state);
    let branch_ref = format!("refs/heads/{branch}");
    if !backend
        .ls_remote(call, &member_root, &remote)?
        .iter()
        .any(|advertised| advertised.name == branch_ref)
    {
        return Err(ModelError::new(
            ErrorCode::MissingRemote,
            format!(
                "remote '{remote}' does not advertise branch '{branch}' for member '{member_id}'"
            ),
        ));
    }
    Ok(())
}

/// Resolve the branch a member is pinned to: the locked branch, else the desired branch,
/// else `main`.
pub(crate) fn pull_branch(member: &ManifestMember, state: &ResolvedMemberArtifact) -> String {
    state
        .branch
        .clone()
        .or_else(|| {
            member
                .desired
                .as_ref()
                .and_then(|desired| desired.branch.clone())
        })
        .unwrap_or_else(|| "main".to_owned())
}

/// The sync-mode-aware dirty guard: fetch-only tolerates a dirty member (it never touches
/// the worktree), reset is gated on the destructive policy for any dirt, untracked files
/// included, and the integrating modes refuse uncommitted changes to tracked files
/// (matching porcelain git's "local changes would be overwritten") with or without
/// `--force`. Untracked files are judged against the update by `refuse_update_collisions`.
pub(crate) fn pull_dirty_guard(
    sync: crate::SyncBehavior,
    status: &crate::git::GitStatus,
    policy: Option<&crate::OperationPolicy>,
    member_id: &str,
) -> ModelResult<()> {
    match sync {
        crate::SyncBehavior::FetchOnly => Ok(()),
        crate::SyncBehavior::Reset if !status.is_dirty || pull_force(policy) => Ok(()),
        crate::SyncBehavior::Reset => Err(ModelError::new(
            ErrorCode::DirtyMember,
            format!("member '{member_id}' has uncommitted changes; reset would discard them"),
        )),
        _ if !status.has_tracked_changes() => Ok(()),
        _ => Err(ModelError::new(
            ErrorCode::DirtyMember,
            format!("member '{member_id}' has uncommitted changes"),
        )),
    }
}

fn pull_force(policy: Option<&crate::OperationPolicy>) -> bool {
    policy.and_then(|policy| policy.destructive) == Some(crate::DestructiveBehavior::Allow)
}

/// The entries, untracked or ignored, that checking out `checkout` (a commit, or for a
/// true merge the tree it checks out) and, for `--sync rebase`, replaying the local
/// commits `replay` = (onto, local) would overwrite (B2): refused, naming them, so the
/// user moves or deletes them and runs pull again. Pull deletes and overwrites none of
/// them, with or without `--force`, and refuses the same way for anything else it cannot
/// continue past. Run at plan time and at the barrier, before any participant is
/// mutated, and once more just before a rebase (a race check). Callers attach the member
/// or root context to the error.
pub(crate) fn refuse_update_collisions<B>(
    backend: &B,
    path: &Path,
    checkout: Option<&str>,
    replay: Option<(&str, &str)>,
) -> ModelResult<()>
where
    B: GitBackend + GitPullUpdate,
{
    if let Some(target) = checkout {
        refuse_collisions(
            &backend.update_collisions(path, target)?,
            "would be overwritten by pull",
        )?;
    }
    if let Some((onto, local)) = replay {
        refuse_collisions(
            &backend.replay_collisions(path, onto, local)?,
            "are in the way of local commits that --sync rebase replays",
        )?;
    }
    Ok(())
}
