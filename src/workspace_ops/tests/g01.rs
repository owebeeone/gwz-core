use crate::git::RemoteGit;
use crate::test_backend::{CloneRepo as _, call};
use std::path::Path;

use crate::artifact::read_lock;
use crate::git::{Git2Backend, GitBackend};
use crate::operation::NullSink;

use super::*;

pub(super) mod tracking_backend;

use tracking_backend::{AnonymousTransfer, TEST_COMMIT, TrackingBackend};

/// The transfer spy keeps the strict clean-worktree pull rule (the trait defaults); the
/// trait is sealed, so only in-crate backends can take them.
impl crate::git::GitPullUpdateSealed for TrackingBackend {}
impl crate::git::GitPullUpdate for TrackingBackend {}

/// gwz 1.0.19: the `GitPullUpdate` defaults are the strict rule, not a runtime failure.
/// They report no collisions; the default prepare step (the clean-worktree merge
/// pipeline) refuses any untracked file instead.
#[test]
fn pull_update_defaults_keep_the_strict_rule() {
    use crate::git::GitPullUpdate;
    let backend = TrackingBackend::new(1);
    let repo = Path::new("/member");
    assert!(
        backend
            .update_collisions(repo, TEST_COMMIT)
            .unwrap()
            .is_empty()
    );
    assert!(
        backend
            .replay_collisions(repo, TEST_COMMIT, TEST_COMMIT)
            .unwrap()
            .is_empty()
    );
}

/// LCM1.0c: the test double observes the anonymous local ports the family
/// transport adapter uses, so orchestration tests can assert exact
/// transfers and inject a failure without a real repository.
#[test]
fn tracking_backend_records_anonymous_transfers_and_injected_failures() {
    let backend = TrackingBackend::new(1);
    let fetched = backend
        .fetch_anonymous(
            Path::new("/recv"),
            "/src",
            &["+refs/heads/main:refs/gwz/local-imports/t1"],
        )
        .unwrap();
    assert_eq!(fetched.remote, "/src");
    backend.fail_next_anonymous("disk gone");
    let error = backend
        .push_anonymous(Path::new("/src"), "/hub", "refs/heads/main:refs/heads/lane")
        .unwrap_err();
    assert_eq!(error.code, crate::model::ErrorCode::GitCommandFailed);
    assert!(
        backend
            .push_anonymous(Path::new("/src"), "/hub", "refs/heads/main:refs/heads/lane")
            .is_ok(),
        "the injected failure is consumed once"
    );
    assert_eq!(
        backend.anonymous_transfers(),
        vec![
            AnonymousTransfer::Fetch {
                path: "/recv".into(),
                url: "/src".to_owned(),
                refspecs: vec!["+refs/heads/main:refs/gwz/local-imports/t1".to_owned()],
            },
            AnonymousTransfer::Push {
                path: "/src".into(),
                url: "/hub".to_owned(),
                refspec: "refs/heads/main:refs/heads/lane".to_owned(),
            },
            AnonymousTransfer::Push {
                path: "/src".into(),
                url: "/hub".to_owned(),
                refspec: "refs/heads/main:refs/heads/lane".to_owned(),
            },
        ]
    );
    assert_eq!(
        backend.fetch_peak(),
        0,
        "anonymous transfers are not overlap-tracked"
    );
}

fn force_push_unrelated_main(fixture: &RemoteFixture, backend: &Git2Backend) -> String {
    let oid = create_orphan_ref(&fixture.source, "refs/heads/main", "unrelated remote\n");
    backend
        .push(
            &call(),
            &fixture.source,
            "origin",
            "+refs/heads/main:refs/heads/main",
        )
        .unwrap();
    oid
}

#[test]
pub(crate) fn pull_head_returns_noop_for_local_only_member() {
    let temp = TempDir::new("pull-local-only");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    handle_create_repo(
        &backend,
        temp.path(),
        create_repo_request("repos/app", None, None),
        "op_repo",
    )
    .unwrap();

    let response = handle_pull_head(
        &backend,
        &call(),
        temp.path(),
        pull_head_request(),
        "op_pull",
    )
    .unwrap();

    assert_eq!(
        response.response.meta.aggregate_status,
        crate::AggregateStatus::Noop
    );
    assert_eq!(
        response.response.members.single().status,
        crate::MemberStatus::Noop
    );
}

