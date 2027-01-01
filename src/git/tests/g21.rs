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
            assert_eq!(
                error.message,
                "git was stopped: the operation was cancelled"
            );
        }
    }
    assert_eq!(Git2Backend::new().head(&repo).unwrap(), head);
    assert_eq!(Git2Backend::new().tag_list(&repo).unwrap(), ["old"]);
}

#[test]
fn a_program_that_does_not_start_is_a_failed_git_command() {
    let program = || Program::new("no-such-program-gwz");
    for error in [
        Programs::default().run("git x", program()).unwrap_err(),
        Programs::default()
            .run_on_terminal("git x", program())
            .unwrap_err(),
    ] {
        assert_eq!(error.code, ErrorCode::GitCommandFailed);
        let reason = error.message.strip_prefix("failed to run git x: ");
        // The system's words alone, as `std` gives them.
        assert!(
            reason.is_some_and(|reason| !reason.contains("no-such-program-gwz")),
            "{error}"
        );
    }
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
