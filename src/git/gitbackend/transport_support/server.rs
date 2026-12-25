//! Which server a call to an HTTP address may sign in to, and what a credential
//! helper is asked about.
//!
//! libgit2 follows a redirect to another host and then does not say reliably where
//! it is. On Unix the credentials callback gets an address put together from
//! decoded parts, so what stands before the first slash need not be the host. On
//! Windows it gets the address as configured (`transports/winhttp.c`). On both, an
//! answer given before a redirect can go along (`server.cred`). So a call that may
//! sign in follows redirects on its own host only; one that is led elsewhere is made
//! again, signs in to nobody, and has no user name or password in its address either.
//! It is not made where Windows could sign in all the same.

use std::cell::RefCell;
use std::io::Write;
use std::process::{Command, Stdio};
use std::rc::Rc;

use crate::model::{ErrorCode, ModelError, ModelResult};

/// The address in the settings of a remote whose real one no rule of the user's may
/// change: the longest `insteadOf` applies, and only the one made for it names all of this.
const STAND_IN: &str = "gwz:unsigned";

/// The server of one libgit2 call.
#[derive(Clone, Default)]
pub(crate) struct Server {
    /// The host of an HTTP address, as written. No other transport is redirected.
    host: Rc<RefCell<Option<String>>>,
    /// Why the address may not be used. git2 loses the error of the function that
    /// makes the remote of a clone.
    problem: Rc<RefCell<Option<String>>>,
    /// Whether redirects lead away from that host.
    pub(crate) elsewhere: bool,
}

/// Runs `work`, one libgit2 call to a remote. It must use the server's
/// [`redirects`](Server::redirects), and the remote from [`visit`](Server::visit)
/// or [`create`](Server::create).
pub(crate) fn reaching<T>(
    failure: impl FnOnce(git2::Error) -> ModelError,
    mut work: impl FnMut(&Server) -> Result<T, git2::Error>,
) -> ModelResult<T> {
    let mut server = Server::default();
    let mut result = work(&server);
    // The refusal of `util/net.c`, `git_net_url_apply_redirect`. It ends the exchange
    // before any object or ref has moved. With a scheme in place of the host it stands.
    let own = server.host.borrow().as_deref().map(|host| {
        let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
        format!("cannot redirect from '{host}' to '")
    });
    if result.as_ref().err().is_some_and(|error| {
        let refusal = error.message().to_ascii_lowercase();
        error.class() == git2::ErrorClass::Net && own.is_some_and(|own| refusal.starts_with(&own))
    }) {
        server.elsewhere = true;
        result = work(&server);
    }
    result.map_err(|error| match server.problem.take() {
        Some(problem) => ModelError::new(ErrorCode::InvalidRequest, problem),
        None => failure(error),
    })
}

/// Splits an address into its scheme, all before the host, the host (an IPv6 one in
/// brackets) and the rest, where libgit2 does.
fn split(url: &str) -> Option<(&str, &str, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let server = &rest[..rest.find('/').unwrap_or(rest.len())];
    let start = server.rfind('@').map_or(0, |at| at + 1);
    let length = match server[start..].find(']') {
        Some(end) => end + 1,
        None => server[start..].find(':').unwrap_or(server.len() - start),
    };
    let (user, host) = rest.split_at(start);
    let (host, after) = host.split_at(length);
    Some((scheme, user, host, after))
}

/// Whether every program reads `text` as part of what stands before the path.
fn is_plain(text: &str) -> bool {
    !text.contains(|c: char| matches!(c, '/' | '?' | '#' | '\\') || c.is_control())
}

/// Whether every program reads `host` as a host, and as this one.
fn is_host(host: &str) -> bool {
    !host.is_empty() && is_plain(host) && !host.contains(['%', '@', ' '])
}

/// Whether `host` is an IP number like 010.0.0.1 or 127.1. macOS begins the first one
/// with ten, others with eight. An SSH address may have one: a helper is asked about it
/// as it is written.
fn is_odd_number(host: &str) -> bool {
    url::Host::parse(host)
        .is_ok_and(|read| matches!(read, url::Host::Ipv4(_)) && read.to_string() != host)
}

/// The rule by which [`STAND_IN`] stands for `url`.
fn rule(url: &str) -> String {
    format!("url.{url}.insteadOf")
}

/// The address that a call to `remote` contacts.
fn contacted<'remote>(
    remote: &'remote git2::Remote<'_>,
    direction: git2::Direction,
) -> Result<&'remote str, git2::Error> {
    match remote.pushurl()? {
        Some(url) if direction == git2::Direction::Push => Ok(url),
        _ => remote.url(),
    }
}

