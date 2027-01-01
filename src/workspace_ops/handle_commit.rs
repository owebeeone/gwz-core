use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::artifact::{self, ManifestArtifact, ResolvedMemberArtifact};
use crate::git::{GitBackend, GitHeadState, MergeAuthorityBackend, Recording};
use crate::model::{ErrorCode, ModelError, ModelResult};
use crate::operation::{OpenMergeCommand, OperationRequest};

use super::*;

/// Fan out `git commit` across the selected targets (root last) — the multi-repo commit
/// verb. Members with staged changes (or, with `all`, tracked modifications too) are
/// committed; a member with nothing to commit is skipped (never an empty commit). The
/// member commits update gwz's lock (new member HEADs); that lock update is then committed
/// into the root last, so the root records the post-commit composition.
///
/// The root is committed only when the selection includes it (the default selection does).
/// `git commit` is not pathspec-scoped, so a root commit sweeps the whole root index — a
/// selection that excludes the root therefore leaves the lock update staged there instead,
/// capture-style, and persists no marker artifact (the message trailers, which is what
/// `gwz log` coalesces on, are still written on every commit). Members are hidden via
/// `.git/info/exclude`, not tracked. Nothing commit-able anywhere is a success no-op.
///
/// A failure part-way through leaves the commits already made, and its error names them.
pub fn handle_commit<B>(
    backend: &B,
    start: &Path,
    request: crate::CommitRequest,
    operation_id: impl Into<String>,
) -> ModelResult<crate::CommitResponse>
where
    B: GitBackend + MergeAuthorityBackend,
{
    let mut done = CommitsDone::default();
    let result = commit_targets(backend, start, request, operation_id.into(), &mut done);
    result.map_err(|error| done.named_in(error))
}

/// The commits one `gwz commit` has made.
#[derive(Default)]
struct CommitsDone {
    /// Member paths, and "the workspace root".
    names: Vec<String>,
    /// Whether a member has a commit that the lock does not record yet.
    lock_is_behind: bool,
}

impl CommitsDone {
    fn commit<B: GitBackend>(
        &mut self,
        backend: &B,
        path: &Path,
        name: &str,
        message: &str,
        all: bool,
    ) -> ModelResult<crate::git::GitCommitResult> {
        let before = backend.head(path)?.commit;
        let result = backend.commit(path, message, all);
        // Git can fail after it has committed, as when it is stopped in a
        // post-commit hook.
        if result.is_ok() || backend.head(path).is_ok_and(|head| head.commit != before) {
            self.names.push(name.to_owned());
        }
        result
    }

    fn named_in(self, mut error: ModelError) -> ModelError {
        if !self.names.is_empty() {
            let names = self.names.join(", ");
            error.message += &format!("\nAlready committed: {names}.");
            if self.lock_is_behind {
                error.message += " The workspace lock was not updated; \
                                  run `gwz capture` to record these commits in it.";
            }
        }
        error
    }
}

