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
fn an_answer_that_ends_early_is_a_lost_connection() {
    let rows = [
        "could not read refs from remote repository",
        "could not read from remote repository",
        "could not read report from remote repository",
    ];
    check(
        Some(FailureKind::ConnectionLost),
        &rows.map(|text| (GitCode::Eof, Class::Net, text)),
    );
}

#[test]
fn a_no_from_the_server_is_a_refusal() {
    check(
        Some(FailureKind::ServerRefused),
        &[
            (GitCode::NotFastForward, Class::Reference, "cannot push"),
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
    let rows = [
        "error parsing ACK pkt-line",
        "error parsing ERR pkt-line",
        "error parsing REF pkt-line",
        "error parsing OK pkt-line",
        "invalid packet line",
        "invalid hex digit in length: 'zzzz'",
        "unexpected pack file",
        "bad packet length",
        "Invalid empty packet",
        "invalid response",
        "remote sent invalid symref",
        "server doesn't support shallow",
        "unexpected packet type",
        "unexpected pkt type",
        "oversized progress message",
        "report-status: protocol error",
        "incomplete pack data pkt-line",
    ];
    check(
        Some(FailureKind::Protocol),
        &rows.map(|text| (ERROR, Class::Net, text)),
    );
}

/// Neither a text nobody listed nor a failure on this side is given a kind.
#[test]
fn anything_else_stays_unknown() {
    let rows = [
        (ERROR, Class::Net, "the connection to the remote failed"),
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
    let error = remote_error(git2::Error::new(ERROR, Class::Net, "unexpected pack file"));
    assert_eq!(error.code, ErrorCode::RemoteProtocolError);
    assert_eq!(error.message, "unexpected pack file");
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
