//! Why a libgit2 call to a remote failed.
//!
//! libgit2 gives a code, a class and a text. The code and class decide where
//! they can. Where they say no more than "it failed" (code -1) the text does,
//! and each text stands beside the line that writes it, in libgit2 1.9.7 under
//! `src/libgit2`. A text not listed here has no kind, and the error stays
//! `GitCommandFailed`; so does a failure on this side of the call, such as a full
//! disk or a locked ref.

use git2::{ErrorClass, ErrorCode as GitCode};
use gwz_connect::{Failure, FailureKind};
use gwz_git_url::Address;

use crate::model::{ErrorCode, ModelError};

/// The error for a failed libgit2 call to a remote. Every such call uses it,
/// through its `TransportAttempt`.
pub(crate) fn remote_error(error: git2::Error) -> ModelError {
    let code = match (error.code(), error.class()) {
        // gwz's own check of the address.
        (GitCode::InvalidSpec, ErrorClass::Net) => ErrorCode::InvalidRequest,
        _ => kind(&error).map_or(ErrorCode::GitCommandFailed, code),
    };
    ModelError::new(code, gwz_repo_inspect::safe_git_message(&error, None))
}

/// The error for a call that failed in a connector, or by the caller's cancel or
/// deadline. The kind is known, and libgit2's text plays no part. `address` is what
/// the connector was to open, if it could not.
pub(crate) fn carried_error(failure: &Failure, address: Option<&Address>) -> ModelError {
    let mut message = failure.to_string();
    if failure.kind() == FailureKind::UnknownServer {
        message.push_str(&introduction(address));
    }
    ModelError::new(code(failure.kind()), message)
}

/// How to accept the host key of a server that nobody has accepted yet. `ssh` checks it
/// before it signs in, so the user in the address is not needed.
fn introduction(address: Option<&Address>) -> String {
    let once = "which shows the key and asks";
    // The user may paste the line into a shell, and others wrote the address.
    let plain = |host: &&str| {
        let is_plain = |c: char| c.is_ascii_alphanumeric() || ".-:".contains(c);
        host.chars().all(is_plain) && !host.starts_with('-')
    };
    match address.and_then(Address::host).filter(plain) {
        Some(host) => {
            let port = address.and_then(Address::port).filter(|port| *port != 22);
            let port = port.map_or(String::new(), |port| format!("-p {port} "));
            format!("; run `ssh -T {port}git@{host}` once, {once}")
        }
        None => format!("; connect to it once with ssh, {once}"),
    }
}

/// The wire code of each kind of failure.
fn code(kind: FailureKind) -> ErrorCode {
    match kind {
        // A proxy that refuses is no answer of the server.
        FailureKind::Unreachable | FailureKind::ProxyRefused => ErrorCode::RemoteUnreachable,
        FailureKind::BadSetting => ErrorCode::InvalidRequest,
        FailureKind::TimedOut => ErrorCode::RemoteTimedOut,
        FailureKind::ConnectionLost => ErrorCode::ConnectionLost,
        FailureKind::SignInRefused => ErrorCode::SignInRefused,
        FailureKind::ServerIdentity | FailureKind::UnknownServer => {
            ErrorCode::ServerIdentityRefused
        }
        FailureKind::ServerRefused => ErrorCode::RemoteRejected,
        FailureKind::Protocol => ErrorCode::RemoteProtocolError,
        FailureKind::Cancelled => ErrorCode::Cancelled,
        FailureKind::Busy => ErrorCode::RemoteBusy,
    }
}

/// A failure that the connector knows of does not come here, so what is left is Git's
/// own protocol.
fn kind(error: &git2::Error) -> Option<FailureKind> {
    const PROTOCOL: [&str; 17] = [
        "error parsing ACK pkt-line",    // transports/smart_pkt.c:91
        "error parsing ERR pkt-line",    // transports/smart_pkt.c:154
        "error parsing REF pkt-line",    // transports/smart_pkt.c:336
        "error parsing OK pkt-line",     // transports/smart_pkt.c:371
        "invalid packet line",           // transports/smart_pkt.c:424, :481, :520
        "invalid hex digit in length: ", // transports/smart_pkt.c:548
        "unexpected pack file",          // transports/smart_pkt.c:596
        "bad packet length",             // transports/smart_pkt.c:598
        "invalid response",              // transports/smart.c:179, :193, :216
        "remote sent invalid symref",    // transports/smart_protocol.c:131
        "server doesn't support ",       // transports/smart_protocol.c:373
        "unexpected packet type",        // transports/smart_protocol.c:458
        "unexpected pkt type",           // transports/smart_protocol.c:520, :589
        "oversized progress message",    // transports/smart_protocol.c:741, :1013
        "report-status: protocol error", // transports/smart_protocol.c:897, :1081
        "incomplete pack data pkt-line", // transports/smart_protocol.c:1034
        "Invalid empty packet",          // transports/smart_pkt.c:624
    ];
    const REFUSED: [&str; 3] = [
        "remote error: ", // transports/smart_protocol.c:72, the server's ERR packet
        "unpacking the sent packfile failed on the remote", // push.c:539
        "report-status: Error reported: ", // transports/smart_protocol.c:1004
    ];
    let text = error.message().trim();
    match (error.code(), error.class()) {
        // libgit2 compares the refs itself before it sends (`push.c:345`, `:356`).
        (GitCode::NotFastForward, _) => Some(FailureKind::ServerRefused),
        // The stream ended where an answer was due (transports/smart_protocol.c:62,
        // :294, :988).
        (GitCode::Eof, ErrorClass::Net) => Some(FailureKind::ConnectionLost),
        (_, ErrorClass::Net) if starts_with_any(text, &REFUSED) => Some(FailureKind::ServerRefused),
        (_, ErrorClass::Net) => starts_with_any(text, &PROTOCOL).then_some(FailureKind::Protocol),
        _ => None,
    }
}

fn starts_with_any(text: &str, starts: &[&str]) -> bool {
    starts.iter().any(|start| text.starts_with(start))
}

#[cfg(test)]
mod tests;
