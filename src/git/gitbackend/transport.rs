use super::repository_support::{open_repo, pin_creation_time_filter_neutralization};
use super::transport_support::{
    fetch_options_with_progress, identity, remote_callbacks, remote_fetch_options,
    remote_push_options, server::reaching,
};
use super::*;

pub(super) fn clone_repo(
    backend: &Git2Backend,
    url: &str,
    path: &Path,
) -> ModelResult<GitCloneResult> {
    backend.clone_repo_with_progress(url, path, &|_progress| {})
}

pub(super) fn clone_repo_with_progress(
    backend: &Git2Backend,
    url: &str,
    path: &Path,
    progress: &dyn Fn(crate::GitTransferProgress),
) -> ModelResult<GitCloneResult> {
    clone_repo_named(backend, url, path, "origin", progress)
}

pub(super) fn clone_repo_named(
    backend: &Git2Backend,
    url: &str,
    path: &Path,
    remote: &str,
    progress: &dyn Fn(crate::GitTransferProgress),
) -> ModelResult<GitCloneResult> {
    ensure_clone_target_is_empty(path)?;
    // Creation-time filter neutralization (Decision 1 Option B), clone edge:
    // this is the single production clone funnel, and `RepoBuilder::clone`
    // materializes the initial worktree itself — so the initial checkout runs
    // with content filters DISABLED (blob bytes verbatim; the strategy stays
    // the clone default, SAFE) and the repo-local pins land immediately
    // after, before anything else can materialize files. Invariant: no file
    // is ever written through a smudge filter into a gwz-created repository.
    let identity = identity::for_remote(backend, None, Some(remote), url)?;
    let attempt = backend.observations.begin(
        path,
        remote,
        crate::TransportOperation::Clone,
        identity.as_ref(),
    );
    let failure = |error| clone_error(url, error);
    let repo = reaching(failure, |server| {
        let mut checkout = git2::build::CheckoutBuilder::new();
        checkout.disable_filters(true);
        let mut builder = git2::build::RepoBuilder::new();
        builder.remote_create(|repo, _default_name, url| server.create(repo, remote, url));
        builder.with_checkout(checkout);
        builder.fetch_options(fetch_options_with_progress(
            backend.credential_helpers,
            identity.clone(),
            Some(attempt.clone()),
            server,
            Some(progress),
        ));
        builder.clone(url, path)
    })?;
    attempt.succeeded();
    pin_creation_time_filter_neutralization(&repo)?;
    Ok(GitCloneResult {
        path: path.to_path_buf(),
        head: backend.head(path)?,
    })
}

pub(super) fn fetch(
    backend: &Git2Backend,
    path: &Path,
    remote: &str,
) -> ModelResult<GitFetchResult> {
    let repo = open_repo(path)?;
    let mut remote_handle = find_remote(&repo, remote)?;
    let identity = identity::for_remote(
        backend,
        Some(&repo),
        Some(remote),
        remote_handle.url().map_err(git_error)?,
    )?;
    let refspecs: [&str; 0] = [];
    let attempt = backend.observations.begin(
        path,
        remote,
        crate::TransportOperation::Fetch,
        identity.as_ref(),
    );
    reaching(git_error, |server| {
        let mut unsigned = server.visit(&repo, &remote_handle, git2::Direction::Fetch)?;
        let remote = unsigned.as_mut().map_or(&mut remote_handle, |(_, it)| it);
        let mut options = remote_fetch_options(
            backend.credential_helpers,
            identity.clone(),
            Some(attempt.clone()),
            server,
        );
        remote.fetch(&refspecs, Some(&mut options), Some("gwz fetch"))
    })?;
    attempt.succeeded();
    Ok(GitFetchResult {
        remote: remote.to_owned(),
    })
}