#[test]
pub(crate) fn pull_head_noops_member_without_fetch_remote_and_continues() {
    let temp = TempDir::new("pull-no-fetch-remote");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();

    let local_path = temp.path().join("local-repo");
    backend.create_repo(&local_path).unwrap();
    commit_file(&local_path, "README.md", "one", "initial", &[]).unwrap();
    handle_add_existing_repo(
        &backend,
        temp.path(),
        crate::AddExistingRepoRequest {
            meta: request_meta_with_workspace(),
            repository_path: local_path.to_string_lossy().into_owned(),
            member_path: None,
            member_id: None,
            source_id: None,
        },
        "op_add_local",
    )
    .unwrap();

    let fixture = RemoteFixture::new("pull-no-fetch-source");
    fixture.commit_and_push("README.md", "one", "initial", &backend);
    let remote_path = temp.path().join("remote");
    backend
        .clone_repo(&call(), fixture.remote_url(), &remote_path)
        .unwrap();
    handle_add_existing_repo(
        &backend,
        temp.path(),
        crate::AddExistingRepoRequest {
            meta: request_meta_with_workspace(),
            repository_path: remote_path.to_string_lossy().into_owned(),
            member_path: None,
            member_id: None,
            source_id: None,
        },
        "op_add_remote",
    )
    .unwrap();

    let response = handle_pull_head(
        &backend,
        &call(),
        temp.path(),
        pull_head_request(),
        "op_pull",
    )
    .unwrap();

    assert_eq!(response.response.members.len(), 2);
    let local = response
        .response
        .members
        .iter()
        .find(|member| member.member_path == "local-repo")
        .unwrap();
    assert_eq!(local.status, crate::MemberStatus::Noop);
    assert_eq!(
        local
            .planned
            .as_ref()
            .and_then(|planned| planned.message.as_deref()),
        Some("no fetch remote configured; skipping pull")
    );
    let remote = response
        .response
        .members
        .iter()
        .find(|member| member.member_path == "remote")
        .unwrap();
    assert_eq!(remote.status, crate::MemberStatus::Noop);
}

#[test]
pub(crate) fn pull_head_fast_forwards_clean_member_and_rewrites_lock() {
    let temp = TempDir::new("pull-ff");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    let fixture = RemoteFixture::new("pull-ff-source");
    let first = fixture.commit_and_push("README.md", "one", "initial", &backend);
    backend
        .clone_repo(
            &call(),
            fixture.remote_url(),
            &temp.path().join("repos/app"),
        )
        .unwrap();
    let second = fixture.commit_and_push("README.md", "two", "second", &backend);
    write_pull_fixture(
        temp.path(),
        vec![("mem_app", "repos/app", fixture.remote_url(), &first)],
    );

    let response = handle_pull_head(
        &backend,
        &call(),
        temp.path(),
        pull_head_request(),
        "op_pull",
    )
    .unwrap();

    assert_eq!(
        response.response.meta.aggregate_status,
        crate::AggregateStatus::Ok
    );
    assert_eq!(
        backend.head(&temp.path().join("repos/app")).unwrap().commit,
        Some(second.clone())
    );
    assert_eq!(
        read_lock(temp.path()).unwrap().members["mem_app"].commit,
        Some(second)
    );
}

#[test]
pub(crate) fn pull_head_merge_conflict_rejects_before_native_merge_state() {
    let temp = TempDir::new("pull-merge-conflict");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    let fixture = RemoteFixture::new("pull-merge-conflict-source");
    let a = fixture.commit_and_push("README.md", "base\n", "A", &backend);
    let repos_app = temp.path().join("repos/app");
    backend
        .clone_repo(&call(), fixture.remote_url(), &repos_app)
        .unwrap();
    let a_oid = git2::Oid::from_str(&a).unwrap();
    let b = commit_file(&repos_app, "README.md", "local\n", "B", &[a_oid]).unwrap();
    fixture.commit_and_push("README.md", "remote\n", "C", &backend);
    write_pull_fixture(
        temp.path(),
        vec![("mem_app", "repos/app", fixture.remote_url(), &b)],
    );

    let error = handle_pull_head(
        &backend,
        &call(),
        temp.path(),
        pull_head_request_with_sync(crate::SyncBehavior::Merge),
        "op_pull",
    )
    .unwrap_err();

    assert_eq!(error.code, crate::model::ErrorCode::MergeValidationFailed);
    assert_eq!(error.member_id.as_deref(), Some("mem_app"));
    assert_eq!(error.member_path.as_deref(), Some("repos/app"));
    assert!(error.message.contains("README.md"));
    assert_eq!(backend.head(&repos_app).unwrap().commit, Some(b));
    assert!(backend.merge_state(&repos_app).unwrap().is_none());
}

