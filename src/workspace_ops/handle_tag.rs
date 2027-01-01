use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::artifact;
use crate::git::{
    CallContext, GitBackend, GitPreparedPush, MergeAuthorityBackend, Recording, RemoteGit, check,
    hear, listed, named,
};
use crate::model::{ErrorCode, ModelError, ModelResult};
use crate::operation::{OpenMergeCommand, OperationRequest};

use super::*;

mod fan_out;

/// Manage git tags across the workspace — the multi-repo `git tag` (GWZTagPlan). Tags are real
/// git refs (`refs/tags/<name>`) fanned out to the selected members + the root, mirroring how
/// `gwz commit` fans out `git commit`. `create`/`list`/`delete` are local; `fetch`/`push` (and
/// `list`/`delete` against a `--remote`) are remote.
pub fn handle_tag<B>(
    backend: &B,
    call: &CallContext,
    start: &std::path::Path,
    request: crate::TagRequest,
    operation_id: impl Into<String>,
) -> ModelResult<crate::TagResponse>
where
    B: GitBackend + RemoteGit + MergeAuthorityBackend + Sync,
{
    let services = crate::operation_context::OperationServices::for_merge(backend);
    handle_tag_with_services(&services, backend, call, start, request, operation_id)
}

/// Execute a tag operation with the services composed by the command driver.
///
/// New command boundaries should use this entry point. `handle_tag` remains
/// for source compatibility while clients migrate.
pub fn handle_tag_with_services<B>(
    services: &crate::operation_context::OperationServices,
    backend: &B,
    call: &CallContext,
    start: &std::path::Path,
    request: crate::TagRequest,
    operation_id: impl Into<String>,
) -> ModelResult<crate::TagResponse>
where
    B: GitBackend + RemoteGit + MergeAuthorityBackend + Sync,
{
    handle_tag_in(services, backend, call, start, request, operation_id)
}

