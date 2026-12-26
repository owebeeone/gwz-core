//! Which server a call may sign in to.
//!
//! libgit2 follows a redirect to another host and then does not say reliably
//! where it is. On Unix the credentials callback gets an address put together from
//! decoded parts, so that in `http://github.com/.evil.test/r.git` the host may be
//! all before the last slash. On Windows it gets the address as configured
//! (`transports/winhttp.c`), and an answer given before the redirect goes along on
//! every system. So a call that may sign in follows redirects on its own host
//! only, and one that is led elsewhere is made again and signs in to nobody, with
//! no user name or password in its address either. It is not made where Windows
//! could sign in all the same. A connector follows redirects by itself and signs in
//! only where the address leads, so a call that one carries is made once.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use gwz_connect::{CallContext, Connector, Redirects, Shape};
use gwz_credentials::is_certain;
use gwz_git_url::{Address, Kind, Platform, Problem, parse};

use super::{Git2Backend, go_on};
use crate::git::remote::proxy::ProxySettings;

/// The address in the settings of a remote whose real one no rule of the user's may
/// change: the longest `insteadOf` applies, and only the one made for it names all of this.
const STAND_IN: &str = "gwz:unsigned";

/// The server of one libgit2 call.
#[derive(Clone, Default)]
pub(crate) struct Server {
    /// Known before the first request; a clone learns it from the remote it made.
    address: Rc<RefCell<Option<Address>>>,
    /// Why the address may not be used. git2 loses the error of the function that
    /// makes the remote of a clone.
    problem: Rc<RefCell<Option<String>>>,
    /// Whether the settings allow a redirect to another host.
    may_leave: Rc<Cell<bool>>,
    /// Whether redirects lead away from that address.
    pub(crate) elsewhere: bool,
    connector: Option<Arc<dyn Connector>>,
    /// What the settings say about proxies, for a connector.
    proxies: Rc<RefCell<ProxySettings>>,
    /// How the connector serves the address, and what this call is made for. They
    /// differ for a clone whose address the settings change.
    served: Rc<Cell<Option<Shape>>>,
    shape: Option<Shape>,
}

/// Runs `work`, a libgit2 call to the address `url`: that of a remote in `repo`, or
/// of the clone that `work` makes with [`create`](Server::create). It must use the
/// [`redirects`](Server::redirects) and the [`route`](Server::route) of the server
/// that it is given, and its [`unsigned`](Server::unsigned) remote or address.
pub(crate) fn reaching<T>(
    backend: &Git2Backend,
    call: &CallContext,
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
    // libgit2 follows only the first request, so nothing has been done yet.
    let by_itself = server.route().is_none();
    let led_away = result.as_ref().err().is_some_and(|error| {
        let address = server.address.borrow();
        let host = address.as_ref().and_then(Address::host);
        host.is_some_and(|host| leads_elsewhere(error, host))
    });
    if by_itself && server.may_leave.get() && led_away {
        go_on(call)?;
        server.elsewhere = true;
        result = work(&server);
    }
    result.map_err(|error| match server.problem.take() {
        Some(problem) => refused(&problem),
        None => error,
    })
}

