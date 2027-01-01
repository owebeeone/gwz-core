//! A core that asks for more than its command needs. What the client's connector is asked
//! for in the end is what counts.

use std::path::PathBuf;
use std::sync::Mutex;

use gwz_connect::Redirects;

use super::*;
use crate::test_support::TempDir;
use crate::workspace_ops::handle_create_workspace;

/// Notes what it is asked for, and opens nothing.
#[derive(Default)]
struct Asked(Mutex<Vec<(String, Choice)>>);

const OPENED: &str = "it was asked";

impl Connector for Asked {
    fn shape(&self, _: &Address) -> Option<Shape> {
        Some(Shape::Requests)
    }

    fn open(
        &self,
        _: &CallContext,
        address: &Address,
        _: Service,
        choice: &Choice,
    ) -> Result<Box<dyn Exchange>, Failure> {
        let asked = (address.text().to_owned(), choice.clone());
        self.0.lock().unwrap().push(asked);
        Err(refused(OPENED))
    }
}

struct Fixture {
    temp: TempDir,
    asked: Arc<Asked>,
}

const ROOT: &str = "git@code.example:team/ws.git";
const MEMBER: &str = "https://member.example/one.git";
const PUSHED: &str = "ssh://git@push.example:2222/one.git";

impl Fixture {
    /// A workspace whose root and one member have remotes.
    fn new(name: &str) -> Self {
        let temp = TempDir::new(name);
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let request = crate::CreateWorkspaceRequest {
            meta: meta(&root),
            workspace_root: root.to_str().unwrap().to_owned(),
            ..Default::default()
        };
        handle_create_workspace(request, "op_create").unwrap();
        let member = git2::Repository::init(root.join("one")).unwrap();
        member.remote("origin", MEMBER).unwrap();
        member.remote_set_pushurl("origin", Some(PUSHED)).unwrap();
        let root_repo = git2::Repository::open(&root).unwrap();
        root_repo.remote("origin", ROOT).unwrap();
        let add = crate::AddExistingRepoRequest {
            meta: meta(&root),
            repository_path: root.join("one").to_str().unwrap().to_owned(),
            ..Default::default()
        };
        crate::workspace_ops::handle_add_existing_repo(&Git2Backend::new(), &root, add, "op_add")
            .unwrap();
        Self {
            temp,
            asked: Arc::default(),
        }
    }

    fn root(&self) -> PathBuf {
        self.temp.path().join("ws")
    }

    fn admitted(&self, method: &RemoteMethod, hosts: CloneHosts) -> Arc<dyn Connector> {
        let asked = Arc::clone(&self.asked) as Arc<dyn Connector>;
        method.admitted(&Git2Backend::new(), asked, hosts)
    }

    /// Whether the client's own connector gets to see what the core asks for.
    fn passes(&self, connector: &dyn Connector, address: &str, service: Service) -> bool {
        self.ask(connector, address, service, &Choice::default()) == OPENED
    }

    fn ask(
        &self,
        connector: &dyn Connector,
        address: &str,
        service: Service,
        choice: &Choice,
    ) -> String {
        let call = crate::test_backend::call();
        let address = parse(address, Platform::native());
        let opened = connector.open(&call, &address, service, choice);
        opened.err().unwrap().to_string()
    }

    fn last(&self) -> Choice {
        self.asked.0.lock().unwrap().last().unwrap().1.clone()
    }
}

fn meta(directory: &Path) -> crate::RequestMeta {
    crate::RequestMeta {
        request_id: "req".to_owned(),
        schema_version: "gwz.protocol/v0".to_owned(),
        invocation: Some(crate::InvocationContext {
            caller_cwd: directory.to_str().unwrap().to_owned(),
        }),
        ..Default::default()
    }
}

const READ: Service = Service::UploadPackList;
const SEND: [Service; 2] = [Service::ReceivePackList, Service::ReceivePack];

#[test]
fn a_fetch_reads_from_the_remotes_of_the_workspace_and_does_nothing_else() {
    let fixture = Fixture::new("admission-fetch");
    let fetch = RemoteMethod::Fetch(crate::FetchRequest {
        meta: meta(&fixture.root()),
    });
    let connector = &*fixture.admitted(&fetch, CloneHosts::Any);
    for address in [ROOT, MEMBER, PUSHED] {
        assert!(fixture.passes(connector, address, READ), "{address}");
        for service in SEND {
            assert!(!fixture.passes(connector, address, service), "{address}");
        }
    }
    for address in [
        "https://member.example/two.git",
        "https://elsewhere.example/one.git",
        "http://member.example/one.git",
        "https://someone@member.example/one.git",
    ] {
        assert!(!fixture.passes(connector, address, READ), "{address}");
    }
    assert_eq!(fixture.asked.0.lock().unwrap().len(), 3);
}