fn file_error(error: std::io::Error) -> git2::Error {
    git2::Error::from_str(&format!("cannot change the settings of a remote: {error}"))
}

impl Server {
    /// Whether this call must not follow a redirect to another host.
    pub(crate) fn stays(&self) -> bool {
        self.host.borrow().is_some() && !self.elsewhere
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
        git2::Error::from_str(problem)
    }

    /// Takes the address that libgit2 will contact. Gives it back without its user
    /// name and password, if it has any and the call is led elsewhere.
    fn take(&self, url: &str) -> Result<Option<String>, git2::Error> {
        let http = |scheme: &str| ["http", "https"].contains(&&*scheme.to_ascii_lowercase());
        let Some((scheme, user, host, after)) = split(url).filter(|parts| http(parts.0)) else {
            return Ok(None);
        };
        if !is_host(host) || is_odd_number(host) || user.contains(['?', '#']) {
            return Err(self.refuse(
                "the host in the address of the remote is missing or can be read in more than one \
                 way, so nothing was sent; write it without %, ?, # or \\, a number as in \
                 192.0.2.1, and ? and # in a user name or password as %3F and %23",
            ));
        }
        *self.host.borrow_mut() = Some(host.to_owned());
        let unsigned = format!("{scheme}://{host}{after}");
        if self.elsewhere && signs_in_by_itself(&unsigned) {
            return Err(self.refuse(
                "the address leads to another host, where Windows could sign in as you; set the \
                 remote to the new address with `git remote set-url`",
            ));
        }
        Ok((self.elsewhere && !user.is_empty()).then_some(unsigned))
    }

    /// Gives back `remote` if a call to it contacts `url`.
    fn sure<'repo>(
        &self,
        remote: git2::Remote<'repo>,
        direction: git2::Direction,
        url: &str,
    ) -> Result<git2::Remote<'repo>, git2::Error> {
        if contacted(&remote, direction)? != url {
            return Err(self.refuse(
                "the address leads to another host, and could not be used without its user name \
                 and password; use the address of that host",
            ));
        }
        Ok(remote)
    }

    /// The remote to use in place of `remote`, if any: a call that is led elsewhere
    /// uses the address without its user name and password. The settings for that are
    /// in the folder, and only this `repo` sees them.
    pub(crate) fn visit<'repo>(
        &self,
        repo: &'repo git2::Repository,
        remote: &git2::Remote<'_>,
        direction: git2::Direction,
    ) -> Result<Option<(tempfile::TempDir, git2::Remote<'repo>)>, git2::Error> {
        let Some(url) = self.take(contacted(remote, direction)?)? else {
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
        repo.config()?
            .add_file(&file, git2::ConfigLevel::App, true)?;
        let unsigned = match name {
            Some(name) => repo.find_remote(name),
            None => repo.remote_anonymous(STAND_IN),
        }?;
        Ok(Some((folder, self.sure(unsigned, direction, &url)?)))
    }

    /// Makes the remote of a clone, whose address the user's settings may change.
    pub(crate) fn create<'repo>(
        &self,
        repo: &'repo git2::Repository,
        name: &str,
        url: &str,
    ) -> Result<git2::Remote<'repo>, git2::Error> {
        let remote = repo.remote(name, url)?;
        let Some(url) = self.take(remote.url()?)? else {
            return Ok(remote);
        };
        // Settings of their own, as in `visit`, would also take in what the clone writes.
        let file = repo.path().join("config");
        let settings = std::fs::read(&file).map_err(file_error)?;
        repo.config()?.set_str(&rule(&url), STAND_IN)?;
        repo.remote_set_url(name, STAND_IN)?;
        let unsigned = repo.find_remote(name)?;
        std::fs::write(&file, settings).map_err(file_error)?;
        self.sure(unsigned, git2::Direction::Fetch, &url)
    }

    /// The address to ask a credential helper about, and its parts. `told` and `user`
    /// are what libgit2 tells the credentials callback. A redirect on the same host may
    /// have changed all but the host, which is therefore looked for in `told`. `None`
    /// if it could stand in more than one place, or be read as another one.
    fn question(&self, told: &str, user: Option<&str>) -> Option<(String, url::Url)> {
        // Each line that a helper reads is a statement of its own.
        if user.is_some_and(|user| user.contains(char::is_control)) {
            return None;
        }
        let own = self.host.borrow();
        let (host, address) = if let Some((scheme, rest)) = told.split_once("://") {
            // An SSH address is told as it is written.
            let host = own.as_deref().or_else(|| Some(split(told)?.2))?;
            let (start, after) = find(host, rest, user)?;
            // libgit2 leaves out the brackets of an IPv6 host.
            let as_told = is_plain(&rest[..start]) && !host.starts_with('[');
            let address = match as_told {
                true => told.to_owned(),
                false => format!("{scheme}://{host}{after}"),
            };
            (host, address)
        } else {
            // SSH, `[user@]host:path`.
            let (place, path) = told.split_once(':')?;
            let host = place.split_once('@').map_or(place, |(_, host)| host);
            (host, format!("ssh://{host}/{path}"))
        };
        let read = url::Url::parse(&address).ok()?;
        // Of a name in other letters only the coded form is sure to be this one.
        let sure = is_host(host) && (host.is_ascii() || read.host_str()?.contains("xn--"));
        sure.then_some((address, read))
    }

    /// The answer of the configured credential helpers, if there is one.
    pub(super) fn ask_helper(
        &self,
        told: &str,
        user: Option<&str>,
    ) -> Result<Option<git2::Cred>, &'static str> {
        let (address, url) = self.question(told, user).ok_or(
            "the host cannot be told for certain from the address, so no Git credential helper \
             was asked; use an address without special characters in or before the host",
        )?;
        let Ok(config) = git2::Config::open_default() else {
            return Ok(None);
        };
        Ok(match url.host() {
            Some(url::Host::Domain(_)) => {
                git2::Cred::credential_helper(&config, &address, user).ok()
            }
            _ => ask_about_number(&config, &url, &address, user),
        })
    }
}