pub(super) fn tag_fetch(
    backend: &Git2Backend,
    path: &Path,
    remote: &str,
) -> ModelResult<GitFetchResult> {
    let repo = open_repo(path)?;
    let mut remote_handle = find_remote(&repo, remote)?;
    // Fetch every tag, force-updating local copies.
    let identity = identity::for_remote(
        backend,
        Some(&repo),
        Some(remote),
        remote_handle.url().map_err(git_error)?,
    )?;
    let refspec = "+refs/tags/*:refs/tags/*";
    let attempt = backend.observations.begin(
        path,
        remote,
        crate::TransportOperation::Fetch,
        identity.as_ref(),
    );
    reaching(git_error, |server| {
        let mut unsigned = server.visit(&repo, &remote_handle, git2::Direction::Fetch)?;
        let remote = unsigned.as_mut().map_or(&mut remote_handle, |(_, it)| it);
        let mut options = remote_fetch_options(
            backend.credential_helpers,
            identity.clone(),
            Some(attempt.clone()),
            server,
        );
        remote.fetch(&[refspec], Some(&mut options), Some("gwz tag fetch"))
    })?;
    attempt.succeeded();
    Ok(GitFetchResult {
        remote: remote.to_owned(),
    })
}

pub(super) fn ls_remote(
    backend: &Git2Backend,
    path: &Path,
    remote: &str,
) -> ModelResult<Vec<GitRemoteRef>> {
    let repo = open_repo(path)?;
    let mut remote_handle = find_remote(&repo, remote)?;
    let identity = identity::for_remote(
        backend,
        Some(&repo),
        Some(remote),
        remote_handle.url().map_err(git_error)?,
    )?;
    let attempt = backend.observations.begin(
        path,
        remote,
        crate::TransportOperation::ReadAdvertisement,
        identity.as_ref(),
    );
    advertised_refs(backend, &repo, &mut remote_handle, identity, attempt)
}

pub(super) fn ls_remote_url(
    backend: &Git2Backend,
    path: &Path,
    url: &str,
    remote_name: &str,
    identity_repo: Option<&Path>,
) -> ModelResult<Vec<GitRemoteRef>> {
    let repo = open_repo(path)?;
    let mut remote = repo.remote_anonymous(url).map_err(git_error)?;
    let report_path = identity_repo.unwrap_or(Path::new("")).to_path_buf();
    let identity_repo = identity_repo.map(open_repo).transpose()?;
    let identity = identity::for_remote(backend, identity_repo.as_ref(), Some(remote_name), url)?;
    let attempt = backend.observations.begin(
        &report_path,
        remote_name,
        crate::TransportOperation::ReadAdvertisement,
        identity.as_ref(),
    );
    advertised_refs(backend, &repo, &mut remote, identity, attempt)
}

fn advertised_refs<'repo>(
    backend: &Git2Backend,
    repo: &'repo git2::Repository,
    remote_handle: &mut git2::Remote<'repo>,
    identity: Option<identity::SelectedIdentity>,
    attempt: super::transport_observations::TransportAttempt,
) -> ModelResult<Vec<GitRemoteRef>> {
    let refs = reaching(git_error, |server| {
        let mut unsigned = server.visit(repo, remote_handle, git2::Direction::Fetch)?;
        let remote = unsigned.as_mut().map_or(&mut *remote_handle, |(_, it)| it);
        let (helpers, attempt) = (backend.credential_helpers, Some(attempt.clone()));
        if server.stays() {
            // `connect_auth` follows redirects as `http.followRedirects` says. This
            // lists the refs as it does, and fetches nothing: a refspec that only
            // leaves out matches no ref.
            let mut options = remote_fetch_options(helpers, identity.clone(), attempt, server);
            options.download_tags(git2::AutotagOption::None);
            let refs = remote
                .download(&["^refs/none"], Some(&mut options))
                .and_then(|()| Ok(listed(remote.list()?)));
            let _ = remote.disconnect();
            return refs;
        }
        let callbacks = remote_callbacks(helpers, identity.clone(), attempt, server);
        // The connection disconnects on drop.
        let connection = remote.connect_auth(git2::Direction::Fetch, Some(callbacks), None)?;
        Ok(listed(connection.list()?))
    })?;
    attempt.succeeded();
    Ok(refs)
}

