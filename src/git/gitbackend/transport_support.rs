use super::transport_observations::TransportAttempt;
use super::*;
use crate::git::remote::subtransport::Subtransport;
use gwz_connect::{CallContext, Choice, Shape};
use std::sync::Arc;
use std::time::Duration;

pub(crate) mod identity;
mod server;

pub(crate) use server::{Server, reaching, served_by_local_transport};

/// The network stall limit when the caller configures none. A sign-in at a large
/// host can take several seconds.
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
        state.milliseconds = Some(ms);
    }
    Ok(())
}

/// How long a server may be silent, for whoever builds a connector. `None` is no limit.
pub fn server_silence() -> Option<Duration> {
    let state = TIMEOUT_STATE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let milliseconds = state.milliseconds.unwrap_or(DEFAULT_SERVER_TIMEOUT_MS);
    let milliseconds = u64::try_from(milliseconds).unwrap_or_default();
    (milliseconds > 0).then(|| Duration::from_millis(milliseconds))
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
    options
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
/// A connector returns when the call is cancelled. Without one libgit2 is at work with
/// a folder for as long as they live; see [`Git2Backend::ending_process_with`].
pub(crate) fn remote_callbacks<'a>(
    call: &CallContext,
    backend: &Git2Backend,
    identity: Option<identity::SelectedIdentity>,
    attempt: &TransportAttempt,
    server: &Server,
) -> git2::RemoteCallbacks<'a> {
    let mut callbacks = git2::RemoteCallbacks::new();
    let mut at_work = None;
    if let Some((connector, shape)) = server.route() {
        let carrier = Subtransport {
            connector,
            shape,
            call: call.clone(),
            choice: Choice {
                identity: identity.map(|identity| identity.path),
                per_host: backend.per_host,
                ..Choice::default()
            },
            proxies: Default::default(),
            attempt: attempt.clone(),
            line: Default::default(),
        };
        let server = server.clone();
        callbacks.smart_transport(shape == Shape::Requests, move |_| {
            let mut carrier = carrier.clone();
            // Only now has a clone its repository, whose settings may be others.
            carrier.proxies = server.proxies();
            carrier.choice.redirects = server.redirects();
            Ok(carrier)
        });
    } else if let Some(end) = &backend.end_process {
        let end = Arc::clone(end);
        at_work = Some(call.cancel().on_cancel(move || end()));
    }
    let watched = call.clone();
    callbacks.transfer_progress(move |_| watched.check().is_ok());
    let watched = call.clone();
    callbacks.sideband_progress(move |_| {
        let _until_dropped = &at_work;
        watched.check().is_ok()
    });
    callbacks
}
