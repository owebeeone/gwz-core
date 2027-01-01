//! A merge moves the commit that a repository records for a submodule, and not what is
//! checked out in it, as `git merge` does.

use super::*;
use crate::git::GitRepositoryState as RepositoryState;

const ONE: &str = "one";
const TWO: &str = "two";

/// Two members, `app` and `lib`. `app` has the submodule `sub`.
struct Place {
    temp: TempDir,
    backend: crate::git::Git2Backend,
    app: PathBuf,
    lib: PathBuf,
}

impl Place {
    fn new(name: &str) -> Self {
        let temp = TempDir::new(name);
        let backend = crate::git::Git2Backend::new();
        let _fixture = init_two_member_workspace(temp.path(), &backend);
        let (app, lib) = (temp.path().join("app"), temp.path().join("lib"));
        git2::Repository::init(app.join("sub")).unwrap();
        let place = Self {
            temp,
            backend,
            app,
            lib,
        };
        commit_file(&place.sub(), "f", ONE, ONE, &[]).unwrap();
        let modules = "[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n";
        fs::write(place.app.join(".gitmodules"), modules).unwrap();
        place
            .backend
            .stage_paths(&place.app, &[".gitmodules"])
            .unwrap();
        place.record("sub at one");
        let request = crate::CaptureRequest {
            meta: request_meta(),
        };
        handle_capture(&place.backend, place.temp.path(), request, "op_capture").unwrap();
        commit_workspace_root(place.temp.path());
        place
    }

    fn sub(&self) -> PathBuf {
        self.app.join("sub")
    }

    /// Commits `text` in the submodule.
    fn advance(&self, text: &str) -> String {
        let head = self.backend.head(&self.sub()).unwrap().commit.unwrap();
        let parent = git2::Oid::from_str(&head).unwrap();
        commit_file(&self.sub(), "f", text, text, &[parent]).unwrap()
    }

    /// Checks `commit` out in the submodule, as `git submodule update` does.
    fn update(&self, commit: &str) {
        self.backend.checkout_commit(&self.sub(), commit).unwrap();
    }

    /// Commits in the member what is checked out in the submodule.
    fn record(&self, message: &str) {
        let repository = git2::Repository::open(&self.app).unwrap();
        let mut index = repository.index().unwrap();
        index.add_path(Path::new("sub")).unwrap();
        index.write().unwrap();
        self.backend.commit(&self.app, message, false).unwrap();
    }

    /// On `feature/source` the member records a later commit, which it gives with the first.
    /// The submodule is at the first one again.
    fn moved_on_source(&self) -> (String, String) {
        let one = self.backend.head(&self.sub()).unwrap().commit.unwrap();
        self.backend
            .branch_create(&self.app, "feature/source", "HEAD")
            .unwrap();
        self.backend
            .switch_branch(&self.app, "feature/source")
            .unwrap();
        let two = self.advance(TWO);
        self.record("sub at two");
        self.update(&one);
        // The switch is strict about a submodule at another commit.
        git2::Repository::open(&self.app)
            .unwrap()
            .set_head("refs/heads/main")
            .unwrap();
        self.backend
            .reset_hard(&self.app, "main", "refs/heads/main")
            .unwrap();
        (one, two)
    }

    fn merge(&self, members: &[&str], operation: &str) -> crate::MergeResponse {
        let mut request = request(false);
        request.meta.selection = Some(crate::Selection {
            targets: members.iter().map(|name| (*name).to_owned()).collect(),
            ..Default::default()
        });
        handle_merge(&self.backend, self.temp.path(), request, operation).unwrap()
    }

    fn resume(&self, op: crate::MergeOp, merge: &crate::MergeResponse) -> crate::MergeResponse {
        let request = recovery_request(op, merge.merge_id.clone());
        handle_merge(&self.backend, self.temp.path(), request, "op_resume").unwrap()
    }

    fn recorded(&self) -> String {
        let index = git2::Repository::open(&self.app).unwrap().index().unwrap();
        index.get_path(Path::new("sub"), 0).unwrap().id.to_string()
    }

    fn checked_out(&self) -> String {
        fs::read_to_string(self.sub().join("f")).unwrap()
    }
}

