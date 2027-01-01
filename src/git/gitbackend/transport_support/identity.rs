//! One resolver for invocation and repository-local SSH identity selection.

use super::server::redirects;
use crate::git::remote::proxy::ProxySettings;
use crate::model::{ErrorCode, ModelError, ModelResult};
use gwz_connect::Choice;
use gwz_git_url::{Kind, Platform, Problem};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

type ResolutionKey = (Option<PathBuf>, Option<String>, String);
type Resolutions = BTreeMap<ResolutionKey, Option<SelectedIdentity>>;

#[derive(Clone, Debug, Default)]
pub(crate) struct Selection {
    default: Option<PathBuf>,
    remotes: BTreeMap<String, PathBuf>,
    resolved: Option<Arc<Mutex<Resolutions>>>,
}

// Backend equality describes configured authority, not observations made while
// executing an operation. Clones within one operation share its frozen choices.
impl PartialEq for Selection {
    fn eq(&self, other: &Self) -> bool {
        self.default == other.default && self.remotes == other.remotes
    }
}
impl Eq for Selection {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Source {
    InvocationRemote,
    InvocationDefault,
    LocalConfiguration,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SelectedIdentity {
    pub path: PathBuf,
    pub source: Source,
}

pub(crate) fn has_options(options: Option<&crate::TransportOptions>) -> bool {
    options.is_some_and(|options| {
        options.default_identity.is_some() || !options.remote_identities.is_empty()
    })
}

impl Selection {
    pub(crate) fn from_options(
        start: &Path,
        home: Option<&Path>,
        options: &crate::TransportOptions,
    ) -> ModelResult<Self> {
        let default = options
            .default_identity
            .as_deref()
            .map(|path| resolve_path(start, home, path))
            .transpose()?;
        let mut remotes = BTreeMap::new();
        for entry in &options.remote_identities {
            if entry.remote.trim().is_empty()
                || !git2::Reference::is_valid_name(&format!("refs/remotes/{}/HEAD", entry.remote))
            {
                return Err(invalid("invalid remote name in SSH identity override"));
            }
            if remotes
                .insert(
                    entry.remote.clone(),
                    resolve_path(start, home, &entry.private_key_path)?,
                )
                .is_some()
            {
                return Err(invalid("duplicate remote SSH identity override"));
            }
        }
        Ok(Self {
            default,
            remotes,
            resolved: Some(Arc::new(Mutex::new(BTreeMap::new()))),
        })
    }

    pub(crate) fn validate_remote_names(&self, names: &[String]) -> ModelResult<()> {
        if let Some(name) = self.remotes.keys().find(|name| !names.contains(name)) {
            return Err(invalid(format!(
                "SSH identity override names unused remote {name}"
            )));
        }
        Ok(())
    }

    pub(crate) fn remote_names(&self) -> impl Iterator<Item = &String> {
        self.remotes.keys()
    }

    pub(crate) fn files(&self) -> impl Iterator<Item = &PathBuf> {
        self.default.iter().chain(self.remotes.values())
    }

    pub(crate) fn validate_files(&self, of_client: &[PathBuf]) -> ModelResult<()> {
        for path in self.files() {
            validate_file(path, of_client)?;
        }
        Ok(())
    }