fn listed(heads: &[git2::RemoteHead<'_>]) -> Vec<GitRemoteRef> {
    heads
        .iter()
        .map(|head| GitRemoteRef {
            name: head.name().to_owned(),
            target: head.oid().to_string(),
        })
        .collect()
}

pub(super) fn remotes(_backend: &Git2Backend, path: &Path) -> ModelResult<Vec<GitRemote>> {
    let repo = open_repo(path)?;
    let names = repo.remotes().map_err(git_error)?;
    let mut remotes = Vec::new();
    for name in names.iter() {
        let Some(name) = name.map_err(git_error)? else {
            continue;
        };
        let remote = find_remote(&repo, name)?;
        remotes.push(GitRemote {
            name: name.to_owned(),
            url: Some(remote.url().map_err(git_error)?.to_owned()),
            push_url: remote.pushurl().map_err(git_error)?.map(ToOwned::to_owned),
        });
    }
    Ok(remotes)
}

pub(super) fn add_remote(
    _backend: &Git2Backend,
    path: &Path,
    name: &str,
    url: &str,
) -> ModelResult<GitRemoteResult> {
    let repo = open_repo(path)?;
    let remote = repo.remote(name, url).map_err(git_error)?;
    Ok(GitRemoteResult {
        remote: GitRemote {
            name: name.to_owned(),
            url: Some(remote.url().map_err(git_error)?.to_owned()),
            push_url: remote.pushurl().map_err(git_error)?.map(ToOwned::to_owned),
        },
    })
}

/// Admit `url` as an anonymous local peer -- an existing directory reachable
/// as a path, never a transport URL -- and return the string libgit2 is
/// handed for it: the canonical `file://` URL of that directory.
///
/// LCM1.0c-rem1 (Code P2-1). libgit2 selects a transport by URL prefix first
/// (`file://` is its local transport) and falls back to heuristics for a bare
/// string; on non-Windows hosts the heuristic treats ANY `:` in the string
/// as scp-style SSH syntax before it tests for a directory
/// (`libgit2/src/libgit2/transport.c`, `transport_find_fn`), and this crate
/// builds libgit2 with the SSH transport. A bare path such as
/// `/Users/x/gwz:lane/A` -- ordinary on macOS -- therefore left the local
/// transport and failed as a host lookup. The `file://` form makes the local
/// transport the only one that can run for every admitted directory;
/// libgit2 percent-decodes it back to the path (`util/fs_path.c`,
/// `git_fs_path_fromurl`). Callers keep passing paths: a `file://` INPUT is
/// refused with every other URL because the port's contract is a path, and
/// results and error messages name the path the caller gave.
fn admitted_local_peer(url: &str) -> ModelResult<String> {
    let refuse = |detail: &str| {
        ModelError::new(
            ErrorCode::InvalidRequest,
            format!(
                "anonymous local transport accepts an existing local repository path only: {detail} ({url})"
            ),
        )
    };
    if url.contains("://") {
        return Err(refuse("URL schemes are not local paths"));
    }
    if url.starts_with("git@") || url.starts_with("ssh@") {
        return Err(refuse("scp-like remote syntax is not a local path"));
    }
    let path = Path::new(url);
    if !path.is_dir() {
        return Err(refuse("not an existing directory"));
    }
    let canonical = std::fs::canonicalize(path)
        .map_err(|error| refuse(&format!("cannot canonicalise the directory: {error}")))?;
    let file_url = url::Url::from_file_path(&canonical)
        .map_err(|()| refuse("the canonical directory path is not absolute"))?;
    Ok(file_url.as_str().to_owned())
}

pub(super) fn fetch_anonymous(
    _backend: &Git2Backend,
    path: &Path,
    url: &str,
    refspecs: &[&str],
) -> ModelResult<GitFetchResult> {
    let peer = admitted_local_peer(url)?;
    if refspecs.is_empty() {
        return Err(ModelError::new(
            ErrorCode::InvalidRequest,
            "anonymous local fetch requires explicit refspecs",
        ));
    }
    let repo = open_repo(path)?;
    let mut remote_handle = repo.remote_anonymous(&peer).map_err(git_error)?;
    // No `RemoteCallbacks` at all: no credentials, no progress, no network.
    let mut options = git2::FetchOptions::new();
    // No fetch record is written. libgit2 still TRUNCATES the receiver's
    // `FETCH_HEAD` to empty on every fetch (`remote.c`,
    // `git_remote_update_tips` -> `truncate_fetch_head`, creating the file
    // when absent); measured by `local_clone::tests::transport`, stated in
    // the port contract, outside its promise.
    options.update_fetchhead(false);
    options.download_tags(git2::AutotagOption::None);
    if let Err(error) = remote_handle.fetch(refspecs, Some(&mut options), Some("gwz local import"))
    {
        // libgit2's file transport walks every ref in the receiver while it
        // builds the pack.  A perfectly valid direct ref to a tree (for
        // example Codex's checkpoint refs) is then treated as a commit and
        // makes the whole import fail with `object is not a committish`.
        // Core Git accepts those refs, and local import must work in a
        // workspace that contains them.  Keep libgit2 as the normal path;
        // use Git only for that library defect.
        if error.message() == "object is not a committish" {
            fetch_anonymous_with_git(path, &peer, refspecs)?;
        } else {
            return Err(git_error(error));
        }
    }
    Ok(GitFetchResult {
        remote: url.to_owned(),
    })
}

fn fetch_anonymous_with_git(path: &Path, peer: &str, refspecs: &[&str]) -> ModelResult<()> {
    let output = std::process::Command::new("git")
        .current_dir(path)
        .arg("-C")
        .arg(path)
        .arg("fetch")
        .arg("--no-write-fetch-head")
        .arg("--no-tags")
        .arg(peer)
        .args(refspecs)
        .output()
        .map_err(|error| {
            ModelError::new(
                ErrorCode::GitCommandFailed,
                format!("failed to run Git local import fallback: {error}"),
            )
        })?;
    if output.status.success() {
        return Ok(());
    }
    Err(ModelError::new(
        ErrorCode::GitCommandFailed,
        format!(
            "Git local import fallback failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    ))
}

pub(super) fn push_anonymous(
    _backend: &Git2Backend,
    path: &Path,
    url: &str,
    refspec: &str,
) -> ModelResult<GitPushResult> {
    let peer = admitted_local_peer(url)?;
    if refspec.trim().is_empty() {
        return Err(ModelError::new(
            ErrorCode::InvalidRequest,
            "anonymous local push requires an explicit refspec",
        ));
    }
    let repo = open_repo(path)?;
    let mut remote_handle = repo.remote_anonymous(&peer).map_err(git_error)?;
    // libgit2 reports a per-ref rejection through this callback and still
    // returns success from `push`; collect it so a rejected update is an
    // error, not a silent no-op.
    let rejected = std::cell::RefCell::new(Vec::<(String, String)>::new());
    let mut callbacks = git2::RemoteCallbacks::new();
    callbacks.push_update_reference(|refname, status| {
        if let Some(message) = status {
            rejected
                .borrow_mut()
                .push((refname.to_owned(), message.to_owned()));
        }
        Ok(())
    });
    let mut options = git2::PushOptions::new();
    options.remote_callbacks(callbacks);
    remote_handle
        .push(&[refspec], Some(&mut options))
        .map_err(|error| {
            // libgit2 checks a non-fast-forward update itself before the
            // transfer ("cannot push because a reference that you are trying
            // to update on the remote contains commits that are not present
            // locally"); that is a rejected ref update, not a Git failure.
            if error.code() == git2::ErrorCode::NotFastForward {
                ModelError::new(
                    ErrorCode::RemoteRejected,
                    format!("{url} rejected {refspec}: {}", error.message()),
                )
            } else {
                git_error(error)
            }
        })?;
    let first_rejection = rejected.borrow().first().cloned();
    if let Some((refname, message)) = first_rejection {
        return Err(ModelError::new(
            ErrorCode::RemoteRejected,
            format!("{url} rejected {refname}: {message}"),
        ));
    }
    Ok(GitPushResult {
        remote: url.to_owned(),
        refspec: refspec.to_owned(),
    })
}

pub(super) fn push(
    backend: &Git2Backend,
    path: &Path,
    remote: &str,
    refspec: &str,
) -> ModelResult<GitPushResult> {
    let repo = open_repo(path)?;
    let mut handle = find_remote(&repo, remote)?;
    let url = handle
        .pushurl()
        .map_err(git_error)?
        .unwrap_or(handle.url().map_err(git_error)?)
        .to_owned();
    perform_push(
        backend,
        &repo,
        &mut handle,
        path,
        &GitPreparedPush {
            remote: remote.to_owned(),
            url,
            refspecs: vec![refspec.to_owned()],
        },
    )
}

pub(super) fn push_prepared(
    backend: &Git2Backend,
    path: &Path,
    plan: &GitPreparedPush,
) -> ModelResult<GitPushResult> {
    let repo = open_repo(path)?;
    // A named handle snapshots its URL on load and preserves normal tracking
    // updates. If configuration moved, use the captured endpoint in memory.
    let configured = repo.find_remote(&plan.remote).ok().filter(|remote| {
        remote
            .pushurl()
            .ok()
            .flatten()
            .or_else(|| remote.url().ok())
            == Some(plan.url.as_str())
    });
    let mut remote_handle = match configured {
        Some(remote) => remote,
        None => repo.remote_anonymous(&plan.url).map_err(git_error)?,
    };
    perform_push(backend, &repo, &mut remote_handle, path, plan)
}

fn perform_push<'repo>(
    backend: &Git2Backend,
    repo: &'repo git2::Repository,
    remote_handle: &mut git2::Remote<'repo>,
    path: &Path,
    plan: &GitPreparedPush,
) -> ModelResult<GitPushResult> {
    let remote = plan.remote.as_str();
    let identity = identity::for_remote(backend, Some(repo), Some(remote), &plan.url)?;
    if plan.refspecs.is_empty() {
        return Ok(GitPushResult {
            remote: remote.to_owned(),
            refspec: String::new(),
        });
    }
    // A local push URL other than the remote's URL goes through an anonymous
    // remote; see `local_push_remote`.
    let mut local_push_remote = local_push_remote(repo, remote_handle, plan)?;
    let attempt = backend.observations.begin(
        path,
        remote,
        crate::TransportOperation::Push,
        identity.as_ref(),
    );
    let report = super::transport_support::PushReport::default();
    let failure = |error: git2::Error| {
        if error.code() == git2::ErrorCode::NotFastForward {
            ModelError::new(ErrorCode::RemoteRejected, error.message())
        } else {
            git_error(error)
        }
    };
    reaching(failure, |server| {
        let handle = local_push_remote.as_mut().unwrap_or(&mut *remote_handle);
        let mut unsigned = server.visit(repo, handle, git2::Direction::Push)?;
        let handle = unsigned.as_mut().map_or(handle, |(_, it)| it);
        let mut options = remote_push_options(
            backend.credential_helpers,
            identity.clone(),
            Some(attempt.clone()),
            server,
            &report,
        );
        handle.push(&plan.refspecs, Some(&mut options))
    })?;
    if local_push_remote.is_some() {
        update_tracking_refs(repo, remote_handle, &report)?;
    }
    attempt.succeeded();
    if let Some((refname, message)) = report.rejected.borrow().first() {
        return Err(ModelError::new(
            ErrorCode::RemoteRejected,
            format!("{remote} rejected {refname}: {message}"),
        ));
    }
    Ok(GitPushResult {
        remote: remote.to_owned(),
        refspec: plan.refspecs.join(" "),
    })
}

/// The remote to push `plan` through instead of `named`, when libgit2 would
/// write the push into another repository than the one it reads.
///
/// libgit2 1.9.7 connects a push to the remote's push URL, its `pushurl` or
/// else its `url` (`remote.c`, `git_remote__urlfordirection`), and its smart
/// transports send the push there. Its local transport reads the push URL's
/// advertisement too, but `local_push` (`transports/local.c`) opens the
/// remote's `url` and writes the pack and the refs into that repository,
/// trusting the advertisement for the fast-forward check and for whether a ref
/// update is forced. Through a named remote whose push URL is a local path
/// other than its URL, that pushed into the fetch URL's repository, could
/// overwrite a branch there, and left the push URL's repository unchanged
/// (gwz-dev `dev-docs/GwzUrlSchemePushPlan.md`, step 3.6). Such a push goes
/// through an anonymous remote for the push URL, whose `url` is the push URL,
/// and [`update_tracking_refs`] then writes `named`'s remote-tracking refs as
/// libgit2 writes them after a push through `named`. Step 3.5's last-known refs
/// are those refs, so they stay as before. A smart transport, or a remote whose
/// push URL is its URL, keeps the remote it was given.
///
/// An anonymous remote applies the repository's `url.<base>.insteadOf` rules to
/// its URL again, as gwz's reads through anonymous remotes do, and its
/// `pushInsteadOf` rules to its push URL. If the remote a local push goes
/// through would still read one URL and write another, the push is refused
/// before it connects.
fn local_push_remote<'repo>(
    repo: &'repo git2::Repository,
    named: &git2::Remote<'_>,
    plan: &GitPreparedPush,
) -> ModelResult<Option<git2::Remote<'repo>>> {
    if !served_by_local_transport(&plan.url) {
        return Ok(None);
    }
    let redirected =
        named.name().map_err(git_error)?.is_some() && named.url().map_err(git_error)? != plan.url;
    let anonymous = if redirected {
        Some(repo.remote_anonymous(&plan.url).map_err(git_error)?)
    } else {
        None
    };
    let pushed_through = anonymous.as_ref().unwrap_or(named);
    let write = pushed_through.url().map_err(git_error)?;
    if let Some(read) = pushed_through.pushurl().map_err(git_error)?
        && read != write
    {
        return Err(ModelError::new(
            ErrorCode::UnsupportedOperation,
            format!(
                "cannot push {} to {} through remote {}: a url.<base>.pushInsteadOf rule rewrites it to {read}, and the local transport would read that repository but write into {write}; nothing was pushed",
                plan.refspecs.join(" "),
                plan.url,
                plan.remote
            ),
        ));
    }
    Ok(anonymous)
}

/// Whether libgit2 1.9.7 serves `url` with its local transport (`transport.c`,
/// `transport_find_fn`): a `file://` URL, or one without a smart transport's
/// prefix that names an existing directory. Except on Windows, a `:` in such a
/// URL selects SSH before the directory is tested. gwz registers no transport.
fn served_by_local_transport(url: &str) -> bool {
    let starts_with = |prefix: &str| {
        url.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    };
    if starts_with("file://") {
        return true;
    }
    let smart = [
        "git://",
        "http://",
        "https://",
        "ssh://",
        "ssh+git://",
        "git+ssh://",
    ];
    if smart.into_iter().any(starts_with) {
        return false;
    }
    if cfg!(windows) {
        Path::new(url).is_dir()
    } else {
        !url.contains(':') && Path::new(url).is_dir()
    }
}

/// Writes `named`'s remote-tracking refs after a push through another remote,
/// as libgit2 1.9.7 writes them after a push through `named` itself (`push.c`,
/// `git_push_update_tips`). For each destination ref the push accepted,
/// [`tracking_ref`] names the tracking ref, which is set to the object the
/// push sent, with the reflog message "update by push", or deleted for a
/// deletion. A missing ref is skipped; any other failure fails the push after
/// the transfer, as it does in libgit2.
fn update_tracking_refs(
    repo: &git2::Repository,
    named: &git2::Remote<'_>,
    report: &super::transport_support::PushReport,
) -> ModelResult<()> {
    let updates = report.updates.borrow();
    for destination in report.accepted.borrow().iter() {
        let Some(tracking) = tracking_ref(named, destination)? else {
            continue;
        };
        let Some((_, object)) = updates.iter().find(|(name, _)| name == destination) else {
            continue;
        };
        let written = if object.is_zero() {
            repo.find_reference(&tracking)
                .and_then(|mut reference| reference.delete())
        } else {
            repo.reference(&tracking, *object, true, "update by push")
                .map(drop)
        };
        match written {
            Ok(()) => {}
            Err(error) if error.code() == git2::ErrorCode::NotFound => {}
            Err(error) => {
                return Err(git_error(error));
            }
        }
    }
    Ok(())
}

/// The tracking ref libgit2 1.9.7 updates for the pushed destination ref
/// `destination` of `named` (`remote.c`, `git_remote__matching_refspec`;
/// `refspec.c`, `git_refspec__dwim_one` and `git_refspec__transform`): the one
/// the first fetch refspec whose source matches maps it to, and none when a
/// negative fetch refspec (`^` and no destination) matches it. A mapped name
/// outside `refs/` gains `refs/` when the refspec's destination starts with
/// `remotes/`, and `refs/heads/` otherwise. A source shorthand is never
/// expanded, because a push handle has no advertised refs when libgit2 expands
/// them. A refspec without a destination maps to the empty name, which fails to
/// update in libgit2 too.
fn tracking_ref(named: &git2::Remote<'_>, destination: &str) -> ModelResult<Option<String>> {
    let mut matched = None;
    for refspec in named.refspecs() {
        if refspec.direction() != git2::Direction::Fetch {
            continue;
        }
        let text = refspec.str().map_err(git_error)?;
        let plain = text.strip_prefix('+').unwrap_or(text);
        // `git2::Refspec::dst` panics for a refspec without a destination.
        let target = plain
            .rsplit_once(':')
            .map(|(_, target)| target)
            .filter(|target| !target.is_empty());
        let source = refspec.src().map_err(git_error)?;
        if let (Some(pattern), None) = (source.strip_prefix('^'), target) {
            if glob_matches(pattern, destination) {
                return Ok(None);
            }
        } else if matched.is_none() && refspec.src_matches(destination) {
            let mapped = refspec.transform(destination).map_err(git_error)?;
            let mapped = String::from_utf8_lossy(&mapped);
            let prefix = match target {
                Some(target) if !target.starts_with("refs/") => {
                    if target.starts_with("remotes/") {
                        "refs/"
                    } else {
                        "refs/heads/"
                    }
                }
                _ => "",
            };
            matched = Some(format!("{prefix}{mapped}"));
        }
    }
    Ok(matched)
}

/// libgit2's `wildmatch` without flags, for a refspec pattern: a ref name
/// cannot hold its other special characters, and a pattern holds at most one
/// `*`, which matches any run of characters, `/` included.
fn glob_matches(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        Some((before, after)) => {
            name.len() >= before.len() + after.len()
                && name.starts_with(before)
                && name.ends_with(after)
        }
        None => pattern == name,
    }
}

