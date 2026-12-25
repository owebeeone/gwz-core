use super::*;
use crate::test_backend::call;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;

/// Given to `RefusingServer` in place of a status: it closes without an answer.
const HANGS_UP: u16 = 0;

pub(super) struct RefusingServer {
    pub(super) url: String,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl RefusingServer {
    pub(super) fn new(status: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/private.git", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker = thread::spawn(move || {
            while !worker_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // The listener is nonblocking, and on Windows the
                        // streams it accepts are too: the read timeout below
                        // applies only to a blocking stream.
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(30)))
                            .unwrap();
                        // TCP may split one request across reads. Closing with
                        // unread request bytes can reset the connection before
                        // libgit2 receives the intended HTTP refusal.
                        let mut request = Vec::new();
                        while !request.ends_with(b"\r\n\r\n") {
                            let mut byte = [0];
                            match stream.read(&mut byte) {
                                Ok(1) => request.push(byte[0]),
                                _ => break,
                            }
                            assert!(request.len() <= 65536, "fixture request too large");
                        }
                        if status == HANGS_UP {
                            continue;
                        }
                        let challenge = if status == 401 {
                            "WWW-Authenticate: Basic realm=\"fixture\"\r\n"
                        } else {
                            ""
                        };
                        let _ = write!(
                            stream,
                            "HTTP/1.1 {status} Refused\r\n{challenge}Content-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("fixture listener failed: {error}"),
                }
            }
        });
        Self {
            url,
            stop,
            worker: Some(worker),
        }
    }
}
impl Drop for RefusingServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.worker.take().unwrap().join().unwrap();
    }
}

