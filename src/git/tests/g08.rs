use super::*;

// The CLI-backed commit primitive (WS6) and SSH fail-fast behavior.

#[test]
fn prepared_push_preserves_wildcards_annotated_tags_shorthand_and_deletion() {
    let temp = TempDir::new("prepared-refspecs");
    let backend = Git2Backend::without_credential_helpers();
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
        .prepare_push(&path, "origin", "+refs/tags/*:refs/tags/*")
        .unwrap();
    assert_eq!(plan.refspecs, vec![format!("+{tag}:refs/tags/release")]);
    repo.tag_lightweight("later", &object, false).unwrap();
    backend.push_prepared(&path, &plan).unwrap();
    assert_eq!(remote_repo.refname_to_id("refs/tags/release").unwrap(), tag);
    assert!(remote_repo.find_reference("refs/tags/later").is_err());
    let plan = backend.prepare_push(&path, "origin", &branch).unwrap();
    assert_eq!(plan.refspecs, vec![format!("{commit}:refs/heads/{branch}")]);
    backend.push_prepared(&path, &plan).unwrap();
    assert_eq!(
        repo.refname_to_id(&format!("refs/remotes/origin/{branch}"))
            .unwrap()
            .to_string(),
        commit,
        "an unchanged configured destination retains ordinary tracking updates"
    );
    let plan = backend.prepare_push(&path, "origin", ":release").unwrap();
    assert_eq!(plan.refspecs, vec![":refs/tags/release"]);
    backend.push_prepared(&path, &plan).unwrap();
    assert!(remote_repo.find_reference("refs/tags/release").is_err());
    let plan = backend.prepare_push(&path, "origin", ":").unwrap();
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

// SSH robustness: fail fast instead of hanging on auth/handshake stalls.

#[test]
fn ssh_credential_callback_gives_up_after_one_agent_attempt() {
    // libgit2 re-invokes the credentials callback after each auth rejection. We must
    // offer the agent once, then return an error — never re-offer it (which would loop).
    let mut attempts = 0u32;
    let first = remote_credential(
        "ssh://git@example.invalid/x.git",
        Some("git"),
        git2::CredentialType::SSH_KEY,
        CredentialHelperPolicy::Disabled,
        &mut attempts,
    );
    assert!(first.is_ok(), "first ssh-key request offers the agent");
    let second = remote_credential(
        "ssh://git@example.invalid/x.git",
        Some("git"),
        git2::CredentialType::SSH_KEY,
        CredentialHelperPolicy::Disabled,
        &mut attempts,
    );
    assert!(
        second.is_err(),
        "second ssh-key request must give up, not loop"
    );
    // The username-negotiation phase must not consume an ssh attempt.
    let mut username_attempts = 0u32;
    let _ = remote_credential(
        "ssh://git@example.invalid/x.git",
        None,
        git2::CredentialType::USERNAME,
        CredentialHelperPolicy::Disabled,
        &mut username_attempts,
    );
    assert_eq!(username_attempts, 0);
}

#[test]
fn ssh_clone_times_out_instead_of_hanging() {
    use std::io::Read;

    // The stall limit is process-wide, so a short one needs its own process.
    if !child::in_child(
        "git::tests::g08::ssh_clone_times_out_instead_of_hanging",
        &[],
    ) {
        return;
    }
    crate::git::configure_server_timeout_ms(500).unwrap();
    let temp = TempDir::new("ssh-timeout");
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    // A server that accepts the TCP connection but never speaks SSH — libssh2 would block
    // forever reading the banner. With a server timeout set, it must fail fast instead.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 64];
            let _ = stream.read(&mut buf); // read the client banner, never reply
            std::thread::sleep(Duration::from_secs(30));
        }
    });

    let url = format!("ssh://git@127.0.0.1:{port}/x.git");
    let start = Instant::now();
    let result = Git2Backend::new().clone_repo(&url, &temp.path().join("clone"));
    let elapsed = start.elapsed();
    assert!(
        result.is_err(),
        "clone of a silent SSH endpoint must fail, not hang"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "must terminate quickly via the timeout (took {elapsed:?})"
    );
}

#[cfg(unix)]
#[test]
fn named_push_reports_server_hook_rejection() {
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    struct Daemon(std::process::Child);
    impl Drop for Daemon {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let temp = TempDir::new("named-push-rejected");
    let remote_path = temp.path().join("remote.git");
    let remote = git2::Repository::init_bare(&remote_path).unwrap();
    let hook = remote_path.join("hooks/pre-receive");
    std::fs::write(&hook, "#!/bin/sh\necho policy-refusal >&2\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut daemon = Daemon(
        Command::new("git")
            .args([
                "daemon",
                "--reuseaddr",
                "--export-all",
                "--enable=receive-pack",
                "--listen=127.0.0.1",
            ])
            .arg(format!("--port={port}"))
            .arg(format!("--base-path={}", temp.path().display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(daemon.0.try_wait().unwrap().is_none(), "git daemon exited");
        assert!(Instant::now() < deadline, "git daemon did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    let backend = Git2Backend::new();
    let source = temp.path().join("source");
    backend.create_repo(&source).unwrap();
    commit_file(&source, "file", "content", "work", &[]).unwrap();
    backend
        .add_remote(
            &source,
            "origin",
            &format!("git://127.0.0.1:{port}/remote.git"),
        )
        .unwrap();
    let error = backend
        .push(&source, "origin", "HEAD:refs/heads/main")
        .unwrap_err();
    assert_eq!(error.code, crate::model::ErrorCode::RemoteRejected);
    assert!(remote.find_reference("refs/heads/main").is_err());
    std::fs::remove_file(hook).unwrap();
    backend
        .push(&source, "origin", "HEAD:refs/heads/main")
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
