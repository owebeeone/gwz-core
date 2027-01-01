//! How this crate starts programs: through `gwz-process`, which contains and
//! ends them. Nothing else here may start one; `scripts/checks` sees to that.

use std::error::Error;
use std::io::ErrorKind;
use std::process::Output;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gwz_connect::{CallContext, Cancel, CancelGuard, FailureKind};
use gwz_process::{ProcessError, Program, Terminal};

use crate::model::{ErrorCode, ModelError, ModelResult};

/// The most a program may write to one stream when GWZ captures its output.
pub const OUTPUT_LIMIT: usize = 64 << 20;

/// The program's one terminal token. A program that may ask the user something
/// holds it while it runs, and a second one waits for the first.
pub type SharedTerminal = Arc<Mutex<Terminal>>;

/// How long a Ctrl-C may take to be heard; see [`Programs::failed`].
const HEARD: Duration = Duration::from_secs(1);

/// What an operation needs to start programs: the signal that ends them, and
/// the terminal for those that may ask, unless it has to do without.
#[derive(Clone, Debug)]
pub(crate) struct Programs {
    cancel: Cancel,
    terminal: Option<SharedTerminal>,
    git_worked: Arc<AtomicBool>,
}

impl Default for Programs {
    /// Without the terminal. Two that both held one would take it from each other, and
    /// the loser would see that as a terminal that has gone, and cancel.
    fn default() -> Self {
        Self::new(Cancel::new(), None)
    }
}

impl Programs {
    pub(crate) fn new(cancel: Cancel, terminal: Option<SharedTerminal>) -> Self {
        Self {
            cancel,
            terminal,
            git_worked: Arc::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn has_terminal(&self) -> bool {
        self.terminal.is_some()
    }

    /// Runs `git` for what GWZ does not do itself, and says what that is if there is
    /// no `git`. `asks` is for a command that may ask the user something, or whose hooks
    /// may. If the operation has no terminal, it fails when it asks.
    pub(crate) fn run_git(
        &self,
        name: &str,
        program: Program,
        why: &str,
        asks: bool,
    ) -> ModelResult<Output> {
        let result = match &self.terminal {
            Some(terminal) if asks => {
                let mut terminal = terminal.lock().unwrap_or_else(PoisonError::into_inner);
                program.run_on_terminal(&self.call(), OUTPUT_LIMIT, &mut terminal)
            }
            _ => program.run(&self.call(), OUTPUT_LIMIT),
        };
        result.map_err(|error| match &error {
            ProcessError::NotStarted { source, .. } if source.kind() == ErrorKind::NotFound => {
                missing(name, why)
            }
            _ => self.failed(name, &error),
        })
    }

    /// Fails if `git`, which `name` needs for `why`, is not there or does not work. Only a
    /// start tells it: a Mac without Git has a `git` that says how to get it. An operation
    /// starts it for this once.
    pub(crate) fn git_works(&self, name: &str, why: &str) -> ModelResult<()> {
        if self.git_worked.load(Ordering::Relaxed) {
            return Ok(());
        }
        let broken = |said: &str| {
            let text = format!("{name} needs the program git, which does not work: {why}\n{said}");
            Err(ModelError::new(ErrorCode::GitCommandFailed, text))
        };
        let version = Program::new("git").arg("--version");
        match version.run(&self.call(), OUTPUT_LIMIT) {
            Ok(output) if output.status.success() => {
                self.git_worked.store(true, Ordering::Relaxed);
                Ok(())
            }
            Ok(output) => broken(String::from_utf8_lossy(&output.stderr).trim()),
            Err(ProcessError::NotStarted { source, .. })
                if source.kind() == ErrorKind::NotFound =>
            {
                Err(missing(name, why))
            }
            Err(error) => match self.failed(name, &error) {
                stopped if stopped.code == ErrorCode::Cancelled => Err(stopped),
                _ => broken(&reason(&error)),
            },
        }
    }

    /// While this lives, a cancel is not the end of the process: the operation ends itself.
    pub(crate) fn hears_cancel(&self) -> CancelGuard {
        self.cancel.on_cancel(|| {})
    }

    /// Fails if the operation has been cancelled.
    pub(crate) fn check(&self, name: &str) -> ModelResult<()> {
        let stopped = self.call().check();
        stopped.map_err(|failure| {
            ModelError::new(
                ErrorCode::Cancelled,
                format!("{name} was stopped: {failure}"),
            )
        })
    }

    fn call(&self) -> CallContext {
        CallContext::new(self.cancel.clone(), None)
    }

    pub(crate) fn failed(&self, name: &str, error: &ProcessError) -> ModelError {
        if let ProcessError::NotStarted { source, .. } = error
            && source.kind() == ErrorKind::UnexpectedEof
        {
            // What guards the program died as it started. A Ctrl-C does that,
            // and reaches the host too, but perhaps a moment later.
            let _ = self.call().wait_until(Instant::now() + HEARD);
        }
        match error {
            ProcessError::Stopped(failure) if failure.kind() == FailureKind::Cancelled => {
                ModelError::new(ErrorCode::Cancelled, error.to_string())
            }
            _ if self.cancel.is_cancelled() => ModelError::new(
                ErrorCode::Cancelled,
                format!("{name} was stopped: the operation was cancelled"),
            ),
            _ => ModelError::new(
                ErrorCode::GitCommandFailed,
                format!("failed to run {name}: {}", reason(error)),
            ),
        }
    }
}

/// The error of work that only `git` can do, where there is none.
pub(crate) fn missing(name: &str, why: &str) -> ModelError {
    ModelError::new(
        ErrorCode::GitCommandFailed,
        format!("{name} needs the program git, which was not found: {why}"),
    )
}

/// The system's own reason where there is one, for a text that names the program.
pub(crate) fn reason(error: &ProcessError) -> String {
    error.source().unwrap_or(error).to_string()
}
