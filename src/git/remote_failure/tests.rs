use super::*;
use git2::ErrorClass as Class;

/// Every text the classifier knows, as libgit2 gives it: code, class and text.
/// `ERROR` stands for -1, which says no more than that the call failed.
const ERROR: GitCode = GitCode::GenericError;

fn check(expected: Option<FailureKind>, rows: &[(GitCode, Class, &str)]) {
    for (code, class, text) in rows {
        let error = git2::Error::new(*code, *class, text);
        assert_eq!(kind(&error, false), expected, "{code:?} {class:?} {text}");
    }
}

#[test]
fn a_host_that_cannot_be_reached_is_unreachable() {
    check(
        Some(FailureKind::Unreachable),
        &[
            (
                ERROR,
                Class::Net,
                "failed to resolve address for nope.invalid: nodename nor servname provided, or not known",
            ),
            (
                ERROR,
                Class::Os,
                "failed to connect to h: Connection refused",
            ),
            (ERROR, Class::Os, "failed to connect to h: No route to host"),
            (
                ERROR,
                Class::Os,
                "failed to send request: The server name or address could not be resolved\r\n",
            ),
            (
                ERROR,
                Class::Os,
                "failed to send request: A connection with the server could not be established\r\n",
            ),
        ],
    );
}

#[test]
fn a_time_limit_is_a_timeout_whatever_the_code_says() {
    check(
        Some(FailureKind::TimedOut),
        &[
            (
                GitCode::Timeout,
                Class::Net,
                "could not read from socket: timed out",
            ),
            (GitCode::Timeout, Class::Net, "any text"),
            (ERROR, Class::Net, "could not read from socket: timed out"),
            (ERROR, Class::Net, "could not write to socket: timed out"),
            (
                ERROR,
                Class::Net,
                "failed to connect to h: Operation timed out",
            ),
            (
                ERROR,
                Class::Os,
                "failed to connect to h: Connection timed out",
            ),
            (
                ERROR,
                Class::Os,
                "failed to send request: The operation timed out\r\n",
            ),
            (
                ERROR,
                Class::Os,
                "failed to receive response: The operation timed out\r\n",
            ),
            (
                ERROR,
                Class::Ssh,
                "failed to start SSH session: Timed out waiting on socket",
            ),
            (
                ERROR,
                Class::Ssh,
                "failed to start SSH session: API timeout expired",
            ),
            (
                ERROR,
                Class::Ssh,
                "failed to authenticate SSH session: Timed out waiting on socket",
            ),
            (
                GitCode::Auth,
                Class::Ssh,
                "remote rejected authentication: Timed out waiting on socket",
            ),
            (
                GitCode::Auth,
                Class::Ssh,
                "remote rejected authentication: API timeout expired",
            ),
        ],
    );
}