/// Execute a tag operation with composed services on any backend. The body
/// needs no merge authority, so crate tests can drive tag publication through a
/// recording backend, as `handle_push_with_events_in` allows for push.
pub(crate) fn handle_tag_in<B>(
    services: &crate::operation_context::OperationServices,
    backend: &B,
    call: &CallContext,
    start: &std::path::Path,
    request: crate::TagRequest,
    operation_id: impl Into<String>,
) -> ModelResult<crate::TagResponse>
where
    B: GitBackend + RemoteGit + Sync,
{
    let _heard = hear(call);
    let start = invocation_start(start, &request.meta)?;
    let context = OperationRequest::Tag(request.clone()).context(operation_id.into())?;
    let scoped_backend = backend.with_transport(&start, &request.meta)?;
    let backend = scoped_backend.as_ref().unwrap_or(backend);
    let error_context = context.clone();
    let mut done = Vec::new();
    let op = request.op;
    let label = match op {
        crate::TagOp::Create => "Already tagged",
        crate::TagOp::Delete => "Already deleted in",
        crate::TagOp::List => "Already listed",
        crate::TagOp::Push => "Already pushed",
        crate::TagOp::Fetch => "Already fetched",
    };
    let result: ModelResult<crate::TagResponse> = (|| {
        let dry_run = request.meta.dry_run.unwrap_or(false);
        let (_access, root) = if request.op == crate::TagOp::List {
            (None, resolve_request_workspace_root(&start, &request.meta)?)
        } else {
            let access = acquire_workspace_mutation_guard_for_request_in(
                services,
                &start,
                &request.meta,
                OpenMergeCommand::TagMutate,
                dry_run,
            )?;
            let root = access.root().to_path_buf();
            (Some(access), root)
        };
        if let Some(access) = _access.as_ref() {
            assert_conf_unmodified_for(
                backend,
                &root,
                OpenMergeCommand::TagMutate,
                access.writes(),
            )?;
        }
        let manifest = artifact::read_manifest_in(services.filesystem(), &root)?;
        assert_workspace_id(&manifest, request.meta.workspace.as_ref())?;
        let lock = artifact::read_lock_in(services.filesystem(), &root)?;
        let selected = resolve_locked_action_selection(
            &manifest,
            &lock,
            request.meta.selection.as_ref(),
            crate::ActionKind::Tag,
        )?;
        let mut member_roots: Vec<PathBuf> = Vec::new();
        for member_id in &selected {
            if member_id == "@root" {
                member_roots.push(root.clone());
                continue;
            }
            let member = manifest
                .members
                .iter()
                .find(|member| &member.id == member_id)
                .ok_or_else(|| ModelError::new(ErrorCode::MemberNotFound, "member not found"))?;
            member_roots.push(root.join(&member.path));
        }
        let repos: Vec<PathBuf> = member_roots.clone();
        let push_plans = if request.op == crate::TagOp::Push {
            plan_tag_pushes(backend, &member_roots, request.name.as_deref())?
        } else {
            Vec::new()
        };
        let uses_remote = matches!(request.op, crate::TagOp::Push | crate::TagOp::Fetch)
            || (matches!(request.op, crate::TagOp::List | crate::TagOp::Delete)
                && request.remote.is_some());
        let prepared_pushes = if !dry_run && request.op == crate::TagOp::Push {
            let remote = request.remote.as_deref().unwrap_or("origin");
            push_plans
                .iter()
                .map(|(repo, refspec)| backend.prepare_push(call, repo, remote, refspec))
                .collect::<ModelResult<Vec<_>>>()?
        } else {
            Vec::new()
        };
        if uses_remote {
            let remote = request.remote.as_deref().unwrap_or("origin");
            let mut names = Vec::new();
            for repo in &repos {
                if backend.is_repository(repo)? {
                    names.push(remote.to_owned());
                }
            }
            for (repo, refspec) in &push_plans {
                if repo == &root {
                    let frozen = crate::PushRequest {
                        meta: request.meta.clone(),
                        remote: Some(remote.into()),
                        refspec: Some(refspec.clone()),
                        remote_check: None,
                    };
                    for dependency in
                        super::publication::root_dependencies(backend, &root, &frozen)?
                    {
                        super::publication::validate_dependency_identity(backend, &dependency)?;
                        names.push(dependency.remote);
                    }
                }
            }
            backend.validate_transport_remotes(&names)?;
            for repo in &repos {
                if backend.is_repository(repo)? {
                    backend.validate_remote_identity(
                        repo,
                        remote,
                        matches!(request.op, crate::TagOp::Push | crate::TagOp::Delete),
                    )?;
                }
            }
            if !dry_run {
                let mut targets = Vec::new();
                for repo in &repos {
                    if !backend.is_repository(repo)? {
                        continue;
                    }
                    if request.op == crate::TagOp::Push {
                        if let Some(index) = push_plans.iter().position(|(path, _)| path == repo) {
                            let plan = &prepared_pushes[index];
                            targets.push(fan_out::Target {
                                path: repo.clone(),
                                host: crate::git::git_host(&plan.url),
                                work: Some(plan),
                            });
                        }
                    } else {
                        targets.push(fan_out::Target::named(backend, repo, remote, None));
                    }
                }
                fan_out::each(
                    &request,
                    &root,
                    targets,
                    &mut Vec::new(),
                    |repo, plan| match plan {
                        Some(plan) => backend
                            .ls_remote_url(call, repo, &plan.url, &plan.remote, Some(repo))
                            .map(|_| ()),
                        None => super::publication::preflight_remote(
                            backend,
                            call,
                            repo,
                            remote,
                            request.op == crate::TagOp::Delete,
                        ),
                    },
                )?;
                for (repo, refspec) in &push_plans {
                    if repo == &root {
                        super::publication::preflight_dependencies(
                            backend,
                            call,
                            &root,
                            &crate::PushRequest {
                                meta: request.meta.clone(),
                                remote: Some(remote.into()),
                                refspec: Some(refspec.clone()),
                                remote_check: None,
                            },
                        )?;
                    }
                }
            }
        }

        match request.op {
            crate::TagOp::Create => {
                let git_name = require_name(&request)?;
                // `git tag -s` with no message fails non-interactively; reject it with one clear
                // error instead of an opaque per-repo git failure during the fan-out.
                if request.signed.unwrap_or(false) && request.message.is_none() {
                    return Err(ModelError::new(
                        ErrorCode::InvalidRequest,
                        "a signed tag requires a message (-m)",
                    ));
                }
                // Validation is done; a dry run stops before the fan-out.
                if dry_run {
                    return ok_envelope(context);
                }
                let message = request.message.as_deref();
                let signed = request.signed.unwrap_or(false);
                let mut untagged = Vec::new();
                for repo in &repos {
                    // Tag a repo only if it has a commit (skip unborn) and does not already carry the
                    // tag — keeping create idempotent and symmetric with delete/push.
                    if backend.is_repository(repo)?
                        && backend.head(repo)?.commit.is_some()
                        && !backend.tag_list(repo)?.contains(&git_name)
                    {
                        let work = Recording::TagCreate {
                            name: &git_name,
                            message,
                            signed,
                        };
                        backend.check_program(repo, work).map_err(tag_error)?;
                        untagged.push(repo);
                    }
                }
                for repo in untagged {
                    check(call)?;
                    backend
                        .tag_create(repo, &git_name, message, signed)
                        .map_err(tag_error)?;
                    done.push(fan_out::name(&root, repo));
                }
                ok_envelope(context)
            }
            crate::TagOp::Delete => {
                let git_name = require_name(&request)?;
                // Validation is done; a dry run stops before the fan-out — including the
                // `ls_remote` probe the remote arm would otherwise make.
                if dry_run {
                    return ok_envelope(context);
                }
                match request.remote.as_deref() {
                    // Remote delete: push a delete refspec to each member's remote that has the tag.
                    Some(remote) => {
                        let delete_refspec = format!(":refs/tags/{git_name}");
                        for member_root in &member_roots {
                            if backend.is_repository(member_root)?
                                && remote_has_tag(backend, call, member_root, remote, &git_name)?
                            {
                                backend
                                    .push(call, member_root, remote, &delete_refspec)
                                    .map_err(tag_error)?;
                                done.push(fan_out::name(&root, member_root));
                            }
                        }
                        ok_envelope(context)
                    }
                    None => {
                        let mut tagged = Vec::new();
                        for repo in &repos {
                            if backend.is_repository(repo)?
                                && backend.tag_list(repo)?.contains(&git_name)
                            {
                                let work = Recording::TagDelete { name: &git_name };
                                backend.check_program(repo, work).map_err(tag_error)?;
                                tagged.push(repo);
                            }
                        }
                        for repo in tagged {
                            check(call)?;
                            backend.tag_delete(repo, &git_name).map_err(tag_error)?;
                            done.push(fan_out::name(&root, repo));
                        }
                        ok_envelope(context)
                    }
                }
            }
            crate::TagOp::List => match request.remote.as_deref() {
                // Remote list: ls-remote each member and keep the tag refs.
                Some(remote) => {
                    let mut targets = Vec::new();
                    for member_root in &member_roots {
                        if backend.is_repository(member_root)? {
                            targets.push(fan_out::Target::named(backend, member_root, remote, ()));
                        }
                    }
                    let advertised =
                        fan_out::each(&request, &root, targets, &mut done, |repo, _| {
                            backend.ls_remote(call, repo, remote).map_err(tag_error)
                        })?;
                    let mut counts: BTreeMap<String, i64> = BTreeMap::new();
                    for advertised in advertised.iter().flatten() {
                        if let Some(name) = remote_tag_name(&advertised.name) {
                            *counts.entry(name).or_insert(0) += 1;
                        }
                    }
                    Ok(list_response(context, counts))
                }
                // Local list: count every tag across root + members.
                None => {
                    let mut counts: BTreeMap<String, i64> = BTreeMap::new();
                    for repo in &repos {
                        if !backend.is_repository(repo)? {
                            continue;
                        }
                        for full in backend.tag_list(repo)? {
                            *counts.entry(full).or_insert(0) += 1;
                        }
                    }
                    Ok(list_response(context, counts))
                }
            },
            crate::TagOp::Push => {
                let remote = request.remote.as_deref().unwrap_or("origin");
                // A dry run stops before any remote traffic.
                if dry_run {
                    return ok_envelope(context);
                }
                // Capture every tag object before the first transfer. Root checks below
                // inspect that captured object even if a local tag moves meanwhile.
                // Members go together, each one's tags in turn. The root goes after
                // them, and only if every member was published.
                let mut members: Vec<fan_out::Target<Vec<GitPreparedPush>>> = Vec::new();
                let mut root_pushes = Vec::new();
                for ((repo, refspec), plan) in push_plans.into_iter().zip(prepared_pushes) {
                    if repo == root {
                        root_pushes.push((refspec, plan));
                    } else if let Some(last) = members.last_mut().filter(|last| last.path == repo) {
                        last.work.push(plan);
                    } else {
                        members.push(fan_out::Target {
                            path: repo,
                            host: crate::git::git_host(&plan.url),
                            work: vec![plan],
                        });
                    }
                }
                fan_out::each(&request, &root, members, &mut done, |repo, plans| {
                    for plan in &plans {
                        backend.push_prepared(call, repo, plan).map_err(tag_error)?;
                    }
                    Ok(())
                })?;
                for (refspec, plan) in root_pushes {
                    super::publication::checked_root_request(
                        backend,
                        call,
                        &root,
                        &crate::PushRequest {
                            meta: request.meta.clone(),
                            remote: Some(remote.into()),
                            refspec: Some(refspec),
                            remote_check: None,
                        },
                        &BTreeMap::new(),
                        &super::publication::ReadPreflight::default(),
                    )?;
                    backend
                        .push_prepared(call, &root, &plan)
                        .map_err(tag_error)?;
                }
                ok_envelope(context)
            }
            crate::TagOp::Fetch => {
                let remote = request.remote.as_deref().unwrap_or("origin");
                // A dry run stops before any remote traffic.
                if dry_run {
                    return ok_envelope(context);
                }
                let mut targets = Vec::new();
                for member_root in &member_roots {
                    if backend.is_repository(member_root)? {
                        targets.push(fan_out::Target::named(backend, member_root, remote, ()));
                    }
                }
                fan_out::each(&request, &root, targets, &mut done, |repo, _| {
                    backend
                        .tag_fetch(call, repo, remote)
                        .map(|_| ())
                        .map_err(tag_error)
                })?;
                ok_envelope(context)
            }
        }
    })();
    result
        .map_err(|error| match op {
            crate::TagOp::Create | crate::TagOp::Delete => named(error, label, &done),
            _ => listed(error, label, &done),
        })
        .map_err(|error| super::publication::attach_transport_error(backend, error, &error_context))
        .map(|mut response| {
            super::publication::attach_transport(backend, &mut response.response);
            response
        })
}

