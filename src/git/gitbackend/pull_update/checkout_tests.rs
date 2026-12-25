//! The checkout pull's merge and fast-forward run (`WorktreeRule::checkout_tree`): under
//! pull's rule libgit2 refuses to overwrite an ignored entry, and gwz merge's rule still
//! replaces one, as in 1.0.18.

use std::fs;

use crate::git::tests::{TempDir, commit_file, run_git};

use super::checkout::{checkout_with, keeping_strategy, rebase_with};
use super::*;

/// `main` at A (`f.txt`), a branch `feature` one commit ahead that adds `out.txt` (and,
/// with `directory`, a file `build` where the user has an ignored directory); the
/// worktree is on `main` and holds the ignored entries.
fn repository(temp: &TempDir, directory: bool) -> (std::path::PathBuf, git2::Oid) {
    let repo = temp.path().join("repo");
    Git2Backend::new().create_repo(&repo).unwrap();
    let a = commit_file(&repo, "f.txt", "a\n", "A", &[]).unwrap();
    let a_oid = git2::Oid::from_str(&a).unwrap();
    run_git(&repo, &["branch", "feature"]);
    run_git(&repo, &["checkout", "feature"]);
    let b = commit_file(&repo, "out.txt", "incoming\n", "B", &[a_oid]).unwrap();
    let mut tip = git2::Oid::from_str(&b).unwrap();
    if directory {
        tip = git2::Oid::from_str(&commit_file(&repo, "build", "incoming\n", "C", &[tip]).unwrap())
            .unwrap();
    }
    run_git(&repo, &["checkout", "main"]);
    fs::write(repo.join(".git/info/exclude"), "out.txt\nbuild\n").unwrap();
    fs::write(repo.join("out.txt"), "MINE\n").unwrap();
    if directory {
        fs::create_dir_all(repo.join("build")).unwrap();
        fs::write(repo.join("build/obj.o"), "MINE\n").unwrap();
    }
    (repo, tip)
}

#[test]
fn pull_checkout_refuses_to_overwrite_an_ignored_file_or_directory() {
    let temp = TempDir::new("pull-checkout-ignored");
    let (repo_path, tip) = repository(&temp, true);
    let repo = git2::Repository::open(&repo_path).unwrap();
    let object = repo.find_object(tip, None).unwrap();

    let error = WorktreeRule::AllowUntracked
        .checkout_tree(&repo, &object)
        .unwrap_err();

    assert_eq!(error.code(), git2::ErrorCode::Conflict, "{error}");
    assert_eq!(
        fs::read_to_string(repo_path.join("out.txt")).unwrap(),
        "MINE\n"
    );
    assert_eq!(
        fs::read_to_string(repo_path.join("build/obj.o")).unwrap(),
        "MINE\n"
    );
    assert_eq!(
        fs::read_to_string(repo_path.join("f.txt")).unwrap(),
        "a\n",
        "the conflict pass wrote before it failed"
    );
}

#[test]
fn the_released_merge_rule_still_replaces_an_ignored_entry() {
    let temp = TempDir::new("merge-checkout-ignored");
    let (repo_path, tip) = repository(&temp, false);
    let repo = git2::Repository::open(&repo_path).unwrap();
    let object = repo.find_object(tip, None).unwrap();

    WorktreeRule::RequireClean
        .checkout_tree(&repo, &object)
        .unwrap();

    assert_eq!(
        fs::read_to_string(repo_path.join("out.txt")).unwrap(),
        "incoming\n"
    );
}

/// `main` at a commit tracking `d/a.txt`, `target` one commit ahead where `d` is a file,
/// and, on `main`, what appeared in `d/` after pull's last check: an ignored `d/x.o` and
/// an untracked `d/notes.txt`. `core.ignorecase` is on, as on macOS and Windows.
struct LateContent {
    _temp: TempDir,
    repo: std::path::PathBuf,
    before: String,
    target: String,
}

fn late_content(name: &str) -> LateContent {
    let temp = TempDir::new(name);
    let repo = temp.path().join("repo");
    Git2Backend::new().create_repo(&repo).unwrap();
    run_git(&repo, &["config", "core.ignorecase", "true"]);
    fs::write(repo.join(".git/info/exclude"), "*.o\n").unwrap();
    fs::create_dir(repo.join("d")).unwrap();
    commit_file(&repo, "d/a.txt", "a\n", "directory", &[]).unwrap();
    run_git(&repo, &["checkout", "-b", "target"]);
    replace_directory(&repo);
    let target = commit(&repo);
    run_git(&repo, &["checkout", "main"]);
    let before = commit(&repo);
    LateContent {
        _temp: temp,
        repo,
        before,
        target,
    }
}

/// Commit the replacement of the tracked directory `d` by a file.
fn replace_directory(repo: &Path) {
    run_git(repo, &["rm", "-r", "-q", "d"]);
    fs::write(repo.join("d"), "file\n").unwrap();
    run_git(repo, &["add", "d"]);
    run_git(repo, &["commit", "-q", "-m", "d is a file"]);
}

