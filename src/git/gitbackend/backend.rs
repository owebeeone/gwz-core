use std::num::NonZeroUsize;
use std::path::PathBuf;

#[cfg(test)]
use super::*;

/// Runs the work that it is given. See [`Git2Backend::finishing_with`].
pub(crate) type Finish = std::sync::Arc<dyn Fn(&mut dyn FnMut()) + Send + Sync>;

#[derive(Clone)]
pub struct Git2Repository {
    pub(crate) filesystem: std::sync::Arc<dyn crate::filesystem::FileSystem>,
    pub(crate) identities: super::transport_support::identity::Selection,
    pub(crate) observations: super::transport_observations::TransportObservations,
    /// What Git's commit and tag read of the environment of this process.
    pub(crate) environment: std::sync::Arc<gwz_git::native_commit::GitEnvironment>,
    /// The name of the folder that this process was started in, if it has another one.
    pub(crate) called: Option<crate::git::called_name::CalledName>,
    pub(crate) programs: crate::git::programs::Programs,
    /// See [`Git2Backend::ending_process_with`].
    pub(crate) end_process: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    /// See [`Git2Backend::finishing_with`].
    pub(crate) finish: Option<Finish>,
    pub(crate) connector: Option<std::sync::Arc<dyn gwz_connect::Connector>>,
    /// What the connector may have open to one host at a time.
    pub(crate) per_host: Option<NonZeroUsize>,
    /// What `~/` stands for in the path of an SSH identity.
    pub(crate) home: Option<PathBuf>,
    /// In a core with a client of its own: the keys that the client can read, which also
    /// reads them. This process may have no right to.
    pub(crate) keys_of_client: Vec<PathBuf>,
}

cfg_if::cfg_if! {
    if #[cfg(test)] {
        /// In every test a piece of work that begins another one fails: a program's guard
        /// would wait for itself there.
        fn usual_finish() -> Option<Finish> {
            let at_work = std::sync::Mutex::new(std::collections::HashSet::new());
            Some(std::sync::Arc::new(move |work: &mut dyn FnMut()| {
                let thread = std::thread::current().id();
                let first = at_work.lock().unwrap().insert(thread);
                assert!(first, "a piece of work to finish has begun another one");
                let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
                at_work.lock().unwrap().remove(&thread);
                if let Err(panic) = done {
                    std::panic::resume_unwind(panic);
                }
            }))
        }
    } else {
        fn usual_finish() -> Option<Finish> {
            None
        }
    }
}

/// Compatibility name for existing callers.
pub type Git2Backend = Git2Repository;

impl std::fmt::Debug for Git2Repository {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Git2Repository")
            .field("identities", &self.identities)
            .field("observations", &self.observations)
            .finish_non_exhaustive()
    }
}

impl PartialEq for Git2Backend {
    fn eq(&self, other: &Self) -> bool {
        self.identities == other.identities
    }
}
impl Eq for Git2Backend {}

impl Git2Backend {
    /// A backend whose programs nobody cancels, and which may not ask the user anything:
    /// a hook or a signer that does fails its command. See [`Self::for_operation`].
    pub fn new() -> Self {
        super::transport_support::ensure_server_timeout();
        Self {
            filesystem: crate::filesystem::native_filesystem(),
            identities: Default::default(),
            observations: Default::default(),
            environment: std::sync::Arc::new(gwz_git::native_commit::GitEnvironment::from_vars(
                std::env::vars_os(),
            )),
            called: crate::git::called_name::CalledName::of_this_process(),
            programs: Default::default(),
            end_process: None,
            finish: usual_finish(),
            connector: None,
            per_host: NonZeroUsize::new(crate::operation::DEFAULT_MAX_PER_HOST),
            home: None,
            keys_of_client: Vec::new(),
        }
    }

    /// The backend of one operation. `cancel` ends the programs it starts, such
    /// as `git commit` with its hooks, and `terminal` is the program's only one.
    /// Without it, a hook or a signer that asks something fails its command.
    pub fn for_operation(
        cancel: gwz_connect::Cancel,
        terminal: Option<crate::git::SharedTerminal>,
    ) -> Self {
        Self {
            programs: crate::git::programs::Programs::new(cancel, terminal),
            ..Self::new()
        }
    }

