//! Remote tag traffic goes member by member through the bounded fan-out.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::git::{Git2Backend, GitBackend};
use crate::model::{ErrorCode, ModelResult};

use super::*;

const MEMBERS: [&str; 4] = ["m0", "m1", "m2", "m3"];

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A slow remote: a `git daemon` over `base`, behind a proxy that holds every
/// connection for a while and records how many it held at once.
fn slow_server(base: &Path) -> (Daemon, u16, Arc<AtomicUsize>) {
    let upstream = free_port();
    let mut daemon = Daemon(
        Command::new("git")
            .args([
                "daemon",
                "--reuseaddr",
                "--export-all",
                "--enable=receive-pack",
                "--listen=127.0.0.1",
            ])
            .arg(format!("--port={upstream}"))
            .arg(format!("--base-path={}", base.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while TcpStream::connect(("127.0.0.1", upstream)).is_err() {
        assert!(daemon.0.try_wait().unwrap().is_none(), "git daemon exited");
        assert!(Instant::now() < deadline, "git daemon did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let peak = Arc::new(AtomicUsize::new(0));
    let active = Arc::new(AtomicUsize::new(0));
    let observed = peak.clone();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let active = active.clone();
            let observed = observed.clone();
            std::thread::spawn(move || {
                observed.fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(250));
                // Counted out before the reply can let the client move on.
                active.fetch_sub(1, Ordering::SeqCst);
                let server = TcpStream::connect(("127.0.0.1", upstream)).unwrap();
                let mut up = (client.try_clone().unwrap(), server.try_clone().unwrap());
                let forward = std::thread::spawn(move || {
                    let _ = std::io::copy(&mut up.0, &mut up.1);
                    let _ = up.1.shutdown(std::net::Shutdown::Write);
                });
                let mut down = (server, client);
                let _ = std::io::copy(&mut down.0, &mut down.1);
                let _ = down.1.flush();
                let _ = down.1.shutdown(std::net::Shutdown::Both);
                let _ = forward.join();
            });
        }
    });
    (daemon, port, peak)
}

struct Fixture {
    temp: TempDir,
    _daemon: Daemon,
    peak: Arc<AtomicUsize>,
    backend: Git2Backend,
}

impl Fixture {
    fn new(prefix: &str) -> Self {
        let temp = TempDir::new(prefix);
        let base = temp.path().join("remotes");
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let backend = Git2Backend::without_credential_helpers();
        handle_create_workspace(create_workspace_request(&root), "op_create").unwrap();
        let (daemon, port, peak) = slow_server(&base);
        for name in MEMBERS {
            let remote = base.join(format!("{name}.git"));
            init_bare_main(&remote);
            let source = temp.path().join(format!("source-{name}"));
            backend.create_repo(&source).unwrap();
            set_identity(&source);
            commit_file(&source, "README.md", name, "initial", &[]).unwrap();
            backend
                .add_remote(&source, "origin", remote.to_str().unwrap())
                .unwrap();
            backend
                .push(&source, "origin", "HEAD:refs/heads/main")
                .unwrap();
            let member = root.join(name);
            backend
                .clone_repo(remote.to_str().unwrap(), &member)
                .unwrap();
            handle_add_existing_repo(
                &backend,
                &root,
                crate::AddExistingRepoRequest {
                    meta: request_meta(),
                    repository_path: member.to_string_lossy().into_owned(),
                    member_path: None,
                    member_id: None,
                    source_id: None,
                },
                "op_add",
            )
            .unwrap();
            set_identity(&member);
            git2::Repository::open(&member)
                .unwrap()
                .remote_set_url("origin", &format!("git://127.0.0.1:{port}/{name}.git"))
                .unwrap();
        }
        Self {
            temp,
            _daemon: daemon,
            peak,
            backend,
        }
    }

    fn member(&self, name: &str) -> PathBuf {
        self.temp.path().join("ws").join(name)
    }

    fn remote(&self, name: &str) -> PathBuf {
        self.temp.path().join("remotes").join(format!("{name}.git"))
    }

    fn tag(&self, op: crate::TagOp, remote: Option<&str>) -> ModelResult<crate::TagResponse> {
        let mut meta = request_meta();
        meta.selection = Some(crate::Selection {
            exclude_targets: vec!["@root".to_owned()],
            ..Default::default()
        });
        handle_tag(
            &self.backend,
            &self.temp.path().join("ws"),
            crate::TagRequest {
                meta,
                op,
                name: Some("v1".to_owned()),
                message: None,
                signed: None,
                remote: remote.map(str::to_owned),
                all: None,
            },
            "op_tag",
        )
    }

    fn overlapped(&self) -> usize {
        self.peak.swap(0, Ordering::SeqCst)
    }
}

fn has_tag(repo: &Path) -> bool {
    git2::Repository::open(repo)
        .unwrap()
        .refname_to_id("refs/tags/v1")
        .is_ok()
}

#[test]
fn tag_push_list_and_fetch_contact_members_concurrently() {
    let fixture = Fixture::new("tag-fanout");
    fixture.tag(crate::TagOp::Create, None).unwrap();
    fixture.tag(crate::TagOp::Push, Some("origin")).unwrap();
    assert!(fixture.overlapped() > 1, "tag push went one at a time");
    for name in MEMBERS {
        assert!(has_tag(&fixture.remote(name)), "{name}");
    }

    let listed = fixture.tag(crate::TagOp::List, Some("origin")).unwrap();
    assert!(fixture.overlapped() > 1, "tag list went one at a time");
    let tags = listed.tags.unwrap();
    assert_eq!((tags[0].name.as_str(), tags[0].members), ("v1", 4));

    for name in MEMBERS {
        fixture
            .backend
            .tag_delete(&fixture.member(name), "v1")
            .unwrap();
    }
    fixture.tag(crate::TagOp::Fetch, Some("origin")).unwrap();
    assert!(fixture.overlapped() > 1, "tag fetch went one at a time");
    for name in MEMBERS {
        assert!(has_tag(&fixture.member(name)), "{name}");
    }
}

#[test]
fn a_refused_member_does_not_stop_or_hide_the_others() {
    let fixture = Fixture::new("tag-fanout-refused");
    fixture.tag(crate::TagOp::Create, None).unwrap();
    for name in ["m0", "m2"] {
        let hook = fixture.remote(name).join("hooks/pre-receive");
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let error = fixture.tag(crate::TagOp::Push, Some("origin")).unwrap_err();
    assert_eq!(error.code, ErrorCode::RemoteRejected);
    assert!(has_tag(&fixture.remote("m1")), "{}", error.message);
    assert!(has_tag(&fixture.remote("m3")), "{}", error.message);
    let first = error.message.find("m0:").expect(&error.message);
    let second = error.message.find("m2:").expect(&error.message);
    assert!(first < second, "selection order: {}", error.message);
}
