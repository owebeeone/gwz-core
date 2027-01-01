use super::*;
use crate::test_backend::{CloneRepo as _, call};

// GWZTagPlan Phase 1: local git-tag primitives — create (lightweight / annotated), list, delete.

fn repo_with_commit(temp: &TempDir, backend: &Git2Backend) -> (std::path::PathBuf, String) {
    let repo = temp.path().join("repo");
    backend.create_repo(&repo).unwrap();
    run_git(&repo, &["config", "user.name", "GWZ"]);
    run_git(&repo, &["config", "user.email", "gwz@example.invalid"]);
    let base = commit_file(&repo, "f.txt", "x\n", "base", &[]).unwrap();
    (repo, base)
}

#[test]
fn tag_create_lightweight_then_list_and_delete() {
    let temp = TempDir::new("tag-prim");
    let backend = Git2Backend::new();
    let (repo, base) = repo_with_commit(&temp, &backend);

    assert!(backend.tag_list(&repo).unwrap().is_empty());

    let result = backend.tag_create(&repo, "v1", None, false).unwrap();
    assert_eq!(result.name, "v1");
    assert_eq!(result.commit, base, "lightweight tag points at HEAD commit");
    assert_eq!(backend.tag_list(&repo).unwrap(), vec!["v1".to_owned()]);

    backend.tag_delete(&repo, "v1").unwrap();
    assert!(
        backend.tag_list(&repo).unwrap().is_empty(),
        "tag gone after delete"
    );
}

#[test]
fn tag_create_annotated_carries_message() {
    let temp = TempDir::new("tag-annot");
    let backend = Git2Backend::new();
    let (repo, base) = repo_with_commit(&temp, &backend);

    let result = backend
        .tag_create(&repo, "rel", Some("release one"), false)
        .unwrap();
    assert!(backend.tag_list(&repo).unwrap().contains(&"rel".to_owned()));
    assert_eq!(result.commit, base, "result commit is the peeled target");

    // An annotated tag creates a real tag object (a lightweight tag would resolve straight
    // to a commit instead).
    let opened = git2::Repository::open(&repo).unwrap();
    let object = opened.revparse_single("refs/tags/rel").unwrap();
    let tag = object.as_tag().expect("annotated tag is a tag object");
    assert_eq!(
        tag.message().unwrap().map(str::trim),
        Some("release one"),
        "annotation message round-trips"
    );
}

#[test]
fn tag_create_errors_on_duplicate() {
    let temp = TempDir::new("tag-dup");
    let backend = Git2Backend::new();
    let (repo, _base) = repo_with_commit(&temp, &backend);

    backend.tag_create(&repo, "v1", None, false).unwrap();
    assert!(
        backend.tag_create(&repo, "v1", None, false).is_err(),
        "creating a duplicate tag must fail"
    );
}

#[test]
fn tag_list_is_sorted() {
    let temp = TempDir::new("tag-sort");
    let backend = Git2Backend::new();
    let (repo, _base) = repo_with_commit(&temp, &backend);

    backend.tag_create(&repo, "b", None, false).unwrap();
    backend.tag_create(&repo, "a", None, false).unwrap();
    assert_eq!(
        backend.tag_list(&repo).unwrap(),
        vec!["a".to_owned(), "b".to_owned()]
    );
}

#[test]
fn tag_fetch_brings_remote_tags_local() {
    let temp = TempDir::new("tag-fetch");
    let backend = Git2Backend::new();

    // A bare remote, plus repo A that publishes main to it.
    let bare = temp.path().join("remote.git");
    init_bare_main(&bare);
    let repo_a = temp.path().join("a");
    backend.create_repo(&repo_a).unwrap();
    run_git(&repo_a, &["config", "user.name", "GWZ"]);
    run_git(&repo_a, &["config", "user.email", "gwz@example.invalid"]);
    commit_file(&repo_a, "f.txt", "x\n", "base", &[]).unwrap();
    backend
        .add_remote(&repo_a, "origin", bare.to_str().unwrap())
        .unwrap();
    backend
        .push(
            &call(),
            &repo_a,
            "origin",
            "refs/heads/main:refs/heads/main",
        )
        .unwrap();

    // Repo B clones before the tag exists, so it has no tags yet.
    let repo_b = temp.path().join("b");
    backend
        .clone_repo(&call(), bare.to_str().unwrap(), &repo_b)
        .unwrap();
    assert!(backend.tag_list(&repo_b).unwrap().is_empty());

    // Repo A creates a tag and pushes it (push reused for tags).
    backend.tag_create(&repo_a, "v1", None, false).unwrap();
    backend
        .push(&call(), &repo_a, "origin", "refs/tags/v1:refs/tags/v1")
        .unwrap();

    // Repo B fetches it.
    backend.tag_fetch(&call(), &repo_b, "origin").unwrap();
    assert!(
        backend
            .tag_list(&repo_b)
            .unwrap()
            .contains(&"v1".to_owned()),
        "remote tag fetched into the local repo"
    );
}

/// The work that leaves a lock file if the process ends in it is given to the program.
#[test]
fn a_commit_a_tag_and_the_writing_of_an_index_are_work_to_finish() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let temp = TempDir::new("finishing");
    let (repo, _) = repo_with_commit(&temp, &Git2Backend::new());
    let times = std::sync::Arc::new(AtomicUsize::new(0));
    let (lock, count) = (repo.join(".git/index.lock"), times.clone());
    let backend = Git2Backend::new().finishing_with(move |work| {
        assert!(!lock.exists());
        work();
        assert!(!lock.exists());
        count.fetch_add(1, Ordering::SeqCst);
    });
    std::fs::write(repo.join("more"), "more").unwrap();
    backend.stage_paths(&repo, &["more"]).unwrap();
    assert_eq!(times.load(Ordering::SeqCst), 1);
    backend.commit(&repo, "more", false).unwrap();
    assert_eq!(times.load(Ordering::SeqCst), 2);
    backend.tag_create(&repo, "v1", None, false).unwrap();
    assert_eq!(times.load(Ordering::SeqCst), 3);
    backend.tag_delete(&repo, "v1").unwrap();
    assert_eq!(times.load(Ordering::SeqCst), 4);

    // What moves a branch, an index or a working tree, as `merge`, `switch` and `stash` do.
    backend.branch_create(&repo, "side", "HEAD").unwrap();
    backend.switch_branch(&repo, "side").unwrap();
    assert_eq!(times.load(Ordering::SeqCst), 6);
    std::fs::write(repo.join("more"), "side").unwrap();
    backend.stage_paths(&repo, &["more"]).unwrap();
    backend.commit(&repo, "side", false).unwrap();
    backend.switch_branch(&repo, "main").unwrap();
    assert_eq!(times.load(Ordering::SeqCst), 9);
    backend.merge_upstream(&repo, "main", "side").unwrap();
    assert_eq!(times.load(Ordering::SeqCst), 10);
    std::fs::write(repo.join("more"), "stash").unwrap();
    backend
        .stash_push(&repo, "kept", GitStashPushOptions::default())
        .unwrap();
    assert_eq!(times.load(Ordering::SeqCst), 11);
    assert_eq!(std::fs::read(repo.join("more")).unwrap(), b"side");
}