fn commit_targets<B>(
    backend: &B,
    start: &Path,
    request: crate::CommitRequest,
    operation_id: String,
    done: &mut CommitsDone,
) -> ModelResult<crate::CommitResponse>
where
    B: GitBackend + MergeAuthorityBackend,
{
    let start = invocation_start(start, &request.meta)?;
    let context = OperationRequest::Commit(request.clone()).context(operation_id)?;
    let services = crate::operation_context::OperationServices::for_merge(backend);
    let access = acquire_workspace_mutation_guard_for_request_in(
        &services,
        &start,
        &request.meta,
        OpenMergeCommand::Commit,
        request.meta.dry_run.unwrap_or(false),
    )?;
    let root = access.root().to_path_buf();
    assert_conf_unmodified_for(backend, &root, OpenMergeCommand::Commit, access.writes())?;
    let manifest = artifact::read_manifest_in(services.filesystem(), &root)?;
    assert_workspace_id(&manifest, request.meta.workspace.as_ref())?;
    let lock = artifact::read_lock_in(services.filesystem(), &root)?;
    let selected_targets = resolve_action_targets(
        &manifest,
        request.meta.selection.as_ref(),
        crate::ActionKind::Commit,
    )?;
    let mut selected = Vec::new();
    let mut commit_root_selected = false;
    for target in selected_targets {
        match target {
            SelectedTarget::Root => commit_root_selected = true,
            SelectedTarget::Member(member) => {
                if !lock.members.contains_key(&member.id) {
                    return Err(ModelError::new(
                        ErrorCode::LockNotFound,
                        format!("lock record missing for member '{}'", member.id),
                    ));
                }
                selected.push(member.id.clone());
            }
        }
    }
    let all = request.all.unwrap_or(false);
    let marker_enabled = request.commit_marker.unwrap_or(true);
    let dry_run = request.meta.dry_run.unwrap_or(false);
    // The marker artifact is a root-commit artifact: it is persisted only when the root is
    // itself committed, so it is never left pending. A selection that excludes the root
    // still gets the message trailers, and `gwz log` coalesces on those.
    let marker_persisted = marker_enabled && commit_root_selected;

    // Validate (non-mutating): every selected member must be materialized before any commit.
    for member_id in &selected {
        let member = manifest
            .members
            .iter()
            .find(|member| &member.id == member_id)
            .ok_or_else(|| ModelError::new(ErrorCode::MemberNotFound, "member not found"))?;
        if !backend.is_repository(&root.join(&member.path))? {
            return Err(ModelError::new(
                ErrorCode::MemberNotFound,
                format!("member '{member_id}' is not materialized; cannot commit"),
            ));
        }
    }

    let mut members_to_commit = Vec::new();
    for member_id in &selected {
        let member = manifest
            .members
            .iter()
            .find(|member| &member.id == member_id)
            .ok_or_else(|| ModelError::new(ErrorCode::MemberNotFound, "member not found"))?;
        let member_root = root.join(&member.path);
        let status = backend.status(&member_root)?;
        let has_changes = if all {
            status.staged > 0 || status.unstaged > 0
        } else {
            status.staged > 0
        };
        if has_changes {
            members_to_commit.push(member_id.clone());
        }
    }

    let root_is_repo = backend.is_repository(&root)?;
    let root_before_head = if root_is_repo {
        Some(backend.head(&root)?)
    } else {
        None
    };
    let root_has_changes = if commit_root_selected && root_is_repo {
        let root_status = backend.status(&root)?;
        if all {
            root_status.staged > 0 || root_status.unstaged > 0
        } else {
            root_status.staged > 0
        }
    } else {
        false
    };
    let will_mutate = !members_to_commit.is_empty() || root_has_changes;
    if !will_mutate {
        let mut response = response_envelope(context, crate::AggregateStatus::Noop, Vec::new());
        response.meta.message =
            Some("No commit was created because no selected changes were staged.".to_owned());
        return Ok(crate::CommitResponse { response });
    }
    // Everything above is planning and validation; a dry run stops before the first write.
    if dry_run {
        return Ok(crate::CommitResponse {
            response: response_envelope(context, crate::AggregateStatus::Ok, Vec::new()),
        });
    }

    let marker = if marker_enabled {
        if !root_is_repo {
            return Err(ModelError::new(
                ErrorCode::GitCommandFailed,
                "workspace root is not a Git repository; cannot persist commit marker",
            ));
        }
        let marker = CommitMarkerContext {
            gwz_commit_id: new_uuid_v7()?,
            workspace_id: manifest.workspace.id.clone(),
            origin_url_hash: root_origin_url_hash(backend, &root)?,
            root_before_head: root_before_head.ok_or_else(|| {
                ModelError::new(
                    ErrorCode::GitCommandFailed,
                    "workspace root has no readable Git HEAD",
                )
            })?,
        };
        if marker_persisted {
            preflight_marker_path(&root, &marker.gwz_commit_id)?;
        }
        Some(marker)
    } else {
        None
    };
    // The root is committed when the marker must be carried into history, or when the root
    // itself has something staged. A selection that excludes the root does neither.
    let commit_root = marker_persisted || root_has_changes;
    let commit_message = marker
        .as_ref()
        .map(|marker| marker.commit_message(&request.message))
        .unwrap_or_else(|| request.message.clone());

    // What needs the program git fails before the first commit if there is none.
    let paths = manifest.members.iter().filter_map(|member| {
        let chosen = members_to_commit.contains(&member.id);
        chosen.then(|| root.join(&member.path))
    });
    for path in paths.chain(commit_root.then(|| root.clone())) {
        let work = Recording::Commit {
            message: &commit_message,
            all,
        };
        backend.check_program(&path, work)?;
    }

    // Commit members first; skip any with nothing to commit (never an empty commit).
    let mut committed_members = Vec::new();
    for member_id in &members_to_commit {
        let member = manifest
            .members
            .iter()
            .find(|member| &member.id == member_id)
            .ok_or_else(|| ModelError::new(ErrorCode::MemberNotFound, "member not found"))?;
        let member_root = root.join(&member.path);
        let result = done.commit(backend, &member_root, &member.path, &commit_message, all);
        done.lock_is_behind = !done.names.is_empty();
        result?;
        committed_members.push(member_id.clone());
    }
    let committed_member = !committed_members.is_empty();

    let mut lock_for_boundary = lock.clone();
    if committed_member {
        // Observe → re-lock from the post-commit member HEADs (the capture machinery).
        let members = observed_member_map(backend, &root, &manifest, &lock, &selected)?;
        let mut next = read_lock_or_empty_in(services.filesystem(), &root, &manifest.workspace.id)?;
        for (member_id, state) in &members {
            next.members.insert(member_id.clone(), state.clone());
        }
        // CAPABILITY-FREE EXCEPTION, §10 rows `:277`/`:278`/`:279`: the operator's ruling names `gwz commit` by name, so its marker, lock and boundary writers stay raw permanently (2026-09-02, GwzM5-8R2E-CapabilityFreeAmendment.md §3).
        artifact::write_lock(&root, &next)?;
        lock_for_boundary = next;
    }

    if let Some(marker) = &marker
        && marker_persisted
    {
        let full_members =
            marker_member_map(backend, &root, &manifest, &lock_for_boundary, &selected)?;
        let mut committed_targets = committed_members.clone();
        if commit_root {
            committed_targets.push("@root".to_owned());
        }
        artifact::write_marker(
            &root,
            &artifact::MarkerArtifact {
                schema: artifact::MARKER_SCHEMA.to_owned(),
                gwz_commit_id: marker.gwz_commit_id.clone(),
                workspace_id: marker.workspace_id.clone(),
                origin_url_hash: marker.origin_url_hash.clone(),
                created_at: now_marker(),
                created_by: created_by(&context),
                root: artifact::MarkerRootArtifact {
                    path: ".".to_owned(),
                    before_commit: marker.root_before_head.commit.clone(),
                    branch: marker.root_before_head.branch.clone(),
                },
                selected_targets: selected_marker_targets(&selected, commit_root_selected),
                committed_targets,
                members: full_members,
                merge: None,
            },
        )?;
        // Refresh the boundary excludes + stage gwz.conf so the lock update and marker
        // land in the root commit.
        sync_workspace_boundary_in(
            services.filesystem(),
            backend,
            &root,
            &manifest,
            &lock_for_boundary,
        )?;
    } else if committed_member {
        // Refresh the boundary excludes + stage gwz.conf so the lock update (the
        // post-commit member HEADs) lands in the root commit when the root is selected —
        // and, when it is not, stays staged in the root index for the user to commit.
        sync_workspace_boundary_in(
            services.filesystem(),
            backend,
            &root,
            &manifest,
            &lock_for_boundary,
        )?;
    }

    done.lock_is_behind = false;

    // Commit the root last. This covers both the lock update from member commits
    // and ordinary root-only staged changes. Marker-enabled commits that include the root
    // force a root metadata commit so the marker is not left pending. When the root is not
    // selected the lock update stays staged in the root index, capture-style.
    let root_commit = if commit_root {
        Some(done.commit(backend, &root, "the workspace root", &commit_message, all)?)
    } else {
        None
    };

    let mut rows = if committed_member {
        let next = artifact::read_lock_in(services.filesystem(), &root)?;
        locked_member_responses(&manifest, &next.members)
    } else {
        Vec::new()
    };
    if let Some(result) = &root_commit {
        rows.push(root_commit_response(backend, &root, result)?);
    }

    Ok(crate::CommitResponse {
        response: response_envelope(context, crate::AggregateStatus::Ok, rows),
    })
}