pub(super) fn read_remote_file(
    backend: &Git2Backend,
    url: &str,
    remote: &str,
    relative_path: &str,
) -> ModelResult<Option<Vec<u8>>> {
    let scratch = tempfile::tempdir().map_err(crate::git::io_error)?;
    let identity = identity::for_remote(backend, None, Some(remote), url)?;
    let attempt = backend.observations.begin(
        Path::new(""),
        remote,
        crate::TransportOperation::Clone,
        identity.as_ref(),
    );
    let repo = reaching(git_error, |server| {
        let mut builder = git2::build::RepoBuilder::new();
        builder.bare(true);
        builder.remote_create(|repo, name, url| server.create(repo, name, url));
        builder.fetch_options(remote_fetch_options(
            backend.credential_helpers,
            identity.clone(),
            Some(attempt.clone()),
            server,
        ));
        builder.clone(url, &scratch.path().join("probe.git"))
    })?;
    attempt.succeeded();
    let tree = repo
        .head()
        .map_err(git_error)?
        .peel_to_commit()
        .map_err(git_error)?
        .tree()
        .map_err(git_error)?;
    let entry = match tree.get_path(Path::new(relative_path)) {
        Ok(entry) => entry,
        Err(error) if error.code() == git2::ErrorCode::NotFound => return Ok(None),
        Err(error) => return Err(git_error(error)),
    };
    Ok(Some(
        repo.find_blob(entry.id())
            .map_err(git_error)?
            .content()
            .to_vec(),
    ))
}

