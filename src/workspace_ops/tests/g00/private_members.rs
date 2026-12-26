use super::*;
use crate::test_backend::call;
use gwz_connect::{FailureKind, Shape};
use gwz_connect_testkit::{Fake, Step};
use std::sync::Arc;

/// Where `refusing` fails, and nobody else is asked.
pub(super) const SECRET: &str = "http://secret.invalid/private.git";

/// A backend for which every remote but a folder fails with `kind`.
pub(super) fn refusing(kind: FailureKind) -> Git2Backend {
    let fake = Fake::new(Shape::Requests, move |_, _| vec![Step::Fail(kind)]);
    Git2Backend::new().reaching_remotes_through(Arc::new(fake))
}

/// A refused sign-in and a refusal by the server: the user has no right to it. gwz-cli
/// tests which answers of a server count as one.
#[test]
fn private_member_clone_access_refusals_are_quiet_and_preserve_public_clones() {
    for kind in [FailureKind::SignInRefused, FailureKind::ServerRefused] {
        clone_case(kind, true, None);
    }
}

#[test]
fn a_refused_public_member_and_every_other_failure_of_a_private_one_are_errors() {
    use ErrorCode as Code;
    use FailureKind as Kind;
    for (kind, private, code) in [
        (Kind::SignInRefused, false, Code::SignInRefused),
        (Kind::ServerRefused, false, Code::RemoteRejected),
        (Kind::Protocol, true, Code::RemoteProtocolError),
        (Kind::Unreachable, true, Code::RemoteUnreachable),
        (Kind::ProxyRefused, true, Code::RemoteUnreachable),
        (Kind::ConnectionLost, true, Code::ConnectionLost),
        (Kind::TimedOut, true, Code::RemoteTimedOut),
        (Kind::ServerIdentity, true, Code::ServerIdentityRefused),
        (Kind::Busy, true, Code::RemoteBusy),
    ] {
        clone_case(kind, private, Some(code));
    }
}

/// Clones a workspace with a public member and one that fails with `kind`. The
/// clone leaves that member out quietly, or fails with `failure`.
fn clone_case(kind: FailureKind, private: bool, failure: Option<ErrorCode>) {
    let temp = TempDir::new("private-member-clone");
    let backend = refusing(kind);
    let source = temp.path().join("source");
    fs::create_dir_all(&source).unwrap();
    handle_create_workspace(create_workspace_request(&source), "create").unwrap();
    let remote = RemoteFixture::new("private-member-public");
    let commit = remote.commit_and_push("README.md", "public", "initial", &backend);
    write_pull_fixture(
        &source,
        vec![
            ("mem_app", "repos/app", remote.remote_url(), &commit),
            ("mem_secret", "repos/secret", SECRET, &commit),
        ],
    );
    // Inject YAML so the pre-feature code can execute this regression test.
    let path = source.join("gwz.conf/gwz.yml");
    let mut manifest: serde_yaml::Value =
        serde_yaml::from_slice(&fs::read(&path).unwrap()).unwrap();
    manifest["members"][1]["private"] = serde_yaml::Value::Bool(private);
    fs::write(&path, serde_yaml::to_string(&manifest).unwrap()).unwrap();
    commit_workspace_root(&source);
    let original_lock = fs::read(source.join("gwz.conf/gwz.lock.yml")).unwrap();
    let target = temp.path().join("target");
    let events = CollectingSink::default();
    let result = handle_clone_workspace(
        &backend,
        &call(),
        request_meta(),
        source.to_str().unwrap(),
        target.to_str().unwrap(),
        "clone",
        &events,
    );
    let Some(failure) = failure else {
        let response = result.unwrap();
        assert_eq!(
            response.response.meta.aggregate_status,
            crate::AggregateStatus::Ok
        );
        assert!(target.join("repos/app/README.md").exists());
        assert!(!target.join("repos/secret").exists());
        assert_eq!(
            fs::read(target.join("gwz.conf/gwz.lock.yml")).unwrap(),
            original_lock
        );
        assert_eq!(read_manifest(&target).unwrap().members.len(), 2);
        assert!(
            !response
                .response
                .meta
                .transport
                .as_deref()
                .unwrap_or_default()
                .iter()
                .any(|row| Path::new(&row.repository_path) == target.join("repos/secret"))
        );
        let rendered = format!("{response:?} {:?}", events.take());
        assert!(!rendered.contains("mem_secret"), "{rendered}");
        assert!(!rendered.contains("repos/secret"), "{rendered}");

        // GwzOpenDecisions D3: the clone's omission is unchanged above, but
        // the lock it copied still records mem_secret as materialized. `ls`
        // answers for the filesystem, so the row is listed and says why it
        // is not there, instead of claiming a member that is not on disk.
        let listed = crate::workspace_ops::handle_ls(
            &target,
            crate::LsRequest {
                meta: crate::RequestMeta {
                    workspace: Some(crate::WorkspaceRef {
                        root: Some(target.to_string_lossy().into_owned()),
                        workspace_id: None,
                    }),
                    ..request_meta()
                },
                include_unmaterialized: None,
            },
            "ls",
        )
        .unwrap();
        let members = listed.members.unwrap();
        let app = members.iter().find(|m| m.id == "mem_app").unwrap();
        assert!(app.materialized);
        assert_eq!(app.note, None);
        let secret = members.iter().find(|m| m.id == "mem_secret").unwrap();
        assert!(!secret.materialized, "nothing is on disk for mem_secret");
        assert_eq!(secret.note.as_deref(), Some("private, skipped"));
        return;
    };
    assert_eq!(result.unwrap_err().code, failure);
    assert!(
        !target.join("repos/app").exists(),
        "ordinary rollback remains unchanged"
    );
}