/// Map an advertised remote ref (`refs/tags/v1`) to its bare tag name (`v1`), skipping peeled
/// `^{}` entries and any non-tag ref (heads, HEAD).
fn remote_tag_name(ref_name: &str) -> Option<String> {
    if ref_name.ends_with("^{}") {
        return None;
    }
    ref_name.strip_prefix("refs/tags/").map(str::to_owned)
}

/// Whether `remote` advertises `refs/tags/<git_name>`.
fn remote_has_tag<B: GitBackend + RemoteGit>(
    backend: &B,
    call: &CallContext,
    path: &std::path::Path,
    remote: &str,
    git_name: &str,
) -> ModelResult<bool> {
    let target = format!("refs/tags/{git_name}");
    Ok(backend
        .ls_remote(call, path, remote)
        .map_err(tag_error)?
        .iter()
        .any(|advertised| advertised.name == target))
}

fn list_response(
    context: crate::operation::OperationContext,
    counts: BTreeMap<String, i64>,
) -> crate::TagResponse {
    let tags = counts
        .into_iter()
        .map(|(name, members)| crate::TagInfo { name, members })
        .collect();
    crate::TagResponse {
        response: response_envelope(context, crate::AggregateStatus::Ok, Vec::new()),
        tags: Some(tags),
    }
}

