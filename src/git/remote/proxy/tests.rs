use std::path::Path;
use std::sync::{Arc, Mutex};

use gwz_connect::{
    CallContext, Choice, Connector, Exchange, Failure, FailureKind, Proxy, Service, Shape,
};
use gwz_git_url::Address;

use super::ProxySettings;
use crate::git::gitbackend::Git2Backend;
use crate::git::{GitRepository, RemoteGit};
use crate::model::ErrorCode;
use crate::test_backend::call;
use crate::test_support::TempDir;

/// The settings of a file that holds `text`.
fn settings(temp: &TempDir, text: &str) -> ProxySettings {
    let file = temp.path().join("config");
    std::fs::write(&file, text).unwrap();
    ProxySettings::read(&git2::Config::open(&file).unwrap()).unwrap()
}

const URL: &str = "https://git.corp.test:8443/team/r.git";

/// What is chosen for `address`, as the key and the value.
fn chosen(settings: &ProxySettings, address: &str) -> Option<(String, String)> {
    let chosen = settings.choose("origin", address).unwrap();
    chosen.map(|(key, proxy)| (key, proxy.0))
}

/// Each row: the settings, the address, and the value that Git 2.52 chooses.
#[test]
fn the_settings_are_chosen_as_git_chooses_them() {
    let temp = TempDir::new("proxy-rules");
    let url = |pattern: &str, value: &str| format!("[http \"{pattern}\"]\n\tproxy = {value}\n");
    let plain = "[http]\n\tproxy = plain\n".to_owned();
    let own = "[remote \"origin\"]\n\tproxy = own\n";
    let exact = url("https://git.corp.test:8443", "host");
    let rows = [
        ("nothing", String::new(), URL, None),
        ("http.proxy", plain.clone(), URL, Some("plain")),
        (
            "remote beats http.proxy",
            plain.clone() + own,
            URL,
            Some("own"),
        ),
        (
            "remote beats http.<url>",
            exact.clone() + own,
            URL,
            Some("own"),
        ),
        (
            "http.<url> beats http.proxy",
            exact.clone() + &plain,
            URL,
            Some("host"),
        ),
        (
            "wildcard",
            url("https://*.corp.test:8443", "any") + &plain,
            URL,
            Some("any"),
        ),
        (
            "a name beats a wildcard",
            exact.clone() + &url("https://*.corp.test:8443", "any"),
            URL,
            Some("host"),
        ),
        (
            "path",
            url("https://git.corp.test:8443/team", "path") + &exact,
            URL,
            Some("path"),
        ),
        (
            "part of a segment",
            url("https://git.corp.test:8443/te", "path") + &plain,
            URL,
            Some("plain"),
        ),
        (
            "other host",
            url("https://else.corp.test:8443", "else") + &plain,
            URL,
            Some("plain"),
        ),
        (
            "other port",
            url("https://git.corp.test", "usual") + &plain,
            URL,
            Some("plain"),
        ),
        (
            "other scheme",
            url("http://git.corp.test:8443", "clear") + &plain,
            URL,
            Some("plain"),
        ),
        (
            "the usual port written",
            url("https://git.corp.test:443", "443"),
            "https://git.corp.test/r",
            Some("443"),
        ),
        (
            "other user",
            url("https://bob@git.corp.test:8443", "bob") + &plain,
            URL,
            Some("plain"),
        ),
        (
            "its user",
            url("https://bob@git.corp.test:8443", "bob") + &exact,
            "https://bob@git.corp.test:8443/r",
            Some("bob"),
        ),
        (
            "empty",
            "[remote \"origin\"]\n\tproxy =\n".to_owned() + &plain,
            URL,
            Some(""),
        ),
        ("another remote's", own.replace("origin", "up"), URL, None),
        ("not a web address", plain, "ssh://git.corp.test/r", None),
    ];
    for (label, text, address, expected) in rows {
        let found = chosen(&settings(&temp, &text), address);
        let value = found.map(|(_, value)| value);
        assert_eq!(value.as_deref(), expected, "{label}");
    }
}

#[test]
fn a_setting_is_named_and_an_address_in_its_name_is_not() {
    let temp = TempDir::new("proxy-names");
    let key = |text: &str| chosen(&settings(&temp, text), URL).unwrap().0;
    assert_eq!(key("[http]\n\tproxy = p\n"), "http.proxy");
    let own = "[remote \"origin\"]\n\tproxy = p\n";
    assert_eq!(key(own), "remote.origin.proxy");
    let scoped = "[http \"https://git.corp.test:8443\"]\n\tproxy = p\n";
    assert_eq!(key(scoped), "http.<url>.proxy");
}

#[test]
fn a_proxy_authority_that_is_not_read_is_not_passed_over() {
    let temp = TempDir::new("proxy-ca");
    let ca = "[http]\n\tproxySSLCAInfo = /some/file\n\tproxy = ";
    let encrypted = settings(&temp, &format!("{ca}https://u:s3cret@p.test\n"));
    let failure = encrypted.choose("origin", URL).unwrap_err();
    assert_eq!(failure.kind(), FailureKind::BadSetting);
    let said = failure.to_string();
    assert!(said.contains("http.proxySSLCAInfo"), "{said}");
    assert!(
        !said.contains("s3cret") && !said.contains("p.test"),
        "{said}"
    );
    // It says nothing about a proxy in the clear.
    let clear = settings(&temp, &format!("{ca}http://p.test\n"));
    assert!(chosen(&clear, URL).is_some());
}

/// Notes the proxy of each open, and refuses.
struct Noting(Mutex<Vec<Option<Proxy>>>);

impl Connector for Noting {
    fn shape(&self, _: &Address) -> Option<Shape> {
        Some(Shape::Requests)
    }

    fn open(
        &self,
        _: &CallContext,
        _: &Address,
        _: Service,
        choice: &Choice,
    ) -> Result<Box<dyn Exchange>, Failure> {
        self.0.lock().unwrap().push(choice.proxy.clone());
        Err(Failure::new(FailureKind::ProxyRefused, "the proxy said no"))
    }
}

/// A member whose configuration holds `settings`.
fn member(path: &Path, settings: &[(&str, &str)]) {
    Git2Backend::new().create_repo(path).unwrap();
    let repo = git2::Repository::open(path).unwrap();
    repo.remote("origin", "http://nowhere.invalid/r.git")
        .unwrap();
    for (name, value) in settings {
        repo.config().unwrap().set_str(name, value).unwrap();
    }
}

#[test]
fn a_member_with_its_own_proxy_hands_it_to_the_connector() {
    let temp = TempDir::new("proxy-members");
    let noting = Arc::new(Noting(Mutex::default()));
    let backend = Git2Backend::new().reaching_remotes_through(noting.clone());
    for (name, settings, key) in [
        (
            "own",
            ("remote.origin.proxy", "http://own.test"),
            "remote.origin.proxy",
        ),
        ("plain", ("http.proxy", "http://plain.test"), "http.proxy"),
        ("off", ("remote.origin.proxy", ""), "remote.origin.proxy"),
    ] {
        let path = temp.path().join(name);
        member(&path, &[settings]);
        let failure = backend.fetch(&call(), &path, "origin").unwrap_err();
        assert_eq!(failure.code, ErrorCode::RemoteUnreachable, "{failure:?}");
        let said = failure.to_string();
        assert!(said.contains(&format!("{key} names")), "{said}");
        assert!(!said.contains(".test"), "{said}");
        let told = noting.0.lock().unwrap().pop().unwrap();
        assert_eq!(
            told.map(|proxy| proxy.0).as_deref(),
            Some(settings.1),
            "{name}"
        );
    }
}
