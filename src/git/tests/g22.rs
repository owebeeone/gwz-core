//! Remotes that a connector serves: every call goes through it, none by libgit2's
//! own transports, and why a call failed is not taken from a text.

use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gwz_connect::{
    CallContext, Cancel, Choice, Connector, Exchange, Failure, FailureKind, IdentityKind, Report,
    Service, Shape,
};
use gwz_connect_testkit::{Fake, Step};
use gwz_git_url::Address;

use super::*;
use crate::model::ErrorCode;
use crate::test_backend::{CloneRepo, call};
use crate::test_support::Served;

/// Neither host exists, so only a connector reaches them.
const HOSTS: [&str; 2] = ["ssh://git@nowhere.invalid/", "http://nowhere.invalid/"];

/// A repository with `count` commits on `main`, a tag, and a bare copy of it.
fn repositories(temp: &TempDir, count: usize) -> std::path::PathBuf {
    let source = temp.path().join("source");
    Git2Backend::new().create_repo(&source).unwrap();
    let mut parents = Vec::new();
    for number in 0..count {
        let text = number.to_string();
        let id = commit_file(&source, "file", &text, &text, &parents).unwrap();
        parents = vec![id.parse().unwrap()];
    }
    run_git(&source, &["tag", "one"]);
    let served = temp.path().join("served");
    std::fs::create_dir(&served).unwrap();
    let bare = served.join("r.git");
    let paths = [source.to_str().unwrap(), bare.to_str().unwrap()];
    run_git(temp.path(), &["clone", "-q", "--bare", paths[0], paths[1]]);
    source
}

fn through(connector: Arc<Served>) -> Git2Backend {
    Git2Backend::new().reaching_remotes_through(connector)
}

#[test]
fn every_call_goes_through_the_connector_and_opens_what_it_needs() {
    use Service::*;
    for (host, requests) in HOSTS.into_iter().zip([false, true]) {
        let temp = TempDir::new("served");
        let source = repositories(&temp, 3);
        let served = Served::new(temp.path().join("served"));
        let backend = through(Arc::clone(&served));
        let url = format!("{host}r.git");
        // A conversation is opened once, and requests one by one.
        let opened = |list: Service, request: Option<Service>| {
            let got = std::mem::take(&mut *served.opened.lock().unwrap());
            assert_eq!(got[0], list, "{url}: {got:?}");
            let more = request.filter(|_| requests);
            assert_eq!(got.len() > 1, more.is_some(), "{url}: {got:?}");
            assert!(got[1..].iter().all(|it| Some(*it) == more), "{got:?}");
            assert_eq!(served.finished.swap(0, Ordering::SeqCst), got.len());
        };

        let clone = temp.path().join("clone");
        let cloned = backend.clone_repo(&call(), &url, &clone).unwrap();
        assert_eq!(cloned.head.commit, backend.head(&source).unwrap().commit);
        opened(UploadPackList, Some(UploadPack));

        let refs = backend.ls_remote(&call(), &clone, "origin").unwrap();
        assert!(refs.iter().any(|it| it.name == "refs/tags/one"), "{refs:?}");
        opened(UploadPackList, None);
        let named = backend.ls_remote_url(&call(), &clone, &url, "origin", None);
        assert_eq!(named.unwrap(), refs);
        opened(UploadPackList, None);

        // Nothing new.
        backend.fetch(&call(), &clone, "origin").unwrap();
        opened(UploadPackList, None);

        let parents = [cloned.head.commit.unwrap().parse().unwrap()];
        let new = commit_file(&source, "file", "new", "new", &parents).unwrap();
        run_git(&source, &["tag", "two"]);
        backend.add_remote(&source, "origin", &url).unwrap();
        for refspec in ["refs/heads/main", "refs/tags/two"] {
            let refspec = format!("+{refspec}:{refspec}");
            backend.push(&call(), &source, "origin", &refspec).unwrap();
            opened(ReceivePackList, Some(ReceivePack));
        }
        backend.fetch(&call(), &clone, "origin").unwrap();
        opened(UploadPackList, Some(UploadPack));
        backend.tag_fetch(&call(), &clone, "origin").unwrap();
        served.opened.lock().unwrap().clear();
        served.finished.store(0, Ordering::SeqCst);
        let copy = git2::Repository::open(&clone).unwrap();
        for name in ["refs/remotes/origin/main", "refs/tags/two"] {
            let target = copy.find_reference(name).unwrap().target();
            assert_eq!(target.unwrap().to_string(), new, "{name}");
        }

        let file = backend.read_remote_file(&call(), &url, "origin", "file");
        assert_eq!(file.unwrap().unwrap(), b"new");
        opened(UploadPackList, Some(UploadPack));
    }
}

