use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::artifact::{
    self, ArtifactSourceKind, DesiredRefArtifact, LockArtifact, ManifestArtifact, ManifestMember,
    RemoteArtifact, ResolvedMemberArtifact, WorkspaceHeader,
};
use crate::filesystem::{FileSystem, FsKind};
use crate::git::{
    CallContext, GitBackend, GitHeadState, MergeAuthorityBackend, RemoteGit, check, git_host, hear,
};
use crate::model::{ErrorCode, MemberId, ModelError, ModelResult, SourceId};
use crate::operation::{
    EventEmitter, EventSink, OperationRequest, WorkspaceMutatorLock, par_map_per_host,
    resolve_jobs, resolve_per_host,
};
use crate::workspace::{
    MemberPath, RUNTIME_DIR, WORKSPACE_MANIFEST, preflight_create_workspace,
    validate_member_path_set,
};

use super::*;

const GIT_DIR: &str = ".git";

pub fn handle_init_from_sources<B>(
    backend: &B,
    call: &CallContext,
    start: &Path,
    request: crate::InitFromSourcesRequest,
    operation_id: impl Into<String>,
    events: &dyn EventSink,
) -> ModelResult<crate::InitFromSourcesResponse>
where
    B: GitBackend + RemoteGit + MergeAuthorityBackend + Sync,
{
    let _heard = hear(call);
    let mut request = request;
    let start = invocation_start(start, &request.meta)?;
    for source in &mut request.sources {
        source.url = resolve_invocation_git_source(&start, &source.url)?;
    }
    let context =
        OperationRequest::InitFromSources(request.clone()).context(operation_id.into())?;
    let scoped_backend = backend.with_transport(&start, &request.meta)?;
    let backend = scoped_backend.as_ref().unwrap_or(backend);
    let services = crate::operation_context::OperationServices::for_merge(backend);
    let error_context = context.clone();
    let result: ModelResult<crate::InitFromSourcesResponse> = (|| {
        let root = if request.workspace_root.trim().is_empty() {
            start.clone()
        } else {
            resolve_invocation_path(&start, &request.workspace_root)?
        };
        if request.sources.is_empty() {
            return Err(invalid("init from sources requires at least one source"));
        }
        assert_init_target_is_head(request.target.as_ref())?;
        let force_bootstrap = force_bootstrap_overwrite(&request.meta);

        let manifest_exists = match services
            .filesystem()
            .metadata(&root.join(WORKSPACE_MANIFEST))
        {
            Ok(_) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(io_error(error)),
        };
        if manifest_exists {
            if crate::git::has_transport_options(request.meta.transport.as_ref()) {
                return Err(ModelError::new(
                    ErrorCode::UnsupportedOperation,
                    "init planning in an existing workspace does not use network credentials",
                ));
            }
            let manifest = artifact::read_manifest_in(services.filesystem(), &root)?;
            if let Some(expected) = &request.workspace_id
                && expected != &manifest.workspace.id
            {
                return Err(ModelError::new(
                    ErrorCode::WorkspaceNotFound,
                    "workspace id does not match manifest",
                ));
            }
            let plans = init_source_plans(&manifest, &request.sources)?;
            return Ok(crate::InitFromSourcesResponse {
                response: response_envelope(
                    context,
                    crate::AggregateStatus::Accepted,
                    plans.iter().map(InitSourcePlan::planned_response).collect(),
                ),
            });
        }

        preflight_create_workspace(&root)?;
        preflight_workspace_bootstrap_files_in(services.filesystem(), &root, force_bootstrap)?;
        let workspace_id = request
            .workspace_id
            .clone()
            .unwrap_or_else(|| "ws_default".to_owned());
        crate::model::WorkspaceId::parse_str(&workspace_id)?;
        let mut manifest = ManifestArtifact {
            schema: artifact::WORKSPACE_SCHEMA.to_owned(),
            workspace: WorkspaceHeader {
                id: workspace_id.clone(),
            },
            members: Vec::new(),
        };
        let plans = init_source_plans(&manifest, &request.sources)?;
        preflight_init_execution_targets_in(services.filesystem(), &root, &plans)?;
        backend.validate_transport_remotes(&["origin".into()])?;
        for plan in &plans {
            backend.validate_url_identity(None, "origin", &plan.source.url)?;
        }

        if request.meta.dry_run.unwrap_or(false) {
            return Ok(crate::InitFromSourcesResponse {
                response: response_envelope(
                    context,
                    crate::AggregateStatus::Accepted,
                    plans.iter().map(InitSourcePlan::planned_response).collect(),
                ),
            });
        }

        let mut made = Made::before(services.filesystem(), &root, &plans)?;
        if !ensure_workspace_git_repo(backend, &root)? {
            made.folders.remove(&root.join(GIT_DIR));
        }
        let guard = WorkspaceMutatorLock::acquire_in(&services, &root)?;
        // Another gwz can have made its workspace here before this one had the lock.
        preflight_create_workspace(&root)?;
        let mut lock = LockArtifact {
            schema: artifact::LOCK_SCHEMA.to_owned(),
            workspace_id,
            manifest_schema: artifact::WORKSPACE_SCHEMA.to_owned(),
            members: BTreeMap::new(),
        };
        let progress_interval = request
            .meta
            .policy
            .as_ref()
            .and_then(|policy| policy.progress_min_interval_ms)
            .unwrap_or(0);
        let emitter = EventEmitter::new(&context, events, progress_interval);
        emitter.operation_started();
        type InitOutcome = (
            ManifestMember,
            ResolvedMemberArtifact,
            crate::MemberResponse,
        );
        let planned: Vec<_> = plans.iter().map(InitSourcePlan::planned_response).collect();
        let outcomes = par_map_per_host(
            plans,
            resolve_jobs(
                request
                    .meta
                    .policy
                    .as_ref()
                    .and_then(|policy| policy.concurrency),
            ),
            resolve_per_host(
                request
                    .meta
                    .policy
                    .as_ref()
                    .and_then(|policy| policy.max_connections_per_host),
            ),
            |plan| git_host(&plan.source.url),
            |plan| -> ModelResult<InitOutcome> {
                check(call)?;
                let member_root = root.join(plan.path.as_str());
                emitter.member_started(&plan.member_id, plan.path.as_str());
                let progress = |progress| {
                    emitter.member_progress(&plan.member_id, plan.path.as_str(), progress)
                };
                let cloned = backend
                    .clone_repo_with_progress(call, &plan.source.url, &member_root, &progress)
                    .and_then(|_| {
                        let head = backend.head(&member_root)?;
                        let status = backend.status(&member_root)?;
                        Ok((head, status, backend.remotes(&member_root)?))
                    });
                // At once: later the folder can be somebody else's, as it is on a collision.
                if let Err(error) = &cloned
                    && error.code != ErrorCode::PathCollision
                {
                    made.empty(&member_root);
                }
                let (head, status, remotes) = cloned?;
                emitter.member_finished(&plan.member_id, plan.path.as_str());
                let manifest_member = ManifestMember {
                    private: false,
                    id: plan.member_id.clone(),
                    path: plan.path.as_str().to_owned(),
                    source_kind: ArtifactSourceKind::Git,
                    source_id: plan.source_id.clone(),
                    active: true,
                    desired: Some(desired_from_head(&head)),
                    remotes: remotes
                        .iter()
                        .map(|remote| RemoteArtifact {
                            name: remote.name.clone(),
                            url: remote.url.clone().unwrap_or_default(),
                            fetch: true,
                            push: true,
                        })
                        .collect(),
                };
                let locked = resolved_member(&manifest_member, &head, &status);
                let response = crate::MemberResponse {
                    member_id: plan.member_id,
                    member_path: manifest_member.path.clone(),
                    source_kind: crate::SourceKind::Git,
                    status: crate::MemberStatus::Ok,
                    error: None,
                    planned: None,
                    state: Some(protocol_state(&manifest_member, &locked)),
                    git_status: None,
                    target_kind: Some(crate::TargetKind::Member),
                    lock_match: Some(crate::LockMatch::Matches),
                    lock_difference_reasons: None,
                    url_resolution: None,
                };
                Ok((manifest_member, locked, response))
            },
        );
        let mut members = Vec::with_capacity(outcomes.len());
        let mut first_error = None;
        for (mut row, outcome) in planned.into_iter().zip(outcomes) {
            match outcome {
                Ok((manifest_member, locked, response)) => {
                    lock.members.insert(manifest_member.id.clone(), locked);
                    members.push(response);
                    manifest.members.push(manifest_member);
                }
                Err(error) => {
                    row.status = crate::MemberStatus::Failed;
                    row.planned = None;
                    row.error = Some(crate::GwzError::from(
                        &error.clone().with_member(&row.member_id, &row.member_path),
                    ));
                    members.push(row);
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        // A cancel is no failure of the batch: the workspace gets what is there.
        let incomplete = check(call).is_err() && !manifest.members.is_empty();
        if let Some(error) = first_error.filter(|_| !incomplete) {
            // F2/Q6 reject-partial: a source failed mid-batch. Roll back this op's
            // fresh clones and write no manifest/lock — failed = nothing changed.
            made.take_back(guard, &manifest);
            emitter.operation_finished();
            return Err(error);
        }
        // CAPABILITY-FREE EXCEPTION, §10 rows `:278`/`:279`: `init-from-sources` is named on E0.2 §5.2's list, so this writer pair stays raw permanently (2026-09-02, GwzM5-8R2E-CapabilityFreeAmendment.md §3).
        let written =
            artifact::write_manifest_and_lock_in(services.filesystem(), &root, &manifest, &lock);
        if let Err(error) = written {
            // With a manifest there, the workspace is recorded: then everything stays.
            if is_missing(services.filesystem(), &root.join(WORKSPACE_MANIFEST)) {
                made.take_back(guard, &manifest);
            }
            return Err(error);
        }
        sync_workspace_boundary_in(services.filesystem(), backend, &root, &manifest, &lock)?;
        let mut bootstrap = ensure_workspace_bootstrap_files_in(
            services.filesystem(),
            backend,
            &root,
            false,
            force_bootstrap,
        )?;
        emitter.operation_finished();

        let aggregate = materialize_aggregate(&members);
        if aggregate != crate::AggregateStatus::Ok {
            let note = "the workspace is incomplete; add the other sources with gwz repo clone";
            bootstrap.notes.push(note.to_owned());
        }
        let mut response = response_envelope(context, aggregate, members);
        // Carry a declined `.claude/settings.json` merge out through the normal channel.
        if !bootstrap.notes.is_empty() {
            response.meta.message = Some(bootstrap.notes.join("; "));
        }
        Ok(crate::InitFromSourcesResponse { response })
    })();
    result
        .map_err(|error| super::publication::attach_transport_error(backend, error, &error_context))
        .map(|mut response| {
            super::publication::attach_transport(backend, &mut response.response);
            response
        })
}

fn is_missing(filesystem: &dyn FileSystem, path: &Path) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let kind = filesystem.kind(path);
    kind.is_err_and(|error| matches!(error.kind(), NotFound | NotADirectory))
}

/// What init makes, to take back when it ends with nothing recorded. A repository that
/// stayed would be taken for a source by the same command.
struct Made<'a> {
    filesystem: &'a dyn FileSystem,
    root: &'a Path,
    folders: BTreeSet<PathBuf>,
}

impl<'a> Made<'a> {
    /// The folders that are not there yet.
    fn before(
        filesystem: &'a dyn FileSystem,
        root: &'a Path,
        plans: &[InitSourcePlan],
    ) -> ModelResult<Self> {
        let is_missing = |path: &&Path| is_missing(filesystem, path);
        if !is_missing(&root) && filesystem.kind(root).map_err(io_error)? != FsKind::Directory {
            let message = "the workspace folder is a symbolic link, or not a folder";
            return Err(ModelError::new(ErrorCode::IoError, message));
        }
        let mut paths = vec![root.join(GIT_DIR), root.join(RUNTIME_DIR).join("locks")];
        paths.extend(root.join(WORKSPACE_MANIFEST).parent().map(Path::to_owned));
        paths.extend(plans.iter().map(|plan| root.join(plan.path.as_str())));
        let folders = paths
            .iter()
            .flat_map(|path| path.ancestors().take_while(is_missing));
        let folders = folders.map(Path::to_owned).collect();
        Ok(Self {
            filesystem,
            root,
            folders,
        })
    }

    fn empty(&self, folder: &Path) {
        for entry in self.filesystem.read_directory(folder).unwrap_or_default() {
            let _ = self.filesystem.remove_tree(&folder.join(entry.name));
        }
    }

    /// Everything that is deleted with its content goes while the lock is held. Without it,
    /// a folder goes only if the system finds it empty: it can be somebody else's by then.
    fn take_back(&self, guard: WorkspaceMutatorLock, cloned: &ManifestArtifact) {
        for member in &cloned.members {
            self.empty(&self.root.join(&member.path));
        }
        for own in [GIT_DIR, RUNTIME_DIR] {
            if self.folders.contains(&self.root.join(own)) {
                self.empty(&self.root.join(own));
            }
        }
        drop(guard);
        for folder in self.folders.iter().rev() {
            let _ = self.filesystem.remove_directory(folder);
        }
    }
}

pub(crate) fn desired_from_head(head: &GitHeadState) -> DesiredRefArtifact {
    if let Some(branch) = &head.branch {
        DesiredRefArtifact {
            branch: Some(branch.clone()),
            ..Default::default()
        }
    } else if let Some(commit) = &head.commit {
        DesiredRefArtifact {
            commit: Some(commit.clone()),
            ..Default::default()
        }
    } else {
        DesiredRefArtifact {
            local_only: Some(true),
            ..Default::default()
        }
    }
}

pub(crate) struct InitSourcePlan {
    pub(crate) source: crate::SourceUrl,
    pub(crate) path: MemberPath,
    pub(crate) member_id: String,
    pub(crate) source_id: String,
}

impl InitSourcePlan {
    pub(crate) fn planned_response(&self) -> crate::MemberResponse {
        crate::MemberResponse {
            member_id: self.member_id.clone(),
            member_path: self.path.as_str().to_owned(),
            source_kind: crate::SourceKind::Git,
            status: crate::MemberStatus::Planned,
            error: None,
            planned: Some(crate::PlannedChange {
                action: crate::PlannedAction::Clone,
                from_ref: None,
                to_ref: self.source.branch.clone(),
                message: Some(format!(
                    "clone {} as {}",
                    self.source.url,
                    self.source.remote_name.as_deref().unwrap_or("origin")
                )),
            }),
            state: None,
            git_status: None,
            target_kind: Some(crate::TargetKind::Member),
            lock_match: None,
            lock_difference_reasons: None,
            url_resolution: None,
        }
    }
}

pub(crate) fn init_source_plans(
    manifest: &ManifestArtifact,
    sources: &[crate::SourceUrl],
) -> ModelResult<Vec<InitSourcePlan>> {
    let mut paths = Vec::with_capacity(manifest.members.len() + sources.len());
    let mut member_ids = manifest
        .members
        .iter()
        .map(|member| member.id.clone())
        .collect::<BTreeSet<_>>();
    for member in manifest.members.iter().filter(|member| member.active) {
        paths.push(MemberPath::parse(&member.path)?);
    }

    let mut plans = Vec::with_capacity(sources.len());
    for source in sources {
        let path = source
            .path
            .clone()
            .unwrap_or_else(|| repo_name_from_url(&source.url));
        let member_path = MemberPath::parse(&path)?;
        paths.push(member_path.clone());
        let slug = path_slug(member_path.as_str())?;
        let member_id = format!("mem_{slug}");
        let source_id = format!("src_{slug}");
        MemberId::parse_str(&member_id)?;
        SourceId::parse_str(&source_id)?;
        plans.push(InitSourcePlan {
            source: source.clone(),
            path: member_path,
            member_id,
            source_id,
        });
    }
    validate_member_path_set(&paths)?;

    for plan in &plans {
        if !member_ids.insert(plan.member_id.clone()) {
            return Err(ModelError::new(
                ErrorCode::InvalidRequest,
                "member id is already registered",
            ));
        }
    }
    Ok(plans)
}

pub(crate) fn assert_init_target_is_head(
    target: Option<&crate::MaterializeTarget>,
) -> ModelResult<()> {
    match target {
        None => Ok(()),
        Some(target)
            if target.kind == crate::MaterializeTargetKind::Head
                && target.name.is_none()
                && target.commit.is_none() =>
        {
            Ok(())
        }
        Some(_) => Err(ModelError::new(
            ErrorCode::UnsupportedOperation,
            "init from sources only supports the default head target in v0",
        )),
    }
}

pub(crate) fn preflight_init_execution_targets_in(
    filesystem: &dyn FileSystem,
    root: &Path,
    plans: &[InitSourcePlan],
) -> ModelResult<()> {
    for plan in plans {
        if plan.source.branch.is_some() {
            return Err(ModelError::new(
                ErrorCode::UnsupportedOperation,
                "fresh init branch selection is not supported in v0",
            ));
        }
        if plan
            .source
            .remote_name
            .as_ref()
            .is_some_and(|name| name != "origin")
        {
            return Err(ModelError::new(
                ErrorCode::UnsupportedOperation,
                "fresh init custom remote names are not supported in v0",
            ));
        }
        ensure_member_target_available_in(filesystem, &root.join(plan.path.as_str()))?;
    }
    Ok(())
}

pub(crate) fn repo_name_from_url(url: &str) -> String {
    let address = gwz_git_url::parse(url, gwz_git_url::Platform::native());
    address.repo_name().unwrap_or_default().to_owned()
}

pub(crate) fn invalid(message: impl Into<String>) -> ModelError {
    ModelError::new(ErrorCode::InvalidRequest, message)
}