fn commit(repo: &Path) -> String {
    Git2Backend::new().head(repo).unwrap().commit.unwrap()
}

impl LateContent {
    fn appear(&self) {
        fs::write(self.repo.join("d/x.o"), "object\n").unwrap();
        fs::write(self.repo.join("d/notes.txt"), "notes\n").unwrap();
    }

    fn assert_content_kept(&self) {
        assert_eq!(
            fs::read_to_string(self.repo.join("d/x.o")).unwrap(),
            "object\n"
        );
        assert_eq!(
            fs::read_to_string(self.repo.join("d/notes.txt")).unwrap(),
            "notes\n"
        );
    }

    fn assert_kept(&self) {
        self.assert_content_kept();
        assert_eq!(commit(&self.repo), self.before, "HEAD moved");
    }
}

#[test]
fn pull_checkout_keeps_what_appears_in_a_directory_that_becomes_a_file() {
    let late = late_content("late-tree");
    late.appear();
    let repo = git2::Repository::open(&late.repo).unwrap();
    let object = repo
        .find_object(git2::Oid::from_str(&late.target).unwrap(), None)
        .unwrap();

    let result = WorktreeRule::AllowUntracked.checkout_tree(&repo, &object);

    late.assert_kept();
    result.unwrap_err();
    // The tracked file it had already removed comes back from the index.
    run_git(&late.repo, &["restore", "."]);
    late.assert_kept();
    assert_eq!(
        fs::read_to_string(late.repo.join("d/a.txt")).unwrap(),
        "a\n"
    );
}

#[test]
fn pull_rebase_fast_forward_keeps_what_appears_in_a_directory_that_becomes_a_file() {
    let late = late_content("late-fast-forward");
    late.appear();

    let result = Git2Backend::new().rebase_onto(&late.repo, "main", &late.target);

    late.assert_kept();
    result.unwrap_err();
}

#[test]
fn pull_rebase_keeps_what_appears_in_a_directory_the_new_base_makes_a_file() {
    let mut late = late_content("late-new-base");
    let base = git2::Oid::from_str(&late.before).unwrap();
    late.before = commit_file(&late.repo, "local.txt", "local\n", "local", &[base]).unwrap();
    late.appear();

    let result = Git2Backend::new().rebase_onto(&late.repo, "main", &late.target);

    late.assert_kept();
    result.unwrap_err();
    let repo = git2::Repository::open(&late.repo).unwrap();
    assert_eq!(
        repo.state(),
        git2::RepositoryState::Clean,
        "rebase left open"
    );
}

#[test]
fn pull_rebase_keeps_what_appears_in_a_directory_a_replayed_commit_makes_a_file() {
    let late = late_content("late-replay");
    run_git(&late.repo, &["checkout", "target"]);
    let target = git2::Oid::from_str(&late.target).unwrap();
    let local = commit_file(&late.repo, "local.txt", "local\n", "local", &[target]).unwrap();
    run_git(&late.repo, &["checkout", "main"]);
    let base = git2::Oid::from_str(&late.before).unwrap();
    let upstream = commit_file(&late.repo, "up.txt", "up\n", "upstream", &[base]).unwrap();
    run_git(&late.repo, &["branch", "upstream"]);
    // `target` holds the local commits to replay onto `upstream`; put the content in the
    // way once the new base is checked out by starting from a worktree that has `d/`.
    let backend = Git2Backend::new();
    let repo = git2::Repository::open(&late.repo).unwrap();
    let onto = repo
        .find_annotated_commit(git2::Oid::from_str(&upstream).unwrap())
        .unwrap();
    run_git(&late.repo, &["checkout", "target"]);
    assert_eq!(backend.head(&late.repo).unwrap().commit, Some(local));
    let mut rebase = rebase_keeping(&repo, &onto).unwrap();
    late.appear();

    let result = rebase.next().unwrap();

    late.assert_content_kept();
    let error = result.err().unwrap();
    assert_eq!(error.code(), git2::ErrorCode::Conflict, "{error}");
}

cfg_if::cfg_if! {
    if #[cfg(unix)] {
        /// A checkout that finds `d` turned into a link to `outside` as soon as the
        /// directory `d` is gone, which is before it writes the file `d`.
        fn checkout_that_meets_a_link(
            repo: &Path,
            outside: &Path,
        ) -> git2::build::CheckoutBuilder<'static> {
            fs::write(outside, "precious\n").unwrap();
            let (link, outside) = (repo.join("d"), outside.to_owned());
            let mut checkout = git2::build::CheckoutBuilder::new();
            checkout.safe().progress(move |_, _, _| {
                if link.symlink_metadata().is_err() {
                    std::os::unix::fs::symlink(&outside, &link).unwrap();
                }
            });
            checkout
        }

        #[test]
        fn pull_does_not_write_through_a_link_that_appears_where_a_directory_was() {
            for rebase in [false, true] {
                let late = late_content("late-link");
                let outside = late.repo.with_file_name("outside");
                let mut checkout = checkout_that_meets_a_link(&late.repo, &outside);
                let repo = git2::Repository::open(&late.repo).unwrap();
                let target = git2::Oid::from_str(&late.target).unwrap();
                let object = repo.find_object(target, None).unwrap();
                let strategy = keeping_strategy(&repo, &object.peel_to_tree().unwrap()).unwrap();

                let result = if rebase {
                    let upstream = repo.find_annotated_commit(target).unwrap();
                    rebase_with(&repo, &upstream, checkout, strategy).map(drop)
                } else {
                    checkout_with(&repo, &object, &mut checkout, strategy)
                };

                assert_eq!(fs::read_to_string(&outside).unwrap(), "precious\n");
                assert!(late.repo.join("d").is_symlink(), "the link was not in the way");
                result.unwrap_err();
            }
        }
    }
}

