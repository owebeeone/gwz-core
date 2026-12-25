use super::transport_observations::TransportAttempt;
use super::*;
use crate::git::remote::subtransport::Subtransport;
use crate::git::remote_failure::unanswered_sign_in;
use gwz_connect::{CallContext, Choice, Shape};
use gwz_credentials::HelperError;
use gwz_process::Program;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) mod identity;
mod server;

pub(crate) use server::{Server, reaching};

cfg_if::cfg_if! {
    if #[cfg(any(windows, test))] {
        mod agent_sock;
    }
}

/// The SSH and network stall limit when the caller configures none. A sign-in
/// at a large host can take several seconds.
pub const DEFAULT_SERVER_TIMEOUT_MS: i32 = 9000;

/// How long Git's credential helpers may take for one answer: enough to sign in
/// in a window they open. A helper that hangs must not hold a script for ever.
const HELPER_LIMIT: Duration = Duration::from_secs(300);

#[derive(Default)]
struct TimeoutState {
    milliseconds: Option<i32>,
    frozen: bool,
}
static TIMEOUT_STATE: std::sync::Mutex<TimeoutState> = std::sync::Mutex::new(TimeoutState {
    milliseconds: None,
    frozen: false,
});

pub(super) fn ensure_server_timeout() {
    let mut state = TIMEOUT_STATE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if state.milliseconds.is_none() {
        apply_server_timeout(DEFAULT_SERVER_TIMEOUT_MS)
            .expect("native transport timeout initialization failed");
        state.milliseconds = Some(DEFAULT_SERVER_TIMEOUT_MS);
    }
    state.frozen = true;
}

/// Legacy startup entrypoint. Must be called before constructing a backend.
/// Use `configure_server_timeout_ms` to handle an invalid or late change.
pub fn set_server_timeout_ms(ms: i32) {
    configure_server_timeout_ms(ms).expect("transport timeout must be configured at startup");
}

pub fn configure_server_timeout_ms(ms: i32) -> ModelResult<()> {
    if ms < 0 {
        return Err(ModelError::new(
            ErrorCode::InvalidRequest,
            "transport timeout cannot be negative",
        ));
    }
    let mut state = TIMEOUT_STATE.lock().map_err(|_| {
        ModelError::new(ErrorCode::InternalError, "transport runtime lock poisoned")
    })?;
    if state.frozen && state.milliseconds != Some(ms) {
        return Err(ModelError::new(
            ErrorCode::UnsupportedOperation,
            "transport timeout is process-wide and already in use; choose it before creating a backend",
        ));
    }
    if state.milliseconds != Some(ms) {
        apply_server_timeout(ms)?;
        state.milliseconds = Some(ms);
    }
    Ok(())
}

fn apply_server_timeout(ms: i32) -> ModelResult<()> {
    // SAFETY: the runtime lock serializes initialization; a different value is
    // refused once any backend exists, before native workers can observe it.
    unsafe {
        git2::opts::set_server_connect_timeout_in_milliseconds(ms).map_err(git_error)?;
        git2::opts::set_server_timeout_in_milliseconds(ms).map_err(git_error)?;
    }
    Ok(())
}

pub(crate) fn remote_fetch_options(
    call: &CallContext,
    backend: &Git2Backend,
    identity: Option<identity::SelectedIdentity>,
    attempt: &TransportAttempt,
    server: &Server,
) -> git2::FetchOptions<'static> {
    fetch_options_with_progress(call, backend, identity, attempt, server, None)
}

pub(crate) fn fetch_options_with_progress<'a>(
    call: &CallContext,
    backend: &Git2Backend,
    identity: Option<identity::SelectedIdentity>,
    attempt: &TransportAttempt,
    server: &Server,
    progress: Option<&'a dyn Fn(crate::GitTransferProgress)>,
) -> git2::FetchOptions<'a> {
    let mut callbacks = remote_callbacks(call, backend, identity, attempt, server);
    if let Some(progress) = progress {
        let call = call.clone();
        callbacks.transfer_progress(move |stats| {
            progress(git_transfer_progress(&stats));
            call.check().is_ok()
        });
    }
    let mut options = git2::FetchOptions::new();
    options.remote_callbacks(callbacks);
    options.follow_redirects(server.redirects());
    options
}

