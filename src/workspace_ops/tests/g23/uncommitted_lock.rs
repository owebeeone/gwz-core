//! A commit in a member changes the lock in the root, staged and not committed. A merge takes
//! that into its commit. What it could not commit, it refuses before it moves a member.

use super::*;

/// A staged lock that no commit has, and what the member to merge was at.
fn place(name: &str) -> (TempDir, crate::git::Git2Backend, PathBuf, String) {
    let temp = TempDir::new(name);
    let backend = crate::git::Git2Backend::new();
    let _fixture = init_two_member_workspace(temp.path(), &backend);
    commit_workspace_root(temp.path());
    let app = temp.path().join("app");
    fs::write(app.join("README.md"), "work\n").unwrap();
    backend.stage_paths(&app, &["README.md"]).unwrap();
    let mut meta = request_meta();
    meta.selection = Some(crate::Selection {
        targets: vec!["app".into()],
        ..Default::default()
    });
    let request = crate::CommitRequest {
        meta,
        message: "work".to_owned(),
        ..Default::default()
    };
    handle_commit(&backend, temp.path(), request, "op_commit").unwrap();
    let root = backend.status(temp.path()).unwrap();
    assert!(root.staged > 0 && root.unstaged == 0, "{root:?}");
    let lib = temp.path().join("lib");
    let (before, _) = feature_commit(&backend, &lib, "README.md", "theirs\n");
    (temp, backend, lib, before)
}

fn of_lib() -> crate::MergeRequest {
    let mut request = request(false);
    request.meta.selection = Some(crate::Selection {
        targets: vec!["lib".into()],
        ..Default::default()
    });
    request
}

#[test]
fn a_staged_lock_goes_into_the_commit_of_the_merge() {
    let (temp, backend, _, _) = place("merge-staged-lock");
    let merged = handle_merge(&backend, temp.path(), of_lib(), "op_merge").unwrap();
    assert_eq!(merged.state, crate::MergeOperationState::Completed);
    let status = backend.status(temp.path()).unwrap();
    assert!(!status.is_dirty, "{status:?}");
    let app = backend.head(&temp.path().join("app")).unwrap().commit;
    assert!(
        read_lock(temp.path())
            .unwrap()
            .members
            .values()
            .any(|member| member.commit == app)
    );
}

#[test]
fn an_abort_restores_a_staged_lock() {
    let (temp, backend, lib, before) = place("merge-staged-lock-abort");
    let parent = git2::Oid::from_str(&before).unwrap();
    commit_file(&lib, "README.md", "ours\n", "ours", &[parent]).unwrap();
    let was = backend.repository_index(temp.path()).unwrap();
    let was: Vec<_> = was
        .entries
        .iter()
        .map(|e| (&e.path, &e.object_id))
        .collect();
    let merge = handle_merge(&backend, temp.path(), of_lib(), "op_merge").unwrap();
    assert_eq!(merge.state, crate::MergeOperationState::AwaitingResolution);
    let request = recovery_request(crate::MergeOp::Abort, merge.merge_id);
    let aborted = handle_merge(&backend, temp.path(), request, "op_abort").unwrap();
    assert_eq!(aborted.state, crate::MergeOperationState::Aborted);
    let now = backend.repository_index(temp.path()).unwrap();
    let now: Vec<_> = now
        .entries
        .iter()
        .map(|e| (&e.path, &e.object_id))
        .collect();
    assert_eq!(was, now);
}

#[test]
fn what_the_merge_cannot_commit_is_refused_before_a_member_moves() {
    for (name, change) in [
        ("lock not staged", crate::artifact::LOCK_PATH),
        ("manifest not staged", crate::workspace::WORKSPACE_MANIFEST),
        ("marker changed", "gwz.conf/markers/conf-integrity.yml"),
    ] {
        let (temp, backend, lib, before) = place("merge-refused-early");
        let file = temp.path().join(change);
        let mut text = fs::read_to_string(&file).unwrap();
        text.push_str("# by hand\n");
        fs::write(&file, text).unwrap();
        for dry_run in [true, false] {
            let mut request = of_lib();
            request.meta.dry_run = dry_run.then_some(true);
            let error = handle_merge(&backend, temp.path(), request, "op_merge").unwrap_err();
            assert_eq!(error.code, ErrorCode::DirtyMember, "{name}: {error:?}");
            assert!(
                error
                    .message
                    .contains("commit it in the workspace root first")
            );
            assert!(no_open_record(temp.path()), "{name}");
            let head = backend.head(&lib).unwrap().commit;
            assert_eq!(head.as_deref(), Some(before.as_str()), "{name}");
        }
    }
}