#[test]
fn a_connection_that_ends_early_is_lost_during_sign_in_too() {
    check(
        Some(FailureKind::ConnectionLost),
        &[
            (
                ERROR,
                Class::Net,
                "error receiving data from socket: Connection reset by peer",
            ),
            (
                GitCode::Eof,
                Class::Net,
                "could not read refs from remote repository",
            ),
            (
                GitCode::Eof,
                Class::Net,
                "could not read from remote repository",
            ),
            (
                GitCode::Eof,
                Class::Net,
                "could not read report from remote repository",
            ),
            (GitCode::Eof, Class::Ssl, "SSL error: received early EOF"),
            (
                ERROR,
                Class::Ssl,
                "SSL error: error:0A000126:SSL routines::unexpected eof while reading",
            ),
            (
                ERROR,
                Class::Ssl,
                "unexpected return value from ssl handshake -9805",
            ),
            (
                ERROR,
                Class::Ssl,
                "unexpected return value from ssl handshake -9806",
            ),
            (
                ERROR,
                Class::Ssl,
                "unexpected return value from ssl handshake -9816",
            ),
            (ERROR, Class::Http, "unexpected EOF"),
            (
                ERROR,
                Class::Http,
                "http parser did not consume entire buffer: Invalid EOF state",
            ),
            (
                ERROR,
                Class::Os,
                "failed to read data: The connection with the server was terminated abnormally\r\n",
            ),
            (
                ERROR,
                Class::Os,
                "failed to send request: The connection with the server was terminated abnormally\r\n",
            ),
            (ERROR, Class::Ssh, "SSH could not read data: transport read"),
            (
                ERROR,
                Class::Ssh,
                "SSH could not read stderr: transport read",
            ),
            (
                ERROR,
                Class::Ssh,
                "SSH could not write data: Unable to send channel data",
            ),
            (
                ERROR,
                Class::Ssh,
                "SSH could not write data: Failure while draining incoming flow",
            ),
            (
                ERROR,
                Class::Ssh,
                "Failed to open SSH channel: Unexpected error",
            ),
            (
                ERROR,
                Class::Ssh,
                "SSH could not execute request: Failed waiting for channel success",
            ),
            (
                ERROR,
                Class::Ssh,
                "Failed to open SSH channel: Unable to send channel-open request",
            ),
            (
                ERROR,
                Class::Ssh,
                "failed to start SSH session: Failed sending banner",
            ),
            (
                ERROR,
                Class::Ssh,
                "failed to start SSH session: Unable to ask for ssh-userauth service",
            ),
            (
                ERROR,
                Class::Ssh,
                "failed to start SSH session: Failed to get response to ssh-userauth request",
            ),
            (
                GitCode::Auth,
                Class::Ssh,
                "remote rejected authentication: Failed getting response",
            ),
            (
                GitCode::Auth,
                Class::Ssh,
                "remote rejected authentication: Unable to send userauth-none request",
            ),
        ],
    );
}

/// `sshd` says no to the last key it allows by hanging up. Before any key the
/// same text is a lost connection, and a time limit is one in both cases.
#[test]
fn a_connection_that_ends_after_a_key_was_offered_is_a_refused_sign_in() {
    let after = |class, text: &str| kind(&git2::Error::new(GitCode::Auth, class, text), true);
    for (reason, expected) in [
        ("Failed getting response", FailureKind::SignInRefused),
        (
            "Unable to send userauth-none request",
            FailureKind::SignInRefused,
        ),
        ("Timed out waiting on socket", FailureKind::TimedOut),
        ("API timeout expired", FailureKind::TimedOut),
    ] {
        let text = format!("remote rejected authentication: {reason}");
        assert_eq!(after(Class::Ssh, &text), Some(expected), "{text}");
    }
    // Only sign-in: a connection lost later is lost, whatever was offered.
    let error = git2::Error::new(ERROR, Class::Ssh, "SSH could not read data: transport read");
    assert_eq!(kind(&error, true), Some(FailureKind::ConnectionLost));
}

#[test]
fn a_refused_or_missing_credential_is_a_refused_sign_in() {
    check(
        Some(FailureKind::SignInRefused),
        &[
            (GitCode::Auth, Class::Ssh, "authentication failed"),
            (
                GitCode::Auth,
                Class::Ssh,
                "remote rejected authentication: ",
            ),
            (
                GitCode::Auth,
                Class::Callback,
                "SSH key authentication failed",
            ),
            (
                GitCode::Auth,
                Class::Http,
                "unexpected authentication failure",
            ),
            (
                GitCode::Auth,
                Class::Http,
                "server authentication required but no callback set",
            ),
            (
                ERROR,
                Class::Http,
                "server requires authentication that we do not support",
            ),
            (ERROR, Class::Http, "unexpected http status code: 401"),
            (ERROR, Class::Http, "request failed with status code: 401"),
        ],
    );
}

#[test]
fn an_untrusted_host_key_or_certificate_is_the_servers_identity() {
    check(
        Some(FailureKind::ServerIdentity),
        &[
            (
                GitCode::Certificate,
                Class::Ssl,
                "untrusted connection error",
            ),
            (
                GitCode::Certificate,
                Class::Http,
                "SSL certificate has expired",
            ),
            (
                GitCode::Certificate,
                Class::Ssh,
                "invalid or unknown remote ssh hostkey",
            ),
            (ERROR, Class::Ssh, "invalid or unknown remote ssh hostkey"),
        ],
    );
}

