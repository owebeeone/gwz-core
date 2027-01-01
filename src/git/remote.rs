//! The Git calls that contact a remote, apart from the local ones of
//! [`GitRepository`](super::GitRepository).

use std::path::Path;

use gwz_connect::CallContext;

use super::*;
use crate::model::ModelResult;

mod native;
pub(in crate::git) mod proxy;
mod stop;
pub(in crate::git) mod subtransport;

pub(crate) use stop::{check, hear, listed, named};

/// Every Git operation that contacts a remote. Each belongs to the operation
/// that `call` stands for. It fails with `Cancelled` when that is cancelled
/// before or during it; one that had already succeeded keeps its result.
pub trait RemoteGit {
    /// Read one regular file from the remote's HEAD without retaining a workspace.
    fn read_remote_file(
        &self,
        call: &CallContext,
        url: &str,
        remote: &str,
        relative_path: &str,
    ) -> ModelResult<Option<Vec<u8>>>;
    /// Clone, forwarding libgit2 transfer progress to `progress`.
    fn clone_repo_with_progress(
        &self,
        call: &CallContext,
        url: &str,
        path: &Path,
        progress: &dyn Fn(crate::GitTransferProgress),
    ) -> ModelResult<GitCloneResult> {
        self.clone_repo_named(call, url, path, "origin", progress)
    }
    /// Clone using the source's declared fetch remote, including its identity.
    fn clone_repo_named(
        &self,
        call: &CallContext,
        url: &str,
        path: &Path,
        remote: &str,
        progress: &dyn Fn(crate::GitTransferProgress),
    ) -> ModelResult<GitCloneResult>;
    fn fetch(&self, call: &CallContext, path: &Path, remote: &str) -> ModelResult<GitFetchResult>;
    /// Fetch every tag, force-updating the local copies.
    fn tag_fetch(
        &self,
        call: &CallContext,
        path: &Path,
        remote: &str,
    ) -> ModelResult<GitFetchResult>;
    /// List the refs a remote advertises WITHOUT fetching objects (porcelain
    /// `git ls-remote`): connect, read the advertised refs, disconnect. Non-mutating
    /// — used to plan a selection before any fetch (Q1).
    fn ls_remote(
        &self,
        call: &CallContext,
        path: &Path,
        remote: &str,
    ) -> ModelResult<Vec<GitRemoteRef>>;
    /// Read advertised refs from an exact URL without persisting a remote or
    /// fetching objects. Used to prove committed-lock publication dependencies.
    fn ls_remote_url(
        &self,
        call: &CallContext,
        path: &Path,
        url: &str,
        remote_name: &str,
        identity_repo: Option<&Path>,
    ) -> ModelResult<Vec<GitRemoteRef>>;
    fn push(
        &self,
        call: &CallContext,
        path: &Path,
        remote: &str,
        refspec: &str,
    ) -> ModelResult<GitPushResult>;
    /// Capture what a push would send. It contacts the remote only for a refspec
    /// that depends on the refs there: `:`, or a destination in shorthand.
    fn prepare_push(
        &self,
        call: &CallContext,
        path: &Path,
        remote: &str,
        refspec: &str,
    ) -> ModelResult<GitPreparedPush>;
    fn push_prepared(
        &self,
        call: &CallContext,
        path: &Path,
        plan: &GitPreparedPush,
    ) -> ModelResult<GitPushResult>;
}
