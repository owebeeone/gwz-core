use super::*;
use git2::ErrorClass as Class;

/// Every text the classifier knows, as libgit2 gives it: code, class and text.
/// `ERROR` stands for -1, which says no more than that the call failed.
const ERROR: GitCode = GitCode::GenericError;

fn check(expected: Option<FailureKind>, rows: &[(GitCode, Class, &str)]) {
    for (code, class, text) in rows {
        let error = git2::Error::new(*code, *class, text);
        assert_eq!(kind(&error), expected, "{code:?} {class:?} {text}");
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
        ],
    );
}

#[test]
fn a_connection_that_ends_early_is_lost() {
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
        ],
    );
}

#[test]
fn a_refused_or_missing_credential_is_a_refused_sign_in() {
    check(
        Some(FailureKind::SignInRefused),
        &[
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
        let error = remote_error(git2::Error::new(code, class, text));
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
        (
            FailureKind::UnknownServer,
            ErrorCode::ServerIdentityRefused,
            77,
        ),
        (FailureKind::ServerRefused, ErrorCode::RemoteRejected, 22),
        (FailureKind::Protocol, ErrorCode::RemoteProtocolError, 78),
        (FailureKind::Cancelled, ErrorCode::Cancelled, 79),
        (FailureKind::Busy, ErrorCode::RemoteBusy, 80),
        (FailureKind::ProxyRefused, ErrorCode::RemoteUnreachable, 73),
        (FailureKind::BadSetting, ErrorCode::InvalidRequest, 1),
    ];
    for (kind, expected, wire) in table {
        assert_eq!(code(kind), expected);
        assert_eq!(crate::GwzErrorCode::from(expected).wire(), wire);
    }
    let error = remote_error(git2::Error::new(ERROR, Class::Http, "unexpected EOF"));
    assert_eq!(error.code, ErrorCode::ConnectionLost);
    assert_eq!(error.message, "unexpected EOF");
}

/// Only for a server that nobody has accepted, not for one whose key has changed.
#[test]
fn a_server_whose_key_is_not_known_is_to_be_visited_once() {
    let said = |kind, url: &str| {
        let address = gwz_git_url::parse(url, gwz_git_url::Platform::Unix);
        carried_error(&Failure::new(kind, "no"), Some(&address)).message
    };
    let unknown = FailureKind::UnknownServer;
    for (url, expected) in [
        ("me@h.test:r", "no; run `ssh -T git@h.test` once, "),
        ("ssh://h.test:22/r", "no; run `ssh -T git@h.test` once, "),
        (
            "ssh://h.test:2222/r",
            "no; run `ssh -T -p 2222 git@h.test` once, ",
        ),
        ("ssh://[::1]/r", "no; run `ssh -T git@::1` once, "),
        ("ssh://$(x)/r", "no; connect to it once with ssh, "),
        ("ssh://a;b/r", "no; connect to it once with ssh, "),
    ] {
        let message = said(unknown, url);
        assert!(message.starts_with(expected), "{url}: {message}");
        assert_eq!(message.matches("ssh").count(), 1, "{message}");
    }
    assert_eq!(said(FailureKind::ServerIdentity, "h.test:r"), "no");
    assert!(
        carried_error(&Failure::new(unknown, "no"), None)
            .message
            .contains("once with ssh")
    );
}
