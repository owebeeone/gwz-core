use super::transport_observations::TransportAttempt;
use super::*;

pub(crate) mod identity;
pub(crate) mod server;

cfg_if::cfg_if! {
    if #[cfg(any(windows, test))] {
        mod agent_sock;
    }
}

/// The SSH and network stall limit when the caller configures none. A sign-in
/// at a large host can take several seconds.
pub const DEFAULT_SERVER_TIMEOUT_MS: i32 = 9000;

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
    credential_helpers: CredentialHelperPolicy,
    identity: Option<identity::SelectedIdentity>,
    attempt: Option<TransportAttempt>,
    server: &server::Server,
) -> git2::FetchOptions<'static> {
    fetch_options_with_progress(credential_helpers, identity, attempt, server, None)
}

pub(crate) fn fetch_options_with_progress<'a>(
    credential_helpers: CredentialHelperPolicy,
    identity: Option<identity::SelectedIdentity>,
    attempt: Option<TransportAttempt>,
    server: &server::Server,
    progress: Option<&'a dyn Fn(crate::GitTransferProgress)>,
) -> git2::FetchOptions<'a> {
    let mut callbacks = remote_callbacks(credential_helpers, identity, attempt, server);
    if let Some(progress) = progress {
        callbacks.transfer_progress(move |stats| {
            progress(git_transfer_progress(&stats));
            true
        });
    }
    let mut options = git2::FetchOptions::new();
    options.follow_redirects(server.redirects());
    options.remote_callbacks(callbacks);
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
    credential_helpers: CredentialHelperPolicy,
    identity: Option<identity::SelectedIdentity>,
    attempt: Option<TransportAttempt>,
    server: &server::Server,
    report: &'a PushReport,
) -> git2::PushOptions<'a> {
    let mut callbacks = remote_callbacks(credential_helpers, identity, attempt, server);
    callbacks.push_negotiation(|updates| {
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
    options.follow_redirects(server.redirects());
    options.remote_callbacks(callbacks);
    options
}

/// The kind of a credential. libgit2's C enum is signed on Windows and unsigned
/// on Unix.
#[allow(clippy::unnecessary_cast)]
fn credential_kind(credential: &git2::Cred) -> git2::CredentialType {
    git2::CredentialType::from_bits_truncate(credential.credtype() as u32)
}

pub(crate) fn remote_callbacks<'a>(
    credential_helpers: CredentialHelperPolicy,
    identity: Option<identity::SelectedIdentity>,
    attempt: Option<TransportAttempt>,
    server: &server::Server,
) -> git2::RemoteCallbacks<'a> {
    let mut callbacks = git2::RemoteCallbacks::new();
    let server = server.clone();
    // libgit2 re-invokes this after each auth rejection; track SSH attempts so we offer
    // the agent once and then fail, instead of re-offering a dead credential forever.
    let mut ssh_attempts = 0u32;
    // A helper is asked once per attempt: libgit2 calls again when the server
    // refuses the answer, and the same helper would only give it again.
    let mut helpers = credential_helpers;
    let mut helper_answered = false;
    callbacks.credentials(move |url, username_from_url, allowed_types| {
        if ssh_attempts != 0
            && allowed_types.is_ssh_key()
            && let Some(attempt) = &attempt
        {
            attempt.rejected();
        }
        if helper_answered && allowed_types.is_user_pass_plaintext() {
            if let Some(attempt) = &attempt {
                attempt.rejected();
            }
            return Err(git2::Error::new(
                git2::ErrorCode::Auth,
                git2::ErrorClass::Callback,
                "the server refused the credential from the Git credential helper; check the \
                 stored credential and the account's access",
            ));
        }
        let credential = if let Some(identity) = &identity {
            explicit_credential(
                identity,
                username_from_url,
                allowed_types,
                &mut ssh_attempts,
            )
        } else if server.elsewhere {
            return Err(git2::Error::new(
                git2::ErrorCode::Auth,
                git2::ErrorClass::Callback,
                "the address leads to another host, and GWZ signs in only to the host that the \
                 address names; set the remote to the new address with `git remote set-url`",
            ));
        } else {
            let credential = remote_credential(
                &server,
                url,
                username_from_url,
                allowed_types,
                helpers,
                &mut ssh_attempts,
            );
            if allowed_types.is_user_pass_plaintext() {
                helpers = CredentialHelperPolicy::Disabled;
                helper_answered = credential
                    .as_ref()
                    .is_ok_and(|value| credential_kind(value).is_user_pass_plaintext());
            }
            credential
        };
        if let (Some(attempt), Ok(credential)) = (&attempt, &credential) {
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

pub(crate) fn remote_credential(
    server: &server::Server,
    url: &str,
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
    let mut problem = "GWZ could not acquire credentials for the requested remote";
    if allowed_types.is_user_pass_plaintext()
        && credential_helpers == CredentialHelperPolicy::AllowConfigured
    {
        match server.ask_helper(url, username_from_url) {
            Ok(Some(credential)) => {
                return Ok(credential);
            }
            Ok(None) => {}
            Err(unclear) => {
                problem = unclear;
            }
        }
    }
    if allowed_types.is_default() {
        return git2::Cred::default();
    }
    Err(git2::Error::new(
        git2::ErrorCode::Auth,
        git2::ErrorClass::Callback,
        problem,
    ))
}
