//! Which server a call may sign in to.
//!
//! libgit2 follows a redirect to another host and then does not say reliably
//! where it is. On Unix the credentials callback gets an address put together from
//! decoded parts, so that in `http://github.com/.evil.test/r.git` the host may be
//! all before the last slash. On Windows it gets the address as configured
//! (`transports/winhttp.c`), and an answer given before the redirect goes along on
//! every system. So a call that may sign in follows redirects on its own host
//! only, and one that is led elsewhere is made again and signs in to nobody, with
//! no user name or password in its address either.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use gwz_connect::{CallContext, Connector, Shape};
use gwz_git_url::{Address, Kind, Platform, parse};

use super::{Git2Backend, go_on};
use crate::git::remote_failure::leads_elsewhere;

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
        None => server.serve(&parse(url, Platform::native())),
    }
    server.shape = server.served.get();
    let mut result = work(&server);
    // `create` has refused, before anything was contacted.
    if server.shape != server.served.get() {
        server.shape = server.served.get();
        result = work(&server);
    }
    // libgit2 follows only the first request, so nothing has been done yet.
    if server.may_leave.get() && result.as_ref().err().is_some_and(leads_elsewhere) {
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

/// `url` without its user name and password, if it holds any.
fn without_user(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let (server, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (_, host) = server.rsplit_once('@')?;
    Some(format!("{scheme}://{host}{path}"))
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

    fn serve(&self, address: &Address) {
        let connector = self.connector.as_ref();
        self.served
            .set(connector.and_then(|connector| connector.shape(address)));
    }

    pub(crate) fn redirects(&self) -> git2::RemoteRedirect {
        if self.elsewhere {
            git2::RemoteRedirect::Initial
        } else {
            git2::RemoteRedirect::None
        }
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
        let Some(url) = without_user(url).filter(|_| self.elsewhere) else {
            return Ok(None);
        };
        let folder = tempfile::tempdir().map_err(|error| {
            let text = format!("cannot make a temporary folder: {error}");
            git2::Error::from_str(&text)
        })?;
        let file = folder.path().join("config");
        let mut settings = git2::Config::open(&file)?;
        // The user's own rules must not put them back: the longest one applies.
        for rule in ["insteadOf", "pushInsteadOf"] {
            settings.set_str(&format!("url.{url}.{rule}"), &url)?;
        }
        let name = remote.name()?;
        if let Some(name) = name {
            for key in ["url", "pushurl"] {
                settings.set_str(&format!("remote.{name}.{key}"), &url)?;
            }
        }
        let level = git2::ConfigLevel::App;
        repo.config()?.add_file(&file, level, true)?;
        let unsigned = match name {
            Some(name) => repo.find_remote(name),
            None => repo.remote_anonymous(&url),
        }?;
        Ok(Some((folder, unsigned)))
    }

    /// Makes the remote of a clone, whose address the user's settings may change.
    /// After a call that is led elsewhere, its address must be set once more.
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
        let Some(url) = without_user(remote.url()?).filter(|_| self.elsewhere) else {
            return Ok(remote);
        };
        repo.remote_set_url(name, &url)?;
        let remote = repo.find_remote(name)?;
        if remote.url()? != url {
            let problem = "the address leads to another host, and the settings add a user \
                           name to it; use the address of that host";
            *self.problem.borrow_mut() = Some(problem.to_owned());
            return Err(refused(problem));
        }
        Ok(remote)
    }

    /// Takes the address that libgit2 will contact for `repo`. One whose host
    /// libgit2 and gwz-git-url could read differently is refused.
    pub(crate) fn set(&self, repo: &git2::Repository, url: &str) -> Result<(), git2::Error> {
        self.may_leave.set(may_leave(repo)?);
        let address = parse(url, Platform::native());
        let rest = ["http://", "https://"].into_iter().find_map(|scheme| {
            let start = url.get(..scheme.len())?;
            start
                .eq_ignore_ascii_case(scheme)
                .then(|| &url[scheme.len()..])
        });
        // libgit2 ends a host only at a slash.
        let ends_at_slash = matches!(address.written_path().chars().next(), None | Some('/'));
        let problem = match address.kind() {
            _ if rest.is_none() => None,
            Kind::Invalid(problem) => Some(problem.to_string()),
            _ if !ends_at_slash || rest.is_some_and(|rest| rest.starts_with('/')) => {
                Some("the address has an unusable host".to_owned())
            }
            _ => None,
        };
        if let Some(problem) = problem {
            let error = refused(&problem);
            *self.problem.borrow_mut() = Some(problem);
            return Err(error);
        }
        self.serve(&address);
        *self.address.borrow_mut() = Some(address);
        Ok(())
    }

    /// The address, without a user, to ask a credential helper about. `told` and
    /// `user` are what libgit2 tells the credentials callback. A redirect on the
    /// same host may have changed all but the host, which is therefore looked for
    /// in `told`. `None` if it could stand in more than one place.
    pub(crate) fn asking(&self, told: &str, user: Option<&str>) -> Option<String> {
        let address = self.address.borrow();
        let address = address.as_ref()?;
        let name = address.host()?;
        // Of an SSH address libgit2 decodes the host after it has found it.
        if address.kind() == &Kind::Ssh && told.contains('%') {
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
    if #[cfg(test)] {
        mod tests;
    }
}