#[test]
fn a_connector_that_panics_fails_only_its_own_call() {
    for host in HOSTS {
        let temp = TempDir::new("panics");
        let source = repositories(&temp, 1);
        let folder = temp.path().join("served");
        let url = format!("{host}r.git");
        let backend = Git2Backend::new();
        backend.add_remote(&source, "origin", &url).unwrap();
        for fault in ["open", "read", "write", "finish"] {
            let served = Served::with_fault(&folder, fault);
            let backend = through(Arc::clone(&served));
            let clone = backend.clone_repo(&call(), &url, &temp.path().join(fault));
            let refspec = format!("refs/heads/main:refs/heads/{fault}");
            let push = backend.push(&call(), &source, "origin", &refspec);
            for result in [clone.map(drop), push.map(drop)] {
                // What the server had done by the end stands.
                let code = result.err().map(|error| error.code);
                let expected = (fault != "finish").then_some(ErrorCode::RemoteProtocolError);
                assert_eq!(code, expected, "{url} {fault}");
            }
            assert_eq!(served.live.load(Ordering::SeqCst), 0, "{url} {fault}");
            // Nothing is left for the next call on this thread.
            through(Served::new(&folder))
                .ls_remote(&call(), &source, "origin")
                .unwrap();
        }
    }
}

/// libgit2 then reads no more of it, and the exchange ends with the rest unread.
#[test]
fn a_damaged_pack_fails_the_call_and_ends_its_exchange() {
    for host in HOSTS {
        let temp = TempDir::new("damaged");
        let source = repositories(&temp, 1);
        let folder = temp.path().join("served");
        let url = format!("{host}r.git");
        let backend = through(Served::new(&folder));
        backend.add_remote(&source, "origin", &url).unwrap();
        // Too much for one read, and too mixed to be packed small.
        let mut seed = 1u32;
        let text: String = std::iter::repeat_with(|| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            format!("{seed:x}\n")
        })
        .take(50_000)
        .collect();
        let head = backend.head(&source).unwrap().commit.unwrap();
        let parents = [head.parse().unwrap()];
        commit_file(&source, "file", &text, "large", &parents).unwrap();
        let refspec = "refs/heads/main:refs/heads/main";
        backend.push(&call(), &source, "origin", refspec).unwrap();
        let served = Served::with_fault(&folder, "damage");
        let backend = through(Arc::clone(&served));
        let clone = backend.clone_repo(&call(), &url, &temp.path().join("clone"));
        assert_eq!(clone.unwrap_err().code, ErrorCode::GitCommandFailed);
        assert_eq!(served.live.load(Ordering::SeqCst), 0);
        // The list ended well; in a conversation it is one with the pack.
        let finished = served.finished.load(Ordering::SeqCst);
        assert_eq!(finished, usize::from(host == HOSTS[1]), "{url}");
    }
}

