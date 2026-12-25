//! Credential helpers are asked once, and configuration errors do not repeat a
//! file's text.

use crate::test_backend::call;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::time::{Duration, Instant};

use super::*;
use crate::model::ErrorCode;

/// Runs `test` again in a child whose only helper is the shell text `helper`,
/// in a home of its own; see [`child::in_child`].
fn in_child_with_helper(test: &str, home: &Path, helper: &str) -> bool {
    std::fs::create_dir_all(home).unwrap();
    let settings = format!("[credential]\n\thelper = \"{helper}\"\n");
    std::fs::write(home.join(".gitconfig"), settings).unwrap();
    child::in_child(
        test,
        &[
            ("HOME", home.as_os_str()),
            ("USERPROFILE", home.as_os_str()),
            ("XDG_CONFIG_HOME", home.as_os_str()),
            ("GIT_CONFIG_NOSYSTEM", "1".as_ref()),
        ],
    )
}

/// A server that answers every request with 401.
fn refusing_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                while let Ok(read) = stream.read(&mut buffer) {
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    if request.ends_with(b"\r\n\r\n") {
                        request.clear();
                        let _ = stream.write_all(
                            b"HTTP/1.1 401 Unauthorized\r\n\
                              WWW-Authenticate: Basic realm=\"fixture\"\r\n\
                              Content-Length: 0\r\n\r\n",
                        );
                    }
                }
            });
        }
    });
    port
}

#[test]
fn a_refused_credential_helper_is_not_asked_again() {
    let temp = TempDir::new("helper-once");
    let home = temp.path().join("home");
    let shell_path = home.join("asked").to_string_lossy().replace('\\', "/");
    let helper = format!(
        "!f() {{ echo asked >> '{shell_path}'; echo username=dummy; echo password=dummy; }}; f"
    );
    let test = "git::tests::g20::a_refused_credential_helper_is_not_asked_again";
    if !in_child_with_helper(test, &home, &helper) {
        return;
    }
    let count = std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join("asked");
    let url = format!("http://127.0.0.1:{}/x.git", refusing_server());
    let backend = Git2Backend::new();
    let repo = temp.path().join("repo");
    backend.create_repo(&repo).unwrap();
    backend.add_remote(&repo, "origin", &url).unwrap();

    let error = backend.fetch(&call(), &repo, "origin").unwrap_err();
    let asked = std::fs::read_to_string(&count).unwrap_or_default();
    assert_eq!(asked.lines().count(), 1, "{}", error.message);

    // A later attempt is a new one, and asks again.
    backend.ls_remote(&call(), &repo, "origin").unwrap_err();
    let asked = std::fs::read_to_string(&count).unwrap();
    assert_eq!(asked.lines().count(), 2);

    let without = Git2Backend::without_credential_helpers();
    let error = without.fetch(&call(), &repo, "origin").unwrap_err();
    assert_eq!(error.code, ErrorCode::SignInRefused, "{}", error.message);
    let asked = std::fs::read_to_string(&count).unwrap();
    assert_eq!(asked.lines().count(), 2);
}

#[test]
fn a_helper_that_hangs_runs_into_a_limit_of_its_own() {
    let temp = TempDir::new("helper-limit");
    let test = "git::tests::g20::a_helper_that_hangs_runs_into_a_limit_of_its_own";
    if !in_child_with_helper(test, &temp.path().join("home"), "!sleep 60 #") {
        return;
    }
    let started = Instant::now();
    let limit = Duration::from_secs(1);
    let url = "https://example.invalid/r.git";
    let error = helper_credential(&call(), url, None, limit).err().unwrap();
    assert!(started.elapsed() < Duration::from_secs(30));
    let error = remote_failure::remote_error(error, false);
    assert_eq!(error.code, ErrorCode::RemoteTimedOut, "{}", error.message);
    assert!(
        error.message.contains("did not answer in time"),
        "{}",
        error.message
    );
}

#[test]
fn a_malformed_config_line_is_not_repeated() {
    let temp = TempDir::new("config-echo");
    let backend = Git2Backend::new();
    let repo = temp.path().join("repo");
    backend.create_repo(&repo).unwrap();
    let config = repo.join(".git/config");
    let mut text = std::fs::read_to_string(&config).unwrap();
    let line = text.lines().count() + 2;
    // `\j` is not an escape libgit2 knows, and it echoes the rest of the line.
    text.push_str("[http]\n\tproxy = http://CORP\\jdoe:NOT-A-SECRET@proxy.invalid:8080\n");
    std::fs::write(&config, text).unwrap();

    for error in [
        backend.is_repository(&repo).unwrap_err(),
        backend.head(&repo).unwrap_err(),
    ] {
        assert!(
            !error.message.contains("NOT-A-SECRET") && !error.message.contains("jdoe"),
            "{}",
            error.message
        );
        assert!(
            error.message.contains(&format!("config:{line}")),
            "{}",
            error.message
        );
    }
}

/// Only then can nothing else stop a call.
#[test]
fn a_cancel_ends_the_process_while_libgit2_works_with_a_remote() {
    use std::sync::atomic::{AtomicBool, Ordering};
    for at_work in [true, false] {
        let ended = std::sync::Arc::new(AtomicBool::new(false));
        let end = std::sync::Arc::clone(&ended);
        let backend = Git2Backend::new()
            .ending_process_with(move || end.store(true, Ordering::SeqCst), || false);
        let call = call();
        let operation = crate::TransportOperation::Fetch;
        let attempt = backend
            .observations
            .begin(Path::new(""), "origin", operation, None);
        let callbacks = remote_callbacks(&call, &backend, None, &attempt, &Server::default());
        let callbacks = at_work.then_some(callbacks);
        assert_eq!(call.cancel().cancel(), at_work);
        assert_eq!(ended.load(Ordering::SeqCst), at_work);
        drop(callbacks);
    }
}

/// A signal cuts libgit2's wait short, before the program has cancelled.
#[test]
fn a_remote_call_that_fails_after_a_signal_ends_the_process() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let closed = "http://127.0.0.1:1/a.git";
    for (come, url, ends) in [
        (true, closed, true),
        (false, closed, false),
        (true, "", false),
    ] {
        let temp = TempDir::new("signal");
        let repo = temp.path().join("repo");
        Git2Backend::new().create_repo(&repo).unwrap();
        let url = if url.is_empty() {
            repo.to_str().unwrap()
        } else {
            url
        };
        let ended = std::sync::Arc::new(AtomicBool::new(false));
        let end = std::sync::Arc::clone(&ended);
        let backend = Git2Backend::new()
            .ending_process_with(move || end.store(true, Ordering::SeqCst), move || come);
        let answer = backend.ls_remote_url(&call(), &repo, url, "origin", None);
        assert_eq!(answer.is_ok(), url != closed, "{answer:?}");
        assert_eq!(ended.load(Ordering::SeqCst), ends);
    }
}