/// The response row for the workspace root's own commit. The root is not a lock member, so
/// it carries the `@root` identity used by every other root row (push, ls) and reports the
/// commit it just created.
fn root_commit_response<B: GitBackend>(
    backend: &B,
    root: &Path,
    result: &crate::git::GitCommitResult,
) -> ModelResult<crate::MemberResponse> {
    let head = backend.head(root)?;
    Ok(crate::MemberResponse {
        member_id: "@root".to_owned(),
        member_path: ".".to_owned(),
        source_kind: crate::SourceKind::Git,
        status: crate::MemberStatus::Ok,
        error: None,
        planned: None,
        state: Some(crate::ResolvedMemberState {
            member_id: "@root".to_owned(),
            path: ".".to_owned(),
            source_id: String::new(),
            source_kind: crate::SourceKind::Git,
            commit: Some(result.commit.clone()),
            branch: head.branch.clone(),
            detached: Some(head.is_detached),
            upstream: None,
            dirty: None,
            materialized: true,
            remotes: Vec::new(),
        }),
        git_status: None,
        target_kind: Some(crate::TargetKind::Root),
        lock_match: None,
        lock_difference_reasons: None,
        url_resolution: None,
    })
}

#[derive(Clone, Debug)]
struct CommitMarkerContext {
    gwz_commit_id: String,
    workspace_id: String,
    origin_url_hash: Option<String>,
    root_before_head: GitHeadState,
}

