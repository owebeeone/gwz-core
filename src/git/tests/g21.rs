use super::*;
use crate::git::programs::Programs;
use crate::model::ErrorCode;
use gwz_connect::Cancel;
use gwz_process::Program;

// The programs a backend starts: how they are cancelled, and how a failure reads.

fn repository(temp: &TempDir, name: &str) -> std::path::PathBuf {
    let repo = temp.path().join(name);
    Git2Backend::new().create_repo(&repo).unwrap();
    for setting in [
        ["user.name", "GWZ"],
        ["user.email", "gwz@example.invalid"],
        ["commit.gpgSign", "false"],
        ["core.hooksPath", ".git/hooks"],
    ] {
        run_git(&repo, &["config", setting[0], setting[1]]);
    }
    commit_file(&repo, "f.txt", "x\n", "base", &[]).unwrap();
    std::fs::write(repo.join("f.txt"), "y\n").unwrap();
    run_git(&repo, &["add", "f.txt"]);
    repo
}

/// There is one terminal, and whoever started the program decides who gets it. Two
/// backends that both took it would cancel each other's `git`.
#[test]
fn only_a_backend_that_is_lent_the_terminal_has_it() {
    assert!(!Programs::default().has_terminal());
    assert!(!Programs::new(Cancel::new(), None).has_terminal());
    assert!(Programs::new(Cancel::new(), Some(Default::default())).has_terminal());
}

/// Also through the copy of the backend that a tag request works with.
#[test]
fn a_cancelled_operation_commits_and_tags_nothing_and_says_it_was_cancelled() {
    let temp = TempDir::new("cancelled");
    let repo = repository(&temp, "repo");
    let head = Git2Backend::new().head(&repo).unwrap();
    Git2Backend::new()
        .tag_create(&repo, "old", None, false)
        .unwrap();

    let cancel = Cancel::new();
    let backend = Git2Backend::for_operation(cancel.clone(), Default::default());
    let copy = backend
        .with_transport(temp.path(), &Default::default())
        .unwrap()
        .unwrap();
    cancel.cancel();
    for backend in [backend, copy] {
        for error in [
            backend.commit(&repo, "work", false).unwrap_err(),
            backend.tag_create(&repo, "new", None, false).unwrap_err(),
            backend.tag_delete(&repo, "old").unwrap_err(),
        ] {
            assert_eq!(error.code, ErrorCode::Cancelled, "{error}");
            let message = error.message;
            assert!(
                message.starts_with("git ")
                    && message.ends_with(" was stopped: the operation was cancelled"),
                "{message}"
            );
        }
    }
    assert_eq!(Git2Backend::new().head(&repo).unwrap(), head);
    assert_eq!(Git2Backend::new().tag_list(&repo).unwrap(), ["old"]);
}

/// What a user without Git reads. The program has another name here, and is as missing.
#[test]
fn without_git_the_error_says_what_it_was_needed_for() {
    for (asks, terminal) in [
        (false, None),
        (true, None),
        (true, Some(Default::default())),
    ] {
        let error = Programs::new(Cancel::new(), terminal)
            .run_git(
                "git x",
                Program::new("no-such-program-gwz"),
                "a hook has to run",
                asks,
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::GitCommandFailed);
        assert_eq!(
            error.message,
            "git x needs the program git, which was not found: a hook has to run"
        );
    }
}

/// What `program` does is tested in gwz-cli, whose tests can run without a `git`.
#[test]
fn a_setting_that_cannot_be_used_stops_commits_and_tags() {
    let temp = TempDir::new("committer");
    let repo = repository(&temp, "repo");
    let head = Git2Backend::new().head(&repo).unwrap();
    let home = temp.path().join("home");
    std::fs::create_dir_all(home.join(".gwz.conf")).unwrap();
    std::fs::write(
        home.join(".gwz.conf/config"),
        "[git]\n\tcommits = sometimes\n",
    )
    .unwrap();
    let backend = Git2Backend::new().with_home(home);
    for error in [
        backend.commit(&repo, "work", true).unwrap_err(),
        backend.tag_create(&repo, "v1", None, false).unwrap_err(),
        backend.tag_delete(&repo, "v1").unwrap_err(),
    ] {
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert_eq!(
            error.message,
            "git.commits in ~/.gwz.conf/config has to be auto or program"
        );
    }
    assert_eq!(Git2Backend::new().head(&repo).unwrap(), head);
}

/// A Ctrl-C can kill what guards a program before that has started, and be
/// heard only a moment later.
#[test]
fn a_program_that_ctrl_c_kept_from_starting_was_cancelled() {
    let cancel = Cancel::new();
    let programs = Programs::new(cancel.clone(), None);
    let not_started = |kind| gwz_process::ProcessError::NotStarted {
        program: "git".into(),
        source: std::io::Error::new(kind, "failed to fill whole buffer"),
    };
    let error = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            cancel.cancel();
        });
        programs.failed("git x", &not_started(std::io::ErrorKind::UnexpectedEof))
    });
    assert_eq!(error.code, ErrorCode::Cancelled);
    assert_eq!(
        error.message,
        "git x was stopped: the operation was cancelled"
    );
    let error = programs.failed("git x", &not_started(std::io::ErrorKind::NotFound));
    assert_eq!(error.code, ErrorCode::Cancelled);
}

/// Each hook stays a moment, and looks whether the other one is there.
#[test]
fn programs_that_may_ask_run_one_at_a_time() {
    let temp = TempDir::new("one-at-a-time");
    let backend = Git2Backend::for_operation(Cancel::new(), Some(Default::default()));
    std::thread::scope(|scope| {
        for (name, other) in [("a", "b"), ("b", "a")] {
            let repo = repository(&temp, name);
            let hook = repo.join(".git/hooks/pre-commit");
            std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
            let script = format!(
                "#!/bin/sh\n: >../{name}.runs\nsleep 0.5\n\
                 test -e ../{other}.runs && : >../both\nrm ../{name}.runs\n"
            );
            std::fs::write(&hook, script).unwrap();
            cfg_if::cfg_if! {
                if #[cfg(unix)] {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&hook, PermissionsExt::from_mode(0o755)).unwrap();
                }
            }
            let backend = backend.clone();
            scope.spawn(move || backend.commit(&repo, "work", false).unwrap());
        }
    });
    assert!(!temp.path().join("both").exists());
}