/// libgit2 asks every server for a report and reads the answer, so the whole push has
/// left. It takes the missing report for a refusal, so nothing is told as done.
#[test]
fn a_push_that_the_server_makes_no_report_of_arrives_and_is_not_told_as_done() {
    for host in HOSTS {
        let temp = TempDir::new("no-report");
        let source = repositories(&temp, 1);
        let served = Served::with_fault(temp.path().join("served"), "no report");
        let backend = through(Arc::clone(&served));
        let url = format!("{host}r.git");
        backend.add_remote(&source, "origin", &url).unwrap();
        let pushed = backend.push(&call(), &source, "origin", "refs/heads/main:refs/heads/new");
        assert_eq!(pushed.unwrap_err().code, ErrorCode::RemoteRejected, "{url}");
        let bare = git2::Repository::open(temp.path().join("served/r.git")).unwrap();
        assert!(bare.find_reference("refs/heads/new").is_ok(), "{url}");
        let repo = git2::Repository::open(&source).unwrap();
        assert!(repo.find_reference("refs/remotes/origin/new").is_err());
        assert_eq!(served.live.load(Ordering::SeqCst), 0, "{url}");
        // The server had come to its end, also where a list was an exchange of its own.
        let opened = served.opened.lock().unwrap().len();
        assert_eq!(served.finished.load(Ordering::SeqCst), opened, "{url}");
    }
}

/// More commits on both sides than libgit2 names in one round.
#[test]
fn a_fetch_of_several_rounds_finds_what_both_sides_have() {
    for host in HOSTS {
        let temp = TempDir::new("rounds");
        let source = repositories(&temp, 2);
        let served = Served::new(temp.path().join("served"));
        let backend = through(Arc::clone(&served));
        let clone = temp.path().join("clone");
        let url = format!("{host}r.git");
        let base = backend
            .clone_repo(&call(), &url, &clone)
            .unwrap()
            .head
            .commit;
        for (repo, name) in [(&clone, "ours"), (&source, "theirs")] {
            let mut parents = vec![base.as_ref().unwrap().parse().unwrap()];
            for number in 0..300 {
                let text = format!("{name} {number}");
                let id = commit_file(repo, "file", &text, &text, &parents).unwrap();
                parents = vec![id.parse().unwrap()];
            }
        }
        backend.add_remote(&source, "origin", &url).unwrap();
        backend
            .push(
                &call(),
                &source,
                "origin",
                "refs/heads/main:refs/heads/main",
            )
            .unwrap();
        served.opened.lock().unwrap().clear();
        backend.fetch(&call(), &clone, "origin").unwrap();
        let opened = served.opened.lock().unwrap().len();
        // The list, and more than one request; or one conversation.
        assert_eq!(opened > 2, host == HOSTS[1], "{host}: {opened}");
        assert!(opened > 2 || opened == 1, "{host}: {opened}");
        let copy = git2::Repository::open(&clone).unwrap();
        let got = copy.find_reference("refs/remotes/origin/main").unwrap();
        let head = backend.head(&source).unwrap().commit;
        assert_eq!(got.target().map(|id| id.to_string()), head);
    }
}

/// The settings may lead a clone to an address that is reached in another way.
#[test]
fn a_clone_that_the_settings_send_elsewhere_still_uses_the_connector() {
    let test = "git::tests::g22::a_clone_that_the_settings_send_elsewhere_still_uses_the_connector";
    let temp = TempDir::new("served-rules");
    let settings = format!(
        "[url \"{}\"]\n\tinsteadOf = http://ssh.invalid/\n\tinsteadOf = file:///no/\n\
         [url \"{}\"]\n\tinsteadOf = ssh://http.invalid/\n",
        HOSTS[0], HOSTS[1]
    );
    std::fs::write(temp.path().join(".gitconfig"), settings).unwrap();
    let home = temp.path().as_os_str();
    if !child::in_child(
        test,
        &[
            ("HOME", home),
            ("USERPROFILE", home),
            ("XDG_CONFIG_HOME", home),
            ("GIT_CONFIG_NOSYSTEM", "1".as_ref()),
        ],
    ) {
        return;
    }
    repositories(&temp, 1);
    let served = Served::new(temp.path().join("served"));
    let backend = through(Arc::clone(&served));
    for (number, url) in ["http://ssh.invalid/", "file:///no/", "ssh://http.invalid/"]
        .into_iter()
        .enumerate()
    {
        let clone = temp.path().join(number.to_string());
        let url = format!("{url}r.git");
        backend.clone_repo(&call(), &url, &clone).unwrap();
        // The first try has contacted nothing.
        let opened = std::mem::take(&mut *served.opened.lock().unwrap());
        assert_eq!(opened.len(), [1, 1, 2][number], "{url}: {opened:?}");
    }
}

