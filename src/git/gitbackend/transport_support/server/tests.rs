//! What a connector is told, and what is refused without one.

use gwz_connect::CallContext;

use super::*;

fn repository() -> (tempfile::TempDir, git2::Repository) {
    let folder = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init(folder.path()).unwrap();
    (folder, repo)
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
    let result = reaching(&backend, None, url, |server| {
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

#[test]
fn an_address_that_nobody_serves_is_refused_before_anything_is_contacted() {
    let backend = Git2Backend::new();
    let (folder, repo) = repository();
    let reach = |url: &str| {
        let mut begun = false;
        let result = reaching(&backend, Some(&repo), url, |_| {
            begun = true;
            Ok(())
        });
        assert_eq!(begun, result.is_ok(), "{url}");
        result.err()
    };
    for (url, cause) in [
        ("ssh://h.test/r", "needs SSH"),
        ("h.test:r", "needs SSH"),
        ("https://u:marker@h.test/r", "needs HTTPS or HTTP"),
        ("HTTP://h.test/r", "needs HTTPS or HTTP"),
        ("git://h.test/r", "does not use git://"),
        ("ftp://h.test/r", "cannot reach this kind of address"),
        ("ext::sh -c marker", "cannot reach this kind of address"),
        ("https://h.test:marker/r", "port"),
    ] {
        let error = reach(url).expect(url);
        assert_eq!(error.code(), git2::ErrorCode::InvalidSpec, "{url}");
        assert!(error.message().contains(cause), "{url}: {error}");
        assert!(!error.message().contains("marker"), "{url}: {error}");
        assert!(!error.message().contains("h.test"), "{url}: {error}");
    }
    let here = folder.path().to_str().unwrap();
    for url in [here, "file:///no/such", "/no/such"] {
        assert!(reach(url).is_none(), "{url}");
    }
}