    pub(crate) fn resolve(
        &self,
        remote: Option<&str>,
        configured: Option<&Path>,
    ) -> Option<SelectedIdentity> {
        if let Some(path) = remote.and_then(|name| self.remotes.get(name)) {
            return Some(SelectedIdentity {
                path: path.clone(),
                source: Source::InvocationRemote,
            });
        }
        if let Some(path) = &self.default {
            return Some(SelectedIdentity {
                path: path.clone(),
                source: Source::InvocationDefault,
            });
        }
        configured.map(|path| SelectedIdentity {
            path: path.to_owned(),
            source: Source::LocalConfiguration,
        })
    }
}

/// `~/` stands for the home folder that the program has given.
pub(crate) fn resolve_path(start: &Path, home: Option<&Path>, path: &str) -> ModelResult<PathBuf> {
    if path.trim().is_empty() || path.contains('\0') {
        return Err(invalid("SSH identity requires a nonempty file path"));
    }
    let path = if path == "~" || path.starts_with("~/") {
        home.ok_or_else(|| invalid("cannot resolve home directory for SSH identity"))?
            .join(path.strip_prefix("~/").unwrap_or(""))
    } else if path.starts_with('~') {
        return Err(invalid("SSH identity supports ~/ paths, not ~user paths"));
    } else {
        start.join(path)
    };
    std::path::absolute(path).map_err(|_| invalid("cannot resolve SSH identity path"))
}

/// Whether the key at `path` can be used. One that this process has no right to read can
/// be, if it is `of_client`: see [`keys_of_client`](super::super::Git2Backend::keys_of_client).
pub(crate) fn validate_file(path: &Path, of_client: &[PathBuf]) -> ModelResult<()> {
    match readable(path) {
        Ok(true) => Ok(()),
        Err(error)
            if error.kind() == ErrorKind::PermissionDenied
                && of_client.iter().any(|known| known == path) =>
        {
            Ok(())
        }
        _ => Err(unavailable()),
    }
}

/// Whether `path` is a regular file that this process can open. Reads no private-key bytes.
fn readable(path: &Path) -> std::io::Result<bool> {
    if !std::fs::metadata(path)?.is_file() {
        return Ok(false);
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    Ok(options.open(path)?.metadata()?.is_file())
}

pub(crate) fn for_remote(
    backend: &super::super::Git2Backend,
    repo: Option<&git2::Repository>,
    remote: Option<&str>,
    url: &str,
) -> ModelResult<Option<SelectedIdentity>> {
    let key = (
        repo.map(|repo| repo.path().to_path_buf()),
        remote.map(str::to_owned),
        url.to_owned(),
    );
    if let Some(cache) = &backend.identities.resolved {
        let mut cache = cache.lock().map_err(|_| {
            ModelError::new(
                ErrorCode::InternalError,
                "identity resolution lock poisoned",
            )
        })?;
        if let Some(identity) = cache.get(&key) {
            if let Some(identity) = identity {
                validate_file(&identity.path, &backend.keys_of_client)?;
            }
            return Ok(identity.clone());
        }
        let identity = resolve_remote(backend, repo, remote, url)?;
        cache.insert(key, identity.clone());
        return Ok(identity);
    }
    resolve_remote(backend, repo, remote, url)
}

/// What the settings say for a connector, as they were when they were read.
pub(crate) struct Network {
    proxies: ProxySettings,
    redirects: gwz_connect::Redirects,
}

impl Network {
    pub(crate) fn read(config: &git2::Config) -> Result<Self, git2::Error> {
        Ok(Self {
            proxies: ProxySettings::read(config)?,
            redirects: redirects(config)?,
        })
    }

    /// The remotes that have settings of their own.
    pub(crate) fn remotes(&self) -> impl Iterator<Item = &str> {
        self.proxies.remotes()
    }

    /// What a connector is told about `url`, the address of `remote` in `repo` or in a
    /// repository that is about to be cloned; or why the settings cannot be used.
    pub(crate) fn choice(
        &self,
        backend: &super::super::Git2Backend,
        repo: Option<&git2::Repository>,
        remote: &str,
        url: &str,
    ) -> Result<Choice, String> {
        let identity =
            for_remote(backend, repo, Some(remote), url).map_err(|error| error.message)?;
        let proxy = self.proxies.choose(remote, url);
        Ok(Choice {
            identity: identity.map(|identity| identity.path),
            per_host: backend.per_host,
            proxy: proxy
                .map_err(|failure| failure.to_string())?
                .map(|(_, proxy)| proxy),
            redirects: self.redirects,
        })
    }
}

fn resolve_remote(
    backend: &super::super::Git2Backend,
    repo: Option<&git2::Repository>,
    remote: Option<&str>,
    url: &str,
) -> ModelResult<Option<SelectedIdentity>> {
    let address = gwz_git_url::parse(url, Platform::native());
    // A path that is not UTF-8 is refused, not handed to the ambient agent.
    if let Kind::Invalid(problem @ Problem::BadEncoding) = address.kind() {
        return Err(invalid(problem.to_string()));
    }
    if !matches!(address.kind(), Kind::Scp | Kind::Ssh) {
        if remote.is_some_and(|remote| backend.identities.remotes.contains_key(remote)) {
            return Err(invalid(
                "a per-remote SSH identity override names a non-SSH destination; use --identity PATH, which non-SSH destinations ignore, or no override for that remote",
            ));
        }
        // An invocation-wide SSH default does not change HTTPS authentication.
        return Ok(None);
    }
    let invocation = backend.identities.resolve(remote, None);
    let configured = match (invocation.is_none(), repo, remote) {
        (true, Some(repo), Some(remote)) => {
            let config = repo.config().map_err(crate::git::git_error)?;
            let local = config
                .open_level(git2::ConfigLevel::Local)
                .map_err(crate::git::git_error)?;
            match local.get_string(&format!("remote.{remote}.gwzSshIdentity")) {
                Ok(value) => {
                    let start = repo.workdir().unwrap_or(repo.path());
                    Some(resolve_path(start, backend.home.as_deref(), &value)?)
                }
                Err(error) if error.code() == git2::ErrorCode::NotFound => None,
                Err(error) => return Err(crate::git::git_error(error)),
            }
        }
        _ => None,
    };
    let identity = invocation.or_else(|| backend.identities.resolve(remote, configured.as_deref()));
    if let Some(identity) = &identity {
        validate_file(&identity.path, &backend.keys_of_client)?;
    }
    Ok(identity)
}

fn unavailable() -> ModelError {
    ModelError::new(
        ErrorCode::PermissionDenied,
        "selected SSH identity is unavailable or not a regular file; no agent fallback was attempted",
    )
}

pub(crate) fn configured_identity(path: &Path, remote: &str) -> ModelResult<Option<String>> {
    let repo = super::super::open_repo(path)?;
    crate::git::find_remote(&repo, remote)?;
    let local = repo
        .config()
        .map_err(crate::git::git_error)?
        .open_level(git2::ConfigLevel::Local)
        .map_err(crate::git::git_error)?;
    match local.get_string(&format!("remote.{remote}.gwzSshIdentity")) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.code() == git2::ErrorCode::NotFound => Ok(None),
        Err(error) => Err(crate::git::git_error(error)),
    }
}

pub(crate) fn set_configured_identity(
    path: &Path,
    remote: &str,
    value: Option<&str>,
) -> ModelResult<()> {
    let repo = super::super::open_repo(path)?;
    crate::git::find_remote(&repo, remote)?;
    let mut local = repo
        .config()
        .map_err(crate::git::git_error)?
        .open_level(git2::ConfigLevel::Local)
        .map_err(crate::git::git_error)?;
    let key = format!("remote.{remote}.gwzSshIdentity");
    match value {
        Some(value) => local.set_str(&key, value).map_err(crate::git::git_error),
        None => match local.remove(&key) {
            Ok(()) => Ok(()),
            Err(error) if error.code() == git2::ErrorCode::NotFound => Ok(()),
            Err(error) => Err(crate::git::git_error(error)),
        },
    }
}
fn invalid(message: impl Into<String>) -> ModelError {
    ModelError::new(ErrorCode::InvalidRequest, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    cfg_if::cfg_if! {
        if #[cfg(unix)] {
            #[test]
            fn a_key_that_only_the_client_can_read_is_left_to_it() {
                use std::os::unix::fs::PermissionsExt;
                let temp = tempfile::tempdir().unwrap();
                let (folder, missing) = (temp.path().join("closed"), temp.path().join("missing"));
                let key = folder.join("key");
                std::fs::create_dir(&folder).unwrap();
                std::fs::write(&key, "fixture").unwrap();
                std::fs::set_permissions(&folder, PermissionsExt::from_mode(0o000)).unwrap();
                // Root can read it all the same.
                let closed = std::fs::metadata(&key).is_err();
                let here = validate_file(&key, std::slice::from_ref(&missing));
                let there = validate_file(&key, std::slice::from_ref(&key));
                std::fs::set_permissions(&folder, PermissionsExt::from_mode(0o700)).unwrap();
                assert_eq!(here.is_err(), closed);
                there.unwrap();
                for path in [missing, folder] {
                    validate_file(&path, std::slice::from_ref(&path)).unwrap_err();
                }
            }
        }
    }

    #[test]
    fn operation_identity_is_frozen_and_scopes_do_not_share_configured_keys() {
        use crate::git::{Git2Backend, GitBackend};
        let temp = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(temp.path()).unwrap();
        let a = temp.path().join("key-a");
        let b = temp.path().join("key-b");
        std::fs::write(&a, "fixture a").unwrap();
        std::fs::write(&b, "fixture b").unwrap();
        repo.config()
            .unwrap()
            .set_str("remote.origin.gwzSshIdentity", a.to_str().unwrap())
            .unwrap();
        let base = Git2Backend::new();
        let scoped_a = base
            .with_transport(temp.path(), &Default::default())
            .unwrap();
        let backend_a = scoped_a.as_ref().unwrap_or(&base);
        let url = "ssh://git@example.invalid/repo";
        assert_eq!(
            for_remote(backend_a, Some(&repo), Some("origin"), url)
                .unwrap()
                .unwrap()
                .path,
            a
        );
        repo.config()
            .unwrap()
            .set_str("remote.origin.gwzSshIdentity", b.to_str().unwrap())
            .unwrap();
        assert_eq!(
            for_remote(backend_a, Some(&repo), Some("origin"), url)
                .unwrap()
                .unwrap()
                .path,
            a
        );
        let scoped_b = base
            .with_transport(temp.path(), &Default::default())
            .unwrap();
        assert_eq!(
            for_remote(
                scoped_b.as_ref().unwrap_or(&base),
                Some(&repo),
                Some("origin"),
                url
            )
            .unwrap()
            .unwrap()
            .path,
            b
        );
    }

    #[test]
    fn invocation_identity_beats_invalid_local_config_and_leaves_https_helpers_unchanged() {
        use crate::git::{Git2Backend, GitBackend};
        let temp = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(temp.path()).unwrap();
        repo.config()
            .unwrap()
            .set_str("remote.origin.gwzSshIdentity", "")
            .unwrap();
        std::fs::write(
            temp.path().join("key"),
            "fixture: only local selection is tested",
        )
        .unwrap();
        let backend = Git2Backend::new()
            .with_transport(
                temp.path(),
                &crate::RequestMeta {
                    transport: Some(crate::TransportOptions {
                        default_identity: Some("key".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap()
            .unwrap();
        let identity = for_remote(
            &backend,
            Some(&repo),
            Some("origin"),
            "ssh://git@example.invalid/repo",
        )
        .unwrap()
        .unwrap();
        assert_eq!(identity.source, Source::InvocationDefault);
        assert!(
            for_remote(
                &backend,
                Some(&repo),
                Some("origin"),
                "https://example.invalid/repo"
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn a_tilde_is_the_home_folder_that_the_program_gives() {
        let (start, home) = (Path::new("/start"), Some(Path::new("/home/me")));
        let absolute = |path| std::path::absolute(path).unwrap();
        let resolved = |home, path| resolve_path(start, home, path);
        let expected = absolute("/home/me/.ssh/id");
        assert_eq!(resolved(home, "~/.ssh/id").unwrap(), expected);
        assert_eq!(resolved(None, "id").unwrap(), absolute("/start/id"));
        for (home, path) in [(None, "~/.ssh/id"), (home, "~you/id")] {
            assert!(resolved(home, path).is_err(), "{path}");
        }
    }

    #[test]
    fn explicit_precedence_and_equals_in_paths_are_preserved() {
        let temp = tempfile::tempdir().unwrap();
        let options = crate::TransportOptions {
            url_scheme: None,
            default_identity: Some("default=key".into()),
            remote_identities: vec![crate::RemoteSshIdentity {
                remote: "origin".into(),
                private_key_path: "specific=key".into(),
            }],
        };
        let selection = Selection::from_options(temp.path(), None, &options).unwrap();
        let local = temp.path().join("configured");
        assert_eq!(
            selection
                .resolve(Some("origin"), Some(&local))
                .unwrap()
                .path,
            temp.path().join("specific=key")
        );
        assert_eq!(
            selection
                .resolve(Some("upstream"), Some(&local))
                .unwrap()
                .path,
            temp.path().join("default=key")
        );
        assert_eq!(
            Selection::default()
                .resolve(Some("origin"), Some(&local))
                .unwrap()
                .path,
            local
        );
        assert!(Selection::default().resolve(Some("origin"), None).is_none());
    }

    #[test]
    fn duplicate_empty_and_unknown_overrides_refuse() {
        let temp = tempfile::tempdir().unwrap();
        let entry = crate::RemoteSshIdentity {
            remote: "origin".into(),
            private_key_path: "key".into(),
        };
        let mut options = crate::TransportOptions {
            url_scheme: None,
            default_identity: None,
            remote_identities: vec![entry.clone(), entry.clone()],
        };
        assert!(Selection::from_options(temp.path(), None, &options).is_err());
        options.remote_identities = vec![entry];
        options.default_identity = Some("".into());
        assert!(Selection::from_options(temp.path(), None, &options).is_err());
        options.default_identity = None;
        let selection = Selection::from_options(temp.path(), None, &options).unwrap();
        assert!(
            selection
                .validate_remote_names(&["upstream".into()])
                .is_err()
        );
        selection
            .validate_remote_names(&["origin".into(), "origin".into()])
            .unwrap();
    }

    #[test]
    fn a_per_remote_override_needs_an_ssh_destination() {
        let mut backend = super::super::super::Git2Backend::default();
        let missing = "/nonexistent/key".into();
        backend.identities.remotes.insert("origin".into(), missing);
        for (url, expected) in [
            // SSH: the selected (missing) identity file is reached for.
            ("git+ssh://h/r", "unavailable"),
            ("u@h:r", "unavailable"),
            ("https://h/r", "non-SSH"),
            ("h::r", "non-SSH"),
            ("ssh://h/%ff", "not UTF-8"),
        ] {
            let error = resolve_remote(&backend, None, Some("origin"), url).unwrap_err();
            assert!(error.message.contains(expected), "{url}: {}", error.message);
        }
    }
}
