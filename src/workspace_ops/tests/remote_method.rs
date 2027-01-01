//! The methods that may reach remotes, with their messages as bytes.

use crate::git::Git2Backend;
use crate::model::{ErrorCode, ModelError};
use crate::operation::NullSink;
use crate::test_backend::call;

use super::*;

fn from(directory: &std::path::Path) -> crate::RequestMeta {
    crate::RequestMeta {
        invocation: Some(crate::InvocationContext {
            caller_cwd: directory.to_str().unwrap().to_owned(),
        }),
        ..request_meta()
    }
}

fn run(method: &RemoteMethod) -> Vec<u8> {
    let (name, request) = method.to_message();
    let (backend, call) = (Git2Backend::new(), call());
    RemoteMethod::run_message(name, &request, &backend, &call, "op_there", &NullSink)
}

/// Each method's name and request come back as the same method. In a folder without a
/// workspace each one fails as its handler does, or answers.
#[test]
fn every_remote_method_survives_its_bytes() {
    let temp = TempDir::new("remote-method");
    let meta = from(temp.path());
    let all = [
        RemoteMethod::CloneWorkspace(crate::CloneWorkspaceRequest {
            meta: meta.clone(),
            url: "nowhere".to_owned(),
            target: "here".to_owned(),
        }),
        RemoteMethod::InitFromSources(crate::InitFromSourcesRequest {
            meta: meta.clone(),
            workspace_root: "relative".to_owned(),
            ..Default::default()
        }),
        RemoteMethod::CloneRepoMember(crate::CloneRepoMemberRequest {
            meta: meta.clone(),
            ..Default::default()
        }),
        RemoteMethod::Materialize(crate::MaterializeRequest {
            meta: meta.clone(),
            ..Default::default()
        }),
        RemoteMethod::PullHead(crate::PullHeadRequest { meta: meta.clone() }),
        RemoteMethod::PullSnapshot(crate::PullSnapshotRequest {
            meta: meta.clone(),
            snapshot_id: "one".to_owned(),
        }),
        RemoteMethod::Push(crate::PushRequest {
            meta: meta.clone(),
            ..Default::default()
        }),
        RemoteMethod::Fetch(crate::FetchRequest { meta: meta.clone() }),
        RemoteMethod::Tag(crate::TagRequest {
            meta,
            ..Default::default()
        }),
    ];
    let mut names = Vec::new();
    for method in all {
        let (name, request) = method.to_message();
        let again = RemoteMethod::from_message(name, &request).unwrap();
        assert_eq!(again.to_message(), (name, request));
        let failure = read_answer(&run(&method), |_| Ok(())).expect_err(name);
        assert_ne!(failure.code, ErrorCode::InternalError, "{name}: {failure}");
        names.push(name);
    }
    names.dedup();
    assert_eq!(names.len(), 9, "{names:?}");
}

#[test]
fn a_remote_method_answers_as_its_handler_does() {
    let temp = TempDir::new("remote-method-answer");
    let root = temp.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    handle_create_workspace(create_workspace_request(&root), "op_create").unwrap();
    let meta = crate::RequestMeta {
        selection: Some(crate::Selection {
            exclude_targets: vec!["@root".to_owned()],
            ..Default::default()
        }),
        ..from(&root)
    };
    let request = crate::FetchRequest { meta };
    let backend = Git2Backend::new();
    let direct = handle_fetch(&backend, &call(), &root, request.clone(), "op_there").unwrap();
    let answer = run(&RemoteMethod::Fetch(request));
    let answer = read_answer(&answer, crate::FetchResponse::from_cbor).unwrap();
    assert_eq!(answer, direct);
}

/// A failure keeps its code, its member, what it says of a record and its metadata.
#[test]
fn a_failure_of_a_remote_method_keeps_all_it_says() {
    let temp = TempDir::new("remote-method-failure");
    let request = crate::PushRequest {
        meta: from(temp.path()),
        ..Default::default()
    };
    let direct = handle_push(
        &Git2Backend::new(),
        &call(),
        temp.path(),
        request.clone(),
        "op_there",
    );
    let answer = run(&RemoteMethod::Push(request));
    let failure = read_answer(&answer, crate::PushResponse::from_cbor).unwrap_err();
    assert_eq!(failure, direct.unwrap_err());

    let whole = ModelError {
        record_context: Some(Box::new(crate::MergeRecordCompatibilityContext::default())),
        response_meta: Some(Box::new(crate::ResponseMeta::default())),
        ..ModelError::new(ErrorCode::MergeDrift, "moved").with_member("@root", ".")
    };
    let bytes = crate::encode(&crate::Cbor::Map(vec![
        (2, crate::GwzError::from(&whole).to_cbor()),
        (3, crate::ResponseMeta::default().to_cbor()),
    ]));
    assert_eq!(read_answer(&bytes, |_| Ok(())).unwrap_err(), whole);
}

#[test]
fn what_is_no_message_is_refused() {
    let refused = |name, bytes: &[u8]| RemoteMethod::from_message(name, bytes).err().unwrap();
    let empty = crate::encode(&crate::Cbor::Map(vec![]));
    assert_eq!(
        refused("status", &empty).code,
        ErrorCode::UnsupportedOperation
    );
    assert_eq!(refused("push", &empty).code, ErrorCode::InternalError);
    assert_eq!(refused("push", b"\xff").code, ErrorCode::InternalError);
    for bytes in [&b""[..], b"\xff", &empty] {
        let error = read_answer(bytes, |_| Ok(())).unwrap_err();
        assert_eq!(error.code, ErrorCode::InternalError);
    }
}

#[test]
fn an_answer_says_whether_the_call_was_cancelled() {
    let (backend, call) = (Git2Backend::new(), call());
    let answer = || RemoteMethod::run_message("x", b"", &backend, &call, "op", &NullSink);
    assert!(!was_cancelled(&answer()));
    call.cancel().cancel();
    assert!(was_cancelled(&answer()));
    assert!(!was_cancelled(b""));
}
