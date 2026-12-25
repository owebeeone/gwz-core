use super::*;

fn server(url: &str) -> Server {
    let server = Server::default();
    server.set(url).unwrap();
    server
}

#[test]
fn a_helper_is_asked_about_the_host_of_the_address_and_no_other() {
    let url = "http://Good.test:81/r.git";
    for (told, user, expected) in [
        (url, None, Some(url)),
        // Decoded: `a%40b`, `github.com%2f`, `x%40github.com%2f`.
        (
            "http://a@b@good.test:81/r",
            Some("a@b"),
            Some("http://good.test:81/r"),
        ),
        (
            "http://github.com/@good.test/r",
            Some("github.com/"),
            Some("http://good.test/r"),
        ),
        (
            "http://x@github.com/@good.test/r",
            Some("x@github.com/"),
            Some("http://good.test/r"),
        ),
        // With a password: `%40github.com%2f`, `p%40ss`.
        (
            "http://x:@github.com/@good.test/r",
            Some("x"),
            Some("http://good.test/r"),
        ),
        (
            "http://x:p@ss@good.test/r",
            Some("x"),
            Some("http://good.test/r"),
        ),
        // As configured, on Windows, before and after a redirect without a user.
        (
            "http://a%40b:p@good.test/r",
            Some("a@b"),
            Some("http://good.test/r"),
        ),
        ("http://a%40b@good.test/r", None, Some("http://good.test/r")),
        // After a redirect on the same host.
        ("https://good.test/s", None, Some("https://good.test/s")),
        ("http://x:@good.test:9/@good.test:82/r", Some("x"), None),
        ("http://x:p@good.test:82/@good.test/r", Some("x"), None),
        // Not after any that this module follows.
        ("http://github.com/.good.test/r", None, None),
        ("http://good.test.evil.test/r", None, None),
        ("http://good.test@evil.test/r", None, None),
    ] {
        let asked = server(url).asking(told, user);
        let expected = expected.map(|text| text.replace("Good", "good"));
        assert_eq!(asked, expected, "{told}");
    }
    // libgit2 leaves out the brackets.
    for told in ["http://::1:81/r", "http://[::1]:81/r"] {
        let asked = server("http://[::1]:81/r").asking(told, None);
        assert_eq!(asked.as_deref(), Some("http://[::1]:81/r"));
    }
    let ssh = "ssh://git@good.test/r";
    let asked = server(ssh).asking(ssh, Some("git"));
    assert_eq!(asked.as_deref(), Some("ssh://good.test/r"));
    let ssh = "ssh://git@good.test%2f.evil.test/r";
    assert_eq!(server(ssh).asking(ssh, Some("git")), None);
}

#[test]
fn an_address_whose_host_two_readers_could_see_differently_is_refused() {
    for url in [
        "http://github.com%2f.evil.test/r",
        "HTTPS://github.com%2f.evil.test/r",
        "http://github.com?.evil.test/r",
        "http://github.com#.evil.test/r",
        "http://github.com%00.evil.test/r",
        "http://github.com%5c.evil.test/r",
        "http:///github.com/r",
        "http://evil.test%0a/r",
    ] {
        let error = Server::default().set(url).unwrap_err();
        assert!(!error.message().contains(".test"), "{url}: {error}");
    }
    for url in [
        "http://h",
        "https://u:p@h:1/",
        "/a?b",
        "h:r",
        "file:///r",
        "ssh://h/r",
    ] {
        server(url);
    }
}

#[test]
fn a_call_that_is_led_elsewhere_is_made_again_without_a_sign_in() {
    let call = crate::test_backend::call();
    let elsewhere = || {
        let text = "cannot redirect from 'a' to 'b'";
        git2::Error::new(git2::ErrorCode::GenericError, git2::ErrorClass::Net, text)
    };
    let mut rounds = Vec::new();
    let result = reaching(&call, Some("http://a/r"), |server| {
        rounds.push(server.elsewhere);
        if server.elsewhere {
            Ok(7)
        } else {
            Err(elsewhere())
        }
    });
    assert_eq!((result.unwrap(), rounds), (7, vec![false, true]));
    // A cancel in between ends it.
    let result: Result<(), _> = reaching(&call, Some("http://a/r"), |_| {
        call.cancel().cancel();
        Err(elsewhere())
    });
    assert_eq!(result.unwrap_err().code(), git2::ErrorCode::User);
}
