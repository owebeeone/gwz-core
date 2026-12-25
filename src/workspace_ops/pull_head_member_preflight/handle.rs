use std::path::Path;

use crate::artifact::{self};
use crate::git::{
    CallContext, GitBackend, GitPullUpdate, MergeAuthorityBackend, RemoteGit, check, hear, listed,
};
use crate::model::{ErrorCode, ModelError, ModelResult};
use crate::operation::{EventEmitter, EventSink, NullSink, OpenMergeCommand, OperationRequest};

use super::super::pull_head_barrier::validate_pull_barrier;
use super::super::pull_head_merge_preflight::plan_root_pull;
use super::super::pull_head_plan::{PullHeadPlan, pull_aggregate_status, pull_response_aggregate};
use super::super::*;
use super::integrate::integrate_pull;
use super::member_preflight::pull_fetch_remote_name;
use super::member_validation::{FETCHED_ONLY, pull_head_preflight};
use super::root_lock::pull_root_remote_name;

/// The row of a member the root update registers that is not materialized here.
fn unmaterialized_response(
    member: &crate::artifact::ManifestMember,
    state: Option<&crate::artifact::ResolvedMemberArtifact>,
) -> crate::MemberResponse {
    crate::MemberResponse {
        member_id: member.id.clone(),
        member_path: member.path.clone(),
        source_kind: crate::SourceKind::Git,
        status: crate::MemberStatus::Noop,
        error: None,
        planned: Some(crate::PlannedChange {
            action: crate::PlannedAction::Noop,
            from_ref: None,
            to_ref: state.and_then(|state| state.commit.clone()),
            message: Some(
                "registered by the root update and not materialized here; run gwz \
                 materialize to create it"
                    .to_owned(),
            ),
        }),
        state: state.map(|state| super::super::protocol_state(member, state)),
        git_status: None,
        target_kind: Some(crate::TargetKind::Member),
        lock_match: None,
        lock_difference_reasons: None,
        url_resolution: None,
    }
}

pub fn handle_pull_head<B>(
    backend: &B,
    call: &CallContext,
    start: &Path,
    request: crate::PullHeadRequest,
    operation_id: impl Into<String>,
) -> ModelResult<crate::PullHeadResponse>
where
    B: GitBackend + RemoteGit + MergeAuthorityBackend + GitPullUpdate + Sync,
{
    handle_pull_head_with_events(backend, call, start, request, operation_id, &NullSink)
}

pub fn handle_pull_head_with_events<B>(
    backend: &B,
    call: &CallContext,
    start: &Path,
    request: crate::PullHeadRequest,
    operation_id: impl Into<String>,
    events: &dyn EventSink,
) -> ModelResult<crate::PullHeadResponse>
where
    B: GitBackend + RemoteGit + MergeAuthorityBackend + GitPullUpdate + Sync,
{
    let start = invocation_start(start, &request.meta)?;
    let scoped_backend = backend.with_transport(&start, request.meta.transport.as_ref())?;
    let backend = scoped_backend.as_ref().unwrap_or(backend);
    let services = crate::operation_context::OperationServices::for_merge(backend);
    handle_pull_head_with_events_in(
        &services,
        backend,
        call,
        &start,
        request,
        operation_id,
        events,
    )
}