#[test]
fn a_merge_that_moves_a_submodule_completes_and_the_next_one_too() {
    let place = Place::new("merge-submodule");
    let (_, two) = place.moved_on_source();
    let merged = place.merge(&["app"], "op_first");
    assert_eq!(merged.state, crate::MergeOperationState::Completed);
    assert_eq!(
        merged.repos[0].state,
        crate::MergeParticipantState::FastForwarded
    );
    assert_eq!(
        (place.recorded(), place.checked_out()),
        (two, ONE.to_owned())
    );

    // The submodule is behind now, which is in nobody's way.
    place
        .backend
        .branch_delete(&place.app, "feature/source")
        .unwrap();
    let head = place.backend.head(&place.app).unwrap().commit.unwrap();
    let repository = git2::Repository::open(&place.app).unwrap();
    let head = repository
        .find_commit(git2::Oid::from_str(&head).unwrap())
        .unwrap();
    let mut tree = repository.treebuilder(Some(&head.tree().unwrap())).unwrap();
    let blob = repository.blob(b"new").unwrap();
    tree.insert("new", blob, 0o100_644).unwrap();
    let tree = repository.find_tree(tree.write().unwrap()).unwrap();
    let who = git2::Signature::now("t", "t@example.invalid").unwrap();
    let name = Some("refs/heads/feature/source");
    repository
        .commit(name, &who, &who, "new", &tree, &[&head])
        .unwrap();
    let merged = place.merge(&["app"], "op_second");
    assert_eq!(merged.state, crate::MergeOperationState::Completed);
    assert_eq!(fs::read(place.app.join("new")).unwrap(), b"new");
    assert_eq!(place.checked_out(), ONE);
}

#[test]
fn a_member_whose_submodule_moved_is_rolled_back() {
    for (number, updated) in [false, true].into_iter().enumerate() {
        let place = Place::new("merge-submodule-abort");
        let (one, two) = place.moved_on_source();
        feature_commit(&place.backend, &place.lib, "README.md", "theirs\n");
        let ours = place.backend.head(&place.lib).unwrap().commit.unwrap();
        let parent = git2::Oid::from_str(&ours).unwrap();
        commit_file(&place.lib, "README.md", "ours\n", "ours", &[parent]).unwrap();

        let merge = place.merge(&["app", "lib"], "op_merge");
        assert_eq!(merge.state, crate::MergeOperationState::AwaitingResolution);
        assert_eq!(place.recorded(), two);
        if updated {
            place.update(&two);
        }
        let aborted = place.resume(crate::MergeOp::Abort, &merge);
        assert_eq!(
            aborted.state,
            crate::MergeOperationState::Aborted,
            "{number}"
        );
        assert_eq!(place.recorded(), one);
        assert_eq!(place.checked_out(), if updated { TWO } else { ONE });
    }
}

#[test]
fn a_submodule_that_both_sides_moved_is_a_conflict_to_resolve_or_to_abort() {
    for op in [crate::MergeOp::Resume, crate::MergeOp::Abort] {
        let place = Place::new("merge-submodule-conflict");
        let (_, two) = place.moved_on_source();
        let three = place.advance("three");
        place.record("sub at three");

        let merge = place.merge(&["app"], "op_merge");
        assert_eq!(merge.state, crate::MergeOperationState::AwaitingResolution);
        assert_eq!(merge.repos[0].conflict_paths, ["sub"]);
        let head = place.backend.head(&place.sub()).unwrap();
        if op == crate::MergeOp::Resume {
            place.update(&two);
            // As `gwz add` does while a merge is open.
            place
                .backend
                .stage_paths_allowing_other_conflicts(&place.app, &["sub"])
                .unwrap();
            let done = place.resume(op, &merge);
            assert_eq!(done.state, crate::MergeOperationState::Completed);
            assert_eq!(place.recorded(), two);
        } else {
            // Work in the submodule, and its repository, are not the merge's to touch.
            fs::write(place.sub().join("f"), "work").unwrap();
            fs::write(place.sub().join("note"), "mine").unwrap();
            let done = place.resume(op, &merge);
            assert_eq!(done.state, crate::MergeOperationState::Aborted);
            assert_eq!(place.recorded(), three);
            assert_eq!(place.checked_out(), "work");
            assert_eq!(fs::read(place.sub().join("note")).unwrap(), b"mine");
            assert_eq!(place.backend.head(&place.sub()).unwrap(), head);
        }
        assert_eq!(
            place.backend.repository_state(&place.app).unwrap(),
            RepositoryState::Clean
        );
    }
}

