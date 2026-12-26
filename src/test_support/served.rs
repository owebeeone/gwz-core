//! A connector to the repositories in a folder, for tests: plain Git answers.

use std::io::{Read as _, Write as _};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gwz_connect::{
    CallContext, Choice, Connector, Exchange, Failure, FailureKind, IdentityKind, Report, Service,
    Shape,
};
use gwz_git_url::{Address, Kind};

/// Serves SSH addresses as one conversation and `http://` ones request by request,
/// whatever their host. Others it does not serve.
pub(crate) struct Served {
    folder: PathBuf,
    pub(crate) opened: Mutex<Vec<Service>>,
    /// The key files that the choices named.
    pub(crate) chosen: Mutex<Vec<Option<PathBuf>>>,
    /// How many connections to a host they allowed.
    pub(crate) limits: Mutex<Vec<Option<NonZeroUsize>>>,
    /// Exchanges finished with nothing unread and no complaint from Git.
    pub(crate) finished: Arc<AtomicUsize>,
    /// The exchanges that were neither finished nor dropped.
    pub(crate) live: Arc<AtomicUsize>,
    /// How long an open takes, and the most that there were at a time.
    pub(crate) wait: Duration,
    pub(crate) peak: AtomicUsize,
    opening: AtomicUsize,
    /// The call that panics, `damage` to spoil a pack, or `no report` for a server
    /// that has none for a push.
    pub(crate) fault: &'static str,
}

impl Served {
    pub(crate) fn new(folder: impl Into<PathBuf>) -> Arc<Self> {
        Self::with_fault(folder, "")
    }

    pub(crate) fn with_fault(folder: impl Into<PathBuf>, fault: &'static str) -> Arc<Self> {
        Arc::new(Self::with(folder, fault, Duration::ZERO))
    }

    pub(crate) fn with(folder: impl Into<PathBuf>, fault: &'static str, wait: Duration) -> Self {
        Self {
            folder: folder.into(),
            opened: Mutex::default(),
            chosen: Mutex::default(),
            limits: Mutex::default(),
            finished: Arc::default(),
            live: Arc::default(),
            wait,
            peak: AtomicUsize::default(),
            opening: AtomicUsize::default(),
            fault,
        }
    }
}

/// Takes the capability out of a list, and out of a request, as a server that does not
/// know it leaves it unread.
fn without_report(data: &mut [u8]) {
    let word = b"report-status";
    while let Some(at) = data.windows(word.len()).position(|it| it == word) {
        data[at..at + word.len()].fill(b'x');
    }
}

fn lost(error: impl std::error::Error + Send + Sync + 'static) -> Failure {
    Failure::new(FailureKind::ConnectionLost, "the child is gone").with_source(error)
}

impl Connector for Served {
    fn shape(&self, address: &Address) -> Option<Shape> {
        match address.kind() {
            Kind::Ssh | Kind::Scp => Some(Shape::Conversation),
            Kind::Http => Some(Shape::Requests),
            _ => None,
        }
    }

    fn open(
        &self,
        context: &CallContext,
        address: &Address,
        service: Service,
        choice: &Choice,
    ) -> Result<Box<dyn Exchange>, Failure> {
        context.check()?;
        assert_ne!(self.fault, "open", "as the test wants");
        self.opened.lock().unwrap().push(service);
        self.chosen.lock().unwrap().push(choice.identity.clone());
        self.limits.lock().unwrap().push(choice.per_host);
        let opening = self.opening.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(opening, Ordering::SeqCst);
        std::thread::sleep(self.wait);
        self.opening.fetch_sub(1, Ordering::SeqCst);
        let requests = self.shape(address) == Some(Shape::Requests);
        let (program, list) = match service {
            Service::UploadPackList => ("upload-pack", true),
            Service::UploadPack => ("upload-pack", false),
            Service::ReceivePackList => ("receive-pack", true),
            Service::ReceivePack => ("receive-pack", false),
        };
        assert!(requests || list, "a conversation is opened with its list");
        let mut command = Command::new("git");
        command.arg(program);
        let mut first = Vec::new();
        if requests {
            command.arg("--stateless-rpc");
            if list {
                command.arg("--advertise-refs");
                let title = format!("# service=git-{program}\n");
                first = format!("{:04x}{title}0000", title.len() + 4).into_bytes();
            }
        }
        let mut child = command
            .arg(self.folder.join(address.path().trim_start_matches('/')))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.folder.join("no-settings"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(lost)?;
        self.live.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Conversation {
            input: child.stdin.take(),
            output: child.stdout.take().unwrap(),
            child,
            first,
            requests,
            identity: choice.identity.as_ref().map(|_| IdentityKind::KeyFile),
            finished: Arc::clone(&self.finished),
            live: Arc::clone(&self.live),
            fault: self.fault,
        }))
    }
}

struct Conversation {
    child: Child,
    input: Option<ChildStdin>,
    output: ChildStdout,
    first: Vec<u8>,
    requests: bool,
    identity: Option<IdentityKind>,
    finished: Arc<AtomicUsize>,
    live: Arc<AtomicUsize>,
    fault: &'static str,
}

impl Exchange for Conversation {
    fn read(&mut self, context: &CallContext, buffer: &mut [u8]) -> Result<usize, Failure> {
        context.check()?;
        assert_ne!(self.fault, "read", "as the test wants");
        if self.requests {
            self.input = None;
        }
        if self.first.is_empty() {
            let count = self.output.read(buffer).map_err(lost)?;
            if self.fault == "no report" {
                without_report(&mut buffer[..count]);
            }
            let mut read = buffer[..count].windows(4);
            if self.fault == "damage"
                && let Some(pack) = read.position(|it| it == b"PACK")
            {
                buffer[pack] = b'p';
            }
            return Ok(count);
        }
        let count = self.first.len().min(buffer.len());
        buffer[..count].copy_from_slice(&self.first[..count]);
        self.first.drain(..count);
        Ok(count)
    }

    fn write(&mut self, context: &CallContext, data: &[u8]) -> Result<(), Failure> {
        context.check()?;
        assert_ne!(self.fault, "write", "as the test wants");
        let input = self.input.as_mut().expect("a write after the answer");
        let mut data = data.to_vec();
        if self.fault == "no report" {
            without_report(&mut data);
        }
        input.write_all(&data).map_err(lost)
    }

    fn finish(&mut self, context: &CallContext) -> Result<(), Failure> {
        context.check()?;
        assert_ne!(self.fault, "finish", "as the test wants");
        let mut rest = Vec::new();
        self.output.read_to_end(&mut rest).map_err(lost)?;
        let status = self.child.wait().map_err(lost)?;
        let clean = rest.is_empty() && status.success();
        self.finished.fetch_add(clean.into(), Ordering::SeqCst);
        Ok(())
    }

    fn report(&self) -> Report {
        Report {
            attempts: 1,
            identity: self.identity,
            ..Report::default()
        }
    }
}

impl Drop for Conversation {
    fn drop(&mut self) {
        self.live.fetch_sub(1, Ordering::SeqCst);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
