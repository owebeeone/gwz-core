//! A cancel in the middle of each operation that works with remotes. One
//! repository is contacted at a time, so that it is known what was done.

use super::*;
use crate::git::{CallContext, Cancel};
use crate::model::ErrorCode;
use crate::operation::EventSink;
use crate::{EventKind, GwzErrorCode};

/// Cancels at the first event of this kind about this repository.
struct CancelAt {
    cancel: Cancel,
    kind: EventKind,
    path: &'static str,
    seen: CollectingSink,
}

impl CancelAt {
    fn new(kind: EventKind, path: &'static str) -> Self {
        Self {
            cancel: Cancel::new(),
            kind,
            path,
            seen: CollectingSink::default(),
        }
    }

    fn call(&self) -> CallContext {
        CallContext::new(self.cancel.clone(), None)
    }

    /// The repositories that were started.
    fn started(&self) -> Vec<String> {
        let started = |event: crate::OperationEvent| {
            (event.kind == EventKind::MemberStarted).then_some(event.member_path)?
        };
        self.seen.take().into_iter().filter_map(started).collect()
    }
}

impl EventSink for CancelAt {
    fn deliver(&self, event: crate::OperationEvent) {
        if event.kind == self.kind && event.member_path.as_deref() == Some(self.path) {
            // A driver need not end the process.
            assert!(self.cancel.cancel());
        }
        self.seen.deliver(event);
    }
}

fn one_at_a_time(meta: crate::RequestMeta) -> crate::RequestMeta {
    let policy = meta.policy.clone().unwrap_or_default();
    crate::RequestMeta {
        policy: Some(crate::OperationPolicy {
            concurrency: Some(1),
            ..policy
        }),
        ..meta
    }
}

fn assert_cancelled(row: &crate::MemberResponse) {
    assert_eq!(row.status, MemberStatus::Failed, "{row:?}");
    assert_eq!(row.error.as_ref().unwrap().code, GwzErrorCode::Cancelled);
}

#[test]
fn a_cancelled_fetch_starts_no_other_and_reports_the_finished() {
    let workspace = behind_workspace("cancel-fetch", &["a", "b", "c"]);
    let at = CancelAt::new(EventKind::MemberFinished, "repos/a");
    let request = crate::FetchRequest {
        meta: one_at_a_time(request_meta_with_workspace()),
    };
    let call = at.call();
    let root = workspace.root();
    let response =
        handle_fetch_with_events(&workspace.backend, &call, root, request, "op_fetch", &at);
    let response = response.unwrap().response;
    assert_eq!(response.meta.aggregate_status, AggregateStatus::Partial);
    let row = |id: &str| response.members.iter().find(|row| row.member_id == id);
    assert_eq!(row("mem_a").unwrap().error, None);
    assert_cancelled(row("mem_b").unwrap());
    assert_cancelled(row("mem_c").unwrap());
    assert_eq!(at.started().last().unwrap(), "repos/a");
}

fn pull(
    workspace: &BehindWorkspace,
    at: &CancelAt,
) -> crate::model::ModelResult<crate::PullHeadResponse> {
    let request = pull_head_request_with_sync(SyncBehavior::FfOnly);
    let request = crate::PullHeadRequest {
        meta: one_at_a_time(request.meta),
    };
    let (backend, root) = (&workspace.backend, workspace.root());
    handle_pull_head_with_events(backend, &at.call(), root, request, "op_pull", at)
}

#[test]
fn a_pull_cancelled_before_it_updates_leaves_every_repository_and_the_lock() {
    for (path, fetched) in [("repos/b", "repos/a."), ("", "repos/a, repos/b.")] {
        let workspace = behind_workspace("cancel-pull-fetch", &["a", "b"]);
        let at = CancelAt::new(EventKind::MemberStarted, path);
        if path.is_empty() {
            let cancel = at.cancel.clone();
            before_next_pull_barrier(move || assert!(cancel.cancel()));
        }
        let error = pull(&workspace, &at).unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        let end = format!("\nNo repository was updated. Already fetched: {fetched}");
        assert!(error.message.ends_with(&end), "{}", error.message);
        for (index, member) in workspace.members.iter().enumerate() {
            assert_eq!(workspace.head(index), member.before);
            assert_eq!(workspace.locked(index), member.before);
        }
        // Nothing is held or half done.
        workspace.pull(SyncBehavior::FfOnly);
        assert_eq!(workspace.locked(1), workspace.members[1].after);
    }
}

#[test]
fn a_pull_cancelled_between_two_updates_records_the_first() {
    let workspace = behind_workspace("cancel-pull-update", &["a", "b"]);
    let at = CancelAt::new(EventKind::MemberFinished, "");
    let cancel = at.cancel.clone();
    Git2Backend::before_next_prepared_execution(move || assert!(cancel.cancel()));
    let response = pull(&workspace, &at).unwrap();
    let status = response.response.meta.aggregate_status;
    assert_eq!(status, AggregateStatus::Partial);
    assert_cancelled(row(&response, "mem_b"));
    for (index, commit) in [&workspace.members[0].after, &workspace.members[1].before]
        .into_iter()
        .enumerate()
    {
        assert_eq!(&workspace.head(index), commit);
        assert_eq!(&workspace.locked(index), commit);
    }
    assert!(matches!(
        inspect_conf_integrity(workspace.root()),
        ConfIntegrityVerdict::Verified
    ));
}