#[test]
fn of_the_addresses_that_the_connector_does_not_serve_only_a_folder_is_used() {
    let temp = TempDir::new("not-served");
    let source = repositories(&temp, 1);
    let served = Served::new(temp.path().join("served"));
    let backend = through(Arc::clone(&served));
    let clone = temp.path().join("clone");
    let url = temp.path().join("served/r.git");
    let cloned = backend.clone_repo(&call(), url.to_str().unwrap(), &clone);
    assert_eq!(
        cloned.unwrap().head.commit,
        backend.head(&source).unwrap().commit
    );
    let git = backend.ls_remote_url(&call(), &clone, "git://127.0.0.1:1/r", "origin", None);
    assert_eq!(git.unwrap_err().code, ErrorCode::InvalidRequest);
    assert!(served.opened.lock().unwrap().is_empty());
}

#[test]
fn the_configured_key_goes_to_the_connector_and_its_use_is_reported() {
    let temp = TempDir::new("served-key");
    let source = repositories(&temp, 1);
    let key = temp.path().join("key");
    std::fs::write(&key, "not read").unwrap();
    let served = Served::new(temp.path().join("served"));
    let backend = through(Arc::clone(&served));
    let url = format!("{}r.git", HOSTS[0]);
    backend.add_remote(&source, "origin", &url).unwrap();
    backend
        .set_remote_identity(&source, "origin", key.to_str())
        .unwrap();
    backend.ls_remote(&call(), &source, "origin").unwrap();
    let chosen = served.chosen.lock().unwrap().remove(0).unwrap();
    assert_eq!(chosen.file_name(), key.file_name());
    let row = backend.observations.snapshot().remove(0);
    assert_eq!(
        row.credential_method,
        crate::TransportCredentialMethod::File
    );
    assert_eq!(row.authenticated, Some(true));
    // A call without a sign-in by hand still counts against the usual limit.
    let limits = served.limits.lock().unwrap();
    let usual = NonZeroUsize::new(crate::operation::DEFAULT_MAX_PER_HOST);
    assert_eq!(*limits, [usual]);
}

#[test]
fn without_a_connector_no_address_of_a_network_is_reached() {
    // libgit2 cannot reach it, whoever asks.
    assert!(!git2::Version::get().ssh() && !git2::Version::get().https());
    let temp = TempDir::new("not-served-at-all");
    let repo = repositories(&temp, 1);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let ssh = "this program has given GWZ no way";
    for (url, cause) in [
        (format!("ssh://git@127.0.0.1:{port}/r"), ssh),
        ("git@127.0.0.1:r".to_owned(), ssh),
        (format!("git+ssh://127.0.0.1:{port}/r"), ssh),
        (format!("https://127.0.0.1:{port}/r"), ssh),
        (format!("http://127.0.0.1:{port}/r"), ssh),
        (format!("git://127.0.0.1:{port}/r"), "does not use git://"),
    ] {
        let url = url.as_str();
        let backend = Git2Backend::new();
        run_git(&repo, &["config", "remote.origin.url", url]);
        let codes = calls(&backend, &call(), &repo, url);
        assert_eq!(codes, vec![ErrorCode::InvalidRequest; 7], "{url}");
        let error = backend.fetch(&call(), &repo, "origin").unwrap_err();
        assert!(error.message.contains(cause), "{}", error.message);
        // Nor does libgit2 itself, asked past GWZ's own check.
        let opened = git2::Repository::open(&repo).unwrap();
        let mut remote = opened.remote_anonymous(url).unwrap();
        assert!(remote.connect(git2::Direction::Fetch).is_err(), "{url}");
        let rows = backend.observations.snapshot();
        assert!(rows.iter().all(|row| row.connection.is_none()));
    }
    assert!(listener.accept().is_err(), "somebody has called");
}

/// Reports, for each open, the next of these.
struct Reporting(Mutex<Vec<Report>>);

