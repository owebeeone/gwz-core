//! Remote tag traffic, one repository to a worker, under the job and per-host
//! limits fetch and push use.

use std::path::{Path, PathBuf};

use crate::git::{GitBackend, git_host};
use crate::model::{ErrorCode, ModelError, ModelResult};
use crate::operation::{par_map_per_host, resolve_jobs, resolve_per_host};

/// One repository to contact, the host that counts against the per-host limit,
/// and what its worker needs.
pub(super) struct Target<W> {
    pub(super) path: PathBuf,
    pub(super) host: Option<String>,
    pub(super) work: W,
}

impl<W> Target<W> {
    /// A repository contacted through its remote `name`. An unreadable or
    /// missing remote has no host; the worker reports why.
    pub(super) fn named<B: GitBackend>(backend: &B, path: &Path, name: &str, work: W) -> Self {
        let host = backend.remotes(path).ok().and_then(|remotes| {
            remotes
                .into_iter()
                .find(|remote| remote.name == name)
                .and_then(|remote| remote.url.as_deref().and_then(git_host))
        });
        Self {
            path: path.to_path_buf(),
            host,
            work,
        }
    }
}

/// How a message names a repository of the workspace.
pub(super) fn name(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    if relative.as_os_str().is_empty() {
        "@root".to_owned()
    } else {
        relative.to_string_lossy().replace('\\', "/")
    }
}

/// Run `contact` on every target and return the answers in target order. Every
/// target is tried. If any fail, the error has the first failure's code and
/// names each failed repository with its reason, in target order; a cancel has
/// its own code whatever failed first. The others are added to `done`.
pub(super) fn each<W, R, F>(
    request: &crate::TagRequest,
    root: &Path,
    targets: Vec<Target<W>>,
    done: &mut Vec<String>,
    contact: F,
) -> ModelResult<Vec<R>>
where
    W: Send,
    R: Send,
    F: Fn(&Path, W) -> ModelResult<R> + Sync,
{
    let policy = request.meta.policy.as_ref();
    let outcomes = par_map_per_host(
        targets,
        resolve_jobs(policy.and_then(|policy| policy.concurrency)),
        resolve_per_host(policy.and_then(|policy| policy.max_connections_per_host)),
        |target| target.host.clone(),
        |target| {
            let outcome = contact(&target.path, target.work);
            (target.path, outcome)
        },
    );
    let mut answers = Vec::new();
    let mut failure: Option<ModelError> = None;
    for (path, outcome) in outcomes {
        let name = name(root, &path);
        match outcome {
            Ok(answer) => {
                answers.push(answer);
                done.push(name);
            }
            Err(error) => {
                let line = format!("{name}: {}", error.message);
                match &mut failure {
                    Some(first) => {
                        first.message.push_str("; ");
                        first.message.push_str(&line);
                        if error.code == ErrorCode::Cancelled {
                            first.code = error.code;
                        }
                    }
                    None => failure = Some(ModelError::new(error.code, line)),
                }
            }
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(answers),
    }
}

cfg_if::cfg_if! {
    if #[cfg(test)] {
        mod tests;
    }
}
