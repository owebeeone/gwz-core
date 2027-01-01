//! How a call to a remote ends when its operation is cancelled.
//!
//! A connector returns then. libgit2 at work with a folder can be stopped only from its
//! callbacks, which it does not call all the time. A program that is not to wait for that
//! ends; see [`Git2Backend::ending_process_with`](crate::git::Git2Backend::ending_process_with).

use gwz_connect::{CallContext, CancelGuard};

use crate::git::remote_failure;
use crate::model::{ErrorCode, ModelError, ModelResult};

/// Fails once the operation is cancelled or out of time.
pub(crate) fn check(call: &CallContext) -> ModelResult<()> {
    call.check()
        .map_err(|failure| remote_failure::carried_error(&failure, None))
}

/// Tells `Cancel::cancel` for as long as it lives that the operation will see a
/// cancel and end by itself, also between its calls to a remote. So the driver
/// need not end the process, perhaps while the lock is being written.
pub(crate) fn hear(call: &CallContext) -> CancelGuard {
    call.cancel().on_cancel(|| {})
}

/// `error`, naming under `label` what a cancelled operation had already done.
pub(crate) fn listed(error: ModelError, label: &str, done: &[String]) -> ModelError {
    if error.code == ErrorCode::Cancelled {
        named(error, label, done)
    } else {
        error
    }
}

/// `error`, naming under `label` what the operation had already done.
pub(crate) fn named(mut error: ModelError, label: &str, done: &[String]) -> ModelError {
    if !done.is_empty() {
        error.message += &format!("\n{label}: {}.", done.join(", "));
    }
    error
}

/// Runs `work`, which has to watch `call` itself.
///
/// An error after a cancel is a cancelled call, whatever libgit2 made of it,
/// unless it is the server's refusal.
pub(super) fn run<T>(call: &CallContext, work: impl FnOnce() -> ModelResult<T>) -> ModelResult<T> {
    check(call)?;
    match work() {
        Err(error) if error.code != ErrorCode::RemoteRejected => {
            check(call)?;
            Err(error)
        }
        result => result,
    }
}

cfg_if::cfg_if! {
    if #[cfg(test)] {
        mod tests;
    }
}