#[test]
fn a_no_from_the_server_is_a_refusal() {
    check(
        Some(FailureKind::ServerRefused),
        &[
            (GitCode::NotFastForward, Class::Reference, "cannot push"),
            (ERROR, Class::Http, "unexpected http status code: 403"),
            (ERROR, Class::Http, "unexpected http status code: 404"),
            (ERROR, Class::Http, "request failed with status code: 403"),
            (ERROR, Class::Http, "request failed with status code: 404"),
            (GitCode::Eof, Class::Ssh, "ERROR: Repository not found.\n"),
            (ERROR, Class::Ssh, "Repository not found."),
            (
                GitCode::Eof,
                Class::Ssh,
                "ERROR: Permission to owner/repo.git denied to user.",
            ),
            (
                ERROR,
                Class::Net,
                "unpacking the sent packfile failed on the remote",
            ),
            (ERROR, Class::Net, "report-status: Error reported: no space"),
            (
                ERROR,
                Class::Net,
                "remote error: access denied or repository not exported: /r",
            ),
        ],
    );
}

#[test]
fn an_answer_that_is_not_the_protocol_is_a_protocol_failure() {
    check(
        Some(FailureKind::Protocol),
        &[
            (ERROR, Class::Net, "cannot redirect from 'https' to 'http'"),
            (ERROR, Class::Net, "error parsing ACK pkt-line"),
            (ERROR, Class::Net, "error parsing ERR pkt-line"),
            (ERROR, Class::Net, "error parsing REF pkt-line"),
            (ERROR, Class::Net, "error parsing OK pkt-line"),
            (ERROR, Class::Net, "invalid packet line"),
            (ERROR, Class::Net, "invalid hex digit in length: 'zzzz'"),
            (ERROR, Class::Net, "unexpected pack file"),
            (ERROR, Class::Net, "bad packet length"),
            (ERROR, Class::Net, "Invalid empty packet"),
            (ERROR, Class::Net, "invalid response"),
            (ERROR, Class::Net, "remote sent invalid symref"),
            (ERROR, Class::Net, "server doesn't support shallow"),
            (ERROR, Class::Net, "unexpected packet type"),
            (ERROR, Class::Net, "unexpected pkt type"),
            (ERROR, Class::Net, "oversized progress message"),
            (ERROR, Class::Net, "report-status: protocol error"),
            (ERROR, Class::Net, "incomplete pack data pkt-line"),
            (ERROR, Class::Http, "redirect without location"),
            (ERROR, Class::Http, "unexpected redirect"),
            (ERROR, Class::Http, "no content-type header in response"),
            (ERROR, Class::Http, "invalid content-type: 'text/html'"),
            (ERROR, Class::Http, "received unexpected content-type"),
            (
                ERROR,
                Class::Http,
                "too many redirects or authentication replays",
            ),
            (ERROR, Class::Http, "http parser error: Expected HTTP/"),
            (
                ERROR,
                Class::Http,
                "http parser did not consume entire buffer: x",
            ),
            (
                ERROR,
                Class::Ssl,
                "unexpected return value from ssl handshake -9847",
            ),
            (
                ERROR,
                Class::Ssl,
                "SSL error: error:0A00010B:SSL routines::wrong version number",
            ),
            (
                ERROR,
                Class::Os,
                "failed to receive response: The server returned an invalid or unrecognized response\r\n",
            ),
            (
                ERROR,
                Class::Ssh,
                "failed to start SSH session: Failed getting banner",
            ),
            (
                ERROR,
                Class::Ssh,
                "failed to start SSH session: Unable to exchange encryption keys",
            ),
        ],
    );
}

#[test]
fn a_server_that_asks_to_be_left_alone_for_now_is_busy() {
    check(
        Some(FailureKind::Busy),
        &[
            (ERROR, Class::Http, "unexpected http status code: 429"),
            (ERROR, Class::Http, "unexpected http status code: 503"),
            (ERROR, Class::Http, "request failed with status code: 503"),
        ],
    );
}

