//! The methods that may reach remotes, by name, with their messages as bytes: for a core
//! that runs in a process of its own. Every other method works on this machine alone.

mod admission;
mod process;

pub use process::{ChildCore, be_the_core};

use gwz_connect::CallContext;

use super::*;
use crate::cbor::{DecodeError, try_decode};
use crate::model::{ErrorCode, ModelError, ModelResult};
use crate::operation::EventSink;
use crate::{Cbor, encode};

/// A request for one of these methods.
pub enum RemoteMethod {
    CloneWorkspace(crate::CloneWorkspaceRequest),
    InitFromSources(crate::InitFromSourcesRequest),
    CloneRepoMember(crate::CloneRepoMemberRequest),
    Materialize(crate::MaterializeRequest),
    PullHead(crate::PullHeadRequest),
    PullSnapshot(crate::PullSnapshotRequest),
    Push(crate::PushRequest),
    Fetch(crate::FetchRequest),
    Tag(crate::TagRequest),
}

fn unreadable(error: &DecodeError) -> ModelError {
    let text = format!("the other process of gwz sent a message that cannot be read: {error:?}");
    ModelError::new(ErrorCode::InternalError, text)
}

impl RemoteMethod {
    /// The name of the method, as the protocol has it, and the request's bytes.
    pub fn to_message(&self) -> (&'static str, Vec<u8>) {
        let (name, request) = match self {
            Self::CloneWorkspace(request) => ("clone_workspace", request.to_cbor()),
            Self::InitFromSources(request) => ("init_from_sources", request.to_cbor()),
            Self::CloneRepoMember(request) => ("clone_repo_member", request.to_cbor()),
            Self::Materialize(request) => ("materialize", request.to_cbor()),
            Self::PullHead(request) => ("pull_head", request.to_cbor()),
            Self::PullSnapshot(request) => ("pull_snapshot", request.to_cbor()),
            Self::Push(request) => ("push", request.to_cbor()),
            Self::Fetch(request) => ("fetch", request.to_cbor()),
            Self::Tag(request) => ("tag", request.to_cbor()),
        };
        (name, encode(&request))
    }

    /// The reverse of [`to_message`](Self::to_message).
    pub fn from_message(name: &str, request: &[u8]) -> ModelResult<Self> {
        let read = || -> Result<Option<Self>, DecodeError> {
            let request = &try_decode(request)?;
            Ok(Some(match name {
                "clone_workspace" => {
                    Self::CloneWorkspace(crate::CloneWorkspaceRequest::from_cbor(request)?)
                }
                "init_from_sources" => {
                    Self::InitFromSources(crate::InitFromSourcesRequest::from_cbor(request)?)
                }
                "clone_repo_member" => {
                    Self::CloneRepoMember(crate::CloneRepoMemberRequest::from_cbor(request)?)
                }
                "materialize" => Self::Materialize(crate::MaterializeRequest::from_cbor(request)?),
                "pull_head" => Self::PullHead(crate::PullHeadRequest::from_cbor(request)?),
                "pull_snapshot" => {
                    Self::PullSnapshot(crate::PullSnapshotRequest::from_cbor(request)?)
                }
                "push" => Self::Push(crate::PushRequest::from_cbor(request)?),
                "fetch" => Self::Fetch(crate::FetchRequest::from_cbor(request)?),
                "tag" => Self::Tag(crate::TagRequest::from_cbor(request)?),
                _ => return Ok(None),
            }))
        };
        let unknown = || {
            let text = format!("{name:?} is no method that reaches remotes");
            ModelError::new(ErrorCode::UnsupportedOperation, text)
        };
        read()
            .map_err(|error| unreadable(&error))?
            .ok_or_else(unknown)
    }

    /// Whether this request reaches remotes: one for tags may not.
    pub fn reaches_remotes(&self) -> bool {
        match self {
            Self::Tag(request) => {
                request.remote.is_some()
                    || matches!(request.op, crate::TagOp::Push | crate::TagOp::Fetch)
            }
            _ => true,
        }
    }

    pub fn meta(&self) -> &crate::RequestMeta {
        match self {
            Self::CloneWorkspace(request) => &request.meta,
            Self::InitFromSources(request) => &request.meta,
            Self::CloneRepoMember(request) => &request.meta,
            Self::Materialize(request) => &request.meta,
            Self::PullHead(request) => &request.meta,
            Self::PullSnapshot(request) => &request.meta,
            Self::Push(request) => &request.meta,
            Self::Fetch(request) => &request.meta,
            Self::Tag(request) => &request.meta,
        }
    }

