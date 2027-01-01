//! What the client lets a core in a process of its own do with remotes.
//!
//! The client takes the core for the less trusted side. Before the call it reads for
//! itself what the command and the workspace name, and then goes by that.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use gwz_connect::{CallContext, Choice, Connector, Exchange, Failure, FailureKind, Service, Shape};
use gwz_git_url::{Address, Kind, Platform, parse};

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
    /// Addresses whose hosts may have further repositories. `None` stands for any host.
    near: Option<Vec<Address>>,
}

impl RemoteMethod {
    /// Has `connector` do for a core what this request needs and nothing else. Of what the
    /// core says about a remote only the address counts.
    ///
    /// - Only a request that pushes may send.
    /// - The address has to be that of a remote in the workspace, as it is now. A request
    ///   that may clone can also read from the hosts of these and of those that it names,
    ///   or from any host if `hosts` says so.
    /// - The identity, the proxy and the like are those that the client finds.
    pub fn admitted(
        &self,
        backend: &Git2Backend,
        connector: Arc<dyn Connector>,
        hosts: CloneHosts,
    ) -> Arc<dyn Connector> {
        // The core finds the same, and says it with all that belongs to it.
        let admission = self.read(backend, Arc::clone(&connector), hosts);
        Arc::new(admission.unwrap_or_else(|error| Admission {
            connector,
            sends: false,
            known: HashMap::new(),
            new: None,
            unread: Some(error.message),
        }))
    }

    fn read(
        &self,
        backend: &Git2Backend,
        connector: Arc<dyn Connector>,
        hosts: CloneHosts,
    ) -> ModelResult<Admission> {
        let start = caller_directory(self.meta())?;
        let scoped = backend.with_transport(&start, self.meta())?;
        let backend = scoped.as_ref().unwrap_or(backend);
        let mut known = HashMap::new();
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
                    named.extend(member.remotes.into_iter().map(|remote| remote.url));
                }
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
            let near = named.iter().map(|url| parse(url, Platform::native()));
            Ok(New {
                backend: backend.clone(),
                networks: networks(&config).map_err(git_error)?,
                near: (hosts == CloneHosts::SameHost).then(|| near.collect()),
            })
        });
        Ok(Admission {
            connector,
            sends: matches!(self, Self::Push(_) | Self::Tag(_)),
            known,
            new: new.transpose()?,
            unread: None,
        })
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
        for file in files.iter().flatten() {
            let included = file.with_file_name(&included);
            if included.is_file() {
                let mut config = git2::Config::open_default()?;
                config.add_file(&included, git2::ConfigLevel::App, true)?;
                networks.push(Network::read(&config)?);
                break;
            }
        }
    }
    Ok(networks)
}

/// Of what the client found for an address, that which the core has too, or else the first.
fn either(
    found: impl IntoIterator<Item = Result<Choice, String>>,
    theirs: &Choice,
) -> Result<Choice, Failure> {
    let mut found = found.into_iter().peekable();
    let first = found.peek().cloned();
    let same = found.find(|ours| ours.as_ref().is_ok_and(|ours| ours == theirs));
    let chosen = same.or(first).unwrap_or_else(|| Ok(Choice::default()));
    chosen.map_err(|text| Failure::new(FailureKind::BadSetting, text))
}

type Known = HashMap<String, Vec<Result<Choice, String>>>;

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

/// Whether `address` is on the host of `known`, in the same way or in a safe one.
fn is_near(address: &Address, known: &Address) -> bool {
    let same = |one: Option<&str>, other: Option<&str>| matches!((one, other), (Some(one), Some(other)) if one.eq_ignore_ascii_case(other));
    let way = |address: &Address| match address.kind() {
        Kind::Scp => Kind::Ssh,
        kind => kind.clone(),
    };
    let alike = way(address) == way(known) && address.port() == known.port();
    let safe = matches!(way(address), Kind::Ssh | Kind::Https) && address.port().is_none();
    same(address.host(), known.host()) && (alike || safe)
}

fn refused(text: &str) -> Failure {
    Failure::new(FailureKind::Protocol, text)
}

impl Admission {
    /// What the client uses for `address`, where the core says `theirs`.
    fn choice(&self, address: &Address, theirs: &Choice) -> Result<Choice, Failure> {
        if let Some(known) = self.known.get(address.text()) {
            // Two remotes may have one address, and different identities.
            return either(known.iter().cloned(), theirs);
        }
        let Some(new) = &self.new else {
            let text = "the core asked for an address that no remote of this workspace has";
            return Err(refused(text));
        };
        let near = |near: &Vec<Address>| near.iter().any(|known| is_near(address, known));
        if !new.near.as_ref().is_none_or(near) {
            let text = format!(
                "a repository of the workspace is on {}, a host that neither the command nor the \
                 workspace has named before; to let gwz sign in to any host that a workspace \
                 names, set core.cloneHosts to any in ~/.gwz.conf/config",
                address.host().unwrap_or("another machine")
            );
            return Err(refused(&text));
        }
        let choice = |network: &Network| {
            let (backend, url) = (&new.backend, address.text());
            network.choice(backend, None, "origin", url)
        };
        either(new.networks.iter().map(choice), theirs)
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
            return Err(refused(unread));
        }
        if sends && !self.sends {
            return Err(refused(
                "the core asked to push, which this command does not do",
            ));
        }
        let choice = self.choice(address, choice)?;
        self.connector.open(call, address, service, &choice)
    }
}

cfg_if::cfg_if! {
    if #[cfg(test)] {
        mod tests;
    }
}
