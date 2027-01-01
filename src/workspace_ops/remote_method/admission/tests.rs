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
        method.admitted(&Git2Backend::new(), asked, hosts).0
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
            let named = !address.contains("elsewhere");
            assert_eq!(told.contains("with another port"), named, "{told}");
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

    // One remote with this address has a key, and the other has none.
    let told = fixture.ask(connector, ROOT, READ, &theirs);
    assert!(told.contains("does not find in your settings"), "{told}");
    let named = Choice {
        identity: Some(std::path::absolute(&key).unwrap()),
        proxy: None,
        per_host: used.per_host,
        ..Choice::default()
    };
    fixture.ask(connector, ROOT, READ, &named);
    assert_eq!(fixture.last(), named);
    let none = Choice {
        identity: None,
        ..named
    };
    fixture.ask(connector, ROOT, READ, &none);
    assert_eq!(fixture.last(), none);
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

#[test]
fn only_a_request_that_sends_may_send() {
    use crate::TagOp::{Create, Delete, Fetch, List, Push};
    let fixture = Fixture::new("admission-sends");
    let tag = |op, remote: Option<&str>, dry_run| {
        let request = crate::TagRequest {
            meta: crate::RequestMeta {
                dry_run: Some(dry_run),
                ..meta(&fixture.root())
            },
            op,
            remote: remote.map(str::to_owned),
            ..Default::default()
        };
        RemoteMethod::Tag(request)
    };
    let push = |dry_run| {
        let mut meta = meta(&fixture.root());
        meta.dry_run = dry_run;
        RemoteMethod::Push(crate::PushRequest {
            meta,
            ..Default::default()
        })
    };
    let origin = Some("origin");
    for (row, method, sends) in [
        (0, push(None), true),
        (1, push(Some(true)), false),
        (2, tag(Push, None, false), true),
        (3, tag(Push, origin, true), false),
        (4, tag(Delete, origin, false), true),
        (5, tag(Delete, origin, true), false),
        (6, tag(Delete, None, false), false),
        (7, tag(Create, origin, false), false),
        (8, tag(List, origin, false), false),
        (9, tag(Fetch, origin, false), false),
        (10, tag(Fetch, None, false), false),
    ] {
        let connector = &*fixture.admitted(&method, CloneHosts::Any);
        assert!(fixture.passes(connector, PUSHED, READ), "{row}");
        for service in SEND {
            assert_eq!(fixture.passes(connector, PUSHED, service), sends, "{row}");
        }
    }
}

/// The path, the query and the text of a request would all be the core's.
#[test]
fn a_new_repository_has_no_query_in_its_address() {
    let fixture = Fixture::new("admission-query");
    let (odd, ssh) = (
        "https://member.example/odd?x=",
        "git@member.example:what?.git",
    );
    let member = git2::Repository::open(fixture.root().join("one")).unwrap();
    member.remote("odd", odd).unwrap();
    let meta = || meta(&fixture.root());
    let methods = [
        RemoteMethod::PullHead(crate::PullHeadRequest { meta: meta() }),
        RemoteMethod::Materialize(crate::MaterializeRequest {
            meta: meta(),
            ..Default::default()
        }),
        RemoteMethod::CloneRepoMember(crate::CloneRepoMemberRequest {
            meta: meta(),
            ..Default::default()
        }),
    ];
    // The user may well have named one that looks like this.
    let typed = "https://member.example/repo?of=mine";
    let clone = RemoteMethod::CloneWorkspace(crate::CloneWorkspaceRequest {
        meta: meta(),
        url: typed.to_owned(),
        ..Default::default()
    });
    let connector = &*fixture.admitted(&clone, CloneHosts::SameHost);
    assert!(fixture.passes(connector, typed, READ));
    assert!(!fixture.passes(connector, "https://member.example/repo?of=x", READ));
    for method in &methods {
        for hosts in [CloneHosts::SameHost, CloneHosts::Any] {
            let connector = &*fixture.admitted(method, hosts);
            for service in [READ, Service::UploadPack] {
                for address in [
                    "https://member.example/api/v3/user/keys?x=",
                    "https://member.example/api#",
                ] {
                    assert!(!fixture.passes(connector, address, service), "{address}");
                }
                // It is the address of a remote, and no query over SSH.
                assert!(fixture.passes(connector, odd, service));
                assert!(fixture.passes(connector, ssh, service));
            }
        }
    }
}

