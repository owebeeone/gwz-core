use std::path::Path;

use sha2::{Digest, Sha256};

use crate::artifact;
use crate::git::{
    GitBackend, GitCandidateFile, GitMergeAnalysisKind, GitRepositoryState, GitStatus,
};
use crate::model::{ErrorCode, ModelError, ModelResult};
use crate::workspace::WORKSPACE_MANIFEST;

use super::super::plan::PlanningBackend;
use super::super::{MergeBaseline, MergeParticipantPlan, MergeTargetKind};

pub(in crate::workspace_ops::merge) fn preflight_root<P: PlanningBackend>(
    backend: &P,
    root: &Path,
    source: &str,
    baseline: &MergeBaseline,
) -> ModelResult<MergeParticipantPlan> {
    if !root.is_dir() || !backend.is_repository(root).map_err(root_backend_error)? {
        return Err(root_error(
            ErrorCode::MemberNotFound,
            "is not an ordinary Git repository",
        ));
    }
    let head = backend.head(root).map_err(root_backend_error)?;
    if head.is_detached || head.branch.is_none() {
        return Err(root_error(
            ErrorCode::BranchDetachedHead,
            "HEAD is detached",
        ));
    }
    let branch = head.branch.expect("checked above");
    let before = head
        .commit
        .ok_or_else(|| root_error(ErrorCode::BranchUnbornHead, "HEAD is unborn"))?;
    let status = backend.status(root).map_err(root_backend_error)?;
    if dirty(&status) {
        return Err(root_error(
            ErrorCode::DirtyMember,
            "has index or worktree changes",
        ));
    }
    if backend
        .merge_state(root)
        .map_err(root_backend_error)?
        .is_some()
    {
        return Err(root_error(
            ErrorCode::MergeValidationFailed,
            "has a merge in progress",
        ));
    }
    verify_baseline_file(
        backend,
        root,
        &before,
        artifact::LOCK_PATH,
        baseline.lock_commit_sha256.as_deref(),
    )?;
    verify_baseline_file(
        backend,
        root,
        &before,
        WORKSPACE_MANIFEST,
        baseline.manifest_commit_sha256.as_deref(),
    )?;
    let analysis = backend
        .merge_analysis(root, &branch, source)
        .map_err(root_backend_error)?;
    if analysis.target_branch != branch
        || analysis.target_commit != before
        || backend
            .read_ref(root, &format!("refs/heads/{branch}"))
            .map_err(root_backend_error)?
            .as_deref()
            != Some(before.as_str())
    {
        return Err(root_error(
            ErrorCode::MergeDrift,
            "target branch changed during merge preflight",
        ));
    }
    crate::git::merge_loses_nothing(root, &before, &analysis.source_commit)
        .map_err(root_backend_error)?;
    Ok(MergeParticipantPlan {
        target_id: "@root".to_owned(),
        target_kind: MergeTargetKind::Root,
        path: ".".to_owned(),
        target_branch: branch.clone(),
        before_commit: before,
        source_commit: analysis.source_commit,
        analysis: Some(match analysis.kind {
            GitMergeAnalysisKind::UpToDate => crate::MergeAnalysisKind::UpToDate,
            GitMergeAnalysisKind::FastForward => crate::MergeAnalysisKind::FastForward,
            GitMergeAnalysisKind::TrueMerge => crate::MergeAnalysisKind::TrueMerge,
        }),
        prediction_complete: analysis.prediction_complete,
        predicted_conflict_paths: Vec::new(),
        commit_message: format!("Merge {source} into {branch}"),
    })
}

/// A merge of members ends in the root, if one of them `moves` with a commit of the lock. This
/// refuses, before any member moves, what would stop it there. A lock that is staged and not
/// committed is in nobody's way: it is in that commit.
pub(in crate::workspace_ops::merge) fn preflight_unselected_root<B: GitBackend>(
    backend: &B,
    root: &Path,
    baseline: &MergeBaseline,
    moves: bool,
) -> ModelResult<()> {
    let files: Vec<_> = [
        (WORKSPACE_MANIFEST, &baseline.manifest_yaml),
        (artifact::LOCK_PATH, &baseline.lock_yaml),
    ]
    .into_iter()
    .filter_map(|(path, yaml)| {
        let bytes = yaml.as_ref()?.as_bytes().to_vec();
        Some(GitCandidateFile {
            path: path.to_owned(),
            bytes,
        })
    })
    .collect();
    let mut fits = backend
        .index_entries_match_candidate_files(root, &files, &[])
        .map_err(root_backend_error)?;
    if moves {
        if backend.repository_state(root).map_err(root_backend_error)? != GitRepositoryState::Clean
        {
            return Err(root_error(
                ErrorCode::MergeValidationFailed,
                "has a native Git operation in progress",
            ));
        }
        let filesystem = crate::filesystem::make_filesystem();
        let head = baseline.root_head.as_deref();
        match super::super::integrity::capture_baseline(&filesystem, backend, root, head) {
            Ok(_) => {}
            Err(error) if error.code == ErrorCode::MergeDrift => fits = false,
            Err(error) => return Err(root_backend_error(error)),
        }
    }
    if fits {
        return Ok(());
    }
    Err(root_error(
        ErrorCode::DirtyMember,
        "gwz.conf is not as the merge would commit it; commit it in the workspace root first (git status does not show an ignored file, or one that differs only in its line ends)",
    ))
}

fn verify_baseline_file<P: PlanningBackend>(
    backend: &P,
    root: &Path,
    before: &str,
    relative_path: &str,
    expected_sha256: Option<&str>,
) -> ModelResult<()> {
    let bytes = backend
        .read_file_at_commit(root, before, relative_path)
        .map_err(root_backend_error)?
        .ok_or_else(|| {
            root_error(
                ErrorCode::MergeValidationFailed,
                &format!(
                    "before commit does not contain required workspace artifact '{relative_path}'"
                ),
            )
        })?;
    if expected_sha256.is_some_and(|expected| format!("{:x}", Sha256::digest(&bytes)) != expected) {
        return Err(root_error(
            ErrorCode::MergeDrift,
            &format!(
                "workspace artifact '{relative_path}' is not committed at the root before commit"
            ),
        ));
    }
    Ok(())
}

fn dirty(status: &GitStatus) -> bool {
    status.is_dirty
        || status.staged > 0
        || status.unstaged > 0
        || status.untracked > 0
        || status.unresolved > 0
}

fn root_error(code: ErrorCode, detail: &str) -> ModelError {
    ModelError::new(code, detail).with_member("@root", ".")
}

fn root_backend_error(error: ModelError) -> ModelError {
    error.with_member("@root", ".")
}