/// What libgit2 reported through its callbacks for one push.
#[derive(Default)]
pub(crate) struct PushReport {
    /// Each destination ref the remote refused, with its message.
    pub(crate) rejected: std::cell::RefCell<Vec<(String, String)>>,
    /// Each destination ref the remote accepted, in report order.
    pub(crate) accepted: std::cell::RefCell<Vec<String>>,
    /// Each negotiated update: its destination ref and the object the push
    /// sets it to, zero for a deletion.
    pub(crate) updates: std::cell::RefCell<Vec<(String, git2::Oid)>>,
}

pub(crate) fn remote_push_options<'a>(
    call: &CallContext,
    backend: &Git2Backend,
    identity: Option<identity::SelectedIdentity>,
    attempt: &TransportAttempt,
    server: &Server,
    report: &'a PushReport,
) -> git2::PushOptions<'a> {
    let mut callbacks = remote_callbacks(call, backend, identity, attempt, server);
    let call = call.clone();
    // Between the server's list of refs and the transfer.
    callbacks.push_negotiation(move |updates| {
        go_on(&call)?;
        report
            .updates
            .borrow_mut()
            .extend(updates.iter().map(|update| {
                let destination = String::from_utf8_lossy(update.dst_refname_bytes()).into_owned();
                (destination, update.dst())
            }));
        Ok(())
    });
    callbacks.push_update_reference(|refname, status| {
        match status {
            Some(message) => {
                report
                    .rejected
                    .borrow_mut()
                    .push((refname.to_owned(), message.to_owned()));
            }
            None => {
                report.accepted.borrow_mut().push(refname.to_owned());
            }
        }
        Ok(())
    });
    let mut options = git2::PushOptions::new();
    options.remote_callbacks(callbacks);
    options.follow_redirects(server.redirects());
    options
}

/// The kind of a credential. libgit2's C enum is signed on Windows and unsigned
/// on Unix.
#[allow(clippy::unnecessary_cast)]
fn credential_kind(credential: &git2::Cred) -> git2::CredentialType {
    git2::CredentialType::from_bits_truncate(credential.credtype() as u32)
}

/// The error that makes libgit2 give up a call whose operation was cancelled.
fn go_on(call: &CallContext) -> Result<(), git2::Error> {
    call.check().map_err(|failure| {
        git2::Error::new(
            git2::ErrorCode::User,
            git2::ErrorClass::Callback,
            failure.to_string(),
        )
    })
}

