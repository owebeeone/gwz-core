use crate::test_backend::{CloneRepo as _, call};
use std::fs;
use std::path::{Path, PathBuf};

use crate::InvocationContext;
use crate::artifact::{read_lock, read_manifest, read_snapshot};
use crate::git::{Git2Backend, GitBackend};
use crate::model::ErrorCode;
use crate::operation::NullSink;

use super::*;

/// Route one raw pathspec the way the command callers do: resolve it into the
/// workspace, then map it to the repo that owns it.
pub(crate) fn route_pathspec(
    root: &Path,
    member_paths: &[String],
    cwd: &Path,
    spec: &str,
) -> crate::model::ModelResult<RoutedPathspec> {
    let relative = workspace_relative_operand(root, cwd, spec)?;
    Ok(route_workspace_path(member_paths, &relative))
}

#[test]
pub(crate) fn path_diagnostics_report_operand_base_candidate_and_allowed_root() {
    let workspace = TempDir::new("diagnostic-workspace");
    let caller = TempDir::new("diagnostic-caller");
    let caller_path = lexical_normalize(caller.path());
    let workspace_path = lexical_normalize(workspace.path());
    handle_create_workspace(create_workspace_request(workspace.path()), "op_create").unwrap();
    let mut meta = request_meta_with_workspace();
    meta.workspace.as_mut().unwrap().root = Some(workspace.path().to_string_lossy().into_owned());
    meta.invocation = Some(InvocationContext {
        caller_cwd: caller.path().to_string_lossy().into_owned(),
    });
    let error = handle_add_existing_repo(
        &Git2Backend::new(),
        workspace.path(),
        crate::AddExistingRepoRequest {
            meta: meta.clone(),
            repository_path: "missing-repo".to_owned(),
            member_path: None,
            member_id: None,
            source_id: None,
        },
        "op_reject",
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::GitCommandFailed);
    for fact in [
        "missing-repo".to_owned(),
        caller_path.display().to_string(),
        caller_path.join("missing-repo").display().to_string(),
        "--root selects the workspace".to_owned(),
    ] {
        assert!(error.message.contains(&fact), "{error:?} lacks {fact}");
    }
    Git2Backend::new().create_repo(caller.path()).unwrap();
    let error = handle_add_existing_repo(
        &Git2Backend::new(),
        workspace.path(),
        crate::AddExistingRepoRequest {
            meta,
            repository_path: ".".to_owned(),
            member_path: None,
            member_id: None,
            source_id: None,
        },
        "op_reject_outside",
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::PathEscape);
    for fact in [
        caller_path.display().to_string(),
        workspace_path.display().to_string(),
        "--root selects the workspace".to_owned(),
    ] {
        assert!(error.message.contains(&fact), "{error:?} lacks {fact}");
    }
    let error = route_pathspec(workspace.path(), &[], caller.path(), "README.md").unwrap_err();
    assert_eq!(error.code, ErrorCode::PathEscape);
    for fact in [
        "README.md".to_owned(),
        caller_path.display().to_string(),
        caller_path.join("README.md").display().to_string(),
        workspace_path.display().to_string(),
    ] {
        assert!(error.message.contains(&fact), "{error:?} lacks {fact}");
    }
}

#[test]
pub(crate) fn local_git_sources_bind_to_the_serialized_caller_but_remotes_do_not() {
    let caller = TempDir::new("git-source-caller");
    let source = resolve_invocation_git_source(caller.path(), "../source").unwrap();
    assert_eq!(
        source,
        lexical_normalize(caller.path())
            .parent()
            .unwrap()
            .join("source")
            .to_string_lossy()
    );
    assert_eq!(
        resolve_invocation_git_source(caller.path(), "git@example.test:org/source.git").unwrap(),
        "git@example.test:org/source.git"
    );
    assert_eq!(
        resolve_invocation_git_source(caller.path(), "https://example.test/org/source.git")
            .unwrap(),
        "https://example.test/org/source.git"
    );
    for kept in ["ftp://h/r", "file:r", "hg::https://h/r", "[::1]:r"] {
        let got = resolve_invocation_git_source(caller.path(), kept).unwrap();
        assert_eq!(got, kept);
    }
    for refused in ["", ":r", "https://", "file:///%ff", "-oProxyCommand=x:r"] {
        let error = resolve_invocation_git_source(caller.path(), refused).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest, "{refused}");
    }
}

#[test]
pub(crate) fn a_default_folder_name_comes_from_the_address() {
    use crate::workspace_ops::handle_init_from_sources::repo_name_from_url;
    // On Windows a drive path may double its slash.
    if cfg!(windows) {
        assert_eq!(repo_name_from_url("C://work/r"), "r");
    }
    for (url, name) in [
        ("https://h/o/r.git", "r"),
        ("git@h:", "h"),
        ("dir/r/.git", "r"),
        ("https://h:port/r", ""),
    ] {
        assert_eq!(repo_name_from_url(url), name, "{url}");
    }
}

