//! The part of `gwz pull` that moves repositories, after every participant has passed the
//! barrier. From the first one that moves, nothing ends the pull early: a member that
//! fails is its own failed row, the others are still attempted, and the lock and the
//! boundary are written from what is really on disk.
use std::path::Path;

use crate::artifact::{self, LockArtifact, ManifestArtifact, ManifestMember};
use crate::git::{CallContext, GitBackend, GitPullUpdate, check};
use crate::model::{ErrorCode, ModelError, ModelResult};
use crate::operation::OpenMergeCommand;

use super::super::pull_head_merge_preflight::{RootPullPlan, apply_root_pull};
use super::super::pull_head_plan::{
    PullHeadPlan, apply_pull_action, pull_failed_response, pull_result_response,
};
use super::super::*;
use super::root_lock::pull_member_state;

/// Apply the validated root and member plans. Appends to `rows` one row per member, puts
/// a failed `@root` row first when the root moved but could not be finished or recorded,
/// and returns them with whether the root moved. An error means that the root did not
/// reach its new commit and that no member was attempted.
#[allow(clippy::too_many_arguments)]
pub(super) fn integrate_pull<B: GitBackend + GitPullUpdate>(
    backend: &B,
    call: &CallContext,
    root: &Path,
    manifest: &ManifestArtifact,
    mut lock: LockArtifact,
    root_plan: Option<&RootPullPlan>,
    plans: &[PullHeadPlan],
    guard: Option<&WorkspaceMutationGuard>,
    mut rows: Vec<crate::MemberResponse>,
) -> ModelResult<(Vec<crate::MemberResponse>, bool)> {
    let members = plans
        .iter()
        .map(|plan| {
            manifest
                .members
                .iter()
                .find(|member| member.id == plan.member_id)
                .ok_or_else(|| ModelError::new(ErrorCode::MemberNotFound, "member not found"))
        })
        .collect::<ModelResult<Vec<_>>>()?;

    let mut root_changed = false;
    let mut root_failure = None;
    if let Some(plan) = root_plan {
        match apply_root_pull(backend, root, plan) {
            Ok((changed, rewritten)) => {
                root_changed = changed;
                lock = rewritten.unwrap_or(lock);
            }
            Err(error) if plan.landed(backend, root) => {
                root_changed = true;
                root_failure = Some(error);
            }
            Err(error) => return Err(error),
        }
    }
    // Only now repair a marker git left stale: staged before the root update, the
    // repaired marker would be a tracked change that update refuses.
    if let Err(error) = assert_conf_unmodified_for(backend, root, OpenMergeCommand::Pull, guard) {
        if !root_changed {
            return Err(error);
        }
        root_failure.get_or_insert(error);
    }

    for (member, plan) in members.into_iter().zip(plans) {
        rows.push(integrate_member(
            backend, call, root, member, plan, &mut lock,
        ));
    }
    // CAPABILITY-FREE EXCEPTION, §10 rows `:278`/`:279`: `gwz pull` is under the mutation guard, so all three lock writers and both boundary writers here stay raw permanently (2026-09-02, GwzM5-8R2E-CapabilityFreeAmendment.md §3).
    if let Err(error) = artifact::write_lock(root, &lock)
        .and_then(|()| sync_workspace_boundary(backend, root, manifest, &lock))
    {
        root_failure.get_or_insert(error);
    }
    if let Some(error) = root_failure {
        let target = crate::TargetKind::Root;
        rows.insert(0, pull_failed_response("@root", ".", target, None, error));
    }
    Ok((rows, root_changed))
}

/// Integrate one member and record in `lock` the state it is then in, whether or not the
/// update succeeded, or was not started after a cancel. A member whose state cannot be read keeps the entry it has.
fn integrate_member<B: GitBackend + GitPullUpdate>(
    backend: &B,
    call: &CallContext,
    root: &Path,
    member: &ManifestMember,
    plan: &PullHeadPlan,
    lock: &mut LockArtifact,
) -> crate::MemberResponse {
    let member_root = root.join(&plan.state.path);
    let applied = check(call).and_then(|()| apply_pull_action(backend, &member_root, plan));
    let observed = (|| {
        if !backend.is_repository(&member_root)? {
            return Ok(plan.state.clone());
        }
        let head = backend.head(&member_root)?;
        let status = backend.status(&member_root)?;
        let recorded = lock.members.get(&plan.member_id);
        Ok(pull_member_state(member, &head, &status, recorded))
    })();
    if let Ok(state) = &observed {
        lock.members.insert(plan.member_id.clone(), state.clone());
    }
    let (state, error) = match (applied, observed) {
        (Ok(conflicts), Ok(state)) => {
            return pull_result_response(member, &state, &plan.action, &conflicts);
        }
        (Err(error), observed) => (observed.ok(), error),
        (Ok(_), Err(error)) => (None, error),
    };
    pull_failed_response(
        &plan.member_id,
        &plan.state.path,
        crate::TargetKind::Member,
        state.map(|state| protocol_state(member, &state)),
        error,
    )
}
