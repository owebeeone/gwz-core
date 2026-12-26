//! What a helper is asked about, for each form in which libgit2 tells an address.
//! `gwz-cli`'s `sign_in_host` test runs the real commands.

use gwz_connect::Redirects;

use super::*;

fn repository() -> (tempfile::TempDir, git2::Repository) {
    let folder = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init(folder.path()).unwrap();
    (folder, repo)
}

fn server(url: &str) -> Server {
    let server = Server::default();
    server.set(&repository().1, url).unwrap();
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
}

#[test]
fn an_address_whose_host_two_readers_could_see_differently_is_refused() {
    let (_folder, repo) = repository();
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
        let error = Server::default().set(&repo, url).unwrap_err();
        assert!(!error.message().contains(".test"), "{url}: {error}");
    }
    for url in ["http://h", "https://u:p@h:1/", "/a?b", "file:///r"] {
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
    let (_folder, repo) = repository();
    let backend = Git2Backend::new();
    let (address, url) = (Some(&repo), "http://a/r");
    let mut rounds = Vec::new();
    let result = reaching(&backend, &call, address, url, |server| {
        rounds.push(server.elsewhere);
        if server.elsewhere {
            Ok(7)
        } else {
            Err(elsewhere())
        }
    });
    assert_eq!((result.unwrap(), rounds), (7, vec![false, true]));
    for (value, expected) in [("Initial", 2), ("yes", 2), ("0", 1), ("maybe", 1)] {
        let mut config = repo.config().unwrap();
        config.set_str("http.followRedirects", value).unwrap();
        let mut rounds = 0;
        let result: Result<(), _> = reaching(&backend, &call, address, url, |_| {
            rounds += 1;
            Err(elsewhere())
        });
        assert!(leads_elsewhere(&result.unwrap_err(), "a"));
        assert_eq!(rounds, expected, "{value}");
    }
    let mut config = repo.config().unwrap();
    config.remove("http.followRedirects").unwrap();
    // A cancel in between ends it.
    let result: Result<(), _> = reaching(&backend, &call, address, url, |_| {
        call.cancel().cancel();
        Err(elsewhere())
    });
    assert_eq!(result.unwrap_err().code(), git2::ErrorCode::User);
}

#[test]
fn a_call_that_is_led_elsewhere_has_no_user_in_its_address() {
    let (_folder, repo) = repository();
    let url = "https://u:p@good.test/r.git";
    let bare = "https://good.test/r.git";
    let mut server = server(url);
    let named = repo.remote("a.b", url).unwrap();
    assert!(server.unsigned(&repo, &named, url).unwrap().is_none());
    server.elsewhere = true;
    // A rule that would put them back.
    let mut config = repo.config().unwrap();
    for rule in ["insteadOf", "pushInsteadOf"] {
        let name = format!("url.https://u:p@good.test/.{rule}");
        config.set_str(&name, "https://good.test/").unwrap();
    }
    let settings = std::fs::read(repo.path().join("config")).unwrap();
    let made = server.create(&repo, "new", bare).unwrap();
    assert_eq!(made.url().unwrap(), bare);
    let kept = std::fs::read_to_string(repo.path().join("config")).unwrap();
    assert!(kept.starts_with(std::str::from_utf8(&settings).unwrap()));
    assert!(!kept.contains(STAND_IN));
    let anonymous = repo.remote_anonymous(url).unwrap();
    for remote in [named, anonymous] {
        let (_settings, unsigned) = server.unsigned(&repo, &remote, url).unwrap().unwrap();
        assert_eq!(unsigned.url().unwrap(), bare);
        assert_eq!(unsigned.pushurl().unwrap().unwrap_or(bare), bare);
        assert_eq!(unsigned.name().unwrap(), remote.name().unwrap());
        assert!(server.unsigned(&repo, &unsigned, bare).unwrap().is_none());
    }
    let kept = git2::Repository::open(repo.path()).unwrap();
    assert_eq!(kept.find_remote("a.b").unwrap().url().unwrap(), url);
}

/// The question about an address written as `url`, told as `told`.
fn asked(url: &str, told: &str, user: Option<&str>) -> Option<String> {
    server(url).asking(told, user)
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
    ] {
        let url = "https://EXAMPLE.com/";
        // The user goes beside the address and not in it, and a password nowhere.
        let (scheme, rest) = told.split_once("://").unwrap();
        let (server, path) = rest.split_once('/').unwrap();
        let host = server.rsplit('@').next().unwrap();
        let expected = format!("{scheme}://{host}/{path}");
        assert_eq!(asked(url, told, user), Some(expected));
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
    ] {
        assert_eq!(asked(url, told, user), None, "{told}");
    }
    let coded = asked("https://bücher.example/", "https://bücher.example/a", None);
    assert!(coded.is_some());
}