/// As libgit2 reads the setting where it is not told (`remote.c`,
/// `lookup_redirect_config`). A value that it cannot read is a no.
fn may_leave(repo: &git2::Repository) -> Result<bool, git2::Error> {
    match repo.config()?.get_string("http.followRedirects") {
        Ok(value) if value.eq_ignore_ascii_case("initial") => Ok(true),
        Ok(value) => Ok(git2::Config::parse_bool(value).unwrap_or(false)),
        Err(error) if error.code() == git2::ErrorCode::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

/// Whether libgit2 refused to follow a redirect from `host` to another host
/// (`util/net.c:973`). Where it refuses the scheme (`:963`), that stands in place of
/// the host.
fn leads_elsewhere(error: &git2::Error, host: &str) -> bool {
    let refusal = format!("cannot redirect from '{host}' to '");
    error.class() == git2::ErrorClass::Net
        && error.message().to_ascii_lowercase().starts_with(&refusal)
}

/// `url` without its user name and password, if it holds any.
fn without_user(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let (server, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (_, host) = server.rsplit_once('@')?;
    Some(format!("{scheme}://{host}{path}"))
}

/// Whether `host` is an IP number like 010.0.0.1 or 127.1. macOS begins the first one
/// with ten, others with eight.
fn is_odd_number(host: &str) -> bool {
    url::Host::parse(host)
        .is_ok_and(|read| matches!(read, url::Host::Ipv4(_)) && read.to_string() != host)
}

/// The rule by which [`STAND_IN`] stands for `url`.
fn rule(url: &str) -> String {
    format!("url.{url}.insteadOf")
}

fn file_error(error: std::io::Error) -> git2::Error {
    git2::Error::from_str(&format!("cannot change the settings of a remote: {error}"))
}

fn refused(problem: &str) -> git2::Error {
    let class = git2::ErrorClass::Net;
    git2::Error::new(git2::ErrorCode::InvalidSpec, class, problem)
}

impl Server {
    /// The connector that carries this call, and how, unless libgit2 itself does.
    pub(crate) fn route(&self) -> Option<(Arc<dyn Connector>, Shape)> {
        Some((Arc::clone(self.connector.as_ref()?), self.shape?))
    }

    pub(crate) fn proxies(&self) -> ProxySettings {
        self.proxies.borrow().clone()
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

    /// What the settings say about redirects, for a connector.
    pub(crate) fn followed(&self) -> Redirects {
        match self.may_leave.get() {
            true => Redirects::Follow,
            false => Redirects::Refuse,
        }
    }

    pub(crate) fn redirects(&self) -> git2::RemoteRedirect {
        if self.elsewhere {
            git2::RemoteRedirect::Initial
        } else {
            git2::RemoteRedirect::None
        }
    }

    fn refuse(&self, problem: &str) -> git2::Error {
        *self.problem.borrow_mut() = Some(problem.to_owned());
        refused(problem)
    }

    /// `url` without its user name and password, if it has any and the call is led
    /// elsewhere.
    fn bare(&self, url: &str) -> Result<Option<String>, git2::Error> {
        if !self.elsewhere {
            return Ok(None);
        }
        let bare = without_user(url);
        if signs_in_by_itself(bare.as_deref().unwrap_or(url)) {
            return Err(self.refuse(
                "the address leads to another host, where Windows could sign in as you; set the \
                 remote to the new address with `git remote set-url`",
            ));
        }
        Ok(bare)
    }

    /// Gives back `remote` if every call to it contacts `url`.
    fn sure<'repo>(
        &self,
        remote: git2::Remote<'repo>,
        url: &str,
    ) -> Result<git2::Remote<'repo>, git2::Error> {
        if remote.url()? != url || remote.pushurl()?.is_some_and(|push| push != url) {
            return Err(self.refuse(
                "the address leads to another host, and could not be used without its user name \
                 and password; use the address of that host",
            ));
        }
        Ok(remote)
    }

    /// The remote to use for `remote` and its address `url`, if it is another one: a
    /// call that is led elsewhere uses the address without its user name and password.
    /// The settings for that are in the folder. Only `repo` sees them, and what is
    /// written to the settings of `repo` afterwards is lost with the folder.
    pub(crate) fn unsigned<'repo>(
        &self,
        repo: &'repo git2::Repository,
        remote: &git2::Remote<'_>,
        url: &str,
    ) -> Result<Option<(tempfile::TempDir, git2::Remote<'repo>)>, git2::Error> {
        let Some(url) = self.bare(url)? else {
            return Ok(None);
        };
        let folder = tempfile::tempdir().map_err(file_error)?;
        let file = folder.path().join("config");
        let mut settings = git2::Config::open(&file)?;
        settings.set_str(&rule(&url), STAND_IN)?;
        let name = remote.name()?;
        if let Some(name) = name {
            for key in ["url", "pushurl"] {
                settings.set_str(&format!("remote.{name}.{key}"), STAND_IN)?;
            }
        }
        let level = git2::ConfigLevel::App;
        repo.config()?.add_file(&file, level, true)?;
        let unsigned = match name {
            Some(name) => repo.find_remote(name),
            None => repo.remote_anonymous(STAND_IN),
        }?;
        Ok(Some((folder, self.sure(unsigned, &url)?)))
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
        let Some(url) = self.bare(remote.url()?)? else {
            return Ok(remote);
        };
        // Settings of their own, as in `unsigned`, would also take in what the clone writes.
        let file = repo.path().join("config");
        let settings = std::fs::read(&file).map_err(file_error)?;
        repo.config()?.set_str(&rule(&url), STAND_IN)?;
        repo.remote_set_url(name, STAND_IN)?;
        let unsigned = repo.find_remote(name)?;
        std::fs::write(&file, settings).map_err(file_error)?;
        self.sure(unsigned, &url)
    }

    /// Takes the address that libgit2 will contact for `repo`. One whose host
    /// libgit2 and gwz-git-url could read differently is refused.
    pub(crate) fn set(&self, repo: &git2::Repository, url: &str) -> Result<(), git2::Error> {
        self.may_leave.set(may_leave(repo)?);
        self.read_proxies(&repo.config()?)?;
        let address = parse(url, Platform::native());
        let rest = ["http://", "https://"].into_iter().find_map(|scheme| {
            let start = url.get(..scheme.len())?;
            start
                .eq_ignore_ascii_case(scheme)
                .then(|| &url[scheme.len()..])
        });
        if let Some(rest) = rest {
            // libgit2 ends a host only at a slash.
            let server = rest.split('/').next().unwrap_or_default();
            let host = server.rsplit('@').next().unwrap_or_default();
            let odd = host.contains('%') || address.host().is_some_and(is_odd_number);
            match address.kind() {
                Kind::Invalid(problem @ (Problem::BadPort | Problem::ControlCharacter)) => {
                    return Err(self.refuse(&problem.to_string()));
                }
                Kind::Http | Kind::Https
                    if !odd && !server.is_empty() && !server.contains(['?', '#']) => {}
                _ => {
                    return Err(self.refuse(
                        "the host in the address of the remote is missing or can be read in more \
                         than one way, so nothing was sent; write it without %, ?, # or \\, a \
                         number as in 192.0.2.1, and ? and # in a user name or password as %3F \
                         and %23",
                    ));
                }
            }
        }
        self.serve(&address);
        if address.over_ssh() && self.served.get().is_none() {
            return Err(self.refuse(
                "the address needs SSH, and this program has given GWZ no way to reach it; gwz and \
                 gwz-py do so unless your home folder, where known_hosts is looked for, is not \
                 known: then set HOME",
            ));
        }
        *self.address.borrow_mut() = Some(address);
        Ok(())
    }

    /// The address, without a user, to ask a credential helper about. `told` and
    /// `user` are what libgit2 tells the credentials callback. A redirect on the
    /// same host may have changed all but the host, which is therefore looked for
    /// in `told`. `None` if it could stand in more than one place, or be read as
    /// another one.
    pub(crate) fn asking(&self, told: &str, user: Option<&str>) -> Option<String> {
        let address = self.address.borrow();
        let address = address.as_ref()?;
        let name = address.host().filter(|name| is_certain(name))?;
        // Each line that a helper reads is a statement of its own.
        if user.is_some_and(|user| user.contains(char::is_control)) {
            return None;
        }
        let host = match name.contains(':') {
            true => format!("[{name}]"),
            false => name.to_owned(),
        };
        let (scheme, rest) = told.split_once("://")?;
        // The port and the path, if the host stands at `start`.
        let after_host = |start: usize| {
            let text = rest.get(start..)?;
            // libgit2 leaves out the brackets.
            let after = [&host, name].into_iter().find_map(|host| {
                let (start, after) = text.split_at_checked(host.len())?;
                start.eq_ignore_ascii_case(host).then_some(after)
            })?;
            let port = after.split('/').next()?;
            let is_port = |digits: &str| digits.bytes().all(|byte| byte.is_ascii_digit());
            (port.is_empty() || port.strip_prefix(':').is_some_and(is_port)).then_some(after)
        };
        // The user is as decoded as the text on Unix, whatever it holds.
        let start = match user {
            Some(user) => rest
                .strip_prefix(user)
                .and_then(|rest| rest.starts_with('@').then_some(user.len() + 1)),
            None => Some(0),
        };
        let after = start.and_then(after_host).or_else(|| {
            let places = rest.match_indices('@');
            let mut found = places.filter_map(|(at, _)| after_host(at + 1));
            let only = found.next()?;
            found.next().is_none().then_some(only)
        })?;
        Some(format!("{scheme}://{host}{after}"))
    }
}

cfg_if::cfg_if! {
    if #[cfg(windows)] {
        mod zone;
        use zone::signs_in_by_itself;
    } else {
        /// Only on Windows libgit2 signs in without being told to.
        fn signs_in_by_itself(_url: &str) -> bool {
            false
        }
    }
}

cfg_if::cfg_if! {
    if #[cfg(test)] {
        mod tests;
    }
}