    /// The same backend, for a program that ends when its operation is cancelled.
    /// A cancel calls `end`, which is not to return, if libgit2 is then at work with a
    /// remote that is a folder: it may not look at the cancel for a while. A call that
    /// a connector carries returns by itself.
    pub fn ending_process_with(self, end: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            end_process: Some(std::sync::Arc::new(end)),
            ..self
        }
    }

    /// The same backend, for a program that signals end. It calls `run` with the work of
    /// each commit or tag that it makes without `git`, and with each that writes an index, a
    /// working tree or a branch. They leave lock files if the process ends in them. `run` is to
    /// call it once, and to put off the end of the process until it returns. Several threads may
    /// do so at once. The work is in one repository, and waits for nobody.
    pub fn finishing_with(self, run: impl Fn(&mut dyn FnMut()) + Send + Sync + 'static) -> Self {
        Self {
            finish: Some(std::sync::Arc::new(run)),
            ..self
        }
    }

    /// As [`Self::unbroken`], and a cancel during the work is for the operation to act on,
    /// which looks at it before it begins the next.
    pub(crate) fn finished<T>(&self, work: impl FnOnce() -> T) -> T {
        let _heard = self.programs.hears_cancel();
        self.unbroken(work)
    }

    /// Does `work`, in which the process is not to end. See [`Self::finishing_with`].
    pub(crate) fn unbroken<T>(&self, work: impl FnOnce() -> T) -> T {
        let Some(finish) = &self.finish else {
            return work();
        };
        let (mut work, mut done) = (Some(work), None);
        finish(&mut || done = work.take().map(|work| work()));
        done.expect("what finishes the work has called it")
    }

    /// The same backend, with the user's home folder. Without it the path of an SSH
    /// identity cannot begin with `~/`.
    pub fn with_home(self, home: PathBuf) -> Self {
        Self {
            home: Some(home),
            ..self
        }
    }

    /// The same backend, reaching every remote that `connector` serves through it.
    /// Of the others only a folder on this machine can be used: any other address
    /// is refused. `connector` also decides how to sign in.
    pub fn reaching_remotes_through(
        self,
        connector: std::sync::Arc<dyn gwz_connect::Connector>,
    ) -> Self {
        Self {
            connector: Some(connector),
            ..self
        }
    }

    /// Compose the filesystem and repository services for one operation from
    /// this exact production backend.
    ///
    /// Command drivers pass the returned opaque value to core entry points;
    /// they do not select a fake or native implementation through global
    /// process state.
    pub fn operation_services(&self) -> crate::operation_context::OperationServices {
        crate::operation_context::OperationServices::from_services(
            self.filesystem.clone(),
            std::sync::Arc::new(self.clone()),
        )
    }

    #[cfg(test)]
    pub(crate) fn before_next_prepared_execution(callback: impl FnOnce() + 'static) {
        BEFORE_PREPARED_EXECUTION.with(|slot| {
            assert!(
                slot.borrow_mut().replace(Box::new(callback)).is_none(),
                "a prepared-execution callback is already installed"
            );
        });
    }

    #[cfg(test)]
    pub(crate) fn before_next_scoped_commit_ref_lock(callback: impl FnOnce() + 'static) {
        BEFORE_SCOPED_COMMIT_REF_LOCK.with(|slot| {
            assert!(
                slot.borrow_mut().replace(Box::new(callback)).is_none(),
                "a scoped-commit callback is already installed"
            );
        });
    }

    #[cfg(test)]
    pub(crate) fn before_next_preservation_stash(callback: impl FnOnce() + 'static) {
        BEFORE_PRESERVATION_STASH.with(|slot| {
            assert!(
                slot.borrow_mut().replace(Box::new(callback)).is_none(),
                "a preservation-stash callback is already installed"
            );
        });
    }
}

#[cfg(test)]
thread_local! {
    static PREPARATION_CALL_COUNT: Cell<usize> = const { Cell::new(0) };
    static BEFORE_PREPARED_EXECUTION: RefCell<Option<Box<dyn FnOnce()>>> =
        const { RefCell::new(None) };
    static BEFORE_SCOPED_COMMIT_REF_LOCK: RefCell<Option<Box<dyn FnOnce()>>> =
        const { RefCell::new(None) };
    static BEFORE_PRESERVATION_STASH: RefCell<Option<Box<dyn FnOnce()>>> =
        const { RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn record_preparation_call() {
    PREPARATION_CALL_COUNT.set(PREPARATION_CALL_COUNT.get() + 1);
}

#[cfg(not(test))]
pub(super) fn record_preparation_call() {}

#[cfg(test)]
pub(super) fn run_before_prepared_execution() {
    if let Some(callback) = BEFORE_PREPARED_EXECUTION.with(|slot| slot.borrow_mut().take()) {
        callback();
    }
}

#[cfg(not(test))]
pub(super) fn run_before_prepared_execution() {}

#[cfg(test)]
pub(super) fn run_before_scoped_commit_ref_lock() {
    if let Some(callback) = BEFORE_SCOPED_COMMIT_REF_LOCK.with(|slot| slot.borrow_mut().take()) {
        callback();
    }
}

#[cfg(not(test))]
pub(super) fn run_before_scoped_commit_ref_lock() {}

#[cfg(test)]
pub(super) fn run_before_preservation_stash() {
    if let Some(callback) = BEFORE_PRESERVATION_STASH.with(|slot| slot.borrow_mut().take()) {
        callback();
    }
}

#[cfg(not(test))]
pub(super) fn run_before_preservation_stash() {}

impl Default for Git2Backend {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod merge_interface_tests {
    use super::*;

    #[test]
    fn merge_simulation_is_wired_to_the_production_backend() {
        let backend = Git2Backend::new();
        let error = backend
            .merge_simulate(Path::new("missing"), "before", "source")
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::GitCommandFailed);
    }

    #[test]
    fn status_contract_distinguishes_recovery_relevant_dirt() {
        let status = GitStatus {
            staged: 1,
            unstaged: 2,
            untracked: 3,
            ignored: 4,
            unresolved: 5,
            ..GitStatus::default()
        };
        assert_eq!(
            (status.staged, status.unstaged, status.untracked),
            (1, 2, 3)
        );
        assert_eq!((status.ignored, status.unresolved), (4, 5));
    }
}
