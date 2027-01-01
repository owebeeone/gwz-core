//! What the client lets a core in a process of its own do with remotes.
//!
//! The client takes the core for the less trusted side. Before the call it reads for
//! itself what the command and the workspace name, and then goes by that.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gwz_connect::{CallContext, Choice, Connector, Exchange, Failure, FailureKind, Service, Shape};
use gwz_git_url::{Address, Kind, Platform, parse};

use super::super::handle_tag::plan_tag_pushes;
use super::super::publication::{freeze_root_request, root_dependencies};
use super::super::resolve_request_workspace_root;
use super::{RemoteMethod, caller_directory};
use crate::git::{CloneHosts, Git2Backend, GitBackend as _, Network, git_error};
use crate::model::ModelResult;

struct Admission {
    connector: Arc<dyn Connector>,
    /// Whether the command sends anything to a remote.
    sends: bool,
    /// The addresses of the workspace's remotes as libgit2 gives them, with the identity,
    /// the proxy and the rest that the client found for them, or why it found none.
    known: Known,
    /// The same for what a command that publishes the root only lists: the repositories
    /// that the commit names, to see that they have what it says.
    listed: Known,
    /// For a command that may clone: what a new repository's remote is used with.
    new: Option<New>,
    /// Why the client could not read the workspace. Then it admits nothing.
    unread: Option<String>,
}

struct New {
    backend: Git2Backend,
    /// What the user's own files say: first without what they include only for some
    /// repositories, then with each file that they include so. Where the new repository will
    /// be, only the core knows.
    networks: Vec<Network>,
    /// What the remote of the new repository may be called: a key or a proxy can be for
    /// one name only. Of a workspace that is still to come these are all that matter.
    names: BTreeSet<String>,
    /// Addresses that may be used as they are, and whose hosts may have further repositories.
    named: Vec<Address>,
    /// Whether any other host may have some too.
    any_host: bool,
}

impl New {
    fn choices(&self, url: &str) -> Vec<Found> {
        let each = |network: &Network| -> Vec<Found> {
            let choice = |name: &String| network.choice(&self.backend, None, name, url);
            self.names.iter().map(choice).collect()
        };
        self.networks.iter().flat_map(each).collect()
    }
}

impl RemoteMethod {
    /// Has `connector` do for a core what this request needs and nothing else. Of what the
    /// core says about a remote only the address counts.
    ///
    /// - Only a request that pushes may send, and not if it is a dry run.
    /// - The address has to be that of a remote in the workspace, as it is now. A request
    ///   that may clone can also read from the hosts of these and of those that it names,
    ///   or from any host if `hosts` says so.
    /// - A request that publishes the root can also list the repositories of its members.
    /// - The identity, the proxy and the like are those that the client finds.
    ///
    /// Also gives the files of the keys that the client can read, for the core to know.
    pub fn admitted(
        &self,
        backend: &Git2Backend,
        connector: Arc<dyn Connector>,
        hosts: CloneHosts,
    ) -> (Arc<dyn Connector>, Vec<PathBuf>) {
        match self.read(backend, Arc::clone(&connector), hosts) {
            Ok((admission, keys)) => (Arc::new(admission), keys),
            // The core finds the same, and says it with all that belongs to it.
            Err(error) => {
                let nothing = Admission {
                    connector,
                    sends: false,
                    known: HashMap::new(),
                    listed: HashMap::new(),
                    new: None,
                    unread: Some(error.message),
                };
                (Arc::new(nothing), Vec::new())
            }
        }
    }

    fn read(
        &self,
        backend: &Git2Backend,
        connector: Arc<dyn Connector>,
        hosts: CloneHosts,
    ) -> ModelResult<(Admission, Vec<PathBuf>)> {
        let start = caller_directory(self.meta())?;
        let scoped = backend.with_transport(&start, self.meta())?;
        let backend = scoped.as_ref().unwrap_or(backend);
        let (mut known, mut listed) = (HashMap::new(), HashMap::new());
        let mut names = BTreeSet::from(["origin".to_owned()]);
        let mut named: Vec<String> = Vec::new();
        match self {
            Self::CloneWorkspace(request) => named.push(request.url.clone()),
            Self::InitFromSources(request) => {
                named.extend(request.sources.iter().map(|source| source.url.clone()));
            }
            _ => {
                let root = resolve_request_workspace_root(&start, self.meta())?;
                read_remotes(backend, &root, &mut known)?;
                for member in crate::artifact::read_manifest(&root)?.members {
                    // One that is not there is cloned, if the command does that.
                    let _ = read_remotes(backend, &root.join(&member.path), &mut known);
                    for remote in member.remotes {
                        names.insert(remote.name);
                        named.push(remote.url);
                    }
                }
                // What is wrong with the commit, the core says.
                let _ = self.read_dependencies(backend, &root, &mut listed);
            }
        }
        if let Self::CloneRepoMember(request) = self {
            named.push(request.source.url.clone());
        }
        let clones = !matches!(self, Self::Push(_) | Self::Fetch(_) | Self::Tag(_));
        let new = clones.then(|| -> ModelResult<New> {
            let config = git2::Config::open_default().map_err(git_error)?;
            // An address may be written for another one in the user's own settings.
            config
                .entries(Some("^url\\..*\\.insteadof$"))
                .and_then(|entries| {
                    entries.for_each(|entry| {
                        let name = entry.name().unwrap_or_default();
                        named.extend(name.get(4..name.len() - 10).map(str::to_owned));
                    })
                })
                .map_err(git_error)?;
            named.extend(known.keys().cloned());
            let networks = networks(&config).map_err(git_error)?;
            names.extend(backend.identities.remote_names().cloned());
            let with_settings = networks.iter().flat_map(Network::remotes);
            names.extend(with_settings.map(str::to_owned));
            let named = named.iter().map(|url| parse(url, Platform::native()));
            Ok(New {
                backend: backend.clone(),
                networks,
                names,
                named: named.collect(),
                any_host: hosts == CloneHosts::Any,
            })
        });
        let found = known.values().chain(listed.values()).flatten();
        let keys = found.filter_map(|found| found.as_ref().ok()?.identity.clone());
        let keys = keys.chain(backend.identities.files().cloned()).collect();
        let admission = Admission {
            connector,
            sends: self.sends(),
            known,
            listed,
            new: new.transpose()?,
            unread: None,
        };
        Ok((admission, keys))
    }