pub(crate) fn handle_pull_head_with_events_in<B>(
    services: &crate::operation_context::OperationServices,
    backend: &B,
    call: &CallContext,
    start: &Path,
    request: crate::PullHeadRequest,
    operation_id: impl Into<String>,
    events: &dyn EventSink,
) -> ModelResult<crate::PullHeadResponse>
where
    B: GitBackend + RemoteGit + GitPullUpdate + Sync,
{
    let _heard = hear(call);
    let context = OperationRequest::PullHead(request.clone()).context(operation_id.into())?;
    let error_context = context.clone();
    let result: ModelResult<crate::PullHeadResponse> = (|| {
        let dry_run = request.meta.dry_run.unwrap_or(false);
        let (_guard, root) = guarded_workspace_root_for_request_in(
            services,
            start,
            &request.meta,
            OpenMergeCommand::Pull,
            dry_run,
        )?;
        // B5: refuse a hand edit now, but repair a stale marker only once every
        // participant has passed its checks and the root has been updated (below).
        assert_conf_unmodified_for(backend, &root, OpenMergeCommand::Pull, None)?;
        let manifest_for_selection = artifact::read_manifest(&root)?;
        assert_workspace_id(&manifest_for_selection, request.meta.workspace.as_ref())?;
        let lock_for_selection = artifact::read_lock(&root)?;
        let selected_for_root = resolve_action_targets(
            &manifest_for_selection,
            request.meta.selection.as_ref(),
            crate::ActionKind::PullHead,
        )?;
        let pull_root_selected = selected_for_root
            .iter()
            .any(|target| matches!(target, SelectedTarget::Root));
        let mut identity_targets = Vec::new();
        for target in &selected_for_root {
            let (path, remote) = match target {
                SelectedTarget::Root => (
                    root.clone(),
                    pull_root_remote_name(backend, &root, request.meta.policy.as_ref())?,
                ),
                SelectedTarget::Member(member) => (
                    root.join(&member.path),
                    pull_fetch_remote_name(member, request.meta.policy.as_ref()),
                ),
            };
            if let Some(remote) = remote {
                identity_targets.push((path, remote));
            }
        }
        backend.validate_transport_remotes(
            &identity_targets
                .iter()
                .map(|(_, remote)| remote.clone())
                .collect::<Vec<_>>(),
        )?;
        for (path, remote) in identity_targets {
            if backend.is_repository(&path)? {
                backend.validate_remote_identity(&path, &remote, false)?;
            }
        }
        // B5: the root is planned without mutation (fetching aside) in every sync mode,
        // and the members are planned against the manifest and lock it will have.
        let root_plan = pull_root_selected
            .then(|| {
                plan_root_pull(
                    backend,
                    call,
                    &root,
                    request.meta.policy.as_ref(),
                    manifest_for_selection.clone(),
                    lock_for_selection.clone(),
                )
            })
            .transpose()?;
        let manifest = root_plan
            .as_ref()
            .map(|plan| plan.manifest.clone())
            .unwrap_or_else(|| manifest_for_selection.clone());
        assert_workspace_id(&manifest, request.meta.workspace.as_ref())?;
        let lock = root_plan
            .as_ref()
            .map(|plan| plan.lock.clone())
            .unwrap_or_else(|| lock_for_selection.clone());
        let selected_targets = resolve_action_targets(
            &manifest,
            request.meta.selection.as_ref(),
            crate::ActionKind::PullHead,
        )?;
        let mut selected = Vec::new();
        let mut unmaterialized = Vec::new();
        for target in selected_targets {
            if let SelectedTarget::Member(member) = target {
                // A member the root update adds that is not materialized here has nothing
                // to integrate yet; `gwz materialize` creates it from the updated manifest.
                if !manifest_for_selection
                    .members
                    .iter()
                    .any(|current| current.id == member.id)
                    && !backend.is_repository(&root.join(&member.path))?
                {
                    unmaterialized.push(unmaterialized_response(
                        member,
                        lock.members.get(&member.id),
                    ));
                    continue;
                }
                if !lock.members.contains_key(&member.id) {
                    return Err(ModelError::new(
                        ErrorCode::LockNotFound,
                        format!("lock record missing for member '{}'", member.id),
                    ));
                }
                selected.push(member.id.clone());
            }
        }
        if dry_run {
            let plans = pull_head_preflight(
                backend,
                call,
                &root,
                &manifest,
                &lock,
                &selected,
                request.meta.policy.as_ref(),
                None,
            )?;
            let mut rows = unmaterialized;
            let status = match pull_aggregate_status(&plans) {
                crate::AggregateStatus::Noop if !rows.is_empty() => {
                    crate::AggregateStatus::Accepted
                }
                status => status,
            };
            rows.extend(plans.iter().map(PullHeadPlan::planned_response));
            return Ok(crate::PullHeadResponse {
                response: response_envelope(context, status, rows),
            });
        }

        let progress_interval = request
            .meta
            .policy
            .as_ref()
            .and_then(|policy| policy.progress_min_interval_ms)
            .unwrap_or(0);
        let emitter = EventEmitter::new(&context, events, progress_interval);
        emitter.operation_started();
        let plans = pull_head_preflight(
            backend,
            call,
            &root,
            &manifest,
            &lock,
            &selected,
            request.meta.policy.as_ref(),
            Some(&emitter),
        )?;
        validate_pull_barrier(backend, &root, root_plan.as_ref(), &plans)?;
        check(call).map_err(|error| {
            let fetched: Vec<_> = plans.iter().map(|plan| plan.state.path.clone()).collect();
            listed(error, FETCHED_ONLY, &fetched)
        })?;
        // Every participant passed every check: from here on the pull mutates.
        let integrated = integrate_pull(
            backend,
            call,
            &root,
            &manifest,
            lock,
            root_plan.as_ref(),
            &plans,
            reconcile_authority(_guard.as_ref(), dry_run),
            unmaterialized,
        );
        emitter.operation_finished();
        let (responses, root_changed) = integrated?;

        Ok(crate::PullHeadResponse {
            response: response_envelope(
                context,
                pull_response_aggregate(&responses, root_changed),
                responses,
            ),
        })
    })();
    result
        .map_err(|error| {
            super::super::publication::attach_transport_error(backend, error, &error_context)
        })
        .map(|mut response| {
            super::super::publication::attach_transport(backend, &mut response.response);
            response
        })
}