/// Neither a text nobody listed nor a failure on this side is given a kind.
#[test]
fn anything_else_stays_unknown() {
    let rows = [
        (ERROR, Class::Http, "unexpected http status code: 400"),
        (ERROR, Class::Http, "unexpected http status code: 500"),
        (ERROR, Class::Http, "proxy returned unexpected status: 502"),
        (
            GitCode::Auth,
            Class::Http,
            "proxy authentication required but no callback set",
        ),
        (
            GitCode::Auth,
            Class::Http,
            "proxy requires authentication that we do not support",
        ),
        (
            GitCode::Eof,
            Class::Ssh,
            "fatal: '/r' does not appear to be a git repository",
        ),
        (
            ERROR,
            Class::Ssh,
            "failed to authenticate SSH session: Unable to open private key file",
        ),
        (
            ERROR,
            Class::Ssh,
            "error loading known_hosts: Failed to open file",
        ),
        (ERROR, Class::Ssl, "SecureTransport error: bad MAC"),
        (ERROR, Class::Ssl, "SSL error: unknown error"),
        (
            ERROR,
            Class::Os,
            "SSL error: syscall failure: Resource temporarily unavailable",
        ),
        (
            ERROR,
            Class::Os,
            "failed to send request: Die Zeit ist abgelaufen",
        ),
        (
            ERROR,
            Class::Os,
            "failed to write to pack: No space left on device",
        ),
        (ERROR, Class::Os, "permission denied writing checkout"),
        (
            GitCode::Locked,
            Class::Reference,
            "failed to lock file for writing",
        ),
        (GitCode::NotFound, Class::Reference, "reference not found"),
        (ERROR, Class::Odb, "object is corrupt"),
        (ERROR, Class::Indexer, "bad packet length"),
        (
            GitCode::Exists,
            Class::Invalid,
            "'r' exists and is not an empty directory",
        ),
    ];
    check(None, &rows);
    for (code, class, text) in rows {
        let error = remote_error(git2::Error::new(code, class, text), false);
        assert_eq!(error.code, ErrorCode::GitCommandFailed, "{text}");
        assert_eq!(error.message, text);
    }
}

#[test]
fn every_kind_has_its_own_code_and_keeps_the_text() {
    let table = [
        (FailureKind::Unreachable, ErrorCode::RemoteUnreachable, 73),
        (FailureKind::TimedOut, ErrorCode::RemoteTimedOut, 74),
        (FailureKind::ConnectionLost, ErrorCode::ConnectionLost, 75),
        (FailureKind::SignInRefused, ErrorCode::SignInRefused, 76),
        (
            FailureKind::ServerIdentity,
            ErrorCode::ServerIdentityRefused,
            77,
        ),
        (FailureKind::ServerRefused, ErrorCode::RemoteRejected, 22),
        (FailureKind::Protocol, ErrorCode::RemoteProtocolError, 78),
        (FailureKind::Cancelled, ErrorCode::Cancelled, 79),
        (FailureKind::Busy, ErrorCode::RemoteBusy, 80),
    ];
    for (kind, expected, wire) in table {
        assert_eq!(code(kind), expected);
        assert_eq!(crate::GwzErrorCode::from(expected).wire(), wire);
    }
    let error = remote_error(
        git2::Error::new(ERROR, Class::Http, "unexpected EOF"),
        false,
    );
    assert_eq!(error.code, ErrorCode::ConnectionLost);
    assert_eq!(error.message, "unexpected EOF");
}

#[test]
fn an_unanswered_sign_in_is_told_from_a_refused_one() {
    let after = |text: &str| unanswered(&git2::Error::new(ERROR, Class::Ssh, text));
    for reason in ["Timed out waiting on socket", "API timeout expired"] {
        let error = after(&format!("error authenticating: {reason}")).unwrap();
        assert_eq!(error.code(), GitCode::Timeout);
        assert_eq!(remote_error(error, true).code, ErrorCode::RemoteTimedOut);
    }
    for refused in [
        "error authenticating: Username/PublicKey combination invalid",
        "Timed out waiting on socket",
    ] {
        assert!(after(refused).is_none(), "{refused}");
    }
}