    /// Adds what the core lists before it publishes the root at `root`.
    fn read_dependencies(
        &self,
        backend: &Git2Backend,
        root: &Path,
        listed: &mut Known,
    ) -> ModelResult<()> {
        let requests = match self {
            Self::Push(request) => vec![freeze_root_request(backend, root, request)?],
            Self::Tag(request) if request.op == crate::TagOp::Push => {
                let plans = plan_tag_pushes(backend, &[root.into()], request.name.as_deref())?;
                let request = |(_, refspec)| crate::PushRequest {
                    meta: request.meta.clone(),
                    remote: request.remote.clone(),
                    refspec: Some(refspec),
                    remote_check: None,
                };
                plans.into_iter().map(request).collect()
            }
            _ => return Ok(()),
        };
        let config = git2::Repository::open(root).and_then(|repo| repo.config());
        let network = config.and_then(|config| Network::read(&config));
        let network = network.map_err(git_error)?;
        for request in requests {
            for dependency in root_dependencies(backend, root, &request)? {
                let repo = dependency.identity_repo().map(git2::Repository::open);
                let repo = repo.transpose().map_err(git_error)?;
                let (name, url) = (&dependency.remote, &dependency.read_url);
                let choice = network.choice(backend, repo.as_ref(), name, url);
                listed.entry(url.clone()).or_default().push(choice);
            }
        }
        Ok(())
    }
}

/// Of the user's own files: see [`New::networks`].
fn networks(config: &git2::Config) -> Result<Vec<Network>, git2::Error> {
    let mut networks = vec![Network::read(config)?];
    let mut names = Vec::new();
    config
        .entries(Some("^includeif\\..*\\.path$"))?
        .for_each(|entry| names.extend(entry.name().map(str::to_owned).ok()))?;
    let files = [
        git2::Config::find_global(),
        git2::Config::find_xdg(),
        git2::Config::find_system(),
    ];
    for name in names {
        let included = config.get_path(&name)?;
        // Relative to the file that includes it, which the library does not name.
        let places = files.iter().flatten();
        let Some(included) = places
            .map(|file| file.with_file_name(&included))
            .find(|included| included.is_file())
        else {
            continue;
        };
        let mut config = git2::Config::open_default()?;
        // One with a mistake matters only where it is included, and the core says so.
        let added = config.add_file(&included, git2::ConfigLevel::App, true);
        if let Ok(network) = added.and_then(|()| Network::read(&config)) {
            networks.push(network);
        }
    }
    Ok(networks)
}

/// Of what the client found for an address, that which the core means. What the core says
/// only tells several apart.
fn meant(found: &[Found], theirs: &Choice) -> Result<Choice, Failure> {
    let usable = || found.iter().filter_map(|found| found.as_ref().ok());
    let choice = match found {
        [one, rest @ ..] if rest.iter().all(|other| other == one) => one.clone(),
        // Each part for itself: several of the user's files can each have added one.
        _ if usable().any(|ours| ours.identity == theirs.identity)
            && usable().any(|ours| ours.proxy == theirs.proxy)
            && usable().any(|ours| ours.redirects == theirs.redirects)
            && usable().any(|ours| ours.per_host == theirs.per_host) =>
        {
            Ok(theirs.clone())
        }
        _ => {
            let problem = found.iter().find(|found| found.is_err()).cloned();
            problem.ok_or_else(|| {
                refused(
                    "the core asked for a key, a proxy or redirects that the settings do not \
                     have for this address",
                )
            })?
        }
    };
    choice.map_err(|text| Failure::new(FailureKind::BadSetting, text))
}

/// A choice, or why the settings allow none.
type Found = Result<Choice, String>;
type Known = HashMap<String, Vec<Found>>;