/// Where `host` starts in `rest`, an address after its scheme as libgit2 tells it, and
/// the port and path after it. `None` if that could be more than one place.
fn find<'told>(host: &str, rest: &'told str, user: Option<&str>) -> Option<(usize, &'told str)> {
    let at = |start: usize| {
        let text = &rest[start..];
        let bare = host.trim_matches(['[', ']']);
        let after = [host, bare].into_iter().find_map(|host| {
            let (start, after) = text.split_at_checked(host.len())?;
            start.eq_ignore_ascii_case(host).then_some(after)
        })?;
        let port = after.split('/').next()?;
        let is_port = |digits: &str| digits.bytes().all(|byte| byte.is_ascii_digit());
        let fits = port.is_empty() || port.strip_prefix(':').is_some_and(is_port);
        fits.then_some((start, after))
    };
    // Without a password the user stands there just as libgit2 tells it.
    let start = user.map_or(Some(0), |user| {
        let after = rest.strip_prefix(user)?;
        after.starts_with('@').then_some(user.len() + 1)
    });
    start.and_then(at).or_else(|| {
        let mut found = rest.match_indices('@').filter_map(|(sign, _)| at(sign + 1));
        let only = found.next()?;
        found.next().is_none().then_some(only)
    })
}

/// Asks through Git, about a host that is an IP address: git2 0.21 leaves such a host
/// out of the question, and a helper may then answer with the password of any host.
/// The helpers are those that git2 asks.
fn ask_about_number(
    config: &git2::Config,
    url: &url::Url,
    address: &str,
    user: Option<&str>,
) -> Option<git2::Cred> {
    let mut git = Command::new("git");
    git.args(["-c", "credential.helper="]);
    let keys = [&format!("credential.{address}.helper"), "credential.helper"];
    let helpers = keys.map(|key| config.get_string(key).unwrap_or_default());
    for helper in helpers.iter().filter(|helper| !helper.is_empty()) {
        git.arg("-c").arg(format!("credential.helper={helper}"));
    }
    if helpers.concat().is_empty() {
        return None;
    }
    let mut child = git
        .args(["credential", "fill"])
        // Git itself must not ask the user.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let host = &url[url::Position::BeforeHost..url::Position::AfterPort];
    let path = url.path().trim_start_matches('/');
    let mut question = format!("protocol={}\nhost={host}\npath={path}\n", url.scheme());
    if let Some(user) = user {
        question += &format!("username={user}\n");
    }
    // Dropping the pipe ends the question. A helper need not read it.
    let _ = child.stdin.take()?.write_all(question.as_bytes());
    let output = child.wait_with_output().ok()?;
    let answer = String::from_utf8(output.stdout).ok()?;
    let value = |key: &str| answer.lines().find_map(|line| line.strip_prefix(key));
    let user = user.or_else(|| value("username="))?;
    git2::Cred::userpass_plaintext(user, value("password=")?).ok()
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
