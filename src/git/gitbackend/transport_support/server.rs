//! Who reaches the address of a libgit2 call.
//!
//! GWZ's build of libgit2 has no network client: by itself it reaches a folder on this
//! machine and nothing else. Every other address goes through the connector, or is
//! refused before anything is contacted.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use gwz_connect::{Connector, Redirects, Shape};
use gwz_git_url::{Address, Kind, Platform, Problem, parse};

use super::Git2Backend;
use crate::git::remote::proxy::ProxySettings;

/// The server of one libgit2 call.
#[derive(Clone, Default)]
pub(crate) struct Server {
    /// Why the address may not be used. git2 loses the error of the function that
    /// makes the remote of a clone.
    problem: Rc<RefCell<Option<String>>>,
    connector: Option<Arc<dyn Connector>>,
    /// What the settings say, for the connector; a clone learns it only from the
    /// repository it made.
    proxies: Rc<RefCell<ProxySettings>>,
    redirects: Rc<Cell<Redirects>>,
    /// How the connector serves the address, and what this call is made for. They
    /// differ for a clone whose address the settings change.
    served: Rc<Cell<Option<Shape>>>,
    shape: Option<Shape>,
}

/// Runs `work`, a libgit2 call to the address `url`: that of a remote in `repo`, or
/// of the clone that `work` makes with [`create`](Server::create). It must use the
/// [`route`](Server::route) of the server that it is given.
pub(crate) fn reaching<T>(
    backend: &Git2Backend,
    repo: Option<&git2::Repository>,
    url: &str,
    mut work: impl FnMut(&Server) -> Result<T, git2::Error>,
) -> Result<T, git2::Error> {
    let mut server = Server {
        connector: backend.connector.clone(),
        ..Server::default()
    };
    match repo {
        Some(repo) => server.set(repo, url)?,
        // A clone has no settings of its own before `create`.
        None => {
            server.read_proxies(&git2::Config::open_default()?)?;
            server.serve(&parse(url, Platform::native()));
        }
    }
    server.shape = server.served.get();
    let mut result = work(&server);
    // `create` has refused, before anything was contacted.
    if server.shape != server.served.get() {
        server.shape = server.served.get();
        result = work(&server);
    }
    result.map_err(|error| match server.problem.take() {
        Some(problem) => refused(&problem),
        None => error,
    })
}

/// Whether libgit2 1.9.7 serves `url` with its local transport (`transport.c`,
/// `transport_find_fn`): a `file://` URL, or one without another transport's prefix
/// that names an existing directory. GWZ's libgit2 has no SSH, so a `:` in it makes no
/// difference.
pub(crate) fn served_by_local_transport(url: &str) -> bool {
    match parse(url, Platform::native()).kind() {
        Kind::File => true,
        Kind::Ssh | Kind::Git | Kind::Https | Kind::Http => false,
        // gwz-git-url refuses a path that is not UTF-8; libgit2 still serves it.
        Kind::Invalid(Problem::BadEncoding) => url.starts_with("file://"),
        _ => Path::new(url).is_dir(),
    }
}

/// As libgit2 reads the setting (`remote.c`, `lookup_redirect_config`). A value that it
/// cannot read is a no.
pub(crate) fn redirects(config: &git2::Config) -> Result<Redirects, git2::Error> {
    let follow = match config.get_string("http.followRedirects") {
        Ok(value) if value.eq_ignore_ascii_case("initial") => true,
        Ok(value) => git2::Config::parse_bool(value).unwrap_or(false),
        Err(error) if error.code() == git2::ErrorCode::NotFound => true,
        Err(error) => return Err(error),
    };
    Ok(match follow {
        true => Redirects::Follow,
        false => Redirects::Refuse,
    })
}

fn refused(problem: &str) -> git2::Error {
    let class = git2::ErrorClass::Net;
    git2::Error::new(git2::ErrorCode::InvalidSpec, class, problem)
}

/// Why nobody reaches `address`, unless it is one for libgit2 itself.
fn unserved(address: &Address) -> Option<String> {
    let text = match address.kind() {
        Kind::Local | Kind::File => return None,
        Kind::Invalid(problem) => return Some(problem.to_string()),
        _ if address.over_ssh() => {
            "the address needs SSH, and this program has given GWZ no way to reach it; gwz and \
             gwz-py do so unless your home folder, where known_hosts is looked for, is not \
             known: then set HOME"
        }
        Kind::Https | Kind::Http => {
            "the address needs HTTPS or HTTP, and this program has given GWZ no way to reach it"
        }
        Kind::Git => {
            "GWZ does not use git:// addresses: nobody can tell who answers there, or whether \
             the answer was changed on the way; use the https:// or SSH address of the repository"
        }
        _ => "GWZ cannot reach this kind of address; use an https:// or SSH address, or a folder",
    };
    Some(text.to_owned())
}

impl Server {
    /// The connector that carries this call, and how, unless libgit2 itself does.
    pub(crate) fn route(&self) -> Option<(Arc<dyn Connector>, Shape)> {
        Some((Arc::clone(self.connector.as_ref()?), self.shape?))
    }

    pub(crate) fn proxies(&self) -> ProxySettings {
        self.proxies.borrow().clone()
    }

    pub(crate) fn redirects(&self) -> Redirects {
        self.redirects.get()
    }

    fn read_proxies(&self, config: &git2::Config) -> Result<(), git2::Error> {
        if self.connector.is_some() {
            *self.proxies.borrow_mut() = ProxySettings::read(config)?;
        }
        Ok(())
    }

    fn serve(&self, address: &Address) {
        let connector = self.connector.as_ref();
        self.served
            .set(connector.and_then(|connector| connector.shape(address)));
    }

    /// Makes the remote of a clone, whose address the user's settings may change.
    pub(crate) fn create<'repo>(
        &self,
        repo: &'repo git2::Repository,
        name: &str,
        url: &str,
    ) -> Result<git2::Remote<'repo>, git2::Error> {
        let remote = repo.remote(name, url)?;
        self.set(repo, remote.url()?)?;
        if self.served.get() != self.shape {
            return Err(refused("the settings change how the address is reached"));
        }
        Ok(remote)
    }

    /// Takes the address that libgit2 will contact for `repo`, or refuses it.
    fn set(&self, repo: &git2::Repository, url: &str) -> Result<(), git2::Error> {
        let config = repo.config()?;
        self.redirects.set(redirects(&config)?);
        self.read_proxies(&config)?;
        let address = parse(url, Platform::native());
        self.serve(&address);
        if self.served.get().is_none()
            && !served_by_local_transport(url)
            && let Some(problem) = unserved(&address)
        {
            *self.problem.borrow_mut() = Some(problem.clone());
            return Err(refused(&problem));
        }
        Ok(())
    }
}

cfg_if::cfg_if! {
    if #[cfg(test)] {
        mod tests;
    }
}