/// Adds the remotes of the repository at `path`.
fn read_remotes(backend: &Git2Backend, path: &Path, known: &mut Known) -> ModelResult<()> {
    let repo = git2::Repository::open(path).map_err(git_error)?;
    let config = repo.config().map_err(git_error)?;
    let network = Network::read(&config).map_err(git_error)?;
    for name in repo.remotes().map_err(git_error)?.iter() {
        let Some(name) = name.map_err(git_error)? else {
            continue;
        };
        let remote = repo.find_remote(name).map_err(git_error)?;
        let urls = [Some(remote.url()), remote.pushurl().transpose()];
        for url in urls.into_iter().flatten() {
            let url = url.map_err(git_error)?;
            let choice = network.choice(backend, Some(&repo), name, url);
            known.entry(url.to_owned()).or_default().push(choice);
        }
    }
    Ok(())
}

/// How near an address is to one that is known.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Distance {
    /// On the same host, in the same way or in a safe one.
    Near,
    /// On the same host, but another port or a way without encryption.
    OtherDoor,
    Far,
}

fn distance(address: &Address, known: &Address) -> Distance {
    let same = |one: Option<&str>, other: Option<&str>| matches!((one, other), (Some(one), Some(other)) if one.eq_ignore_ascii_case(other));
    if !same(address.host(), known.host()) {
        return Distance::Far;
    }
    let way = |address: &Address| match address.kind() {
        Kind::Scp => Kind::Ssh,
        kind => kind.clone(),
    };
    let alike = way(address) == way(known) && address.port() == known.port();
    let safe = matches!(way(address), Kind::Ssh | Kind::Https) && address.port().is_none();
    match alike || safe {
        true => Distance::Near,
        false => Distance::OtherDoor,
    }
}

fn refused(text: &str) -> Failure {
    Failure::new(FailureKind::Protocol, text)
}

impl Admission {
    /// What the client uses for `address`, where the core says `theirs`.
    fn choice(
        &self,
        address: &Address,
        service: Service,
        theirs: &Choice,
    ) -> Result<Choice, Failure> {
        let url = address.text();
        let listed = self.listed.get(url);
        let listed = listed.filter(|_| service == Service::UploadPackList);
        // Two remotes may have one address, and different identities.
        let known = self.known.get(url).into_iter().chain(listed).flatten();
        let mut found: Vec<Found> = known.cloned().collect();
        match &self.new {
            Some(new) if !found.is_empty() => found.extend(new.choices(url)),
            Some(new) => {
                new.admits(address)?;
                found = new.choices(url);
            }
            None => {}
        }
        if found.is_empty() {
            let text = "the core asked for an address that no remote of this workspace has";
            return Err(refused(text));
        }
        meant(&found, theirs)
    }
}

impl New {
    /// Whether a repository that is not in the workspace yet may be at `address`.
    fn admits(&self, address: &Address) -> Result<(), Failure> {
        if self
            .named
            .iter()
            .any(|named| named.text() == address.text())
        {
            return Ok(());
        }
        let web = matches!(address.kind(), Kind::Https | Kind::Http);
        if web && address.text().contains(['?', '#']) {
            // What comes after them is not in the path, so a read could be made into a
            // request for anything that the server does.
            let text = "the address of a repository to clone has a ? or #, and neither the command nor \
                 the workspace has named it before";
            return Err(Failure::new(FailureKind::BadSetting, text));
        }
        if self.any_host {
            return Ok(());
        }
        let nearest = self
            .named
            .iter()
            .map(|known| distance(address, known))
            .min();
        let host = address.host().unwrap_or("another machine");
        let why = match nearest {
            Some(Distance::Near) => return Ok(()),
            Some(Distance::OtherDoor) => format!(
                "a repository of the workspace is on {host}, which the command or the workspace \
                 has named before, but with another port or without encryption"
            ),
            _ => format!(
                "a repository of the workspace is on {host}, a host that neither the command nor \
                 the workspace has named before"
            ),
        };
        let text = format!(
            "{why}; look at the addresses in gwz.conf/gwz.yml: if they are right, run gwz \
             materialize in the workspace, which then knows them, or set core.cloneHosts to any in \
             ~/.gwz.conf/config"
        );
        Err(Failure::new(FailureKind::BadSetting, text))
    }
}

impl Connector for Admission {
    fn shape(&self, address: &Address) -> Option<Shape> {
        self.connector.shape(address)
    }

    fn open(
        &self,
        call: &CallContext,
        address: &Address,
        service: Service,
        choice: &Choice,
    ) -> Result<Box<dyn Exchange>, Failure> {
        let sends = matches!(service, Service::ReceivePackList | Service::ReceivePack);
        if let Some(unread) = &self.unread {
            return Err(Failure::new(FailureKind::BadSetting, unread.as_str()));
        }
        if sends && !self.sends {
            return Err(refused(
                "the core asked to push, which this command does not do",
            ));
        }
        let choice = self.choice(address, service, choice)?;
        self.connector.open(call, address, service, &choice)
    }
}

cfg_if::cfg_if! {
    if #[cfg(test)] {
        mod tests;
    }
}
