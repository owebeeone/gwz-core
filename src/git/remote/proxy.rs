//! The proxy that Git's configuration names for a remote. libgit2 has a reading of
//! its own, which it does not hand out and which is not Git's: it takes no `*` for a
//! host and no usual port for one that is not written.

use gwz_connect::{Failure, FailureKind, Proxy};
use url::Url;

/// The settings that speak of a proxy, each with the value that counts, as they were
/// when the call began. It may hold passwords, so it is not shown.
#[derive(Clone, Default)]
pub(crate) struct ProxySettings(Vec<(String, String)>);

impl ProxySettings {
    pub(crate) fn read(config: &git2::Config) -> Result<Self, git2::Error> {
        let mut names = Vec::new();
        config.entries(None)?.for_each(|entry| {
            if let Ok(name) = entry.name()
                && (name.starts_with("http.") || name.starts_with("remote."))
                && (name.ends_with(".proxy") || name.ends_with(".proxysslcainfo"))
            {
                names.push(name.to_owned());
            }
        })?;
        let value = |name: String| Ok((config.get_string(&name)?, name));
        let found: Result<Vec<_>, git2::Error> = names.into_iter().map(value).collect();
        Ok(Self(
            found?
                .into_iter()
                .map(|(value, name)| (name, value))
                .collect(),
        ))
    }

    /// The remotes that have a proxy of their own.
    pub(crate) fn remotes(&self) -> impl Iterator<Item = &str> {
        let names = self.0.iter().map(|(name, _)| name);
        names.filter_map(|name| name.strip_prefix("remote.")?.strip_suffix(".proxy"))
    }

    /// `remote.<name>.proxy`, else the best `http.<url>.proxy`, else `http.proxy`,
    /// with what names it. An empty one says "no proxy" and is passed on so.
    pub(crate) fn choose(
        &self,
        remote: &str,
        address: &str,
    ) -> Result<Option<(String, Proxy)>, Failure> {
        let web = |url: &Url| matches!(url.scheme(), "http" | "https");
        let Some(url) = Url::parse(address).ok().filter(web) else {
            return Ok(None);
        };
        let own = format!("remote.{remote}.proxy");
        let own = self.0.iter().find(|(name, _)| *name == own);
        let Some((name, value)) = own.or_else(|| self.best("proxy", &url)) else {
            return Ok(None);
        };
        let authority = self.best("proxysslcainfo", &url);
        if value.to_ascii_lowercase().starts_with("https://")
            && authority.is_some_and(|(_, file)| !file.is_empty())
        {
            let text = "http.proxySSLCAInfo is set, and gwz does not read it: have the system \
                        trust the proxy's certificate, or name it in GIT_SSL_CAINFO, and unset \
                        http.proxySSLCAInfo";
            return Err(Failure::new(FailureKind::BadSetting, text));
        }
        // The key of a setting for one address holds that address, which is not told.
        let scoped = name.starts_with("http.") && name != "http.proxy";
        let named = match scoped {
            true => "http.<url>.proxy".to_owned(),
            false => name.clone(),
        };
        Ok(Some((named, Proxy(value.clone()))))
    }

    /// `http.<url>.<variable>` of the closest URL, else `http.<variable>`.
    fn best(&self, variable: &str, url: &Url) -> Option<&(String, String)> {
        let ranked = self.0.iter().filter_map(|setting| {
            let middle = setting.0.strip_prefix("http.")?.strip_suffix(variable)?;
            let rank = match middle.strip_suffix('.') {
                Some(pattern) => rank(pattern, url)?,
                None if middle.is_empty() => (0, 0, false),
                None => return None,
            };
            Some((rank, setting))
        });
        ranked
            .max_by_key(|(rank, _)| *rank)
            .map(|(_, setting)| setting)
    }
}

/// How closely `pattern` fits `url`, by Git's matching: the same scheme and port, the
/// host label by label with `*` for any one, the path by whole segments, and the user
/// if the pattern has one. A longer host counts before a longer path, then the user.
fn rank(pattern: &str, url: &Url) -> Option<(usize, usize, bool)> {
    let pattern = Url::parse(pattern).ok()?;
    let (wanted, host) = (pattern.host_str()?, url.host_str()?);
    let labels = wanted.split('.').count() == host.split('.').count()
        && std::iter::zip(wanted.split('.'), host.split('.'))
            .all(|(wanted, label)| wanted == "*" || wanted == label);
    let path = pattern.path().trim_end_matches('/');
    let rest = url.path().strip_prefix(path);
    let under = rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    let user = !pattern.username().is_empty();
    let fits = pattern.scheme() == url.scheme()
        && pattern.port_or_known_default() == url.port_or_known_default()
        && labels
        && under
        && (!user || pattern.username() == url.username());
    fits.then_some((wanted.len(), path.len(), user))
}

cfg_if::cfg_if! {
    if #[cfg(test)] {
        mod tests;
    }
}
