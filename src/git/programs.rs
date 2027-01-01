//! How this crate starts programs: through `gwz-process`, which contains and
//! ends them. Nothing else here may start one; `scripts/checks` sees to that.

use std::error::Error;
use std::io::ErrorKind;
use std::process::Output;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gwz_connect::{CallContext, Cancel, FailureKind};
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
        Self { cancel, terminal }
    }

    #[cfg(test)]
    pub(crate) fn has_terminal(&self) -> bool {
        self.terminal.is_some()
    }

    /// Runs a program that never asks. `name` stands for it in an error.
    pub(crate) fn run(&self, name: &str, program: Program) -> ModelResult<Output> {
        let result = program.run(&self.call(), OUTPUT_LIMIT);
        result.map_err(|error| self.failed(name, &error))
    }

    /// Runs a program that may ask the user something, or whose hooks may. If
    /// the operation has no terminal, it fails when it asks.
    pub(crate) fn run_on_terminal(&self, name: &str, program: Program) -> ModelResult<Output> {
        let Some(terminal) = &self.terminal else {
            return self.run(name, program);
        };
        let mut terminal = terminal.lock().unwrap_or_else(PoisonError::into_inner);
        let result = program.run_on_terminal(&self.call(), OUTPUT_LIMIT, &mut terminal);
        result.map_err(|error| self.failed(name, &error))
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

/// The system's own reason where there is one, for a text that names the program.
pub(crate) fn reason(error: &ProcessError) -> String {
    error.source().unwrap_or(error).to_string()
}