/// A client connects first and sends its request later, as a loaded machine
/// delivers it. The server must wait for the request, up to its read timeout,
/// and answer it: a listener in nonblocking mode hands out streams that
/// inherit the mode on Windows (not on macOS or Linux), where a read that
/// finds nothing yet fails with `WouldBlock` instead of waiting, and a server
/// that takes that for the end of the request answers without reading it and
/// resets the connection (the clone's "invalid or unrecognized response").
#[test]
fn the_refusing_server_waits_for_a_request_that_follows_the_connection() {
    let server = RefusingServer::new(403);
    let address = server
        .url
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap()
        .to_owned();
    let mut client = std::net::TcpStream::connect(&address).unwrap();
    thread::sleep(Duration::from_millis(300));
    client
        .write_all(b"GET /private.git/info/refs HTTP/1.1\r\nHost: fixture\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).unwrap();
    assert!(
        response.starts_with("HTTP/1.1 403 Refused\r\n"),
        "{response:?}"
    );
}

#[test]
fn private_member_clone_access_refusals_are_quiet_and_preserve_public_clones() {
    // 401 is a refused sign-in, the other two are refusals by the server.
    for status in [401, 403, 404] {
        clone_case(&RefusingServer::new(status).url, true, None);
    }
}

#[test]
fn public_member_access_refusal_and_private_server_failure_remain_errors() {
    clone_case(
        &RefusingServer::new(401).url,
        false,
        Some(ErrorCode::SignInRefused),
    );
    clone_case(
        &RefusingServer::new(404).url,
        false,
        Some(ErrorCode::RemoteRejected),
    );
    clone_case(
        &RefusingServer::new(500).url,
        true,
        Some(ErrorCode::GitCommandFailed),
    );
}

#[test]
fn a_private_member_that_cannot_be_reached_or_hangs_up_is_an_error() {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    clone_case(
        &format!("http://127.0.0.1:{port}/private.git"),
        true,
        Some(ErrorCode::RemoteUnreachable),
    );
    // Windows has one text for no answer and for one that is not HTTP.
    let lost = if cfg!(windows) {
        ErrorCode::RemoteProtocolError
    } else {
        ErrorCode::ConnectionLost
    };
    clone_case(&RefusingServer::new(HANGS_UP).url, true, Some(lost));
}

/// Clones a workspace with a public member and one at `secret_url`. The clone
/// leaves that member out quietly, or fails with `failure`.
fn clone_case(secret_url: &str, private: bool, failure: Option<ErrorCode>) {
    let temp = TempDir::new("private-member-clone");
    let backend = Git2Backend::without_credential_helpers();
    let source = temp.path().join("source");
    fs::create_dir_all(&source).unwrap();
    handle_create_workspace(create_workspace_request(&source), "create").unwrap();
    let remote = RemoteFixture::new("private-member-public");
    let commit = remote.commit_and_push("README.md", "public", "initial", &backend);
    write_pull_fixture(
        &source,
        vec![
            ("mem_app", "repos/app", remote.remote_url(), &commit),
            ("mem_secret", "repos/secret", secret_url, &commit),
        ],
    );
    // Inject YAML so the pre-feature code can execute this regression test.
    let path = source.join("gwz.conf/gwz.yml");
    let mut manifest: serde_yaml::Value =
        serde_yaml::from_slice(&fs::read(&path).unwrap()).unwrap();
    manifest["members"][1]["private"] = serde_yaml::Value::Bool(private);
    fs::write(&path, serde_yaml::to_string(&manifest).unwrap()).unwrap();
    commit_workspace_root(&source);
    let original_lock = fs::read(source.join("gwz.conf/gwz.lock.yml")).unwrap();
    let target = temp.path().join("target");
    let events = CollectingSink::default();
    let result = handle_clone_workspace(
        &backend,
        &call(),
        request_meta(),
        source.to_str().unwrap(),
        target.to_str().unwrap(),
        "clone",
        &events,
    );
    let Some(failure) = failure else {
        let response = result.unwrap();
        assert_eq!(
            response.response.meta.aggregate_status,
            crate::AggregateStatus::Ok
        );
        assert!(target.join("repos/app/README.md").exists());
        assert!(!target.join("repos/secret").exists());
        assert_eq!(
            fs::read(target.join("gwz.conf/gwz.lock.yml")).unwrap(),
            original_lock
        );
        assert_eq!(read_manifest(&target).unwrap().members.len(), 2);
        assert!(
            !response
                .response
                .meta
                .transport
                .as_deref()
                .unwrap_or_default()
                .iter()
                .any(|row| Path::new(&row.repository_path) == target.join("repos/secret"))
        );
        let rendered = format!("{response:?} {:?}", events.take());
        assert!(!rendered.contains("mem_secret"), "{rendered}");
        assert!(!rendered.contains("repos/secret"), "{rendered}");

        // GwzOpenDecisions D3: the clone's omission is unchanged above, but
        // the lock it copied still records mem_secret as materialized. `ls`
        // answers for the filesystem, so the row is listed and says why it
        // is not there, instead of claiming a member that is not on disk.
        let listed = crate::workspace_ops::handle_ls(
            &target,
            crate::LsRequest {
                meta: crate::RequestMeta {
                    workspace: Some(crate::WorkspaceRef {
                        root: Some(target.to_string_lossy().into_owned()),
                        workspace_id: None,
                    }),
                    ..request_meta()
                },
                include_unmaterialized: None,
            },
            "ls",
        )
        .unwrap();
        let members = listed.members.unwrap();
        let app = members.iter().find(|m| m.id == "mem_app").unwrap();
        assert!(app.materialized);
        assert_eq!(app.note, None);
        let secret = members.iter().find(|m| m.id == "mem_secret").unwrap();
        assert!(!secret.materialized, "nothing is on disk for mem_secret");
        assert_eq!(secret.note.as_deref(), Some("private, skipped"));
        return;
    };
    assert_eq!(result.unwrap_err().code, failure);
    assert!(
        !target.join("repos/app").exists(),
        "ordinary rollback remains unchanged"
    );
}

#[test]
fn private_member_policy_round_trips_and_sync_preserves_or_clears_it() {
    let temp = TempDir::new("private-member-policy");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "create").unwrap();
    handle_create_repo(
        &backend,
        temp.path(),
        create_repo_request("repos/app", None, None),
        "member",
    )
    .unwrap();
    assert!(!read_manifest(temp.path()).unwrap().members[0].private);
    for (private, expected, dry_run) in [
        (Some(true), false, true),
        (Some(true), true, false),
        (None, true, false),
        (Some(false), false, false),
    ] {
        let before = fs::read(temp.path().join("gwz.conf/gwz.yml")).unwrap();
        let request = crate::RepoSyncRequest {
            private,
            meta: crate::RequestMeta {
                dry_run: Some(dry_run),
                ..request_meta()
            },
        };
        handle_repo_sync(&backend, temp.path(), request, "sync").unwrap();
        let manifest = read_manifest(temp.path()).unwrap();
        assert_eq!(manifest.members[0].private, expected);
        let bytes = fs::read(temp.path().join("gwz.conf/gwz.yml")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&bytes).contains("private: true"),
            expected
        );
        if dry_run {
            assert_eq!(bytes, before);
        }
    }
}