/// A repository that is published through its workspace needs members that are not here.
#[test]
fn what_publishes_the_root_lists_the_members_that_its_commit_names() {
    let fixture = Fixture::new("admission-publish");
    let root = git2::Repository::open(fixture.root()).unwrap();
    let forked = "https://member.example/fork.git";
    let member = git2::Repository::open(fixture.root().join("one")).unwrap();
    let person = git2::Signature::now("t", "t@example.invalid").unwrap();
    let commit = |repo: &git2::Repository| {
        let mut index = repo.index().unwrap();
        let all = git2::IndexAddOption::DEFAULT;
        index.add_all(["gwz.conf"], all, None).unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        repo.commit(Some("HEAD"), &person, &person, "one", &tree, &[])
            .unwrap()
    };
    let pinned = commit(&member);
    let request = crate::CaptureRequest {
        meta: meta(&fixture.root()),
    };
    crate::workspace_ops::handle_capture(
        &Git2Backend::new(),
        &fixture.root(),
        request,
        "op_capture",
    )
    .unwrap();
    let published = commit(&root);
    let object = root.find_object(published, None).unwrap();
    root.tag_lightweight("v1", &object, false).unwrap();
    member.remote_set_url("origin", forked).unwrap();
    member.remote_set_pushurl("origin", None).unwrap();
    assert!(!pinned.is_zero());

    let push = RemoteMethod::Push(crate::PushRequest {
        meta: meta(&fixture.root()),
        ..Default::default()
    });
    let tag = |op| {
        RemoteMethod::Tag(crate::TagRequest {
            meta: meta(&fixture.root()),
            op,
            ..Default::default()
        })
    };
    for method in [&push, &tag(crate::TagOp::Push)] {
        let connector = &*fixture.admitted(method, CloneHosts::SameHost);
        assert!(fixture.passes(connector, MEMBER, READ));
        for service in [Service::UploadPack, SEND[0], SEND[1]] {
            assert!(!fixture.passes(connector, MEMBER, service));
            assert!(fixture.passes(connector, forked, service));
        }
    }
    let connector = &*fixture.admitted(&tag(crate::TagOp::Fetch), CloneHosts::SameHost);
    assert!(!fixture.passes(connector, MEMBER, READ));
}

/// A key or a proxy can be for remotes of one name, and the new one may be called so.
#[test]
fn a_new_repository_gets_what_is_for_the_name_of_its_remote() {
    let fixture = Fixture::new("admission-names");
    let key = fixture.temp.path().join("key");
    std::fs::write(&key, "").unwrap();
    let mut pull = crate::PullHeadRequest {
        meta: meta(&fixture.root()),
    };
    pull.meta.transport = Some(crate::TransportOptions {
        remote_identities: vec![crate::RemoteSshIdentity {
            remote: "upstream".to_owned(),
            private_key_path: key.to_str().unwrap().to_owned(),
        }],
        ..Default::default()
    });
    let pull = RemoteMethod::PullHead(pull);
    let asked = Arc::clone(&fixture.asked) as Arc<dyn Connector>;
    let (connector, keys) = pull.admitted(&Git2Backend::new(), asked, CloneHosts::SameHost);
    let key = std::path::absolute(&key).unwrap();
    assert_eq!(keys, std::slice::from_ref(&key));
    let new = "git@member.example:new.git";
    fixture.ask(&*connector, new, READ, &Choice::default());
    let per_host = crate::operation::resolve_per_host(None).try_into().ok();
    for identity in [Some(key), None] {
        let theirs = Choice {
            identity,
            per_host,
            ..Choice::default()
        };
        fixture.ask(&*connector, new, READ, &theirs);
        assert_eq!(fixture.last(), theirs);
    }
    let theirs = Choice {
        identity: Some(fixture.temp.path().join("another")),
        per_host,
        ..Choice::default()
    };
    let told = fixture.ask(&*connector, new, READ, &theirs);
    assert!(told.contains("does not find in your settings"), "{told}");
}