/// The callbacks of a call to a remote. All of them end it once `call` is
/// cancelled. A caller that sets another `transfer_progress` keeps to that.
///
/// While they live, libgit2 is taken to be at work with the remote; see
/// [`Git2Backend::ending_process_with`]. Not if a connector carries the call,
/// since that returns when it is cancelled.
pub(crate) fn remote_callbacks<'a>(
    call: &CallContext,
    backend: &Git2Backend,
    identity: Option<identity::SelectedIdentity>,
    attempt: &TransportAttempt,
    server: &Server,
) -> git2::RemoteCallbacks<'a> {
    let mut callbacks = git2::RemoteCallbacks::new();
    let watched = call.clone();
    callbacks.transfer_progress(move |_| watched.check().is_ok());
    let watched = call.clone();
    callbacks.sideband_progress(move |_| watched.check().is_ok());
    let watched = call.clone();
    // libgit2 re-invokes this after each auth rejection; track SSH attempts so we offer
    // the agent once and then fail, instead of re-offering a dead credential forever.
    let mut ssh_attempts = 0u32;
    // A helper is asked once per attempt: libgit2 calls again when the server
    // refuses the answer, and the same helper would only give it again.
    let mut helpers = backend.credential_helpers;
    let mut helper_answered = false;
    // Why no helper answered, once the sign-in of the Windows session was offered.
    let mut session_offered = None;
    let route = server.route();
    let process = backend.process.clone().filter(|_| route.is_none());
    if let Some((connector, shape)) = route {
        let carrier = Subtransport {
            connector,
            shape,
            call: call.clone(),
            choice: Choice {
                identity: identity.as_ref().map(|identity| identity.path.clone()),
                // The operation itself makes no more calls to a host at a time.
                per_host: None,
            },
            attempt: attempt.clone(),
            line: Default::default(),
        };
        callbacks.smart_transport(shape == Shape::Requests, move |_| Ok(carrier.clone()));
    }
    let server = server.clone();
    let attempt = attempt.clone();
    let at_work = move |call: &CallContext| {
        let end = Arc::clone(&process.as_ref()?.end);
        Some(call.cancel().on_cancel(move || end()))
    };
    let mut working = at_work(call);
    callbacks.credentials(move |url, username_from_url, allowed_types| {
        go_on(&watched)?;
        if server.elsewhere {
            return Err(git2::Error::new(
                git2::ErrorCode::Auth,
                git2::ErrorClass::Callback,
                "the address leads to another host, and GWZ signs in only to the host that the \
                 address names; set the remote to the new address with `git remote set-url`",
            ));
        }
        if ssh_attempts != 0 && allowed_types.is_ssh_key() {
            if let Some(unanswered) = unanswered_sign_in() {
                return Err(unanswered);
            }
            attempt.rejected();
        }
        if helper_answered && allowed_types.is_user_pass_plaintext() {
            attempt.rejected();
            return Err(git2::Error::new(
                git2::ErrorCode::Auth,
                git2::ErrorClass::Callback,
                "the server refused the credential from the Git credential helper; check the \
                 stored credential and the account's access",
            ));
        }
        if let Some(unanswered) = session_offered.take() {
            attempt.rejected();
            return Err(unanswered);
        }
        let credential = if let Some(identity) = &identity {
            explicit_credential(
                identity,
                username_from_url,
                allowed_types,
                &mut ssh_attempts,
            )
        } else {
            // A cancel ends a helper, and so this call too.
            drop(working.take());
            let address = server.asking(url, username_from_url);
            let credential = remote_credential(
                &watched,
                address.as_deref(),
                username_from_url,
                allowed_types,
                helpers,
                &mut ssh_attempts,
            );
            go_on(&watched)?;
            working = at_work(&watched);
            if allowed_types.is_user_pass_plaintext() {
                helpers = CredentialHelperPolicy::Disabled;
                helper_answered = credential
                    .as_ref()
                    .is_ok_and(|value| credential_kind(value).is_user_pass_plaintext());
            }
            match credential {
                // Only on Windows does libgit2 know how to use it.
                Err(unanswered) if cfg!(windows) && allowed_types.is_default() => {
                    session_offered = Some(unanswered);
                    git2::Cred::default()
                }
                credential => credential,
            }
        };
        if let Ok(credential) = &credential {
            let kind = credential_kind(credential);
            if !kind.is_username() {
                let method = if identity.is_some() {
                    crate::TransportCredentialMethod::File
                } else if kind.is_ssh_key() {
                    crate::TransportCredentialMethod::Agent
                } else if kind.is_user_pass_plaintext() {
                    crate::TransportCredentialMethod::Helper
                } else {
                    crate::TransportCredentialMethod::Unknown
                };
                attempt.offered(method);
            }
        }
        credential
    });
    callbacks
}