fn require_name(request: &crate::TagRequest) -> ModelResult<String> {
    request
        .name
        .clone()
        .ok_or_else(|| ModelError::new(ErrorCode::InvalidRequest, "a tag name is required"))
}

fn ok_envelope(context: crate::operation::OperationContext) -> ModelResult<crate::TagResponse> {
    Ok(crate::TagResponse {
        response: response_envelope(context, crate::AggregateStatus::Ok, Vec::new()),
        tags: None,
    })
}

/// Enumerate concrete tag objects without transferring anything. Keep annotated
/// tag objects intact and preserve the resolver's member-before-root ordering.
pub(super) fn plan_tag_pushes<B: GitBackend>(
    backend: &B,
    repos: &[PathBuf],
    name: Option<&str>,
) -> ModelResult<Vec<(PathBuf, String)>> {
    let mut plans = Vec::new();
    for repo in repos {
        if !backend.is_repository(repo)? {
            continue;
        }
        for tag in backend.tag_list(repo)? {
            if name.is_some_and(|name| name != tag) {
                continue;
            }
            let reference = format!("refs/tags/{tag}");
            let object = backend.read_ref(repo, &reference)?.ok_or_else(|| {
                ModelError::new(
                    ErrorCode::GitCommandFailed,
                    "tag disappeared while preparing publication; retry",
                )
            })?;
            plans.push((repo.clone(), format!("{object}:{reference}")));
        }
    }
    Ok(plans)
}