/// Preserve transport access refusals as a typed error at the clone boundary.
/// libgit2 exposes HTTP statuses and SSH remote stderr as messages, so match
/// only its known refusal forms within the corresponding transport class.
fn clone_error(url: &str, error: git2::Error) -> ModelError {
    let message = error.message().trim().to_ascii_lowercase();
    let access_refused = error.code() == git2::ErrorCode::Auth && !message.contains("proxy")
        || error.class() == git2::ErrorClass::Http
            && matches!(
                message.as_str(),
                "unexpected http status code: 401"
                    | "unexpected http status code: 403"
                    | "unexpected http status code: 404"
                    | "request failed with status code: 401"
                    | "request failed with status code: 403"
                    | "request failed with status code: 404"
                    | "server requires authentication that we do not support"
                    | "server authentication required but no callback set"
            )
        || error.class() == git2::ErrorClass::Ssh
            && (message == "error: repository not found."
                || message == "repository not found."
                || (message.starts_with("error: permission to ")
                    && message.contains(" denied to ")));
    if crate::git::git_host(url).is_some() && access_refused {
        ModelError::new(ErrorCode::RemoteRejected, error.message())
    } else {
        git_error(error)
    }
}

#[cfg(test)]
mod private_clone_access_tests {
    use super::*;