#[test]
fn private_member_policy_round_trips_and_sync_preserves_or_clears_it() {
    let temp = TempDir::new("private-member-policy");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "create").unwrap();
    handle_create_repo(
        &backend,
        temp.path(),
        create_repo_request("repos/app", None, None),
        "member",
    )
    .unwrap();
    assert!(!read_manifest(temp.path()).unwrap().members[0].private);
    for (private, expected, dry_run) in [
        (Some(true), false, true),
        (Some(true), true, false),
        (None, true, false),
        (Some(false), false, false),
    ] {
        let before = fs::read(temp.path().join("gwz.conf/gwz.yml")).unwrap();
        let request = crate::RepoSyncRequest {
            private,
            meta: crate::RequestMeta {
                dry_run: Some(dry_run),
                ..request_meta()
            },
        };
        handle_repo_sync(&backend, temp.path(), request, "sync").unwrap();
        let manifest = read_manifest(temp.path()).unwrap();
        assert_eq!(manifest.members[0].private, expected);
        let bytes = fs::read(temp.path().join("gwz.conf/gwz.yml")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&bytes).contains("private: true"),
            expected
        );
        if dry_run {
            assert_eq!(bytes, before);
        }
    }
}

#[test]
fn private_accessible_members_are_materialized_and_reported() {
    let temp = TempDir::new("private-member-accessible");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "create").unwrap();
    let remote = RemoteFixture::new("private-member-accessible-source");
    let commit = remote.commit_and_push("README.md", "available", "initial", &backend);
    write_materialize_fixture(temp.path(), remote.remote_url(), &commit);
    let mut manifest = read_manifest(temp.path()).unwrap();
    manifest.members[0].private = true;
    crate::artifact::write_manifest(temp.path(), &manifest).unwrap();
    let response = handle_materialize(
        &backend,
        &call(),
        temp.path(),
        materialize_lock_request(false),
        "materialize",
        &NullSink,
    )
    .unwrap();
    assert_eq!(response.response.members.len(), 1);
    assert!(temp.path().join("repos/app/README.md").exists());
}

#[test]
fn private_policy_does_not_hide_root_access_failure() {
    let temp = TempDir::new("private-root-refusal");
    let result = handle_clone_workspace(
        &refusing(FailureKind::ServerRefused),
        &call(),
        request_meta(),
        SECRET,
        temp.path().join("target").to_str().unwrap(),
        "clone",
        &NullSink,
    );
    assert_eq!(result.unwrap_err().code, ErrorCode::RemoteRejected);
}

#[test]
fn private_policy_does_not_hide_or_delete_a_preexisting_nonrepo_directory() {
    let temp = TempDir::new("private-member-destination");
    let backend = refusing(FailureKind::ServerRefused);
    handle_create_workspace(create_workspace_request(temp.path()), "create").unwrap();
    write_materialize_fixture(temp.path(), SECRET, "deadbeef");
    let mut manifest = read_manifest(temp.path()).unwrap();
    manifest.members[0].private = true;
    crate::artifact::write_manifest(temp.path(), &manifest).unwrap();
    fs::create_dir_all(temp.path().join("repos/app")).unwrap();
    let sentinel = temp.path().join("repos/app/keep.txt");
    fs::write(&sentinel, "existing work").unwrap();
    let result = handle_materialize(
        &backend,
        &call(),
        temp.path(),
        materialize_lock_request(false),
        "materialize",
        &NullSink,
    );
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "existing work");
}

#[test]
fn workspace_clone_with_only_inaccessible_private_members_succeeds_quietly() {
    let temp = TempDir::new("private-only-workspace");
    let backend = refusing(FailureKind::ServerRefused);
    let source = temp.path().join("source");
    fs::create_dir_all(&source).unwrap();
    handle_create_workspace(create_workspace_request(&source), "create").unwrap();
    write_materialize_fixture(&source, SECRET, "deadbeef");
    let mut manifest = read_manifest(&source).unwrap();
    manifest.members[0].private = true;
    crate::artifact::write_manifest(&source, &manifest).unwrap();
    commit_workspace_root(&source);
    let target = temp.path().join("target");
    let events = CollectingSink::default();
    let response = handle_clone_workspace(
        &backend,
        &call(),
        request_meta(),
        source.to_str().unwrap(),
        target.to_str().unwrap(),
        "clone",
        &events,
    )
    .unwrap();
    assert_eq!(
        response.response.meta.aggregate_status,
        crate::AggregateStatus::Ok
    );
    assert!(response.response.members.is_empty());
    assert_eq!(read_manifest(&target).unwrap(), manifest);
    assert!(!target.join("repos/app").exists());
    assert!(!format!("{response:?} {:?}", events.take()).contains("mem_app"));
}