#[test]
pub(crate) fn pull_head_merge_rejects_unrelated_history_without_mutation() {
    let temp = TempDir::new("pull-merge-unrelated");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    let fixture = RemoteFixture::new("pull-merge-unrelated-source");
    let local = fixture.commit_and_push("README.md", "local\n", "local", &backend);
    let repos_app = temp.path().join("repos/app");
    backend
        .clone_repo(&call(), fixture.remote_url(), &repos_app)
        .unwrap();
    write_pull_fixture(
        temp.path(),
        vec![("mem_app", "repos/app", fixture.remote_url(), &local)],
    );
    force_push_unrelated_main(&fixture, &backend);
    let head = backend.head(&repos_app).unwrap();
    let target_ref = backend.read_ref(&repos_app, "refs/heads/main").unwrap();
    let index = std::fs::read(repos_app.join(".git/index")).unwrap();
    let worktree = std::fs::read(repos_app.join("README.md")).unwrap();
    let status = backend.status(&repos_app).unwrap();
    let native_state = backend.merge_state(&repos_app).unwrap();
    let lock = std::fs::read(temp.path().join(crate::artifact::LOCK_PATH)).unwrap();

    let error = handle_pull_head(
        &backend,
        &call(),
        temp.path(),
        pull_head_request_with_sync(crate::SyncBehavior::Merge),
        "op_pull",
    )
    .unwrap_err();

    assert_eq!(error.code, crate::model::ErrorCode::GitCommandFailed);
    assert!(error.message.contains("do not share a merge base"));
    assert_eq!(backend.head(&repos_app).unwrap(), head);
    assert_eq!(
        backend.read_ref(&repos_app, "refs/heads/main").unwrap(),
        target_ref
    );
    assert_eq!(std::fs::read(repos_app.join(".git/index")).unwrap(), index);
    assert_eq!(
        std::fs::read(repos_app.join("README.md")).unwrap(),
        worktree
    );
    assert_eq!(backend.status(&repos_app).unwrap(), status);
    assert_eq!(backend.merge_state(&repos_app).unwrap(), native_state);
    assert_eq!(
        std::fs::read(temp.path().join(crate::artifact::LOCK_PATH)).unwrap(),
        lock
    );
    assert!(!repos_app.join(".git/MERGE_HEAD").exists());
}

#[test]
pub(crate) fn pull_head_reset_discards_local_divergence() {
    // `--sync reset` on a member with a divergent local commit: throw the local work
    // away and snap onto the remote. Clean worktree ⇒ no destructive flag needed.
    let temp = TempDir::new("pull-reset");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    let fixture = RemoteFixture::new("pull-reset-source");
    let a = fixture.commit_and_push("README.md", "base\n", "A", &backend);
    let repos_app = temp.path().join("repos/app");
    backend
        .clone_repo(&call(), fixture.remote_url(), &repos_app)
        .unwrap();
    let a_oid = git2::Oid::from_str(&a).unwrap();
    let b = commit_file(&repos_app, "README.md", "local\n", "B", &[a_oid]).unwrap();
    let c = fixture.commit_and_push("README.md", "remote\n", "C", &backend);
    write_pull_fixture(
        temp.path(),
        vec![("mem_app", "repos/app", fixture.remote_url(), &b)],
    );

    let response = handle_pull_head(
        &backend,
        &call(),
        temp.path(),
        pull_head_request_with_sync(crate::SyncBehavior::Reset),
        "op_pull",
    )
    .unwrap();

    let member = response.response.members.single();
    assert_eq!(member.status, crate::MemberStatus::Ok);
    assert_eq!(
        response.response.meta.aggregate_status,
        crate::AggregateStatus::Ok
    );
    // Local B is discarded; the member sits exactly on the remote commit C.
    assert_eq!(backend.head(&repos_app).unwrap().commit, Some(c));
    assert_ne!(backend.head(&repos_app).unwrap().commit, Some(b));
}

