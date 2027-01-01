//! Commits and tags: done here where the result is exactly Git's, which `gwz-git` decides,
//! and else by `git`.

use std::path::{Path, PathBuf};

use gwz_git::native_commit::{self, Answer, Request};
use gwz_process::Program;

use super::{Git2Backend, GitBackend as _, GitCommitResult, GitTagResult, Recording};
use crate::git::user_config::{Commits, commits};
use crate::model::{ErrorCode, ModelError, ModelResult};

/// What came of trying without `git`.
enum Tried<T> {
    Done(T),
    /// Why `git` has to do it.
    NeedsGit(String),
}

const COMMIT: &str = "git commit";
const TAG: &str = "git tag";
const TAG_DELETE: &str = "git tag -d";
const ASKED_ALL: &str = "only git does commit -a";
const ASKED_SIGNED: &str = "a signature was asked for";

pub(super) fn check_program(
    backend: &Git2Backend,
    path: &Path,
    work: Recording<'_>,
) -> ModelResult<()> {
    let (name, asked, request) = match work {
        Recording::Commit { message, all } => (
            COMMIT,
            all.then_some(ASKED_ALL),
            Request::Commit { message },
        ),
        Recording::TagCreate {
            name,
            message,
            signed,
        } => {
            let request = Request::TagCreate { name, message };
            (TAG, signed.then_some(ASKED_SIGNED), request)
        }
        Recording::TagDelete { name } => (TAG_DELETE, None, Request::TagDelete { name }),
    };
    let called = called(backend, path);
    if let Request::Commit { .. } = request {
        // That stops Git as well.
        let free = native_commit::index_is_free(&called);
        free.map_err(|error| failed(format!("{name} failed: {error}")))?;
    }
    let tried = tried(backend, path, name, asked, || {
        native_commit::ask(&backend.environment, &called, request)
    })?;
    match tried {
        Tried::NeedsGit(why) => backend.programs.git_works(name, &why),
        Tried::Done(()) => Ok(()),
    }
}

pub(super) fn commit(
    backend: &Git2Backend,
    path: &Path,
    message: &str,
    all: bool,
) -> ModelResult<GitCommitResult> {
    let asked = all.then_some(ASKED_ALL);
    let called = called(backend, path);
    let tried = tried(backend, path, COMMIT, asked, || {
        native_commit::commit(&backend.environment, &called, message)
    })?;
    let why = match tried {
        Tried::Done(commit) => {
            return Ok(GitCommitResult {
                commit: commit.to_string(),
            });
        }
        Tried::NeedsGit(why) => why,
    };
    let before = backend.head(path)?.commit;
    let command = git(path, &called)
        .arg("commit")
        .args(all.then_some("-a"))
        .arg("-m")
        .arg(message);
    run(backend, COMMIT, command, &why, true)?;
    // HEAD is read again: it has to be a new commit.
    let after = backend.head(path)?.commit;
    let after = after.ok_or_else(|| failed("HEAD is unborn after commit"))?;
    if Some(&after) == before.as_ref() {
        return Err(failed("git commit did not advance HEAD"));
    }
    Ok(GitCommitResult { commit: after })
}

pub(super) fn tag_create(
    backend: &Git2Backend,
    path: &Path,
    name: &str,
    message: Option<&str>,
    signed: bool,
) -> ModelResult<GitTagResult> {
    let asked = signed.then_some(ASKED_SIGNED);
    let called = called(backend, path);
    let tried = tried(backend, path, TAG, asked, || {
        native_commit::tag_create(&backend.environment, &called, name, message)
    })?;
    let why = match tried {
        Tried::Done(tag) => {
            return Ok(GitTagResult {
                name: tag.name,
                commit: tag.commit.to_string(),
            });
        }
        Tried::NeedsGit(why) => why,
    };
    let mut command = git(path, &called).arg("tag");
    if signed {
        command = command.arg("-s");
    } else if message.is_some() {
        command = command.arg("-a");
    }
    if let Some(message) = message {
        command = command.arg("-m").arg(message);
    }
    run(backend, TAG, command.arg(name), &why, true)?;
    // The tag is read again, and has to lead to a commit.
    if !backend.tag_list(path)?.iter().any(|tag| tag == name) {
        return Err(failed(format!("tag '{name}' missing after creation")));
    }
    let commit = backend.read_ref(path, &format!("refs/tags/{name}^{{commit}}"))?;
    Ok(GitTagResult {
        name: name.to_owned(),
        commit: commit.ok_or_else(|| failed(format!("tag '{name}' did not resolve")))?,
    })
}

pub(super) fn tag_delete(backend: &Git2Backend, path: &Path, name: &str) -> ModelResult<()> {
    let called = called(backend, path);
    let tried = tried(backend, path, TAG_DELETE, None, || {
        native_commit::tag_delete(&backend.environment, &called, name)
    })?;
    let why = match tried {
        Tried::Done(()) => return Ok(()),
        Tried::NeedsGit(why) => why,
    };
    let command = git(path, &called).arg("tag").arg("-d").arg(name);
    run(backend, TAG_DELETE, command, &why, false)?;
    if backend.tag_list(path)?.iter().any(|tag| tag == name) {
        return Err(failed(format!("tag '{name}' still present after delete")));
    }
    Ok(())
}

/// Does `work`, unless the user's settings or `asked`, which is why, leave it to `git`.
fn tried<T>(
    backend: &Git2Backend,
    path: &Path,
    name: &str,
    asked: Option<&str>,
    work: impl FnOnce() -> Result<Answer<T>, gwz_git::Error>,
) -> ModelResult<Tried<T>> {
    let commits = commits(backend.home.as_deref());
    let commits = commits
        .map_err(|failure| ModelError::new(ErrorCode::InvalidRequest, failure.to_string()))?;
    if let Some(asked) = asked {
        return Ok(Tried::NeedsGit(asked.to_owned()));
    }
    if commits == Commits::Program {
        let why = "git.commits in ~/.gwz.conf/config is program";
        return Ok(Tried::NeedsGit(why.to_owned()));
    }
    let tried = backend.finished(|| backend.programs.check(name).map(|()| work()))?;
    match tried {
        Ok(Answer::Done(done)) => Ok(Tried::Done(done)),
        Ok(Answer::NeedsGit(reason)) => Ok(Tried::NeedsGit(reason.to_string())),
        Err(error) => {
            let error = super::reads::failed(&error, path);
            Err(failed(format!("{name} failed: {}", error.message)))
        }
    }
}

/// The repository at `path` by the name that the user knows it by.
fn called(backend: &Git2Backend, path: &Path) -> PathBuf {
    let called = backend.called.as_ref();
    called.map_or_else(|| path.to_path_buf(), |called| called.name(path))
}

/// `git` in the repository at `path`. Its directory is explicit: it never inherits the host's.
/// It learns the name that the user knows from `PWD`, as from a shell.
fn git(path: &Path, called: &Path) -> Program {
    let program = Program::new("git").current_dir(path).env("PWD", called);
    program.arg("-C").arg(path)
}

fn run(
    backend: &Git2Backend,
    name: &str,
    command: Program,
    why: &str,
    asks: bool,
) -> ModelResult<()> {
    let output = backend.programs.run_git(name, command, why, asks)?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(failed(format!("{name} failed: {}", said.trim())))
}

fn failed(text: impl Into<String>) -> ModelError {
    ModelError::new(ErrorCode::GitCommandFailed, text)
}