impl Connector for Reporting {
    fn shape(&self, _: &Address) -> Option<Shape> {
        Some(Shape::Conversation)
    }
    fn open(
        &self,
        _: &CallContext,
        _: &Address,
        _: Service,
        _: &Choice,
    ) -> Result<Box<dyn Exchange>, Failure> {
        let report = self.0.lock().unwrap().remove(0);
        let failure = Failure::new(FailureKind::SignInRefused, "no");
        Err(failure.with_report(report))
    }
}

#[test]
fn a_call_reports_its_connection_and_what_was_refused() {
    let temp = TempDir::new("served-report");
    let repo = repositories(&temp, 1);
    let ms = Duration::from_millis;
    let report = Report {
        reused: false,
        attempts: 2,
        identity: Some(IdentityKind::Agent),
        waiting: ms(1),
        connecting: ms(2),
        signing_in: ms(3),
        transferring: ms(4),
    };
    let reporting = Reporting(Mutex::new(vec![report]));
    let backend = Git2Backend::new().reaching_remotes_through(Arc::new(reporting));
    let url = format!("{}r.git", HOSTS[0]);
    backend.add_remote(&repo, "origin", &url).unwrap();
    backend.fetch(&call(), &repo, "origin").unwrap_err();
    let row = backend.observations.snapshot().remove(0);
    let method = crate::TransportCredentialMethod::Agent;
    assert_eq!(
        (row.credential_method, row.credential_offered),
        (method, true)
    );
    assert_eq!(row.authenticated, Some(false));
    let expected = crate::TransportConnection {
        reused: false,
        attempts: 2,
        waiting_ms: 1,
        connecting_ms: 2,
        signing_in_ms: 3,
        transferring_ms: 4,
    };
    assert_eq!(row.connection, Some(expected));
}

#[test]
fn a_call_reports_how_it_signed_in() {
    use crate::TransportCredentialMethod as Method;
    let temp = TempDir::new("served-methods");
    let repo = repositories(&temp, 1);
    let kinds = [
        (IdentityKind::Agent, Method::Agent),
        (IdentityKind::KeyFile, Method::File),
        (IdentityKind::Helper, Method::Helper),
        // The protocol has no word for that of the address, or the Windows session.
        (IdentityKind::Password, Method::Unknown),
        (IdentityKind::Session, Method::Unknown),
    ];
    let reports = kinds.map(|(kind, _)| Report {
        identity: Some(kind),
        ..Report::default()
    });
    let reporting = Reporting(Mutex::new(reports.to_vec()));
    let backend = Git2Backend::new().reaching_remotes_through(Arc::new(reporting));
    let url = format!("{}r.git", HOSTS[0]);
    backend.add_remote(&repo, "origin", &url).unwrap();
    for (kind, method) in kinds {
        backend.fetch(&call(), &repo, "origin").unwrap_err();
        let row = backend.observations.snapshot().pop().unwrap();
        let expected = (method, true);
        assert_eq!(
            (row.credential_method, row.credential_offered),
            expected,
            "{kind:?}"
        );
    }
}

/// Each call that contacts a remote, on a repository whose `origin` is at `url`.
fn calls(backend: &Git2Backend, call: &CallContext, repo: &Path, url: &str) -> Vec<ErrorCode> {
    let clone = repo.with_extension("clone");
    let codes = [
        backend.clone_repo(call, url, &clone).map(drop),
        backend.fetch(call, repo, "origin").map(drop),
        backend.tag_fetch(call, repo, "origin").map(drop),
        backend.ls_remote(call, repo, "origin").map(drop),
        backend
            .ls_remote_url(call, repo, url, "origin", None)
            .map(drop),
        backend
            .read_remote_file(call, url, "origin", "file")
            .map(drop),
        backend
            .push(call, repo, "origin", "refs/heads/main:refs/heads/main")
            .map(drop),
    ]
    .map(|result| result.unwrap_err().code)
    .to_vec();
    assert!(!clone.exists());
    codes
}