/// Also in a command that clones: the core cannot have the settings for a new repository
/// used for one that is here.
#[test]
fn a_remote_keeps_what_its_own_repository_says() {
    let (key, missing) = ("key", "missing");
    for (row, name, value) in [
        (0, "remote.origin.gwzSshIdentity", key),
        (1, "remote.origin.gwzSshIdentity", missing),
        (2, "http.proxy", "http://proxy.example:1"),
        (3, "http.followRedirects", "false"),
    ] {
        let fixture = Fixture::new("admission-own");
        std::fs::write(fixture.temp.path().join(key), "").unwrap();
        let (url, value) = match row {
            0 | 1 => (ROOT, fixture.temp.path().join(value)),
            _ => (MEMBER, PathBuf::from(value)),
        };
        let folder = match row {
            0 | 1 => fixture.root(),
            _ => fixture.root().join("one"),
        };
        let config = git2::Repository::open(folder).unwrap().config();
        let value = value.to_str().unwrap();
        config.unwrap().set_str(name, value).unwrap();
        let meta = || meta(&fixture.root());
        for method in [
            RemoteMethod::Fetch(crate::FetchRequest { meta: meta() }),
            RemoteMethod::PullHead(crate::PullHeadRequest { meta: meta() }),
            RemoteMethod::Materialize(crate::MaterializeRequest {
                meta: meta(),
                ..Default::default()
            }),
        ] {
            let connector = &*fixture.admitted(&method, CloneHosts::Any);
            let theirs = Choice {
                per_host: crate::operation::resolve_per_host(None).try_into().ok(),
                ..Choice::default()
            };
            let told = fixture.ask(connector, url, READ, &theirs);
            if row == 1 {
                assert_ne!(told, OPENED);
                assert!(fixture.asked.0.lock().unwrap().is_empty());
                continue;
            }
            assert_eq!(told, OPENED, "{row}");
            let used = fixture.last();
            assert_eq!(used.identity.is_some(), row == 0, "{row}");
            assert_eq!(used.proxy != Choice::default().proxy, row == 2, "{row}");
            assert_eq!(used.redirects == Redirects::Refuse, row == 3, "{row}");
        }
    }
}

/// Also if all that the client found is the same.
#[test]
fn what_only_the_core_has_found_for_a_new_repository_is_refused() {
    let fixture = Fixture::new("admission-only-core");
    let pull = RemoteMethod::PullHead(crate::PullHeadRequest {
        meta: meta(&fixture.root()),
    });
    let proxy = gwz_connect::Proxy("http://proxy.example:1".to_owned());
    for hosts in [CloneHosts::SameHost, CloneHosts::Any] {
        let connector = &*fixture.admitted(&pull, hosts);
        for theirs in [
            Choice {
                identity: Some(fixture.temp.path().join("key")),
                ..Choice::default()
            },
            Choice {
                proxy: Some(proxy.clone()),
                ..Choice::default()
            },
            Choice {
                redirects: Redirects::Refuse,
                ..Choice::default()
            },
        ] {
            let told = fixture.ask(connector, "git@member.example:new.git", READ, &theirs);
            assert!(told.contains("does not find in your settings"), "{told}");
            // Of one that is here the client knows better.
            assert_eq!(fixture.ask(connector, MEMBER, READ, &theirs), OPENED);
            let used = fixture.last();
            assert_eq!((used.identity, used.proxy), (None, None));
        }
    }
}