#[test]
pub(crate) fn pull_head_fetches_selected_members_in_parallel() {
    let temp = TempDir::new("pull-parallel");
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    let backend = TrackingBackend::new(2);
    let world = crate::operation_context::TestWorld::physical();
    let services = world.context();
    write_pull_fixture(
        temp.path(),
        vec![
            (
                "mem_app",
                "repos/app",
                "ssh://one.invalid/app.git",
                TEST_COMMIT,
            ),
            (
                "mem_lib",
                "repos/lib",
                "ssh://two.invalid/lib.git",
                TEST_COMMIT,
            ),
        ],
    );

    let response = handle_pull_head_with_events_in(
        &services,
        &backend,
        &call(),
        temp.path(),
        pull_head_request(),
        "op_pull",
        &NullSink,
    )
    .unwrap();

    assert_eq!(
        response.response.meta.aggregate_status,
        crate::AggregateStatus::Noop
    );
    assert_eq!(backend.fetch_peak(), 2);
}

#[test]
pub(crate) fn push_runs_selected_members_in_parallel() {
    let temp = TempDir::new("push-parallel");
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    let backend = TrackingBackend::new(2);
    let world = crate::operation_context::TestWorld::physical();
    let services = world.context();
    write_pull_fixture(
        temp.path(),
        vec![
            (
                "mem_app",
                "repos/app",
                "ssh://one.invalid/app.git",
                TEST_COMMIT,
            ),
            (
                "mem_lib",
                "repos/lib",
                "ssh://two.invalid/lib.git",
                TEST_COMMIT,
            ),
        ],
    );

    let response = handle_push_with_events_in(
        &services,
        &backend,
        &call(),
        temp.path(),
        push_request(None, None),
        "op_push",
        &NullSink,
    )
    .unwrap();

    assert_eq!(
        response.response.meta.aggregate_status,
        crate::AggregateStatus::Ok
    );
    assert_eq!(backend.push_peak(), 2);
}

pub(crate) fn pull_head_request() -> crate::PullHeadRequest {
    crate::PullHeadRequest {
        meta: request_meta_with_workspace(),
    }
}

pub(crate) fn pull_head_request_with_sync(sync: crate::SyncBehavior) -> crate::PullHeadRequest {
    crate::PullHeadRequest {
        meta: crate::RequestMeta {
            policy: Some(crate::OperationPolicy {
                sync: Some(sync),
                ..Default::default()
            }),
            ..request_meta_with_workspace()
        },
    }
}

pub(crate) fn write_pull_fixture(root: &Path, members: Vec<(&str, &str, &str, &str)>) {
    crate::artifact::write_manifest(
        root,
        &crate::artifact::ManifestArtifact {
            schema: crate::artifact::WORKSPACE_SCHEMA.to_owned(),
            workspace: crate::artifact::WorkspaceHeader {
                id: "ws_ops".to_owned(),
            },
            members: members
                .iter()
                .map(
                    |(member_id, path, remote_url, _)| crate::artifact::ManifestMember {
                        private: false,
                        id: (*member_id).to_owned(),
                        path: (*path).to_owned(),
                        source_kind: crate::artifact::ArtifactSourceKind::Git,
                        source_id: format!("src_{}", member_id.trim_start_matches("mem_")),
                        active: true,
                        desired: Some(crate::artifact::DesiredRefArtifact {
                            branch: Some("main".to_owned()),
                            ..Default::default()
                        }),
                        remotes: vec![crate::artifact::RemoteArtifact {
                            name: "origin".to_owned(),
                            url: (*remote_url).to_owned(),
                            fetch: true,
                            push: true,
                        }],
                    },
                )
                .collect(),
        },
    )
    .unwrap();
    crate::artifact::write_lock(
        root,
        &crate::artifact::LockArtifact {
            schema: crate::artifact::LOCK_SCHEMA.to_owned(),
            workspace_id: "ws_ops".to_owned(),
            manifest_schema: crate::artifact::WORKSPACE_SCHEMA.to_owned(),
            members: members
                .into_iter()
                .map(|(member_id, path, _, commit)| {
                    (
                        member_id.to_owned(),
                        test_member_state(path, Some(commit.to_owned()), false),
                    )
                })
                .collect(),
        },
    )
    .unwrap();
}
