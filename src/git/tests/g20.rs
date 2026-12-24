//! Credential helpers are asked once, and configuration errors do not repeat a
//! file's text.

use std::io::{Read, Write};
use std::net::TcpListener;

use super::*;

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
    std::fs::create_dir_all(&home).unwrap();
    let count = home.join("asked");
    let shell_path = count.to_string_lossy().replace('\\', "/");
    std::fs::write(
        home.join(".gitconfig"),
        format!(
            "[credential]\n\thelper = \"!f() {{ echo asked >> '{shell_path}'; \
             echo username=dummy; echo password=dummy; }}; f\"\n"
        ),
    )
    .unwrap();
    if !child::in_child(
        "git::tests::g20::a_refused_credential_helper_is_not_asked_again",
        &[
            ("HOME", home.as_os_str()),
            ("USERPROFILE", home.as_os_str()),
            ("XDG_CONFIG_HOME", home.as_os_str()),
        ],
    ) {
        return;
    }
    let count = std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join("asked");
    let url = format!("http://127.0.0.1:{}/x.git", refusing_server());
    let backend = Git2Backend::new();
    let repo = temp.path().join("repo");
    backend.create_repo(&repo).unwrap();
    backend.add_remote(&repo, "origin", &url).unwrap();

    let error = backend.fetch(&repo, "origin").unwrap_err();
    let asked = std::fs::read_to_string(&count).unwrap_or_default();
    assert_eq!(asked.lines().count(), 1, "{}", error.message);

    // A later attempt is a new one, and asks again.
    backend.ls_remote(&repo, "origin").unwrap_err();
    let asked = std::fs::read_to_string(&count).unwrap();
    assert_eq!(asked.lines().count(), 2);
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
