use super::*;
use crate::test_backend::call;

// The CLI-backed commit primitive (WS6) and fail-fast behavior.

#[test]
fn prepared_push_preserves_wildcards_annotated_tags_shorthand_and_deletion() {
    let temp = TempDir::new("prepared-refspecs");
    let backend = Git2Backend::new();
    let path = temp.path().join("source");
    backend.create_repo(&path).unwrap();
    run_git(&path, &["config", "user.name", "GWZ"]);
    run_git(&path, &["config", "user.email", "gwz@example.invalid"]);
    let commit = commit_file(&path, "file", "one", "one", &[]).unwrap();
    let repo = git2::Repository::open(&path).unwrap();
    let branch = repo.head().unwrap().shorthand().unwrap().to_owned();
    let remote_path = temp.path().join("remote.git");
    let remote_repo = git2::Repository::init_bare(&remote_path).unwrap();
    backend
        .add_remote(&path, "origin", remote_path.to_str().unwrap())
        .unwrap();
    let object = repo
        .find_object(git2::Oid::from_str(&commit).unwrap(), None)
        .unwrap();
    let tag = repo
        .tag(
            "release",
            &object,
            &repo.signature().unwrap(),
            "annotated",
            false,
        )
        .unwrap();
    let plan = backend
        .prepare_push(&call(), &path, "origin", "+refs/tags/*:refs/tags/*")
        .unwrap();
    assert_eq!(plan.refspecs, vec![format!("+{tag}:refs/tags/release")]);
    repo.tag_lightweight("later", &object, false).unwrap();
    backend.push_prepared(&call(), &path, &plan).unwrap();
    assert_eq!(remote_repo.refname_to_id("refs/tags/release").unwrap(), tag);
    assert!(remote_repo.find_reference("refs/tags/later").is_err());
    let plan = backend
        .prepare_push(&call(), &path, "origin", &branch)
        .unwrap();
    assert_eq!(plan.refspecs, vec![format!("{commit}:refs/heads/{branch}")]);
    backend.push_prepared(&call(), &path, &plan).unwrap();
    assert_eq!(
        repo.refname_to_id(&format!("refs/remotes/origin/{branch}"))
            .unwrap()
            .to_string(),
        commit,
        "an unchanged configured destination retains ordinary tracking updates"
    );
    let plan = backend
        .prepare_push(&call(), &path, "origin", ":release")
        .unwrap();
    assert_eq!(plan.refspecs, vec![":refs/tags/release"]);
    backend.push_prepared(&call(), &path, &plan).unwrap();
    assert!(remote_repo.find_reference("refs/tags/release").is_err());
    let plan = backend.prepare_push(&call(), &path, "origin", ":").unwrap();
    assert_eq!(plan.refspecs, vec![format!("{commit}:refs/heads/{branch}")]);
}

#[test]
fn commit_creates_a_commit_and_self_verifies_head_advanced() {
    let temp = TempDir::new("commit-prim");
    let backend = Git2Backend::new();
    let repo = temp.path().join("repo");
    backend.create_repo(&repo).unwrap();
    // The CLI commit needs a resolvable identity (no ambient global identity assumed).
    run_git(&repo, &["config", "user.name", "GWZ"]);
    run_git(&repo, &["config", "user.email", "gwz@example.invalid"]);
    std::fs::write(repo.join("f.txt"), "x\n").unwrap();
    backend.stage_paths(&repo, &["f.txt"]).unwrap();

    let before = backend.head(&repo).unwrap().commit;
    let result = backend.commit(&repo, "first", false).unwrap();
    let after = backend.head(&repo).unwrap().commit;
    assert_eq!(after.as_deref(), Some(result.commit.as_str()));
    assert_ne!(before, after);
    assert!(
        status_porcelain(&repo).trim().is_empty(),
        "clean tree at the new commit"
    );
}

#[test]
fn commit_all_stages_tracked_modifications_like_git_commit_dash_a() {
    let temp = TempDir::new("commit-all");
    let backend = Git2Backend::new();
    let repo = temp.path().join("repo");
    backend.create_repo(&repo).unwrap();
    run_git(&repo, &["config", "user.name", "GWZ"]);
    run_git(&repo, &["config", "user.email", "gwz@example.invalid"]);
    let base = commit_file(&repo, "f.txt", "x\n", "base", &[]).unwrap();
    // Modify a tracked file without staging; `-a` must pick it up.
    std::fs::write(repo.join("f.txt"), "y\n").unwrap();
    assert!(backend.status(&repo).unwrap().unstaged > 0);

    let result = backend.commit(&repo, "second", true).unwrap();
    assert_ne!(result.commit, base);
    assert!(
        status_porcelain(&repo).trim().is_empty(),
        "clean after commit -a"
    );
}

#[cfg(unix)]
#[test]
fn named_push_reports_server_hook_rejection() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new("named-push-rejected");
    let remote_path = temp.path().join("remote.git");
    let remote = git2::Repository::init_bare(&remote_path).unwrap();
    let hook = remote_path.join("hooks/pre-receive");
    std::fs::write(&hook, "#!/bin/sh\necho policy-refusal >&2\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let connector = crate::test_support::Served::new(temp.path());
    let backend = Git2Backend::new().reaching_remotes_through(connector);
    let source = temp.path().join("source");
    backend.create_repo(&source).unwrap();
    commit_file(&source, "file", "content", "work", &[]).unwrap();
    backend
        .add_remote(&source, "origin", "http://nowhere.invalid/remote.git")
        .unwrap();
    let error = backend
        .push(&call(), &source, "origin", "HEAD:refs/heads/main")
        .unwrap_err();
    assert_eq!(
        error.code,
        crate::model::ErrorCode::RemoteRejected,
        "{}",
        error.message
    );
    assert!(remote.find_reference("refs/heads/main").is_err());
    std::fs::remove_file(hook).unwrap();
    backend
        .push(&call(), &source, "origin", "HEAD:refs/heads/main")
        .unwrap();
    assert_eq!(
        remote.find_reference("refs/heads/main").unwrap().target(),
        Some(
            backend
                .head(&source)
                .unwrap()
                .commit
                .unwrap()
                .parse()
                .unwrap()
        )
    );
}
