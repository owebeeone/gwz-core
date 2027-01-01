//! A core in a process of its own, and the client that starts it. They speak over the
//! core's standard input and output, as `gwz-wire` has it.

use std::ffi::OsString;
use std::io::{stdin, stdout};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gwz_connect::{CallContext, Connector, FailureKind};
use gwz_process::Program;
use gwz_wire::{Call, Core, accept, serve};

use super::{RemoteMethod, decoded, was_cancelled, written};
use crate::cbor::DecodeError;
use crate::git::{CloneHosts, Git2Backend, SharedTerminal};
use crate::model::{ErrorCode, ModelError, ModelResult};
use crate::operation::EventSink;
use crate::{Cbor, OperationEvent, encode};

/// What the client starts as the core, and what it has for it.
pub struct ChildCore<'a> {
    /// A program that calls [`be_the_core`] when it is given `arguments`.
    pub program: &'a Path,
    pub arguments: &'a [OsString],
    /// The version of both, which have to be the same.
    pub version: &'a str,
    /// What reaches remotes for the core, as far as the method needs that: see
    /// [`RemoteMethod::admitted`].
    pub connector: Arc<dyn Connector>,
    pub hosts: CloneHosts,
}

impl ChildCore<'_> {
    /// As [`RemoteMethod::run`], in a process that is started for this and has ended when
    /// this returns. `backend` only reads what the workspace's remotes are.
    ///
    /// A core that is cancelled while libgit2 is at work in a folder ends without an answer,
    /// which is a failure here.
    pub fn run(
        &self,
        method: &RemoteMethod,
        backend: &Git2Backend,
        call: &CallContext,
        operation_id: &str,
        events: &dyn EventSink,
    ) -> ModelResult<Vec<u8>> {
        let (connector, keys) = method.admitted(backend, Arc::clone(&self.connector), self.hosts);
        let (name, request) = method.to_message();
        let mut message = vec![
            (1, Cbor::Text(operation_id.to_owned())),
            (2, Cbor::Bytes(request)),
        ];
        let home = backend.home.as_deref().and_then(Path::to_str);
        message.extend(home.map(|home| (3, Cbor::Text(home.to_owned()))));
        let keys = keys.iter().filter_map(|key| key.to_str());
        let keys = keys.map(|key| Cbor::Text(key.to_owned())).collect();
        message.push((4, Cbor::Array(keys)));
        let message = Call {
            method: name.to_owned(),
            request: encode(&Cbor::Map(message)),
        };
        let mut told = |event: &[u8]| {
            // One that cannot be read is no reason to give up the command.
            let event = decoded(event).and_then(|event| OperationEvent::from_cbor(&event));
            if let Ok(event) = event {
                events.deliver(event);
            }
        };
        let failed = |text: String| {
            let text = format!("the core of gwz in a process of its own: {text}");
            ModelError::new(ErrorCode::InternalError, text)
        };
        let program = Program::new(self.program).args(self.arguments);
        let served = program.talk(call, |output, input| {
            let version = self.version;
            serve(call, output, input, version, &connector, message, &mut told)
        });
        let answer = served
            .map_err(|error| failed(error.to_string()))?
            .map_err(|failure| failed(failure.to_string()))?;
        if was_cancelled(&answer) {
            call.cancel().cancel();
        }
        Ok(answer)
    }
}

/// How long the core goes on when its client has ended: enough to stop what it can stop, as
/// `git` with its hooks, and no more, because nobody sees it.
const GRACE: Duration = Duration::from_secs(1);

/// What the client sends with a call, but for the method's name.
struct Sent {
    operation_id: String,
    request: Vec<u8>,
    home: Option<String>,
    /// The files of the keys that the client can read.
    keys: Vec<PathBuf>,
}

fn sent(message: &[u8]) -> Result<Sent, DecodeError> {
    let message = decoded(message)?;
    let keys = message.try_get(4)?.try_array()?.iter();
    Ok(Sent {
        operation_id: message.try_get(1)?.try_text()?,
        request: message.try_get(2)?.try_bytes()?,
        home: message.try_get(3).ok().map(Cbor::try_text).transpose()?,
        keys: keys
            .map(|key| key.try_text().map(PathBuf::from))
            .collect::<Result<_, _>>()?,
    })
}

/// Sends the events of the one call to the client.
struct Events<'a>(&'a Core);

impl EventSink for Events<'_> {
    fn deliver(&self, event: OperationEvent) {
        self.0.event(&encode(&event.to_cbor()));
    }
}

/// Is the core of the client at the other end of the standard input and output, for the one
/// call that it makes. The process is to end when this returns, and it is not to act on a
/// Ctrl-C: the client hears that as well, and says what it means here.
///
/// The programs that the core starts may use `terminal`. What went wrong is for the standard
/// error; there is nothing to say if the client has ended.
pub fn be_the_core(version: &str, terminal: Option<SharedTerminal>) -> Result<(), Option<String>> {
    // libgit2 does not look at a cancel while it writes files. What is left is then what a
    // `gwz` in one process leaves when it is killed.
    let gone = || {
        std::thread::sleep(GRACE);
        std::process::exit(1);
    };
    let (core, call) = accept(stdin(), stdout(), version, gone).map_err(|failure| {
        (failure.kind() != FailureKind::ConnectionLost).then(|| failure.to_string())
    })?;
    let mut backend = Git2Backend::for_operation(core.cancel().clone(), terminal)
        .ending_process_with(|| std::process::exit(1))
        .reaching_remotes_through(core.connector());
    let context = CallContext::new(core.cancel().clone(), None);
    let answer = match sent(&call.request) {
        Ok(sent) => {
            // `~/` in the path of a key means the same for both.
            backend.home = sent.home.map(PathBuf::from);
            backend.keys_of_client = sent.keys;
            let (method, request, id) = (&call.method, &sent.request, &sent.operation_id);
            RemoteMethod::run_message(method, request, &backend, &context, id, &Events(&core))
        }
        Err(error) => written(Err(super::unreadable(&error)), &context),
    };
    core.answer(&answer);
    Ok(())
}