#[test]
fn private_accessible_members_are_materialized_and_reported() {
    let temp = TempDir::new("private-member-accessible");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "create").unwrap();
    let remote = RemoteFixture::new("private-member-accessible-source");
    let commit = remote.commit_and_push("README.md", "available", "initial", &backend);
    write_materialize_fixture(temp.path(), remote.remote_url(), &commit);
    let mut manifest = read_manifest(temp.path()).unwrap();
    manifest.members[0].private = true;
    crate::artifact::write_manifest(temp.path(), &manifest).unwrap();
    let response = handle_materialize(
        &backend,
        &call(),
        temp.path(),
        materialize_lock_request(false),
        "materialize",
        &NullSink,
    )
    .unwrap();
    assert_eq!(response.response.members.len(), 1);
    assert!(temp.path().join("repos/app/README.md").exists());
}

#[test]
fn private_policy_does_not_hide_root_access_failure() {
    let temp = TempDir::new("private-root-refusal");
    let server = RefusingServer::new(404);
    let result = handle_clone_workspace(
        &Git2Backend::new(),
        &call(),
        request_meta(),
        &server.url,
        temp.path().join("target").to_str().unwrap(),
        "clone",
        &NullSink,
    );
    assert!(result.is_err());
}

#[test]
fn private_policy_does_not_hide_or_delete_a_preexisting_nonrepo_directory() {
    let temp = TempDir::new("private-member-destination");
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "create").unwrap();
    let server = RefusingServer::new(404);
    write_materialize_fixture(temp.path(), &server.url, "deadbeef");
    let mut manifest = read_manifest(temp.path()).unwrap();
    manifest.members[0].private = true;
    crate::artifact::write_manifest(temp.path(), &manifest).unwrap();
    fs::create_dir_all(temp.path().join("repos/app")).unwrap();
    let sentinel = temp.path().join("repos/app/keep.txt");
    fs::write(&sentinel, "existing work").unwrap();
    let result = handle_materialize(
        &backend,
        &call(),
        temp.path(),
        materialize_lock_request(false),
        "materialize",
        &NullSink,
    );
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "existing work");
}

#[test]
fn workspace_clone_with_only_inaccessible_private_members_succeeds_quietly() {
    let temp = TempDir::new("private-only-workspace");
    let backend = Git2Backend::new();
    let source = temp.path().join("source");
    fs::create_dir_all(&source).unwrap();
    handle_create_workspace(create_workspace_request(&source), "create").unwrap();
    let server = RefusingServer::new(404);
    write_materialize_fixture(&source, &server.url, "deadbeef");
    let mut manifest = read_manifest(&source).unwrap();
    manifest.members[0].private = true;
    crate::artifact::write_manifest(&source, &manifest).unwrap();
    commit_workspace_root(&source);
    let target = temp.path().join("target");
    let events = CollectingSink::default();
    let response = handle_clone_workspace(
        &backend,
        &call(),
        request_meta(),
        source.to_str().unwrap(),
        target.to_str().unwrap(),
        "clone",
        &events,
    )
    .unwrap();
    assert_eq!(
        response.response.meta.aggregate_status,
        crate::AggregateStatus::Ok
    );
    assert!(response.response.members.is_empty());
    assert_eq!(read_manifest(&target).unwrap(), manifest);
    assert!(!target.join("repos/app").exists());
    assert!(!format!("{response:?} {:?}", events.take()).contains("mem_app"));
}