#[test]
fn a_cancelled_materialize_keeps_what_is_there_and_can_go_on() {
    let workspace = behind_workspace("cancel-materialize", &["a", "b"]);
    workspace.pull(SyncBehavior::FfOnly);
    for member in &workspace.members {
        fs::remove_dir_all(&member.path).unwrap();
    }
    let at = CancelAt::new(EventKind::MemberFinished, "repos/a");
    let materialize = |call: &CallContext, events: &dyn EventSink| {
        let request = crate::MaterializeRequest {
            meta: one_at_a_time(request_meta_with_workspace()),
            ..materialize_lock_request(false)
        };
        let (backend, root) = (&workspace.backend, workspace.root());
        handle_materialize(backend, call, root, request, "op_materialize", events)
            .unwrap()
            .response
    };
    let response = materialize(&at.call(), &at);
    assert_eq!(response.meta.aggregate_status, AggregateStatus::Partial);
    assert_eq!(response.members[0].status, MemberStatus::Ok);
    assert_cancelled(&response.members[1]);
    assert_eq!(at.started(), ["repos/a"]);
    assert_eq!(workspace.head(0), workspace.members[0].after);
    assert!(!workspace.members[1].path.exists());

    let response = materialize(&call(), &CollectingSink::default());
    assert_eq!(response.meta.aggregate_status, AggregateStatus::Ok);
    assert_eq!(workspace.head(1), workspace.members[1].after);
}

#[test]
fn a_cancelled_init_keeps_the_finished_sources_or_nothing() {
    let source = behind_workspace("cancel-init-sources", &["a", "b"]);
    for (kind, path) in [
        (EventKind::MemberFinished, "x/a"),
        (EventKind::MemberStarted, "x/a"),
    ] {
        let temp = TempDir::new("cancel-init");
        let at = CancelAt::new(kind, path);
        let sources = source.members.iter().zip(["x/a", "x/b"]);
        let request = crate::InitFromSourcesRequest {
            meta: one_at_a_time(request_meta()),
            workspace_root: temp.path().to_string_lossy().into_owned(),
            sources: sources
                .map(|(member, path)| crate::SourceUrl {
                    url: member._fixture.remote_url().to_owned(),
                    path: Some(path.to_owned()),
                    remote_name: None,
                    branch: None,
                })
                .collect(),
            target: None,
            workspace_id: Some("ws_ops".to_owned()),
        };
        let (backend, root) = (&source.backend, temp.path());
        let result = handle_init_from_sources(backend, &at.call(), root, request, "op_init", &at);
        assert_eq!(at.started(), ["x/a"]);
        if kind == EventKind::MemberStarted {
            assert_eq!(result.unwrap_err().code, ErrorCode::Cancelled);
            assert!(!root.join("gwz.conf").exists() && !root.join("x/a").exists());
            assert!(!root.join(".git").exists() && !root.join(".gwz").exists());
            continue;
        }
        let response = result.unwrap().response;
        assert_eq!(response.meta.aggregate_status, AggregateStatus::Partial);
        assert_cancelled(&response.members[1]);
        let members: Vec<_> = read_lock(root).unwrap().members.into_keys().collect();
        assert_eq!(members, [response.members[0].member_id.clone()]);
        assert!(!root.join("x/b").exists());
    }
}

#[test]
fn a_cancelled_push_sends_nothing_more() {
    let workspace = behind_workspace("cancel-push", &["a", "b"]);
    workspace.pull(SyncBehavior::FfOnly);
    for member in &workspace.members {
        pin_fixture_identity(&member.path);
        let git = std::process::Command::new("git")
            .current_dir(&member.path)
            .args(["commit", "--allow-empty", "-qm", "work"])
            .status();
        assert!(git.unwrap().success());
    }
    let at = CancelAt::new(EventKind::MemberFinished, "repos/a");
    let mut request = push_request(None, None);
    request.meta = one_at_a_time(request.meta);
    let (backend, root) = (&workspace.backend, workspace.root());
    let response = handle_push_with_events(backend, &at.call(), root, request, "op_push", &at);
    let response = response.unwrap().response;
    assert_eq!(response.members[0].status, MemberStatus::Ok);
    assert_cancelled(&response.members[1]);
    let sent = |index: usize| {
        let remotes = backend.ls_remote(&call(), &workspace.members[index].path, "origin");
        let head = workspace.head(index);
        remotes.unwrap().iter().any(|entry| entry.target == head)
    };
    assert!(sent(0));
    assert!(!sent(1));
}

#[test]
fn a_cancelled_repo_clone_leaves_no_trace() {
    let workspace = behind_workspace("cancel-repo-clone", &["a"]);
    let at = CancelAt::new(EventKind::MemberStarted, "repos/new");
    let manifest = || fs::read_to_string(workspace.root().join("gwz.conf/gwz.yml")).unwrap();
    let before = manifest();
    let request = crate::CloneRepoMemberRequest {
        meta: request_meta(),
        source: crate::SourceUrl {
            url: workspace.members[0]._fixture.remote_url().to_owned(),
            path: Some("repos/new".to_owned()),
            remote_name: None,
            branch: None,
        },
        member_id: Some("mem_new".to_owned()),
        source_id: Some("src_new".to_owned()),
    };
    let (backend, root) = (&workspace.backend, workspace.root());
    let error = handle_clone_repo_member(backend, &at.call(), root, request, "op_clone", &at);
    assert_eq!(error.unwrap_err().code, ErrorCode::Cancelled);
    assert_eq!(manifest(), before);
    assert!(!root.join("repos/new").exists());
}