#[test]
fn a_change_of_the_recorded_commit_and_other_work_still_count() {
    let place = Place::new("submodule-status");
    let status = || crate::git::status_besides_submodules(&place.backend, &place.app).unwrap();
    place.advance(TWO);
    assert!(place.backend.status(&place.app).unwrap().is_dirty);
    assert!(!status().is_dirty && status().files.is_empty());
    fs::write(place.app.join("README.md"), "work").unwrap();
    assert!(status().is_dirty && status().unstaged == 1);
    git2::Repository::open(&place.app)
        .unwrap()
        .checkout_head(Some(
            git2::build::CheckoutBuilder::new()
                .path("README.md")
                .force(),
        ))
        .unwrap();
    place.backend.stage_paths(&place.app, &["sub"]).unwrap();
    assert!(status().is_dirty && status().staged == 1);
}

/// `feature/source` changes `README.md` and adds the submodule `new`, `main` changes
/// `README.md` too, and the merge of both waits. With the folder of `new`.
fn with_an_added_submodule(name: &str) -> (Place, crate::MergeResponse, PathBuf) {
    let place = Place::new(name);
    let commit = place.backend.head(&place.sub()).unwrap().commit.unwrap();
    let (_, source) = feature_commit(&place.backend, &place.app, "README.md", "theirs\n");
    let repository = git2::Repository::open(&place.app).unwrap();
    let source = repository
        .find_commit(git2::Oid::from_str(&source).unwrap())
        .unwrap();
    let mut tree = repository
        .treebuilder(Some(&source.tree().unwrap()))
        .unwrap();
    let commit = git2::Oid::from_str(&commit).unwrap();
    tree.insert("new", commit, 0o160_000).unwrap();
    let blob = repository.blob(b"odd").unwrap();
    tree.insert("#odd# ", blob, 0o100_644).unwrap();
    commit_on_source(&repository, tree.write().unwrap());
    fs::write(place.app.join("README.md"), "ours\n").unwrap();
    place
        .backend
        .stage_paths(&place.app, &["README.md"])
        .unwrap();
    place.backend.commit(&place.app, "ours", false).unwrap();
    let merge = place.merge(&["app"], "op_merge");
    assert_eq!(merge.state, crate::MergeOperationState::AwaitingResolution);
    let new = place.app.join("new");
    (place, merge, new)
}

#[test]
fn an_abort_does_not_delete_work_in_a_submodule_that_the_merge_added() {
    let (place, merge, new) = with_an_added_submodule("merge-added-submodule-abort");
    git2::Repository::init(&new).unwrap();
    commit_file(&new, "f", "work", "work", &[]).unwrap();
    let abort = || {
        let request = recovery_request(crate::MergeOp::Abort, merge.merge_id.clone());
        handle_merge(&place.backend, place.temp.path(), request, "op_abort")
    };
    let error = abort().unwrap_err();
    assert!(
        error.message.contains("added the submodule 'new'"),
        "{error:?}"
    );
    assert_eq!(fs::read(new.join("f")).unwrap(), b"work");
    fs::rename(&new, place.temp.path().join("saved")).unwrap();
    fs::create_dir(&new).unwrap();
    assert_eq!(abort().unwrap().state, crate::MergeOperationState::Aborted);
    assert!(!new.exists());
    // libgit2 would take this name for a comment in a list of patterns.
    assert!(!place.app.join("#odd# ").exists());
}

#[test]
fn work_in_a_submodule_that_the_merge_added_is_not_in_the_way_of_its_end() {
    let (place, merge, new) = with_an_added_submodule("merge-added-submodule-continue");
    git2::Repository::init(&new).unwrap();
    commit_file(&new, "f", "work", "work", &[]).unwrap();
    fs::write(place.app.join("README.md"), "both\n").unwrap();
    place
        .backend
        .stage_paths_allowing_other_conflicts(&place.app, &["README.md"])
        .unwrap();
    let done = place.resume(crate::MergeOp::Resume, &merge);
    assert_eq!(done.state, crate::MergeOperationState::Completed);
    assert_eq!(fs::read(new.join("f")).unwrap(), b"work");
}

