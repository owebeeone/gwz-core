//! Configuration errors do not repeat a file's text, and what a cancel does to a program
//! while libgit2 works with a remote.

use std::path::Path;

use super::*;
use crate::test_backend::call;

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

/// Only then can nothing else stop a call: a connector returns by itself.
#[test]
fn a_cancel_ends_the_process_while_libgit2_works_with_a_folder() {
    use std::sync::atomic::{AtomicBool, Ordering};
    for at_work in [true, false] {
        let ended = std::sync::Arc::new(AtomicBool::new(false));
        let end = std::sync::Arc::clone(&ended);
        let backend =
            Git2Backend::new().ending_process_with(move || end.store(true, Ordering::SeqCst));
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
