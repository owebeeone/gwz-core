//! Which server a call may sign in to.
//!
//! libgit2 follows a redirect to another host and then does not say reliably
//! where it is. On Unix the credentials callback gets an address put together from
//! decoded parts, so that in `http://github.com/.evil.test/r.git` the host may be
//! all before the last slash. On Windows it gets the address as configured
//! (`transports/winhttp.c`), and an answer given before the redirect goes along on
//! every system. So a call that may sign in follows redirects on its own host
//! only, and one that is led elsewhere is made again and signs in to nobody.

use std::cell::RefCell;
use std::rc::Rc;

use gwz_connect::CallContext;
use gwz_git_url::{Address, Kind, Platform, parse};

use super::go_on;
use crate::git::remote_failure::leads_elsewhere;

/// The server of one libgit2 call.
#[derive(Clone, Default)]
pub(crate) struct Server {
    /// Known before the first request; a clone learns it from the remote it made.
    address: Rc<RefCell<Option<Address>>>,
    /// Why the address may not be used. git2 loses the error of the function that
    /// makes the remote of a clone.
    problem: Rc<RefCell<Option<String>>>,
    /// Whether redirects lead away from that address.
    pub(super) elsewhere: bool,
}

/// Runs `work`, a libgit2 call to `url`, or to the address it sets itself. It must
/// use the [`redirects`](Server::redirects) of the server that it is given.
pub(crate) fn reaching<T>(
    call: &CallContext,
    url: Option<&str>,
    mut work: impl FnMut(&Server) -> Result<T, git2::Error>,
) -> Result<T, git2::Error> {
    let mut server = Server::default();
    if let Some(url) = url {
        server.set(url)?;
    }
    match work(&server) {
        // libgit2 follows only the first request, so nothing has been done yet.
        Err(error) if leads_elsewhere(&error) => {
            go_on(call)?;
            server.elsewhere = true;
            work(&server)
        }
        Err(error) => Err(match server.problem.take() {
            Some(problem) => refused(&problem),
            None => error,
        }),
        result => result,
    }
}

fn refused(problem: &str) -> git2::Error {
    let class = git2::ErrorClass::Net;
    git2::Error::new(git2::ErrorCode::InvalidSpec, class, problem)
}

impl Server {
    pub(crate) fn redirects(&self) -> git2::RemoteRedirect {
        if self.elsewhere {
            git2::RemoteRedirect::Initial
        } else {
            git2::RemoteRedirect::None
        }
    }

    /// Takes the address that libgit2 will contact. One whose host libgit2 and
    /// gwz-git-url could read differently is refused.
    pub(crate) fn set(&self, url: &str) -> Result<(), git2::Error> {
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
