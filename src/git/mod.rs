mod called_name;
mod git_host;
mod git_transfer_progress;
mod gitbackend;
pub(crate) mod programs;
mod remote;
pub(crate) mod remote_failure;
#[cfg(test)]
mod tests;
mod url_scheme;
mod user_config;
mod verify_checkout_state;

pub use git_host::*;
pub(crate) use git_transfer_progress::*;
pub use gitbackend::*;
/// The signal of an operation, and what each of its calls to a remote takes.
pub use gwz_connect::{CallContext, Cancel};
pub use programs::{OUTPUT_LIMIT, SharedTerminal};
pub use remote::RemoteGit;
pub(crate) use remote::{check, hear, listed, named};
pub use url_scheme::*;
pub use user_config::{CloneHosts, CoreProcess, core_process, sign_in_rules};
pub(crate) use verify_checkout_state::*;
