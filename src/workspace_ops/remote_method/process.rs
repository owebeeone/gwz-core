//! A core in a process of its own, and the client that starts it. They speak over the
//! core's standard input and output, as `gwz-wire` has it.

use std::ffi::OsString;
use std::io::{stdin, stdout};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gwz_connect::{CallContext, Connector, FailureKind};
use gwz_process::Program;
use gwz_wire::{Call, Core, accept, serve};

use super::{RemoteMethod, was_cancelled, written};
use crate::cbor::{DecodeError, try_decode};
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
        let connector = method.admitted(backend, Arc::clone(&self.connector), self.hosts);
        let (name, request) = method.to_message();
        let mut message = vec![
            (1, Cbor::Text(operation_id.to_owned())),
            (2, Cbor::Bytes(request)),
        ];
        let home = backend.home.as_deref().and_then(Path::to_str);
        message.extend(home.map(|home| (3, Cbor::Text(home.to_owned()))));
        let message = Call {
            method: name.to_owned(),
            request: encode(&Cbor::Map(message)),
        };
        let mut told = |event: &[u8]| {
            // One that cannot be read is no reason to give up the command.
            let event = try_decode(event).and_then(|event| OperationEvent::from_cbor(&event));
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
    let (core, call) = accept(stdin(), stdout(), version).map_err(|failure| {
        (failure.kind() != FailureKind::ConnectionLost).then(|| failure.to_string())
    })?;
    let mut backend = Git2Backend::for_operation(core.cancel().clone(), terminal)
        .ending_process_with(|| std::process::exit(1))
        .reaching_remotes_through(core.connector())
        .with_keys_of_another_process();
    let context = CallContext::new(core.cancel().clone(), None);
    let read = || -> Result<(String, Vec<u8>, Option<String>), DecodeError> {
        let request = try_decode(&call.request)?;
        Ok((
            request.try_get(1)?.try_text()?,
            request.try_get(2)?.try_bytes()?,
            request.try_get(3).ok().map(Cbor::try_text).transpose()?,
        ))
    };
    let answer = match read() {
        Ok((operation_id, request, home)) => {
            // `~/` in the path of a key means the same for both.
            backend.home = home.map(PathBuf::from);
            let (events, method) = (Events(&core), &call.method);
            RemoteMethod::run_message(method, &request, &backend, &context, &operation_id, &events)
        }
        Err(error) => written(Err(super::unreadable(&error)), &context),
    };
    core.answer(&answer);
    Ok(())
}