    /// Runs the method's handler, in the directory that the request names, and gives its
    /// answer, also a failure, as bytes for [`read_answer`].
    pub fn run(
        self,
        backend: &crate::git::Git2Backend,
        call: &CallContext,
        operation_id: &str,
        events: &dyn EventSink,
    ) -> Vec<u8> {
        let response = self.respond(backend, call, operation_id, events);
        written(response, call)
    }

    /// The same for a request that came as a message. One that is no request of these
    /// methods is answered with a failure.
    pub(crate) fn run_message(
        name: &str,
        request: &[u8],
        backend: &crate::git::Git2Backend,
        call: &CallContext,
        operation_id: &str,
        events: &dyn EventSink,
    ) -> Vec<u8> {
        match Self::from_message(name, request) {
            Ok(method) => method.run(backend, call, operation_id, events),
            Err(error) => written(Err(error), call),
        }
    }

    fn respond(
        self,
        backend: &crate::git::Git2Backend,
        call: &CallContext,
        id: &str,
        events: &dyn EventSink,
    ) -> ModelResult<Cbor> {
        let start = &caller_directory(self.meta())?;
        Ok(match self {
            Self::CloneWorkspace(request) => {
                handle_clone_workspace_request(backend, call, start, request, id, events)?.to_cbor()
            }
            Self::InitFromSources(request) => {
                handle_init_from_sources(backend, call, start, request, id, events)?.to_cbor()
            }
            Self::CloneRepoMember(request) => {
                handle_clone_repo_member(backend, call, start, request, id, events)?.to_cbor()
            }
            Self::Materialize(request) => {
                handle_materialize(backend, call, start, request, id, events)?.to_cbor()
            }
            Self::PullHead(request) => {
                handle_pull_head_with_events(backend, call, start, request, id, events)?.to_cbor()
            }
            Self::PullSnapshot(request) => {
                handle_pull_snapshot(backend, call, start, request, id, events)?.to_cbor()
            }
            Self::Push(request) => {
                handle_push_with_events(backend, call, start, request, id, events)?.to_cbor()
            }
            Self::Fetch(request) => {
                handle_fetch_with_events(backend, call, start, request, id, events)?.to_cbor()
            }
            Self::Tag(request) => {
                let services = backend.operation_services();
                handle_tag_with_services(&services, backend, call, start, request, id)?.to_cbor()
            }
        })
    }
}

fn written(response: ModelResult<Cbor>, call: &CallContext) -> Vec<u8> {
    let mut answer = match response {
        Ok(response) => vec![(1, response)],
        Err(error) => {
            let meta = error.response_meta.as_ref();
            let meta = meta.map_or(Cbor::Null, |meta| meta.to_cbor());
            vec![(2, crate::GwzError::from(&error).to_cbor()), (3, meta)]
        }
    };
    answer.push((4, Cbor::Bool(call.cancel().is_cancelled())));
    encode(&Cbor::Map(answer))
}

/// Whether the call that this is the answer of was cancelled before its end. A Ctrl-C that
/// went to a program with the terminal cancels it where that program was started.
pub fn was_cancelled(answer: &[u8]) -> bool {
    let answer = try_decode(answer);
    answer.is_ok_and(|answer| matches!(answer.try_get(4), Ok(Cbor::Bool(true))))
}

/// Reads what [`RemoteMethod::run`] gave. `response` is the `from_cbor` of the method's
/// response.
pub fn read_answer<T>(
    answer: &[u8],
    response: impl FnOnce(&Cbor) -> Result<T, DecodeError>,
) -> ModelResult<T> {
    let read = || -> Result<ModelResult<T>, DecodeError> {
        let answer = try_decode(answer)?;
        if let Ok(given) = answer.try_get(1) {
            return response(given).map(Ok);
        }
        let error = crate::GwzError::from_cbor(answer.try_get(2)?)?;
        let meta = Some(answer.try_get(3)?).filter(|meta| !meta.is_null());
        Ok(Err(ModelError {
            code: error.code.into(),
            message: error.message,
            member_id: error.member_id,
            member_path: error.member_path,
            record_context: error.record_context.map(Box::new),
            response_meta: meta
                .map(crate::ResponseMeta::from_cbor)
                .transpose()?
                .map(Box::new),
        }))
    };
    read().unwrap_or_else(|error| Err(unreadable(&error)))
}