#[test]
fn a_failure_of_the_connector_keeps_its_kind() {
    let temp = TempDir::new("served-kinds");
    let repo = repositories(&temp, 1);
    let url = format!("{}r.git", HOSTS[0]);
    Git2Backend::new()
        .add_remote(&repo, "origin", &url)
        .unwrap();
    for (kind, code) in [
        (FailureKind::Unreachable, ErrorCode::RemoteUnreachable),
        (FailureKind::TimedOut, ErrorCode::RemoteTimedOut),
        (FailureKind::ConnectionLost, ErrorCode::ConnectionLost),
        (FailureKind::SignInRefused, ErrorCode::SignInRefused),
        (
            FailureKind::ServerIdentity,
            ErrorCode::ServerIdentityRefused,
        ),
        (FailureKind::UnknownServer, ErrorCode::ServerIdentityRefused),
        (FailureKind::ServerRefused, ErrorCode::RemoteRejected),
        (FailureKind::Protocol, ErrorCode::RemoteProtocolError),
        (FailureKind::Busy, ErrorCode::RemoteBusy),
        (FailureKind::ProxyRefused, ErrorCode::RemoteUnreachable),
        (FailureKind::BadSetting, ErrorCode::InvalidRequest),
    ] {
        for shape in [Shape::Conversation, Shape::Requests] {
            for list in [None, Some(&b"00"[..])] {
                let fake = Fake::new(shape, move |_, _| match list {
                    // While it is opened, and in the middle of the list.
                    None => vec![Step::Fail(kind)],
                    Some(list) => vec![Step::Open, Step::Answer(list.into()), Step::Fail(kind)],
                });
                let backend = Git2Backend::new().reaching_remotes_through(Arc::new(fake));
                let codes = calls(&backend, &call(), &repo, &url);
                assert_eq!(codes, vec![code; 7], "{shape:?} {list:?}");
                // The connector does not say that it offered anything.
                let rows = backend.observations.snapshot();
                assert!(rows.iter().all(|row| row.authenticated.is_none()));
            }
        }
    }
}

/// The process need not end for it, as it must when libgit2 reads a folder.
#[test]
fn a_cancel_or_a_deadline_ends_a_call_that_hangs() {
    let temp = TempDir::new("served-hangs");
    let repo = repositories(&temp, 1);
    let url = format!("{}r.git", HOSTS[0]);
    Git2Backend::new()
        .add_remote(&repo, "origin", &url)
        .unwrap();
    let ended = Arc::new(AtomicBool::new(false));
    let end = Arc::clone(&ended);
    let fake = Fake::new(Shape::Conversation, |_, _| vec![Step::Open, Step::Hang]);
    let backend = Git2Backend::new()
        .ending_process_with(move || end.store(true, Ordering::SeqCst))
        .reaching_remotes_through(Arc::new(fake));
    let soon = Duration::from_millis(100);
    for (deadline, code) in [
        (true, ErrorCode::RemoteTimedOut),
        (false, ErrorCode::Cancelled),
    ] {
        let cancel = Cancel::new();
        let started = Instant::now();
        let call = CallContext::new(cancel.clone(), deadline.then(|| started + soon));
        let error = std::thread::scope(|scope| {
            if !deadline {
                scope.spawn(|| {
                    std::thread::sleep(soon);
                    cancel.cancel();
                });
            }
            backend.fetch(&call, &repo, "origin").unwrap_err()
        });
        assert_eq!(error.code, code, "{error}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }
    assert!(!ended.load(Ordering::SeqCst));
}

/// The fork of git2 is built without a network client, so a call that went past the
/// connector would fail, and not go out in the clear.
#[test]
fn libgit2_reaches_no_network_by_itself() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    for scheme in ["http", "https", "git", "ssh"] {
        let url = format!("{scheme}://{address}/r.git");
        let mut remote = git2::Remote::create_detached(url.as_str()).unwrap();
        assert!(remote.connect(git2::Direction::Fetch).is_err(), "{scheme}");
        assert!(listener.accept().is_err(), "{scheme} was contacted");
    }
}