#[test]
pub(crate) fn outside_caller_allows_absolute_workspace_operands_but_rejects_relative_ones() {
    let workspace = TempDir::new("pathspec-workspace");
    let caller = TempDir::new("pathspec-caller");
    let absolute = workspace.path().join("README.md");

    let routed = route_pathspec(
        workspace.path(),
        &[],
        caller.path(),
        absolute.to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(routed.member_path, None);
    assert_eq!(routed.pathspec, "README.md");

    let error = route_pathspec(workspace.path(), &[], caller.path(), "README.md").unwrap_err();
    assert_eq!(error.code, ErrorCode::PathEscape);
}

#[test]
pub(crate) fn serialized_invocation_context_overrides_an_unrelated_executor_start() {
    let workspace = TempDir::new("invocation-workspace");
    let caller = workspace.path().join("member");
    fs::create_dir_all(&caller).unwrap();
    let executor = TempDir::new("invocation-executor");
    let meta = crate::RequestMeta {
        request_id: "req_context".to_owned(),
        schema_version: "gwz.protocol/v0".to_owned(),
        invocation: Some(InvocationContext {
            caller_cwd: caller.to_string_lossy().into_owned(),
        }),
        ..Default::default()
    };

    let resolved = resolve_request_workspace_root(executor.path(), &meta).unwrap_err();
    assert_eq!(resolved.code, ErrorCode::WorkspaceNotFound);

    fs::create_dir_all(workspace.path().join("gwz.conf")).unwrap();
    fs::write(workspace.path().join("gwz.conf/gwz.yml"), "workspace: {}\n").unwrap();
    let resolved = resolve_request_workspace_root(executor.path(), &meta).unwrap();
    assert_eq!(resolved, lexical_normalize(workspace.path()));
}

#[test]
pub(crate) fn serialized_context_refuses_relative_caller_and_root() {
    let executor = TempDir::new("invocation-reject");
    let relative_cwd = crate::RequestMeta {
        request_id: "req_relative_cwd".to_owned(),
        schema_version: "gwz.protocol/v0".to_owned(),
        invocation: Some(InvocationContext {
            caller_cwd: "member".to_owned(),
        }),
        ..Default::default()
    };
    assert_eq!(
        invocation_start(executor.path(), &relative_cwd)
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    let relative_root = crate::RequestMeta {
        request_id: "req_relative_root".to_owned(),
        schema_version: "gwz.protocol/v0".to_owned(),
        workspace: Some(crate::WorkspaceRef {
            root: Some("workspace".to_owned()),
            workspace_id: None,
        }),
        invocation: Some(InvocationContext {
            caller_cwd: executor.path().to_string_lossy().into_owned(),
        }),
        ..Default::default()
    };
    assert_eq!(
        resolve_request_workspace_root(executor.path(), &relative_root)
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
}

#[test]
pub(crate) fn create_workspace_writes_empty_manifest_and_lock() {
    let temp = TempDir::new("create-workspace");
    let backend = Git2Backend::new();
    let response =
        handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();

    assert_eq!(
        response.response.meta.aggregate_status,
        crate::AggregateStatus::Ok
    );
    assert!(response.response.members.is_empty());
    assert!(backend.is_repository(temp.path()).unwrap());
    assert!(temp.path().join("gwz.conf/gwz.yml").is_file());
    assert!(temp.path().join("gwz.conf/gwz.lock.yml").is_file());
    assert_eq!(
        fs::read_to_string(temp.path().join(AGENTS_GWZ_PATH)).unwrap(),
        managed_agents_gwz_contents()
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("AGENTS.md")).unwrap(),
        "Read and follow `AGENTS_GWZ.md` before doing any work in this workspace.\n"
    );
    assert!(!temp.path().join("workspace").exists());
    let root_status = backend.status(temp.path()).unwrap();
    assert_eq!(root_status.untracked, 0);
    assert!(
        root_status
            .files
            .iter()
            .any(|file| { file.path == AGENTS_GWZ_PATH && file.index_status == "A" })
    );
    assert!(
        root_status
            .files
            .iter()
            .any(|file| { file.path == "AGENTS.md" && file.index_status == "A" })
    );
    assert!(
        root_status
            .files
            .iter()
            .any(|file| { file.path == "gwz.conf/gwz.yml" && file.index_status == "A" })
    );
    assert!(
        root_status
            .files
            .iter()
            .any(|file| { file.path == "gwz.conf/gwz.lock.yml" && file.index_status == "A" })
    );
    assert_eq!(read_manifest(temp.path()).unwrap().members.len(), 0);
    assert_eq!(read_lock(temp.path()).unwrap().members.len(), 0);
}

#[test]
pub(crate) fn update_workspace_bootstrap_rewrites_trusted_managed_file() {
    let temp = TempDir::new("bootstrap-update");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    fs::write(
        temp.path().join(AGENTS_GWZ_PATH),
        managed_agents_gwz_contents_for_body("# Old GWZ Bootstrap\n"),
    )
    .unwrap();

    let response = handle_update_workspace_bootstrap(
        &backend,
        temp.path(),
        request_meta_with_workspace(),
        "op_bootstrap",
    )
    .unwrap();

    assert_eq!(response.meta.aggregate_status, crate::AggregateStatus::Ok);
    assert_eq!(
        response.meta.message.as_deref(),
        Some("updated workspace agent bootstrap files")
    );
    assert_eq!(
        fs::read_to_string(temp.path().join(AGENTS_GWZ_PATH)).unwrap(),
        managed_agents_gwz_contents()
    );
}

#[test]
pub(crate) fn update_workspace_bootstrap_noops_when_current() {
    let temp = TempDir::new("bootstrap-noop");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();

    let response = handle_update_workspace_bootstrap(
        &backend,
        temp.path(),
        request_meta_with_workspace(),
        "op_bootstrap",
    )
    .unwrap();

    assert_eq!(response.meta.aggregate_status, crate::AggregateStatus::Noop);
    assert_eq!(
        response.meta.message.as_deref(),
        Some("workspace agent bootstrap files already current")
    );
}

#[test]
pub(crate) fn update_workspace_bootstrap_adds_reference_without_replacing_local_agent_rules() {
    let temp = TempDir::new("bootstrap-agent-reference");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    fs::write(
        temp.path().join("AGENTS.md"),
        "# Local rules\n\nKeep this text.\n",
    )
    .unwrap();

    let response = handle_update_workspace_bootstrap(
        &backend,
        temp.path(),
        request_meta_with_workspace(),
        "op_bootstrap",
    )
    .unwrap();

    assert_eq!(response.meta.aggregate_status, crate::AggregateStatus::Ok);
    assert_eq!(
        fs::read_to_string(temp.path().join("AGENTS.md")).unwrap(),
        "# Local rules\n\nKeep this text.\n\nRead and follow `AGENTS_GWZ.md` before doing any work in this workspace.\n"
    );
}

#[test]
pub(crate) fn update_workspace_bootstrap_rejects_untrusted_file_without_force() {
    let temp = TempDir::new("bootstrap-reject");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    fs::write(temp.path().join(AGENTS_GWZ_PATH), "# Local agent notes\n").unwrap();

    let err = handle_update_workspace_bootstrap(
        &backend,
        temp.path(),
        request_meta_with_workspace(),
        "op_bootstrap",
    )
    .unwrap_err();

    assert_eq!(err.code, ErrorCode::PermissionDenied);
    assert_eq!(
        fs::read_to_string(temp.path().join(AGENTS_GWZ_PATH)).unwrap(),
        "# Local agent notes\n"
    );
}

#[test]
pub(crate) fn update_workspace_bootstrap_force_overwrites_untrusted_file() {
    let temp = TempDir::new("bootstrap-force");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    fs::write(temp.path().join(AGENTS_GWZ_PATH), "# Local agent notes\n").unwrap();

    let response = handle_update_workspace_bootstrap(
        &backend,
        temp.path(),
        request_meta_with_force(),
        "op_bootstrap",
    )
    .unwrap();

    assert_eq!(response.meta.aggregate_status, crate::AggregateStatus::Ok);
    assert_eq!(
        fs::read_to_string(temp.path().join(AGENTS_GWZ_PATH)).unwrap(),
        managed_agents_gwz_contents()
    );
}

#[test]
pub(crate) fn create_workspace_rejects_untrusted_bootstrap_file_without_force() {
    let temp = TempDir::new("bootstrap-create-reject");
    fs::write(temp.path().join(AGENTS_GWZ_PATH), "# Local agent notes\n").unwrap();

    let err =
        handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap_err();

    assert_eq!(err.code, ErrorCode::PermissionDenied);
    assert!(!temp.path().join("gwz.conf/gwz.yml").exists());
    assert_eq!(
        fs::read_to_string(temp.path().join(AGENTS_GWZ_PATH)).unwrap(),
        "# Local agent notes\n"
    );
}

#[test]
pub(crate) fn create_workspace_rejects_existing_and_nested_workspaces() {
    let temp = TempDir::new("reject-workspace");
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();

    assert_eq!(
        handle_create_workspace(create_workspace_request(temp.path()), "op_create")
            .unwrap_err()
            .code,
        ErrorCode::WorkspaceAlreadyExists
    );

    let child = temp.path().join("repos/child");
    fs::create_dir_all(&child).unwrap();
    assert_eq!(
        handle_create_workspace(create_workspace_request(&child), "op_create")
            .unwrap_err()
            .code,
        ErrorCode::NestedWorkspace
    );
}

#[test]
pub(crate) fn create_repo_writes_manifest_lock_and_empty_git_repo() {
    let temp = TempDir::new("create-repo");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();

    let response = handle_create_repo(
        &backend,
        temp.path(),
        create_repo_request("repos/app", None, None),
        "op_repo",
    )
    .unwrap();

    let member = response.response.members.single();
    assert_eq!(member.status, crate::MemberStatus::Ok);
    assert_eq!(member.state.as_ref().unwrap().member_id, "mem_app");
    assert_eq!(member.state.as_ref().unwrap().commit, None);
    assert_eq!(
        member.state.as_ref().unwrap().branch,
        Some("main".to_owned())
    );
    assert!(
        backend
            .is_repository(&temp.path().join("repos/app"))
            .unwrap()
    );

    let manifest = read_manifest(temp.path()).unwrap();
    assert_eq!(manifest.members.len(), 1);
    assert_eq!(manifest.members[0].id, "mem_app");
    assert_eq!(manifest.members[0].source_id, "src_app");
    assert_eq!(
        manifest.members[0]
            .desired
            .as_ref()
            .and_then(|desired| desired.local_only),
        Some(true)
    );

    let lock = read_lock(temp.path()).unwrap();
    let locked = lock.members.get("mem_app").unwrap();
    assert_eq!(locked.commit, None);
    assert_eq!(locked.branch, Some("main".to_owned()));
    assert_eq!(locked.dirty, Some(false));
    assert_eq!(locked.materialized, Some(true));
}

#[test]
fn manifest_writers_refuse_contention_before_read_modify_write() {
    let temp = TempDir::new("manifest-writer-lock");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    let existing = temp.path().join("repos/existing");
    backend.create_repo(&existing).unwrap();
    let before_manifest = read_manifest(temp.path()).unwrap();
    let before_lock = read_lock(temp.path()).unwrap();
    let _held = crate::operation::WorkspaceMutatorLock::acquire(temp.path()).unwrap();

    let create_error = handle_create_repo(
        &backend,
        temp.path(),
        create_repo_request("repos/new", None, None),
        "op_create_contended",
    )
    .unwrap_err();
    assert_eq!(create_error.code, ErrorCode::UnsupportedOperation);
    assert!(!temp.path().join("repos/new").exists());

    let add_error = handle_add_existing_repo(
        &backend,
        temp.path(),
        crate::AddExistingRepoRequest {
            meta: request_meta_with_workspace(),
            repository_path: existing.to_string_lossy().into_owned(),
            member_path: None,
            member_id: None,
            source_id: None,
        },
        "op_add_contended",
    )
    .unwrap_err();
    assert_eq!(add_error.code, ErrorCode::UnsupportedOperation);

    let sync_error = handle_repo_sync(
        &backend,
        temp.path(),
        crate::RepoSyncRequest {
            private: None,
            meta: request_meta_with_workspace(),
        },
        "op_sync_contended",
    )
    .unwrap_err();
    assert_eq!(sync_error.code, ErrorCode::UnsupportedOperation);

    assert_eq!(read_manifest(temp.path()).unwrap(), before_manifest);
    assert_eq!(read_lock(temp.path()).unwrap(), before_lock);
}

#[test]
pub(crate) fn add_existing_repo_records_current_git_state_and_remotes_without_reclone() {
    let temp = TempDir::new("add-existing");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    let repo_path = temp.path().join("repos/existing");
    backend.create_repo(&repo_path).unwrap();
    let commit = commit_file(&repo_path, "README.md", "one", "initial", &[]).unwrap();
    backend
        .add_remote(&repo_path, "origin", "file:///tmp/existing.git")
        .unwrap();
    fs::write(repo_path.join("README.md"), "dirty").unwrap();

    let response = handle_add_existing_repo(
        &backend,
        temp.path(),
        crate::AddExistingRepoRequest {
            meta: request_meta_with_workspace(),
            repository_path: repo_path.to_string_lossy().into_owned(),
            member_path: None,
            member_id: None,
            source_id: None,
        },
        "op_add",
    )
    .unwrap();

    let member = response.response.members.single();
    assert_eq!(member.member_path, "repos/existing");
    assert_eq!(member.state.as_ref().unwrap().commit, Some(commit.clone()));
    assert_eq!(member.state.as_ref().unwrap().dirty, Some(true));
    assert!(repo_path.join(".git").is_dir());

    let manifest = read_manifest(temp.path()).unwrap();
    assert_eq!(
        manifest.members[0].remotes[0].url,
        "file:///tmp/existing.git"
    );
    let locked = read_lock(temp.path())
        .unwrap()
        .members
        .get("mem_existing")
        .cloned()
        .unwrap();
    assert_eq!(locked.commit, Some(commit));
    assert_eq!(locked.dirty, Some(true));
}

#[test]
pub(crate) fn add_existing_repo_accepts_relative_path_inside_workspace() {
    let temp = TempDir::new("add-existing-relative");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    let repo_path = temp.path().join("local-repo");
    backend.create_repo(&repo_path).unwrap();
    commit_file(&repo_path, "README.md", "one", "initial", &[]).unwrap();
    let start = temp.path().join("gwz.conf");

    let response = handle_add_existing_repo(
        &backend,
        &start,
        crate::AddExistingRepoRequest {
            meta: request_meta_with_workspace(),
            repository_path: "../local-repo".to_owned(),
            member_path: None,
            member_id: None,
            source_id: None,
        },
        "op_add",
    )
    .unwrap();

    assert_eq!(response.response.members.single().member_path, "local-repo");
    let manifest = read_manifest(temp.path()).unwrap();
    assert_eq!(manifest.members[0].path, "local-repo");
}

#[test]
pub(crate) fn repo_sync_refreshes_existing_member_remotes_without_rewriting_lock() {
    let temp = TempDir::new("repo-sync");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    handle_create_repo(
        &backend,
        temp.path(),
        create_repo_request("repos/app", None, None),
        "op_repo",
    )
    .unwrap();
    let repo_path = temp.path().join("repos/app");
    let original_lock = read_lock(temp.path()).unwrap();
    let commit = commit_file(&repo_path, "README.md", "one", "initial", &[]).unwrap();
    backend
        .add_remote(&repo_path, "origin", "git@example.invalid:org/app.git")
        .unwrap();

    let response = handle_repo_sync(
        &backend,
        temp.path(),
        crate::RepoSyncRequest {
            private: None,
            meta: crate::RequestMeta {
                selection: Some(crate::Selection {
                    paths: vec!["repos/app".to_owned()],
                    ..Default::default()
                }),
                ..request_meta_with_workspace()
            },
        },
        "op_repo_sync",
    )
    .unwrap();

    assert_eq!(
        response.response.meta.aggregate_status,
        crate::AggregateStatus::Ok
    );
    let member = response.response.members.single();
    assert_eq!(member.status, crate::MemberStatus::Ok);
    assert_eq!(member.state.as_ref().unwrap().commit, Some(commit));
    assert_eq!(
        member.state.as_ref().unwrap().remotes[0].url,
        "git@example.invalid:org/app.git"
    );

    let manifest = read_manifest(temp.path()).unwrap();
    assert_eq!(manifest.members[0].remotes.len(), 1);
    assert_eq!(manifest.members[0].remotes[0].name, "origin");
    assert!(manifest.members[0].remotes[0].fetch);
    assert!(manifest.members[0].remotes[0].push);
    assert_eq!(
        manifest.members[0]
            .desired
            .as_ref()
            .and_then(|desired| desired.branch.as_deref()),
        Some("main")
    );
    assert_eq!(
        manifest.members[0]
            .desired
            .as_ref()
            .and_then(|desired| desired.local_only),
        None
    );
    assert_eq!(read_lock(temp.path()).unwrap(), original_lock);

    fs::write(repo_path.join("preserved.txt"), "keep this work\n").unwrap();
    let noop = handle_repo_sync(
        &backend,
        temp.path(),
        crate::RepoSyncRequest {
            private: None,
            meta: crate::RequestMeta {
                selection: Some(crate::Selection {
                    paths: vec!["repos/app".to_owned()],
                    ..Default::default()
                }),
                ..request_meta_with_workspace()
            },
        },
        "op_repo_sync_noop",
    )
    .unwrap();
    assert_eq!(
        noop.response.meta.aggregate_status,
        crate::AggregateStatus::Noop
    );
    assert_eq!(
        noop.response.meta.message.as_deref(),
        Some(
            "Repository metadata already matches local Git configuration; sync does not change worktree contents."
        )
    );
    assert!(repo_path.join("preserved.txt").is_file());
    assert!(
        noop.response
            .members
            .single()
            .lock_difference_reasons
            .as_ref()
            .is_some_and(|reasons| reasons.contains(&crate::LockDifferenceReason::DirtyWorktree))
    );
}

#[test]
pub(crate) fn repo_sync_dry_run_plans_without_mutating_manifest() {
    let temp = TempDir::new("repo-sync-dry-run");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    handle_create_repo(
        &backend,
        temp.path(),
        create_repo_request("repos/app", None, None),
        "op_repo",
    )
    .unwrap();
    let repo_path = temp.path().join("repos/app");
    commit_file(&repo_path, "README.md", "one", "initial", &[]).unwrap();
    backend
        .add_remote(&repo_path, "origin", "git@example.invalid:org/app.git")
        .unwrap();
    let original_manifest = read_manifest(temp.path()).unwrap();

    let response = handle_repo_sync(
        &backend,
        temp.path(),
        crate::RepoSyncRequest {
            private: None,
            meta: crate::RequestMeta {
                dry_run: Some(true),
                selection: Some(crate::Selection {
                    paths: vec!["repos/app".to_owned()],
                    ..Default::default()
                }),
                ..request_meta_with_workspace()
            },
        },
        "op_repo_sync",
    )
    .unwrap();

    assert_eq!(
        response.response.meta.aggregate_status,
        crate::AggregateStatus::Accepted
    );
    let member = response.response.members.single();
    assert_eq!(member.status, crate::MemberStatus::Planned);
    assert_eq!(
        member.planned.as_ref().unwrap().action,
        crate::PlannedAction::WriteManifest
    );
    assert_eq!(read_manifest(temp.path()).unwrap(), original_manifest);
}

#[test]
pub(crate) fn init_from_sources_derives_default_paths_and_rejects_collisions() {
    let temp = TempDir::new("init-sources");
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();

    let backend = Git2Backend::new();
    let response = handle_init_from_sources(
        &backend,
        &call(),
        temp.path(),
        crate::InitFromSourcesRequest {
            meta: request_meta(),
            workspace_root: temp.path().to_string_lossy().into_owned(),
            sources: vec![
                crate::SourceUrl {
                    url: "git@github.com:org/repo-a.git".to_owned(),
                    path: None,
                    remote_name: None,
                    branch: None,
                },
                crate::SourceUrl {
                    url: "https://github.com/org/repo-b".to_owned(),
                    path: None,
                    remote_name: Some("github".to_owned()),
                    branch: Some("main".to_owned()),
                },
            ],
            target: None,
            workspace_id: Some("ws_ops".to_owned()),
        },
        "op_init",
        &NullSink,
    )
    .unwrap();

    assert_eq!(response.response.members[0].member_path, "repo-a");
    assert_eq!(response.response.members[1].member_path, "repo-b");
    assert_eq!(
        response.response.members[0]
            .planned
            .as_ref()
            .unwrap()
            .action,
        crate::PlannedAction::Clone
    );

    let collision = handle_init_from_sources(
        &backend,
        &call(),
        temp.path(),
        crate::InitFromSourcesRequest {
            meta: request_meta(),
            workspace_root: temp.path().to_string_lossy().into_owned(),
            sources: vec![
                crate::SourceUrl {
                    url: "https://example.invalid/dup.git".to_owned(),
                    path: None,
                    remote_name: None,
                    branch: None,
                },
                crate::SourceUrl {
                    url: "ssh://example.invalid/dup".to_owned(),
                    path: None,
                    remote_name: None,
                    branch: None,
                },
            ],
            target: None,
            workspace_id: Some("ws_ops".to_owned()),
        },
        "op_init",
        &NullSink,
    )
    .unwrap_err();
    assert_eq!(collision.code, ErrorCode::PathCollision);
}

#[test]
pub(crate) fn snapshot_write_selected_member_records_with_attribution() {
    let temp = TempDir::new("snapshot-tag");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    handle_create_repo(
        &backend,
        temp.path(),
        create_repo_request("repos/app", None, None),
        "op_repo",
    )
    .unwrap();
    let lock_before = read_lock(temp.path()).unwrap();

    let snapshot_response = handle_snapshot(
        &backend,
        temp.path(),
        crate::SnapshotRequest {
            meta: request_meta_with_actor_selection("agent://tester", &["mem_app"]),
            snapshot_id: "snap_one".to_owned(),
            source: None,
        },
        "op_snapshot",
    )
    .unwrap();

    assert_eq!(
        snapshot_response.response.members.single().member_id,
        "mem_app"
    );
    let snapshot = read_snapshot(temp.path(), "snap_one").unwrap();
    assert_eq!(snapshot.created_by.actor_id, "agent://tester");
    assert_eq!(snapshot.selected_members, vec!["mem_app"]);
    assert!(snapshot.members.contains_key("mem_app"));
    assert_eq!(read_lock(temp.path()).unwrap(), lock_before);
}

#[test]
pub(crate) fn snapshot_rejects_a_duplicate_id() {
    // F13: snapshot must refuse to overwrite an existing snapshot id, like `tag` does.
    let temp = TempDir::new("snapshot-dup");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    handle_create_repo(
        &backend,
        temp.path(),
        create_repo_request("repos/app", None, None),
        "op_repo",
    )
    .unwrap();
    let request = || crate::SnapshotRequest {
        meta: request_meta_with_actor_selection("agent://tester", &["mem_app"]),
        snapshot_id: "snap_dup".to_owned(),
        source: None,
    };
    handle_snapshot(&backend, temp.path(), request(), "op_snap1").unwrap();
    let err = handle_snapshot(&backend, temp.path(), request(), "op_snap2").unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
}

#[test]
pub(crate) fn snapshot_records_observed_dirty_state_not_stale_lock() {
    let temp = TempDir::new("snapshot-observe");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    let fixture = RemoteFixture::new("snap-dirty-source");
    let commit = fixture.commit_and_push("README.md", "one", "initial", &backend);
    write_materialize_fixture(temp.path(), fixture.remote_url(), &commit);
    backend
        .clone_repo(
            &call(),
            fixture.remote_url(),
            &temp.path().join("repos/app"),
        )
        .unwrap();
    // Dirty the tracked worktree AFTER the lock was recorded (lock says clean).
    std::fs::write(temp.path().join("repos/app/README.md"), "dirty").unwrap();

    let response = handle_snapshot(
        &backend,
        temp.path(),
        crate::SnapshotRequest {
            meta: request_meta_with_actor_selection("agent://tester", &["mem_app"]),
            snapshot_id: "snap_dirty".to_owned(),
            source: None,
        },
        "op_snapshot",
    )
    .unwrap();
    assert_eq!(response.response.members.single().member_id, "mem_app");

    // F3: the snapshot records the OBSERVED dirty worktree, not the stale clean
    // lock (the fixture lock records dirty=false).
    let snapshot = read_snapshot(temp.path(), "snap_dirty").unwrap();
    assert_eq!(snapshot.members["mem_app"].dirty, Some(true));
}

#[test]
pub(crate) fn snapshot_dry_run_writes_no_artifact_and_leaves_the_tree_byte_identical() {
    let temp = TempDir::new("snapshot-dry-run");
    let backend = Git2Backend::new();
    let _fixture = init_one_member_workspace(temp.path(), &backend, "snapshot-dry-run-source");
    let member_root = temp.path().join("remote");
    let request = |dry_run: bool| crate::SnapshotRequest {
        meta: crate::RequestMeta {
            dry_run: dry_run.then_some(true),
            ..request_meta()
        },
        snapshot_id: "snap_dry".to_owned(),
        source: None,
    };

    let snapshot_path = crate::artifact::snapshot_path(temp.path(), "snap_dry").unwrap();
    let lock_path = temp.path().join(crate::artifact::LOCK_PATH);
    let manifest_path = temp.path().join(crate::workspace::WORKSPACE_MANIFEST);
    let lock_bytes = fs::read(&lock_path).unwrap();
    let manifest_bytes = fs::read(&manifest_path).unwrap();
    let porcelain = conf_porcelain(&backend, temp.path());
    let member_head = backend.head(&member_root).unwrap();

    let response =
        handle_snapshot(&backend, temp.path(), request(true), "op_snapshot_dry").unwrap();

    assert_eq!(
        response.response.meta.aggregate_status,
        crate::AggregateStatus::Ok
    );
    assert!(
        response.response.members.is_empty(),
        "dry run reports no rows"
    );
    assert!(!snapshot_path.exists(), "no snapshot artifact");
    assert_eq!(fs::read(&lock_path).unwrap(), lock_bytes, "lock bytes");
    assert_eq!(
        fs::read(&manifest_path).unwrap(),
        manifest_bytes,
        "manifest bytes"
    );
    assert_eq!(
        conf_porcelain(&backend, temp.path()),
        porcelain,
        "root status"
    );
    assert_eq!(
        backend.head(&member_root).unwrap(),
        member_head,
        "member HEAD"
    );

    // The same request without --dry-run does write it: the dry run really skipped work.
    handle_snapshot(&backend, temp.path(), request(false), "op_snapshot").unwrap();
    assert!(snapshot_path.exists(), "the real run writes the snapshot");
}

#[test]
pub(crate) fn capture_adopts_observed_state_into_lock_without_mutating() {
    let temp = TempDir::new("capture");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    let fixture = RemoteFixture::new("capture-source");
    let first = fixture.commit_and_push("README.md", "one", "initial", &backend);
    write_materialize_fixture(temp.path(), fixture.remote_url(), &first);
    backend
        .clone_repo(
            &call(),
            fixture.remote_url(),
            &temp.path().join("repos/app"),
        )
        .unwrap();
    // Developer advances the member past the lock with a local commit.
    let first_oid = git2::Oid::from_str(&first).unwrap();
    let second = commit_file(
        &temp.path().join("repos/app"),
        "README.md",
        "two",
        "second",
        &[first_oid],
    )
    .unwrap();
    assert_eq!(
        read_lock(temp.path()).unwrap().members["mem_app"].commit,
        Some(first)
    );

    let response = handle_capture(
        &backend,
        temp.path(),
        crate::CaptureRequest {
            meta: request_meta_with_actor_selection("agent://tester", &["mem_app"]),
        },
        "op_capture",
    )
    .unwrap();

    // The lock now records the OBSERVED commit; the worktree is untouched.
    assert_eq!(
        read_lock(temp.path()).unwrap().members["mem_app"].commit,
        Some(second.clone())
    );
    assert_eq!(
        backend.head(&temp.path().join("repos/app")).unwrap().commit,
        Some(second)
    );
    assert_eq!(response.response.members.single().member_id, "mem_app");
}

#[test]
pub(crate) fn capture_dry_run_leaves_the_lock_and_boundary_byte_identical() {
    let temp = TempDir::new("capture-dry-run");
    let backend = Git2Backend::new();
    let _fixture = init_one_member_workspace(temp.path(), &backend, "capture-dry-run-source");
    let member_root = temp.path().join("remote");
    // Advance the member past the lock, so a real capture would rewrite it.
    fs::write(member_root.join("work.txt"), "data\n").unwrap();
    backend.stage_paths(&member_root, &["work.txt"]).unwrap();
    backend.commit(&member_root, "advance", false).unwrap();
    let advanced = backend.head(&member_root).unwrap().commit;
    assert_ne!(
        read_lock(temp.path()).unwrap().members["mem_remote"].commit,
        advanced,
        "the lock lags the member, so capture has work to do"
    );

    let lock_path = temp.path().join(crate::artifact::LOCK_PATH);
    let exclude_path = temp.path().join(".git/info/exclude");
    let lock_bytes = fs::read(&lock_path).unwrap();
    let exclude_before = fs::read(&exclude_path).ok();
    let porcelain = conf_porcelain(&backend, temp.path());

    let response = handle_capture(
        &backend,
        temp.path(),
        crate::CaptureRequest {
            meta: crate::RequestMeta {
                dry_run: Some(true),
                ..request_meta()
            },
        },
        "op_capture_dry",
    )
    .unwrap();

    assert_eq!(
        response.response.meta.aggregate_status,
        crate::AggregateStatus::Ok
    );
    assert!(
        response.response.members.is_empty(),
        "dry run reports no rows"
    );
    assert_eq!(fs::read(&lock_path).unwrap(), lock_bytes, "lock bytes");
    assert_eq!(
        fs::read(&exclude_path).ok(),
        exclude_before,
        ".git/info/exclude"
    );
    assert_eq!(
        conf_porcelain(&backend, temp.path()),
        porcelain,
        "root status"
    );

    // The real run does adopt the advanced commit.
    handle_capture(
        &backend,
        temp.path(),
        crate::CaptureRequest {
            meta: request_meta(),
        },
        "op_capture",
    )
    .unwrap();
    assert_eq!(
        read_lock(temp.path()).unwrap().members["mem_remote"].commit,
        advanced
    );
}

#[test]
pub(crate) fn creating_a_duplicate_git_tag_is_idempotent() {
    let temp = TempDir::new("tag-errors");
    let backend = Git2Backend::new();
    let _fixture = init_one_member_workspace(temp.path(), &backend, "tag-errors-source");
    let request = crate::TagRequest {
        meta: request_meta(),
        op: crate::TagOp::Create,
        name: Some("release-one".to_owned()),
        message: None,
        signed: None,
        remote: None,
        all: None,
    };
    handle_tag(&backend, &call(), temp.path(), request.clone(), "op_tag").unwrap();
    // A second create is an idempotent no-op (members already carrying the tag are skipped),
    // not an error — the duplicate guard lives in the handler, ahead of the primitive.
    handle_tag(&backend, &call(), temp.path(), request, "op_tag").unwrap();
}

#[test]
pub(crate) fn clone_workspace_rejects_url_that_is_not_a_workspace() {
    let temp = TempDir::new("clone-non-workspace");
    let backend = Git2Backend::new();
    let fixture = RemoteFixture::new("clone-non-workspace-source");
    fixture.commit_and_push("README.md", "one", "initial", &backend);
    let target = temp.path().join("clone");

    let err = handle_clone_workspace(
        &backend,
        &call(),
        request_meta(),
        fixture.remote_url(),
        target.to_str().unwrap(),
        "op_clone",
        &NullSink,
    )
    .unwrap_err();

    assert_eq!(err.code, ErrorCode::WorkspaceNotFound);
}

const CLAUDE_SETTINGS: &str = ".claude/settings.json";

#[test]
pub(crate) fn create_workspace_writes_the_banner_marker_and_claude_deny_rule() {
    // The four layers as a workspace actually receives them.
    let temp = TempDir::new("conf-defence-create");
    let backend = Git2Backend::new();

    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();

    // Layer 1: the manifest carries the banner and still parses. The lock deliberately
    // does not — the merge v1 lane re-renders it through a comment-stripping value round
    // trip and then demands byte equality with the baseline it read off disk.
    let manifest_text =
        fs::read_to_string(temp.path().join(crate::workspace::WORKSPACE_MANIFEST)).unwrap();
    assert!(
        manifest_text.starts_with(crate::artifact::CONF_BANNER),
        "gwz.yml lost its banner: {manifest_text}"
    );
    assert!(manifest_text.contains("gwz repo <add|clone|create|detach|attach|sync>"));
    assert!(
        !fs::read_to_string(temp.path().join(crate::artifact::LOCK_PATH))
            .unwrap()
            .starts_with('#')
    );
    read_manifest(temp.path()).unwrap();
    read_lock(temp.path()).unwrap();

    // Layer 2: the workspace is enrolled and verifies.
    assert_eq!(
        crate::artifact::inspect_conf_integrity(temp.path()),
        crate::artifact::ConfIntegrityVerdict::Verified
    );

    // Layer 3: the deny rule is emitted.
    assert_eq!(
        fs::read_to_string(temp.path().join(CLAUDE_SETTINGS)).unwrap(),
        "{\n  \"permissions\": {\n    \"deny\": [\n      \"Edit(/gwz.conf/**)\"\n    ]\n  }\n}\n"
    );

    // Layer 4: the emitted agent brief carries the merged Workspace Integrity section.
    let brief = fs::read_to_string(temp.path().join(AGENTS_GWZ_PATH)).unwrap();
    assert!(brief.contains("Direct text-based edits to `gwz.conf/` are strictly forbidden"));
    assert!(brief.contains("refuses any structural command"));
    assert!(brief.contains("There is no rename or move verb."));
    assert!(!brief.contains("gwz repo rename"));
    assert!(!brief.contains("gwz repo move"));

    // Both the marker and the settings file are staged, so git moves them with the conf
    // files they vouch for — that is what makes pull/checkout/branch-switch pass.
    let staged = backend.status(temp.path()).unwrap();
    for relative in [crate::artifact::CONF_INTEGRITY_MARKER_PATH, CLAUDE_SETTINGS] {
        assert!(
            staged
                .files
                .iter()
                .any(|file| file.path == relative && file.index_status == "A"),
            "{relative} was not staged: {:?}",
            staged.files
        );
    }
}

#[test]
pub(crate) fn hand_editing_the_manifest_refuses_commands_until_force_accepts_it() {
    let temp = TempDir::new("conf-defence-refuse");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    handle_create_repo(
        &backend,
        temp.path(),
        create_repo_request("repos/app", None, None),
        "op_repo",
    )
    .unwrap();

    // An agent "renames" a member by editing the manifest — the incident this defends.
    let manifest_path = temp.path().join(crate::workspace::WORKSPACE_MANIFEST);
    fs::write(
        &manifest_path,
        fs::read_to_string(&manifest_path)
            .unwrap()
            .replace("repos/app", "repos/renamed"),
    )
    .unwrap();

    let error = handle_create_repo(
        &backend,
        temp.path(),
        create_repo_request("repos/other", None, None),
        "op_repo_blocked",
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::PermissionDenied);
    assert!(error.message.contains(crate::workspace::WORKSPACE_MANIFEST));
    assert!(error.message.contains("gwz init --update --force"));
    assert!(!temp.path().join("repos/other").exists());

    // The one sanctioned acceptance path re-blesses what is on disk.
    let accepted = handle_update_workspace_bootstrap(
        &backend,
        temp.path(),
        request_meta_with_force(),
        "op_accept",
    )
    .unwrap();
    assert!(
        accepted
            .meta
            .message
            .as_deref()
            .unwrap()
            .contains("accepted the current on-disk gwz.conf state")
    );

    // ... and commands work again.
    handle_create_repo(
        &backend,
        temp.path(),
        create_repo_request("repos/other", None, None),
        "op_repo_ok",
    )
    .unwrap();
    assert_eq!(
        read_manifest(temp.path()).unwrap().members[0].path,
        "repos/renamed"
    );
}

#[test]
pub(crate) fn a_pre_upgrade_workspace_is_adopted_by_bootstrap_update_not_refused() {
    // Grandfathering: strip the marker to model every workspace that predates it, then
    // hand-edit the conf. Nothing may refuse, and `gwz init --update` enrols it.
    let temp = TempDir::new("conf-defence-grandfather");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    fs::remove_file(
        temp.path()
            .join(crate::artifact::CONF_INTEGRITY_MARKER_PATH),
    )
    .unwrap();
    let manifest_path = temp.path().join(crate::workspace::WORKSPACE_MANIFEST);
    fs::write(
        &manifest_path,
        fs::read_to_string(&manifest_path)
            .unwrap()
            .replace("ws_ops", "ws_ops2"),
    )
    .unwrap();

    // No marker, no refusal — a pre-upgrade workspace keeps working untouched.
    read_manifest(temp.path()).unwrap();

    let response = handle_update_workspace_bootstrap(
        &backend,
        temp.path(),
        crate::RequestMeta {
            workspace: None,
            ..request_meta()
        },
        "op_adopt",
    )
    .unwrap();

    assert!(
        response
            .meta
            .message
            .as_deref()
            .unwrap()
            .starts_with("workspace agent bootstrap files")
    );
    assert_eq!(
        crate::artifact::inspect_conf_integrity(temp.path()),
        crate::artifact::ConfIntegrityVerdict::Verified
    );
    assert!(
        backend
            .status(temp.path())
            .unwrap()
            .files
            .iter()
            .any(|file| file.path == crate::artifact::CONF_INTEGRITY_MARKER_PATH)
    );
}

#[test]
pub(crate) fn bootstrap_update_merges_into_an_existing_claude_settings_file() {
    let temp = TempDir::new("conf-defence-settings-merge");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    fs::write(
        temp.path().join(CLAUDE_SETTINGS),
        "{\"permissions\": {\"deny\": [\"Read(./.env)\"]}}",
    )
    .unwrap();

    handle_update_workspace_bootstrap(
        &backend,
        temp.path(),
        request_meta_with_workspace(),
        "op_settings",
    )
    .unwrap();

    let merged = fs::read_to_string(temp.path().join(CLAUDE_SETTINGS)).unwrap();
    assert!(merged.contains("\"Read(./.env)\""), "{merged}");
    assert!(merged.contains("\"Edit(/gwz.conf/**)\""), "{merged}");
}

#[test]
pub(crate) fn an_unparseable_claude_settings_file_warns_and_is_left_alone() {
    let temp = TempDir::new("conf-defence-settings-broken");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    let broken = "{\"permissions\": {\"deny\": [\n";
    fs::write(temp.path().join(CLAUDE_SETTINGS), broken).unwrap();

    let response = handle_update_workspace_bootstrap(
        &backend,
        temp.path(),
        request_meta_with_workspace(),
        "op_settings_broken",
    )
    .unwrap();

    assert!(
        response
            .meta
            .message
            .as_deref()
            .unwrap()
            .contains("left .claude/settings.json untouched"),
        "{:?}",
        response.meta.message
    );
    assert_eq!(
        fs::read_to_string(temp.path().join(CLAUDE_SETTINGS)).unwrap(),
        broken
    );
}

/// `git status --porcelain`-shaped view of the workspace root.
fn conf_porcelain(backend: &Git2Backend, root: &Path) -> Vec<String> {
    let mut lines: Vec<String> = backend
        .status(root)
        .unwrap()
        .files
        .iter()
        .map(|file| {
            format!(
                "{}{} {}",
                file.index_status, file.worktree_status, file.path
            )
        })
        .collect();
    lines.sort();
    lines
}

/// Commit everything in the root repo, the way a real workspace carries gwz.conf.
fn commit_workspace(root: &Path) {
    let repo = git2::Repository::open(root).unwrap();
    let mut index = repo.index().unwrap();
    index
        .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
        .unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let signature = git2::Signature::now("GWZ Test", "gwz@example.invalid").unwrap();
    let parents: Vec<_> = repo
        .head()
        .ok()
        .and_then(|head| head.target())
        .into_iter()
        .map(|id| repo.find_commit(id).unwrap())
        .collect();
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "workspace",
        &tree,
        &parents.iter().collect::<Vec<_>>(),
    )
    .unwrap();
}

#[test]
pub(crate) fn a_dry_run_repo_command_refuses_a_hand_edit_without_touching_the_tree() {
    // [P1-1] Dry-run purity through the real handler: a dry run must report the refusal
    // the real run would raise, and leave the worktree byte-identical while doing it.
    let temp = TempDir::new("conf-defence-dry-run");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    commit_workspace(temp.path());
    let manifest_path = temp.path().join(crate::workspace::WORKSPACE_MANIFEST);
    fs::write(
        &manifest_path,
        fs::read_to_string(&manifest_path)
            .unwrap()
            .replace("ws_ops", "ws_typed"),
    )
    .unwrap();
    let before = conf_porcelain(&backend, temp.path());

    let error = handle_create_repo(
        &backend,
        temp.path(),
        crate::CreateRepoRequest {
            meta: crate::RequestMeta {
                dry_run: Some(true),
                ..request_meta_with_workspace()
            },
            ..create_repo_request("repos/app", None, None)
        },
        "op_repo_dry",
    )
    .unwrap_err();

    assert_eq!(error.code, ErrorCode::PermissionDenied);
    assert_eq!(conf_porcelain(&backend, temp.path()), before);
}

#[test]
pub(crate) fn branch_and_stash_dry_runs_refuse_a_hand_edit_too() {
    // Verification NF-1: these two handlers wrapped the gate in
    // `if _guard.is_some()`, and a mutate dry run holds no guard — so
    // `branch --create --dry-run` and `stash push --dry-run` returned Ok
    // over a real hand edit while their real runs refused. The gate now
    // conditions on the op (List stays ungated so a damaged workspace
    // remains inspectable); a dry run refuses and touches nothing.
    let temp = TempDir::new("conf-defence-nf1");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    commit_workspace(temp.path());
    let manifest_path = temp.path().join(crate::workspace::WORKSPACE_MANIFEST);
    fs::write(
        &manifest_path,
        fs::read_to_string(&manifest_path)
            .unwrap()
            .replace("ws_ops", "ws_typed"),
    )
    .unwrap();
    let before = conf_porcelain(&backend, temp.path());
    let dry_meta = crate::RequestMeta {
        dry_run: Some(true),
        ..request_meta_with_workspace()
    };

    let branch_error = handle_branch(
        &backend,
        temp.path(),
        crate::BranchRequest {
            meta: dry_meta.clone(),
            op: crate::BranchOp::Create,
            name: Some("feature/nf1".into()),
            ..Default::default()
        },
        "op_branch_dry",
    )
    .unwrap_err();
    let stash_error = handle_stash(
        &backend,
        temp.path(),
        crate::StashRequest {
            meta: dry_meta,
            op: crate::StashOp::Push,
            ..Default::default()
        },
        "op_stash_dry",
    )
    .unwrap_err();

    assert_eq!(branch_error.code, ErrorCode::PermissionDenied);
    assert_eq!(stash_error.code, ErrorCode::PermissionDenied);
    assert_eq!(conf_porcelain(&backend, temp.path()), before);

    // List stays ungated on the same damaged workspace, by design: it gets
    // PAST the conf gate (no PermissionDenied) and fails only on the
    // workspace-id validation this fixture's hand edit happens to break —
    // the inspection path itself was not refused.
    let list_error = handle_branch(
        &backend,
        temp.path(),
        crate::BranchRequest {
            meta: request_meta_with_workspace(),
            op: crate::BranchOp::List,
            ..Default::default()
        },
        "op_branch_list",
    )
    .unwrap_err();
    assert_eq!(list_error.code, ErrorCode::WorkspaceNotFound);
    assert_ne!(list_error.code, ErrorCode::PermissionDenied);
}

#[test]
pub(crate) fn a_dry_run_over_a_git_side_rewrite_reconciles_nothing() {
    // [P1-1] The reviewer's probe: a stale-but-clean marker used to be rewritten by a dry
    // run, leaving `M gwz.conf/markers/conf-integrity.yml` behind.
    let temp = TempDir::new("conf-defence-dry-run-clean");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    // A byte change git could plausibly have produced, committed, and left the marker
    // behind on. The workspace id is untouched so nothing else can refuse.
    let manifest_path = temp.path().join(crate::workspace::WORKSPACE_MANIFEST);
    let rewritten = format!(
        "{}# rewritten by git\n",
        fs::read_to_string(&manifest_path).unwrap()
    );
    fs::write(&manifest_path, rewritten).unwrap();
    commit_workspace(temp.path());
    assert!(crate::artifact::inspect_conf_integrity(temp.path()).refuses());
    let before = conf_porcelain(&backend, temp.path());
    let marker_before = fs::read(
        temp.path()
            .join(crate::artifact::CONF_INTEGRITY_MARKER_PATH),
    )
    .unwrap();

    handle_create_repo(
        &backend,
        temp.path(),
        crate::CreateRepoRequest {
            meta: crate::RequestMeta {
                dry_run: Some(true),
                ..request_meta_with_workspace()
            },
            ..create_repo_request("repos/app", None, None)
        },
        "op_repo_dry_clean",
    )
    .unwrap();

    assert_eq!(conf_porcelain(&backend, temp.path()), before);
    assert_eq!(
        fs::read(
            temp.path()
                .join(crate::artifact::CONF_INTEGRITY_MARKER_PATH)
        )
        .unwrap(),
        marker_before
    );
}

#[test]
pub(crate) fn a_parse_breaking_hand_edit_gets_the_teaching_refusal_not_a_yaml_error() {
    // [P2-5] The likeliest agent breakage is an edit that also breaks the YAML. Gating
    // before the read means it still gets the teaching refusal.
    let temp = TempDir::new("conf-defence-broken-yaml");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    commit_workspace(temp.path());
    fs::write(
        temp.path().join(crate::workspace::WORKSPACE_MANIFEST),
        "<<<<<<< HEAD\nschema: gwz.workspace/v0\n=======\n",
    )
    .unwrap();

    let error = handle_create_repo(
        &backend,
        temp.path(),
        create_repo_request("repos/app", None, None),
        "op_repo_broken",
    )
    .unwrap_err();

    assert_eq!(error.code, ErrorCode::PermissionDenied);
    assert!(error.message.contains("gwz init --update --force"));
}

#[test]
pub(crate) fn force_refuses_to_bless_an_unparseable_lock() {
    // [P1-2] `--force` must validate BOTH documents before it blesses them, or it leaves
    // the workspace "Verified" with a lock every later command dies on.
    let temp = TempDir::new("conf-defence-force-lock");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    fs::write(temp.path().join(crate::artifact::LOCK_PATH), "not: [a lock").unwrap();
    assert!(crate::artifact::inspect_conf_integrity(temp.path()).refuses());

    let error = handle_update_workspace_bootstrap(
        &backend,
        temp.path(),
        request_meta_with_force(),
        "op_force_bad_lock",
    )
    .unwrap_err();

    assert_eq!(error.code, ErrorCode::ManifestInvalid);
    // The marker was NOT re-blessed, so the workspace still reports the drift.
    assert!(crate::artifact::inspect_conf_integrity(temp.path()).refuses());
}

pub(crate) fn create_workspace_request(root: &Path) -> crate::CreateWorkspaceRequest {
    crate::CreateWorkspaceRequest {
        meta: request_meta(),
        workspace_root: root.to_string_lossy().into_owned(),
        workspace_id: Some("ws_ops".to_owned()),
    }
}

pub(crate) fn create_repo_request(
    member_path: &str,
    member_id: Option<&str>,
    source_id: Option<&str>,
) -> crate::CreateRepoRequest {
    crate::CreateRepoRequest {
        meta: request_meta_with_workspace(),
        member_path: member_path.to_owned(),
        initial_branch: None,
        member_id: member_id.map(ToOwned::to_owned),
        source_id: source_id.map(ToOwned::to_owned),
    }
}

pub(crate) fn commit_file(
    repo_path: &Path,
    relative_path: &str,
    content: &str,
    message: &str,
    parents: &[git2::Oid],
) -> Result<String, git2::Error> {
    fs::write(repo_path.join(relative_path), content).unwrap();
    let repo = git2::Repository::open(repo_path)?;
    let mut config = repo.config()?;
    config.set_str("user.name", "GWZ Test")?;
    config.set_str("user.email", "gwz@example.invalid")?;
    let mut index = repo.index()?;
    index.add_path(Path::new(relative_path))?;
    index.write()?;
    let tree_id = index.write_tree()?;
    let tree = repo.find_tree(tree_id)?;
    let signature = git2::Signature::now("GWZ Test", "gwz@example.invalid")?;
    let parent_commits = parents
        .iter()
        .map(|id| repo.find_commit(*id))
        .collect::<Result<Vec<_>, _>>()?;
    let parent_refs = parent_commits.iter().collect::<Vec<_>>();
    Ok(repo
        .commit(
            Some("HEAD"),
            &signature,
            &signature,
            message,
            &tree,
            &parent_refs,
        )?
        .to_string())
}

/// Pin conversion off in a fixture repo, safe ONLY at creation time —
/// before any filtered materialization. Flipping the key mid-life turns
/// files a filtered checkout/clone already wrote (CRLF under the Windows
/// runners' machine-level autocrlf=true) into permanent manufactured dirt
/// against their LF blobs (matrix run 9 regression). Clone-based fixtures
/// must NOT use this; they stay consistently filter-aware.
pub(crate) fn pin_fixture_autocrlf(repo_path: &Path) {
    git2::Repository::open(repo_path)
        .unwrap()
        .config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
}

/// Set the commit identity in a fixture repo. `commit_file` does this as a
/// side effect, but fixtures whose commits are created by PRODUCTION code
/// (e.g. the unborn-root first-commit publication) never pass through it,
/// and CI runners carry no machine-level git identity.
pub(crate) fn pin_fixture_identity(repo_path: &Path) {
    let repo = git2::Repository::open(repo_path).unwrap();
    let mut config = repo.config().unwrap();
    config.set_str("user.name", "GWZ Test").unwrap();
    config.set_str("user.email", "gwz@example.invalid").unwrap();
}

pub(crate) fn request_meta() -> crate::RequestMeta {
    crate::RequestMeta {
        request_id: "req_ops".to_owned(),
        schema_version: "gwz.protocol/v0".to_owned(),
        ..Default::default()
    }
}

pub(crate) fn request_meta_with_workspace() -> crate::RequestMeta {
    crate::RequestMeta {
        workspace: Some(crate::WorkspaceRef {
            root: None,
            workspace_id: Some("ws_ops".to_owned()),
        }),
        ..request_meta()
    }
}

pub(crate) fn request_meta_with_force() -> crate::RequestMeta {
    crate::RequestMeta {
        policy: Some(crate::OperationPolicy {
            destructive: Some(crate::DestructiveBehavior::Allow),
            ..Default::default()
        }),
        ..request_meta_with_workspace()
    }
}

pub(crate) fn request_meta_with_actor_selection(
    actor_id: &str,
    member_ids: &[&str],
) -> crate::RequestMeta {
    crate::RequestMeta {
        selection: Some(crate::Selection {
            all: Some(false),
            member_ids: member_ids.iter().map(|value| (*value).to_owned()).collect(),
            paths: Vec::new(),
            targets: Vec::new(),
            exclude_targets: Vec::new(),
        }),
        attribution: Some(crate::OperationAttribution {
            actor: Some(crate::OperationActor {
                actor_id: actor_id.to_owned(),
                display_name: None,
                email: None,
                authority: None,
            }),
            ..Default::default()
        }),
        ..request_meta_with_workspace()
    }
}

pub(crate) struct TempDir {
    pub(crate) path: PathBuf,
    pub(crate) _workspace: crate::filesystem::TestFsWorkspace,
}

// DR-4: `gwz --dry-run init` (the create-workspace shape) used to create the git
// repo, the manifest/lock pair, the marker directory and the AGENTS/.claude
// bootstrap files for real. The assertion is over the directory contents.
#[test]
pub(crate) fn dry_run_create_workspace_creates_nothing() {
    let temp = TempDir::new("create-workspace-dry-run");
    let root = temp.path().join("fresh");
    fs::create_dir_all(&root).unwrap();
    let mut request = create_workspace_request(&root);
    request.meta.dry_run = Some(true);

    let response = handle_create_workspace(request, "op_create_dry").unwrap();

    assert_eq!(
        response.response.meta.aggregate_status,
        crate::AggregateStatus::Accepted
    );
    let entries: Vec<String> = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(entries.is_empty(), "dry run created {entries:?}");
    assert!(!root.join(".git").exists());
    assert!(!root.join(crate::workspace::WORKSPACE_DIR).exists());
    assert!(!root.join("AGENTS.md").exists());
    assert!(!root.join("AGENTS_GWZ.md").exists());
    assert!(!root.join(".claude").exists());

    // The real create still works in the same directory afterwards.
    handle_create_workspace(create_workspace_request(&root), "op_create_real").unwrap();
    assert!(root.join(crate::workspace::WORKSPACE_DIR).is_dir());
}