impl CommitMarkerContext {
    fn commit_message(&self, message: &str) -> String {
        let mut out = message.trim_end_matches('\n').to_owned();
        out.push_str("\n\nGWZ-Commit-ID: ");
        out.push_str(&self.gwz_commit_id);
        out.push_str("\nGWZ-Workspace-ID: ");
        out.push_str(&self.workspace_id);
        if let Some(hash) = &self.origin_url_hash {
            out.push_str("\nGWZ-Origin-URL-Hash: ");
            out.push_str(hash);
        }
        out
    }
}

fn preflight_marker_path(root: &Path, gwz_commit_id: &str) -> ModelResult<()> {
    let marker_path = artifact::marker_path(root, gwz_commit_id);
    if marker_path.exists() {
        return Err(ModelError::new(
            ErrorCode::InvalidRequest,
            format!("commit marker '{gwz_commit_id}' already exists"),
        ));
    }
    fs::create_dir_all(root.join(artifact::MARKER_DIR)).map_err(|error| {
        ModelError::new(
            ErrorCode::IoError,
            format!("failed to create commit marker directory: {error}"),
        )
    })
}

fn root_origin_url_hash<B: GitBackend>(backend: &B, root: &Path) -> ModelResult<Option<String>> {
    let remotes = backend.remotes(root)?;
    Ok(remotes
        .into_iter()
        .find(|remote| remote.name == "origin")
        .and_then(|remote| remote.url)
        .map(|url| {
            let digest = Sha256::digest(url.trim_end_matches('\n').as_bytes());
            format!("sha256:{digest:x}")
        }))
}

pub(crate) fn new_uuid_v7() -> ModelResult<String> {
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| {
            ModelError::new(
                ErrorCode::InternalError,
                format!("system clock before Unix epoch: {error}"),
            )
        })?
        .as_millis();
    if timestamp_ms > 0xffff_ffff_ffff {
        return Err(ModelError::new(
            ErrorCode::InternalError,
            "current time exceeds UUIDv7 timestamp range",
        ));
    }

    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| {
        ModelError::new(
            ErrorCode::InternalError,
            format!("failed to generate commit marker UUID randomness: {error}"),
        )
    })?;
    let timestamp = timestamp_ms as u64;
    bytes[0] = (timestamp >> 40) as u8;
    bytes[1] = (timestamp >> 32) as u8;
    bytes[2] = (timestamp >> 24) as u8;
    bytes[3] = (timestamp >> 16) as u8;
    bytes[4] = (timestamp >> 8) as u8;
    bytes[5] = timestamp as u8;
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    ))
}

fn selected_marker_targets(selected_members: &[String], root_selected: bool) -> Vec<String> {
    let mut targets = Vec::with_capacity(selected_members.len() + usize::from(root_selected));
    if root_selected {
        targets.push("@root".to_owned());
    }
    targets.extend(selected_members.iter().cloned());
    targets
}

fn marker_member_map<B: GitBackend>(
    backend: &B,
    root: &Path,
    manifest: &ManifestArtifact,
    lock: &artifact::LockArtifact,
    selected: &[String],
) -> ModelResult<BTreeMap<String, ResolvedMemberArtifact>> {
    let selected: BTreeSet<&str> = selected.iter().map(String::as_str).collect();
    let mut members = BTreeMap::new();
    for member in &manifest.members {
        if !member.active && !selected.contains(member.id.as_str()) {
            continue;
        }
        let member_root = root.join(&member.path);
        if member_root.exists() && backend.is_repository(&member_root)? {
            let head = backend.head(&member_root)?;
            let status = backend.status(&member_root)?;
            members.insert(member.id.clone(), resolved_member(member, &head, &status));
        } else if let Some(state) = lock.members.get(&member.id) {
            let mut state = state.clone();
            state.materialized = Some(false);
            members.insert(member.id.clone(), state);
        } else {
            members.insert(
                member.id.clone(),
                ResolvedMemberArtifact {
                    path: member.path.clone(),
                    source_id: Some(member.source_id.clone()),
                    source_kind: member.source_kind,
                    materialized: Some(false),
                    ..ResolvedMemberArtifact::default()
                },
            );
        }
    }
    Ok(members)
}