/// A rename by letter case alone, with nothing else changed, still lands under
/// `core.ignorecase`, spelled the new way on disk.
#[test]
fn pull_checkout_still_lands_a_rename_by_case_alone() {
    for (name, from, to) in [
        ("case-file", "Foo.txt", "foo.txt"),
        ("case-dir", "Docs/a.txt", "docs/a.txt"),
    ] {
        let temp = TempDir::new(name);
        let path = temp.path().join("repo");
        Git2Backend::new().create_repo(&path).unwrap();
        commit_file(&path, from, "same\n", "old case", &[]).unwrap();
        run_git(&path, &["checkout", "-b", "target"]);
        run_git(&path, &["mv", from, "moved.txt"]);
        fs::create_dir_all(path.join(to).parent().unwrap()).unwrap();
        run_git(&path, &["mv", "moved.txt", to]);
        run_git(&path, &["commit", "-q", "-m", "new case"]);
        let target = commit(&path);
        run_git(&path, &["checkout", "main"]);
        run_git(&path, &["config", "core.ignorecase", "true"]);
        let repo = git2::Repository::open(&path).unwrap();
        let object = repo
            .find_object(git2::Oid::from_str(&target).unwrap(), None)
            .unwrap();

        WorktreeRule::AllowUntracked
            .checkout_tree(&repo, &object)
            .unwrap();

        assert_eq!(fs::read_to_string(path.join(to)).unwrap(), "same\n");
        let spelled = fs::read_dir(&path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        let top = to.split('/').next().unwrap();
        assert!(spelled.iter().any(|entry| entry == top), "{spelled:?}");
    }
}

/// What a checkout replaces rather than writes over still lands under
/// `core.ignorecase`: a read-only file, and a rename by letter case whose content changes.
#[test]
fn pull_checkout_still_replaces_what_cannot_be_written_over() {
    let temp = TempDir::new("replace");
    let path = temp.path().join("repo");
    Git2Backend::new().create_repo(&path).unwrap();
    commit_file(&path, "locked.txt", "old\n", "one", &[]).unwrap();
    fs::write(path.join("Case.txt"), "old\n").unwrap();
    run_git(&path, &["add", "."]);
    run_git(&path, &["commit", "-q", "-m", "two"]);
    run_git(&path, &["checkout", "-b", "target"]);
    fs::write(path.join("locked.txt"), "new\n").unwrap();
    run_git(&path, &["rm", "-q", "Case.txt"]);
    fs::write(path.join("case.txt"), "new\n").unwrap();
    run_git(&path, &["add", "."]);
    run_git(&path, &["commit", "-q", "-m", "three"]);
    let target = commit(&path);
    run_git(&path, &["checkout", "main"]);
    run_git(&path, &["config", "core.ignorecase", "true"]);
    let locked = path.join("locked.txt");
    let mut permissions = fs::metadata(&locked).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&locked, permissions).unwrap();
    let repo = git2::Repository::open(&path).unwrap();
    let object = repo
        .find_object(git2::Oid::from_str(&target).unwrap(), None)
        .unwrap();

    let result = WorktreeRule::AllowUntracked.checkout_tree(&repo, &object);

    result.unwrap();
    assert_eq!(fs::read_to_string(&locked).unwrap(), "new\n");
    assert_eq!(fs::read_to_string(path.join("case.txt")).unwrap(), "new\n");
}

/// Only an update that writes a file where a tracked directory is, in any letter case,
/// needs the flag.
#[test]
fn only_a_directory_that_becomes_a_file_changes_the_checkout() {
    let late = late_content("strategy");
    let repo = git2::Repository::open(&late.repo).unwrap();
    let tree = |spec: &str| repo.revparse_single(spec).unwrap().peel_to_tree().unwrap();
    assert_ne!(keeping_strategy(&repo, &tree("target")).unwrap(), 0);
    assert_eq!(keeping_strategy(&repo, &tree("main")).unwrap(), 0);

    let blob = repo.blob(b"file\n").unwrap();
    let mut builder = repo.treebuilder(None).unwrap();
    builder.insert("D", blob, 0o100644).unwrap();
    let other_case = repo.find_tree(builder.write().unwrap()).unwrap();
    assert_ne!(keeping_strategy(&repo, &other_case).unwrap(), 0);
}
