//! What a helper is asked about, for each form in which libgit2 tells an address.
//! `gwz-cli`'s `sign_in_host` test runs the real commands.

use super::*;

/// The question about an address written as `url`, told as `told`.
fn asked(url: &str, told: &str, user: Option<&str>) -> Option<String> {
    let server = Server::default();
    assert_eq!(server.take(url).unwrap(), None, "{url}");
    server.question(told, user).map(|(address, _)| address)
}

#[test]
fn an_address_is_asked_about_as_it_is_told_where_everybody_reads_it_alike() {
    for (told, user) in [
        ("https://example.com/a.git", None),
        ("https://example.com:8443/a@b/c?d=e", None),
        ("https://me@example.com/a.git", Some("me")),
        ("https://me@b.c@example.com/a.git", Some("me@b.c")),
        ("https://me:p@ss@example.com/a.git", Some("me")),
        // As WinHTTP tells it.
        ("https://me%40b.c@example.com/a.git", Some("me@b.c")),
        // From here on not HTTP.
        ("ssh://me@example.com:22/a.git", Some("me")),
        ("ssh://me@10.0.0.1/a.git", Some("me")),
        ("ssh://me@010.0.0.1/a.git", Some("me")),
    ] {
        let url = if told.starts_with("https") {
            "https://EXAMPLE.com/"
        } else {
            told
        };
        assert_eq!(asked(url, told, user).as_deref(), Some(told));
    }
}

#[test]
fn what_stands_before_the_host_is_left_out_where_it_could_be_read_as_one() {
    let url = "https://example.com/";
    for (told, user) in [
        ("https://github.com/@example.com:1/a", Some("github.com/")),
        ("https://github.com#@example.com:1/a", Some("github.com#")),
        ("https://github.com?@example.com:1/a", Some("github.com?")),
        ("https://github.com\\@example.com:1/a", Some("github.com\\")),
        ("https://x:@github.com/@example.com:1/a", Some("x")),
        (
            "https://x@example.com:9/@example.com:1/a",
            Some("x@example.com:9/"),
        ),
    ] {
        let address = asked(url, told, user);
        assert_eq!(
            address.as_deref(),
            Some("https://example.com:1/a"),
            "{told}"
        );
    }
    for (url, told) in [
        ("ssh://github.com#@example.com/a", "ssh://example.com/a"),
        ("git@example.com:a/b.git", "ssh://example.com/a/b.git"),
        ("example.com:a", "ssh://example.com/a"),
    ] {
        assert_eq!(asked(url, url, Some("git")).as_deref(), Some(told));
    }
    let six = asked("http://[::1]:80/a", "http://::1:81/a", None);
    assert_eq!(six.as_deref(), Some("http://[::1]:81/a"));
}

#[test]
fn nothing_is_asked_where_the_host_is_not_certain() {
    let url = "https://example.com/";
    for (url, told, user) in [
        // In two places.
        (url, "https://x:@example.com:9/@example.com/a", Some("x")),
        // Another host, or none.
        (url, "https://github.com/a", None),
        (url, "https://example.com.evil.test/a", None),
        (url, "https://example.com", Some("x")),
        // A line of its own.
        (
            url,
            "https://x\nhost=github.com@example.com/a",
            Some("x\nhost=github.com"),
        ),
        ("https://ｇithub.com/", "https://ｇithub.com/a", None),
        (
            "ssh://github.com%2f.evil.test/a",
            "ssh://github.com%2f.evil.test/a",
            None,
        ),
        (
            "ssh://github.com?.evil.test/a",
            "ssh://github.com?.evil.test/a",
            None,
        ),
        (
            "a@github.com@evil.test:a",
            "a@github.com@evil.test:a",
            Some("a"),
        ),
        ("[example.com:22]:a", "[example.com:22]:a", Some("git")),
    ] {
        assert_eq!(asked(url, told, user), None, "{told}");
    }
    let coded = asked("https://bücher.example/", "https://bücher.example/a", None);
    assert!(coded.is_some());
}

#[test]
fn only_a_call_that_is_led_elsewhere_loses_the_sign_in_in_its_address() {
    let server = Server {
        elsewhere: true,
        ..Server::default()
    };
    for (url, unsigned) in [
        ("https://u:p@h.test:1/a@b", Some("https://h.test:1/a@b")),
        ("HTTP://u@[2001:db8::1]/a", Some("HTTP://[2001:db8::1]/a")),
        ("https://h.test/u@b", None),
        ("ssh://u:p@h/a", None),
        ("u@h:a", None),
        ("/a/b@c", None),
        ("C:\\a", None),
    ] {
        assert_eq!(server.take(url).unwrap().as_deref(), unsigned, "{url}");
    }
}

/// macOS reads the first number as 12.0.0.5, others as 10.0.0.5.
#[test]
fn a_number_is_a_host_only_as_everybody_writes_it() {
    for host in ["012.0.0.5", "10.5", "0xa.0.0.5", "167772165", "10.0.0.5."] {
        let server = Server::default();
        assert!(server.take(&format!("https://{host}/a")).is_err(), "{host}");
    }
    for host in ["10.0.0.5", "[::1]", "[0::1]", "10.example", "example.com."] {
        let server = Server::default();
        assert!(server.take(&format!("https://{host}/a")).is_ok(), "{host}");
    }
}