#[test]
fn a_submodule_that_this_side_removed_and_the_other_moved_can_be_aborted() {
    let place = Place::new("merge-submodule-removed");
    place.moved_on_source();
    let mut index = git2::Repository::open(&place.app).unwrap().index().unwrap();
    index.remove_path(Path::new("sub")).unwrap();
    index.write().unwrap();
    fs::rename(place.sub(), place.temp.path().join("parked")).unwrap();
    place.backend.commit(&place.app, "no sub", false).unwrap();
    let merge = place.merge(&["app"], "op_merge");
    assert_eq!(merge.state, crate::MergeOperationState::AwaitingResolution);
    let done = place.resume(crate::MergeOp::Abort, &merge);
    assert_eq!(done.state, crate::MergeOperationState::Aborted);
    assert!(!place.sub().exists());
}

fn commit_on_source(repository: &git2::Repository, tree: git2::Oid) {
    let name = "refs/heads/feature/source";
    let parent = repository.find_reference(name).unwrap();
    let parent = parent.peel_to_commit().unwrap();
    let tree = repository.find_tree(tree).unwrap();
    let who = git2::Signature::now("t", "t@example.invalid").unwrap();
    repository
        .commit(Some(name), &who, &who, "theirs", &tree, &[&parent])
        .unwrap();
}

/// `feature/source` has a folder with a file in place of the submodule.
fn replaced_on_source(place: &Place) {
    feature_commit(&place.backend, &place.app, "other", "theirs\n");
    let repository = git2::Repository::open(&place.app).unwrap();
    let source = repository
        .find_reference("refs/heads/feature/source")
        .unwrap();
    let mut folder = repository.treebuilder(None).unwrap();
    let blob = repository.blob(b"theirs").unwrap();
    folder.insert("f", blob, 0o100_644).unwrap();
    let folder = folder.write().unwrap();
    let mut tree = repository
        .treebuilder(Some(&source.peel_to_tree().unwrap()))
        .unwrap();
    tree.insert("sub", folder, 0o040_000).unwrap();
    commit_on_source(&repository, tree.write().unwrap());
}

#[test]
fn a_merge_does_not_delete_work_in_a_submodule_that_the_other_side_replaced() {
    let place = Place::new("merge-submodule-replaced");
    replaced_on_source(&place);
    fs::write(place.sub().join("f"), "work").unwrap();
    let before = place.backend.head(&place.app).unwrap();
    let mut start = request(false);
    start.meta.selection = Some(crate::Selection {
        targets: vec!["app".to_owned()],
        ..Default::default()
    });
    let refused = handle_merge(&place.backend, place.temp.path(), start, "op_merge");
    let error = refused.unwrap_err();
    assert_eq!(error.code, ErrorCode::DirtyMember, "{error:?}");
    assert!(error.message.contains("submodule 'sub'"), "{error:?}");
    assert_eq!(place.checked_out(), "work");
    assert!(place.sub().join(".git").exists());
    assert_eq!(place.backend.head(&place.app).unwrap(), before);

    fs::rename(place.sub(), place.temp.path().join("saved")).unwrap();
    fs::create_dir(place.sub()).unwrap();
    let merge = place.merge(&["app"], "op_again");
    assert_eq!(merge.state, crate::MergeOperationState::Completed);
    assert_eq!(place.checked_out(), "theirs");
}

#[test]
fn work_in_a_submodule_that_the_other_side_never_had_is_in_nobodys_way() {
    let place = Place::new("merge-submodule-of-this-side");
    feature_commit(&place.backend, &place.app, "other", "theirs\n");
    let mine = place.app.join("mine");
    git2::Repository::init(&mine).unwrap();
    commit_file(&mine, "f", "mine", "mine", &[]).unwrap();
    let repository = git2::Repository::open(&place.app).unwrap();
    let mut index = repository.index().unwrap();
    index.add_path(Path::new("mine")).unwrap();
    index.write().unwrap();
    place.backend.commit(&place.app, "mine", false).unwrap();
    fs::write(mine.join("f"), "work").unwrap();
    let merge = place.merge(&["app"], "op_merge");
    assert_eq!(merge.state, crate::MergeOperationState::Completed);
    assert_eq!(fs::read(mine.join("f")).unwrap(), b"work");
}