/// What the core could do otherwise: send one repository's secrets to another one.
#[test]
fn a_push_sends_to_the_remotes_of_the_workspace_only() {
    let fixture = Fixture::new("admission-push");
    let push = RemoteMethod::Push(crate::PushRequest {
        meta: meta(&fixture.root()),
        ..Default::default()
    });
    let connector = &*fixture.admitted(&push, CloneHosts::Any);
    for service in SEND {
        assert!(fixture.passes(connector, PUSHED, service));
        let other = "ssh://git@push.example:2222/two.git";
        assert!(!fixture.passes(connector, other, service));
    }
}

/// A remote that the core adds while the command runs is not one that the client has read.
#[test]
fn what_the_workspace_names_later_does_not_count() {
    let fixture = Fixture::new("admission-later");
    let fetch = RemoteMethod::Fetch(crate::FetchRequest {
        meta: meta(&fixture.root()),
    });
    let connector = &*fixture.admitted(&fetch, CloneHosts::SameHost);
    let repo = git2::Repository::open(fixture.root().join("one")).unwrap();
    let later = "https://later.example/x.git";
    repo.remote("later", later).unwrap();
    assert!(!fixture.passes(connector, later, READ));
}

#[test]
fn a_command_that_clones_reads_from_the_hosts_that_it_knows() {
    let fixture = Fixture::new("admission-clone");
    let pull = RemoteMethod::PullHead(crate::PullHeadRequest {
        meta: meta(&fixture.root()),
    });
    let clone = RemoteMethod::CloneWorkspace(crate::CloneWorkspaceRequest {
        meta: meta(fixture.temp.path()),
        url: MEMBER.to_owned(),
        target: "new".to_owned(),
    });
    let near = [
        "https://member.example/two.git",
        "https://Member.Example/two.git",
        "git@member.example:two.git",
    ];
    let far = [
        "https://member.example:8443/two.git",
        "http://member.example/two.git",
        "https://elsewhere.example/two.git",
    ];
    for method in [&pull, &clone] {
        let connector = &*fixture.admitted(method, CloneHosts::SameHost);
        for address in near {
            assert!(fixture.passes(connector, address, READ), "{address}");
            assert!(!fixture.passes(connector, address, SEND[0]), "{address}");
        }
        for address in far {
            let told = fixture.ask(connector, address, READ, &Choice::default());
            assert!(told.contains("core.cloneHosts"), "{address}: {told}");
        }
        let connector = &*fixture.admitted(method, CloneHosts::Any);
        for address in near.iter().chain(&far) {
            assert!(fixture.passes(connector, address, READ), "{address}");
            assert!(!fixture.passes(connector, address, SEND[1]), "{address}");
        }
    }
}

/// The core's word for the identity, the proxy and redirects counts for nothing, but to
/// tell two remotes with one address apart.
#[test]
fn the_client_goes_by_its_own_reading_of_the_settings() {
    let fixture = Fixture::new("admission-choice");
    let key = fixture.temp.path().join("key");
    std::fs::write(&key, "").unwrap();
    let root = git2::Repository::open(fixture.root()).unwrap();
    root.remote("other", ROOT).unwrap();
    let mut config = root.config().unwrap();
    let name = "remote.other.gwzSshIdentity";
    config.set_str(name, key.to_str().unwrap()).unwrap();
    let member = git2::Repository::open(fixture.root().join("one")).unwrap();
    let mut config = member.config().unwrap();
    config.set_str("http.proxy", "http://ours:1").unwrap();
    config.set_str("http.followRedirects", "false").unwrap();

    let fetch = RemoteMethod::Fetch(crate::FetchRequest {
        meta: meta(&fixture.root()),
    });
    let connector = &*fixture.admitted(&fetch, CloneHosts::SameHost);
    let theirs = Choice {
        identity: Some(fixture.temp.path().join("another")),
        proxy: Some(gwz_connect::Proxy("http://theirs:1".to_owned())),
        ..Choice::default()
    };
    fixture.ask(connector, MEMBER, READ, &theirs);
    let used = fixture.last();
    assert_eq!(used.identity, None);
    assert_eq!(used.proxy.unwrap().0, "http://ours:1");
    assert_eq!(used.redirects, Redirects::Refuse);

    fixture.ask(connector, ROOT, READ, &theirs);
    assert_eq!(fixture.last().identity, None);
    let named = Choice {
        identity: Some(std::path::absolute(&key).unwrap()),
        proxy: None,
        per_host: fixture.last().per_host,
        ..Choice::default()
    };
    fixture.ask(connector, ROOT, READ, &named);
    assert_eq!(fixture.last(), named);
}

#[test]
fn a_workspace_that_cannot_be_read_admits_nothing() {
    let fixture = Fixture::new("admission-unread");
    let push = RemoteMethod::Push(crate::PushRequest {
        meta: meta(fixture.temp.path()),
        ..Default::default()
    });
    let connector = &*fixture.admitted(&push, CloneHosts::Any);
    for service in [READ, SEND[0]] {
        assert!(!fixture.passes(connector, ROOT, service));
    }
}