#[test]
fn only_a_call_that_is_led_elsewhere_loses_the_sign_in_in_its_address() {
    let mut server = Server::default();
    assert_eq!(server.bare("https://u:p@h.test/a").unwrap(), None);
    server.elsewhere = true;
    for (url, unsigned) in [
        ("https://u:p@h.test:1/a@b", Some("https://h.test:1/a@b")),
        ("HTTP://u@[2001:db8::1]/a", Some("HTTP://[2001:db8::1]/a")),
        ("https://h.test/u@b", None),
    ] {
        assert_eq!(server.bare(url).unwrap().as_deref(), unsigned, "{url}");
    }
}

/// macOS reads the first number as 12.0.0.5, others as 10.0.0.5.
#[test]
fn a_number_is_a_host_only_as_everybody_writes_it() {
    let (_folder, repo) = repository();
    for host in ["012.0.0.5", "10.5", "0xa.0.0.5", "167772165", "10.0.0.5."] {
        let url = format!("https://{host}/a");
        assert!(Server::default().set(&repo, &url).is_err(), "{host}");
    }
    for host in ["10.0.0.5", "[::1]", "[0::1]", "10.example", "example.com."] {
        server(&format!("https://{host}/a"));
    }
}

/// Notes the proxy of a call and what it says about redirects, and refuses it.
struct Noting(std::sync::Mutex<Vec<(Option<String>, Redirects)>>);

impl Connector for Noting {
    fn shape(&self, _: &Address) -> Option<Shape> {
        Some(Shape::Requests)
    }

    fn open(
        &self,
        _: &CallContext,
        _: &Address,
        _: gwz_connect::Service,
        choice: &gwz_connect::Choice,
    ) -> Result<Box<dyn gwz_connect::Exchange>, gwz_connect::Failure> {
        let proxy = choice.proxy.as_ref().map(|proxy| proxy.0.clone());
        self.0.lock().unwrap().push((proxy, choice.redirects));
        let kind = gwz_connect::FailureKind::Unreachable;
        Err(gwz_connect::Failure::new(kind, "not today"))
    }
}

/// What a connector is told by a clone whose repository alone has these settings, as with
/// `includeIf "gitdir:..."`, which says nothing before there is a repository.
fn told_by_a_clone(settings: &[(&str, &str)]) -> Vec<(Option<String>, Redirects)> {
    let noting = Arc::new(Noting(Default::default()));
    let backend = Git2Backend::new().reaching_remotes_through(noting.clone());
    let call = crate::test_backend::call();
    let (_folder, repo) = repository();
    let url = "https://git.invalid/r.git";
    let operation = crate::TransportOperation::Clone;
    let attempt = backend
        .observations
        .begin(repo.path(), "origin", operation, None);
    let result = reaching(&backend, &call, None, url, |server| {
        let mut options = super::super::fetch_options_with_progress(
            &call, &backend, None, &attempt, server, None,
        );
        let mut config = repo.config()?;
        for (name, value) in settings {
            config.set_str(name, value)?;
        }
        let mut remote = server.create(&repo, "origin", url)?;
        remote.fetch(&["main"], Some(&mut options), None)
    });
    assert!(result.is_err());
    noting.0.lock().unwrap().clone()
}

#[test]
fn a_clone_uses_the_proxy_that_only_its_new_repository_knows() {
    let told = told_by_a_clone(&[("http.proxy", "http://inside.test")]);
    let proxy = Some("http://inside.test".to_owned());
    assert_eq!(told, [(proxy, Redirects::Follow)]);
}

#[test]
fn a_connector_is_told_whether_to_follow_a_redirect() {
    use Redirects::{Follow, Refuse};
    for (value, expected) in [
        ("initial", Follow),
        ("Initial", Follow),
        ("true", Follow),
        ("yes", Follow),
        ("false", Refuse),
        ("0", Refuse),
        ("maybe", Refuse),
    ] {
        let told = told_by_a_clone(&[("http.followRedirects", value)]);
        assert_eq!(told, [(None, expected)], "{value}");
    }
}

/// It follows them itself, and signs in nowhere else.
#[test]
fn a_call_through_a_connector_is_not_made_again_where_it_is_led() {
    let backend = Git2Backend::new().reaching_remotes_through(Arc::new(Noting(Default::default())));
    let call = crate::test_backend::call();
    let (_folder, repo) = repository();
    let mut rounds = 0;
    let result: Result<(), _> = reaching(&backend, &call, Some(&repo), "http://a/r", |_| {
        rounds += 1;
        let text = "cannot redirect from 'a' to 'b'";
        let (code, class) = (git2::ErrorCode::GenericError, git2::ErrorClass::Net);
        Err(git2::Error::new(code, class, text))
    });
    assert!(leads_elsewhere(&result.unwrap_err(), "a"));
    assert_eq!(rounds, 1);
}
