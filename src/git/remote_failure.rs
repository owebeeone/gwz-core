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
        // An address that cannot be used (`util/net.c:178`, and gwz's own check).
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

fn kind(error: &git2::Error) -> Option<FailureKind> {
    let text = error.message().trim();
    match error.code() {
        GitCode::Certificate => Some(FailureKind::ServerIdentity),
        GitCode::Timeout => Some(FailureKind::TimedOut),
        // libgit2 compares the refs itself before it sends (`push.c:345`, `:356`).
        GitCode::NotFastForward => Some(FailureKind::ServerRefused),
        // A proxy's sign-in is not the server's (`transports/http.c:166`, `:207`).
        GitCode::Auth => (!text.contains("proxy")).then_some(FailureKind::SignInRefused),
        code => match error.class() {
            ErrorClass::Net => net(code, text),
            ErrorClass::Os => os(text),
            ErrorClass::Ssl => tls(code, text),
            ErrorClass::Http => http(text),
            _ => None,
        },
    }
}

fn net(code: GitCode, text: &str) -> Option<FailureKind> {
    const TIMED_OUT: [&str; 2] = [
        "could not read from socket: timed out", // streams/socket.c:323
        "could not write to socket: timed out",  // streams/socket.c:287
    ];
    const PROTOCOL: [&str; 18] = [
        "cannot redirect from '",        // util/net.c:963, :973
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
    if text.starts_with("failed to resolve address for ") {
        return Some(FailureKind::Unreachable); // streams/socket.c:186
    }
    if text.starts_with("failed to connect to ") {
        return Some(connect(text)); // streams/socket.c:242
    }
    // The timeout code is lost under TLS (streams/stransport.c:95).
    if starts_with_any(text, &TIMED_OUT) {
        return Some(FailureKind::TimedOut);
    }
    // The stream ended where an answer was due (transports/smart_protocol.c:62,
    // :294, :988), or the socket failed (streams/socket.c:294, :330).
    if code == GitCode::Eof || text.starts_with("error receiving data from socket") {
        return Some(FailureKind::ConnectionLost);
    }
    if starts_with_any(text, &REFUSED) {
        return Some(FailureKind::ServerRefused);
    }
    starts_with_any(text, &PROTOCOL).then_some(FailureKind::Protocol)
}

/// "SSL error: syscall failure: <errno>" (`streams/openssl.c:325`) is left out:
/// OpenSSL hides the socket's own error, and the same old errno stands there
/// for a timeout and for a closed connection.
fn os(text: &str) -> Option<FailureKind> {
    if text.starts_with("failed to connect to ") {
        // streams/socket.c:244 and, on Windows, transports/winhttp.c:870.
        return Some(connect(text));
    }
    // Windows: transports/winhttp.c:950, :1150, :1313. The reason is the system's own
    // text, so only an English Windows is understood.
    let reason = text
        .strip_prefix("failed to send request: ")
        .or_else(|| text.strip_prefix("failed to receive response: "))
        .or_else(|| text.strip_prefix("failed to read data: "))?;
    match reason {
        "The server name or address could not be resolved"
        | "A connection with the server could not be established" => Some(FailureKind::Unreachable),
        "The operation timed out" => Some(FailureKind::TimedOut),
        "The connection with the server was terminated abnormally" => {
            Some(FailureKind::ConnectionLost)
        }
        // Also for a server that hung up without an answer.
        "The server returned an invalid or unrecognized response" => Some(FailureKind::Protocol),
        _ => None,
    }
}

/// A failed connect: over gwz's own limit, over the system's, or refused.
fn connect(text: &str) -> FailureKind {
    if text.ends_with("timed out") {
        FailureKind::TimedOut
    } else {
        FailureKind::Unreachable
    }
}

fn tls(code: GitCode, text: &str) -> Option<FailureKind> {
    if code == GitCode::Eof {
        return Some(FailureKind::ConnectionLost); // streams/openssl.c:329
    }
    // macOS: streams/stransport.c:97. errSSLClosedGraceful, errSSLClosedAbort
    // and errSSLClosedNoNotify; any other status is a handshake that failed.
    if let Some(status) = text.strip_prefix("unexpected return value from ssl handshake ") {
        return Some(match status {
            "-9805" | "-9806" | "-9816" => FailureKind::ConnectionLost,
            _ => FailureKind::Protocol,
        });
    }
    // OpenSSL's own texts, passed on at streams/openssl.c:336.
    if text.ends_with(":unexpected eof while reading") {
        return Some(FailureKind::ConnectionLost);
    }
    text.ends_with(":wrong version number")
        .then_some(FailureKind::Protocol)
}

fn http(text: &str) -> Option<FailureKind> {
    const PROTOCOL: [&str; 8] = [
        "redirect without location",                    // transports/http.c:248
        "unexpected redirect",                          // transports/http.c:258
        "no content-type header in response",           // transports/http.c:288
        "invalid content-type: ",                       // transports/http.c:294
        "too many redirects or authentication replays", // transports/http.c:439
        "http parser error: ",                          // transports/httpclient.c:1221
        "http parser did not consume entire buffer: ",  // transports/httpclient.c:1228
        "received unexpected content-type",             // transports/winhttp.c:1301
    ];
    // transports/http.c:282 and, on Windows, transports/winhttp.c:1274.
    if let Some(status) = text
        .strip_prefix("unexpected http status code: ")
        .or_else(|| text.strip_prefix("request failed with status code: "))
    {
        return match status {
            "401" => Some(FailureKind::SignInRefused),
            "403" | "404" => Some(FailureKind::ServerRefused),
            "429" | "503" => Some(FailureKind::Busy),
            _ => None,
        };
    }
    match text {
        "server requires authentication that we do not support" // transports/http.c:185
        | "server authentication required but no callback set" => { // transports/http.c:166
            Some(FailureKind::SignInRefused)
        }
        // The end before an answer (transports/httpclient.c:1236) and inside one
        // (:1228, with the reason from deps/llhttp/api.c:167).
        "unexpected EOF" | "http parser did not consume entire buffer: Invalid EOF state" => {
            Some(FailureKind::ConnectionLost)
        }
        _ => starts_with_any(text, &PROTOCOL).then_some(FailureKind::Protocol),
    }
}

fn starts_with_any(text: &str, starts: &[&str]) -> bool {
    starts.iter().any(|start| text.starts_with(start))
}

#[cfg(test)]
mod tests;
