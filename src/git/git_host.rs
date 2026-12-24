/// The remote host a git URL names, for per-host connection limiting; `None`
/// for local paths and for text with no usable host (which the caller bounds
/// only by the global concurrency ceiling). Lowercase, without brackets.
pub fn git_host(url: &str) -> Option<String> {
    gwz_git_url::parse(url, gwz_git_url::Platform::native())
        .host()
        .map(str::to_owned)
}