    #[test]
    fn clone_access_classification_does_not_hide_other_failures() {
        for (code, class, message, denied) in [
            (
                git2::ErrorCode::Auth,
                git2::ErrorClass::Ssh,
                "authentication failed",
                true,
            ),
            (
                git2::ErrorCode::GenericError,
                git2::ErrorClass::Ssh,
                "ERROR: Repository not found.",
                true,
            ),
            (
                git2::ErrorCode::GenericError,
                git2::ErrorClass::Ssh,
                "ERROR: Permission to owner/repo.git denied to user.",
                true,
            ),
            (
                git2::ErrorCode::GenericError,
                git2::ErrorClass::Http,
                "unexpected http status code: 404",
                true,
            ),
            (
                git2::ErrorCode::GenericError,
                git2::ErrorClass::Http,
                "unexpected http status code: 500",
                false,
            ),
            (
                git2::ErrorCode::Auth,
                git2::ErrorClass::Http,
                "proxy authentication required",
                false,
            ),
            (
                git2::ErrorCode::GenericError,
                git2::ErrorClass::Ssh,
                "invalid or unknown remote ssh hostkey",
                false,
            ),
            (
                git2::ErrorCode::NotFound,
                git2::ErrorClass::Reference,
                "reference not found",
                false,
            ),
            (
                git2::ErrorCode::GenericError,
                git2::ErrorClass::Os,
                "permission denied writing checkout",
                false,
            ),
        ] {
            let error = git2::Error::new(code, class, message);
            assert_eq!(
                clone_error("https://example.invalid/repo", error).code
                    == ErrorCode::RemoteRejected,
                denied,
                "{message}"
            );
        }
        assert_eq!(
            clone_error(
                "/local/repo",
                git2::Error::new(
                    git2::ErrorCode::Auth,
                    git2::ErrorClass::Ssh,
                    "authentication failed"
                )
            )
            .code,
            ErrorCode::GitCommandFailed
        );
    }
}