/// Explicit authority never enters the ambient agent/helper credential path.
pub(crate) fn explicit_credential(
    identity: &identity::SelectedIdentity,
    username_from_url: Option<&str>,
    allowed_types: git2::CredentialType,
    ssh_attempts: &mut u32,
) -> Result<git2::Cred, git2::Error> {
    let username = username_from_url.unwrap_or("git");
    if allowed_types.is_ssh_key() {
        if *ssh_attempts != 0 {
            return Err(git2::Error::new(
                git2::ErrorCode::Auth,
                git2::ErrorClass::Callback,
                "selected SSH identity was rejected or unavailable (encrypted file keys require exact-agent support, which is unavailable); no agent fallback was attempted",
            ));
        }
        *ssh_attempts = 1;
        return git2::Cred::ssh_key(username, None, &identity.path, None);
    }
    if allowed_types.is_username() {
        return git2::Cred::username(username);
    }
    Err(git2::Error::new(
        git2::ErrorCode::Auth,
        git2::ErrorClass::Callback,
        "remote did not accept selected SSH authentication; no credential fallback was attempted",
    ))
}

/// `url` is what a credential helper is asked about; see [`Server::asking`].
pub(crate) fn remote_credential(
    call: &CallContext,
    url: Option<&str>,
    username_from_url: Option<&str>,
    allowed_types: git2::CredentialType,
    credential_helpers: CredentialHelperPolicy,
    ssh_attempts: &mut u32,
) -> Result<git2::Cred, git2::Error> {
    let username = username_from_url.unwrap_or("git");
    if allowed_types.is_ssh_key() {
        // Offer the ssh-agent once. If libgit2 asks again, that attempt was rejected and
        // we have nothing else — return an error so it stops rather than looping forever.
        *ssh_attempts += 1;
        if *ssh_attempts > 1 {
            return Err(git2::Error::new(
                git2::ErrorCode::Auth,
                git2::ErrorClass::Callback,
                "SSH key authentication failed (no usable identity in the ssh-agent); \
                 run `ssh-add` or check your SSH setup",
            ));
        }
        cfg_if::cfg_if! {
            if #[cfg(windows)] {
                if let Some(refusal) = agent_sock::current_refusal() {
                    return Err(git2::Error::new(
                        git2::ErrorCode::Auth,
                        git2::ErrorClass::Callback,
                        refusal,
                    ));
                }
            }
        }
        return git2::Cred::ssh_key_from_agent(username);
    }
    if allowed_types.is_username() {
        return git2::Cred::username(username);
    }
    let mut unanswered = git2::Error::new(
        git2::ErrorCode::Auth,
        git2::ErrorClass::Callback,
        if allowed_types.is_user_pass_plaintext() {
            "GWZ could not acquire credentials for the requested remote"
        } else {
            "the server offers no way to sign in that GWZ could use"
        },
    );
    if allowed_types.is_user_pass_plaintext()
        && credential_helpers == CredentialHelperPolicy::AllowConfigured
    {
        let Some(url) = url else {
            return Err(git2::Error::new(
                git2::ErrorCode::Auth,
                git2::ErrorClass::Callback,
                "the host cannot be told for certain from the address, so no Git credential \
                 helper was asked; use an address without special characters in or before the \
                 host",
            ));
        };
        match helper_credential(call, url, username_from_url, HELPER_LIMIT) {
            Ok(credential) => return Ok(credential),
            Err(error) => unanswered = error,
        }
    }
    Err(unanswered)
}

/// Asks Git's credential helpers, for `limit` at most. The error says why there
/// is no answer, and nothing of what a helper wrote.
pub(crate) fn helper_credential(
    call: &CallContext,
    url: &str,
    username: Option<&str>,
    limit: Duration,
) -> Result<git2::Cred, git2::Error> {
    let call = call.with_deadline(Instant::now() + limit);
    match gwz_credentials::fill(&call, Program::new("git"), url, username) {
        Ok(answer) => {
            // The name in the address goes first, and libgit2 takes no other over SSH.
            let username = username.unwrap_or(answer.username.expose());
            git2::Cred::userpass_plaintext(username, answer.password.expose())
        }
        Err(error) => Err(git2::Error::new(
            match error {
                HelperError::TimedOut => git2::ErrorCode::Timeout,
                _ => git2::ErrorCode::Auth,
            },
            git2::ErrorClass::Callback,
            format!("the server asks for a user name and password, but {error}"),
        )),
    }
}
