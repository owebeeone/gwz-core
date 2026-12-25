//! A pull that fails after the barrier, once repositories have started to move: every
//! other member is still attempted, and the lock, the boundary, the answer and the event
//! stream all say what happened.

use super::*;
use crate::artifact::{ConfIntegrityVerdict, LOCK_PATH, inspect_conf_integrity, read_lock};
use crate::test_backend::call;
use crate::{AggregateStatus, MemberStatus, SyncBehavior};

mod cancelled;

/// A workspace whose members `mem_a`, `mem_b`, ... are each one commit behind their
/// remote, the lock recording the commit each one is on.
struct BehindWorkspace {
    temp: TempDir,
    backend: Git2Backend,
    members: Vec<BehindMember>,
}

struct BehindMember {
    id: String,
    path: PathBuf,
    before: String,
    after: String,
    _fixture: RemoteFixture,
}

fn behind_workspace(tag: &str, names: &[&str]) -> BehindWorkspace {
    let temp = TempDir::new(tag);
    let backend = Git2Backend::new();
    handle_create_workspace(create_workspace_request(temp.path()), "op_create").unwrap();
    let members = names
        .iter()
        .map(|name| {
            let (fixture, before, after) = seed_behind_member(
                &backend,
                temp.path(),
                &format!("repos/{name}"),
                &format!("{tag}-{name}"),
            );
            BehindMember {
                id: format!("mem_{name}"),
                path: temp.path().join("repos").join(name),
                before,
                after,
                _fixture: fixture,
            }
        })
        .collect::<Vec<_>>();
    let paths = names
        .iter()
        .map(|name| format!("repos/{name}"))
        .collect::<Vec<_>>();
    write_pull_fixture(
        temp.path(),
        members
            .iter()
            .zip(&paths)
            .map(|(member, path)| {
                (
                    member.id.as_str(),
                    path.as_str(),
                    member._fixture.remote_url(),
                    member.before.as_str(),
                )
            })
            .collect(),
    );
    BehindWorkspace {
        temp,
        backend,
        members,
    }
}

impl BehindWorkspace {
    fn root(&self) -> &Path {
        self.temp.path()
    }

    fn pull(&self, sync: SyncBehavior) -> (crate::PullHeadResponse, Vec<crate::EventKind>) {
        let events = CollectingSink::default();
        let result = handle_pull_head_with_events(
            &self.backend,
            &call(),
            self.root(),
            pull_head_request_with_sync(sync),
            "op_pull",
            &events,
        );
        let kinds = events.take().into_iter().map(|event| event.kind).collect();
        (result.unwrap(), kinds)
    }

    fn head(&self, index: usize) -> String {
        let head = self.backend.head(&self.members[index].path).unwrap();
        head.commit.unwrap()
    }

    fn locked(&self, index: usize) -> String {
        let lock = read_lock(self.root()).unwrap();
        lock.members[&self.members[index].id]
            .commit
            .clone()
            .unwrap()
    }
}

/// Hold a member's branch ref lock from just before the barrier, whose checks do not take
/// it, so that the member's own update fails and leaves the member as it was.
fn hold_branch_locks(members: &[&BehindMember]) {
    let locks = members
        .iter()
        .map(|member| member.path.join(".git/refs/heads/main.lock"))
        .collect::<Vec<_>>();
    before_next_pull_barrier(move || {
        for lock in &locks {
            fs::write(lock, "").unwrap();
        }
    });
}

fn row<'a>(response: &'a crate::PullHeadResponse, id: &str) -> &'a crate::MemberResponse {
    response
        .response
        .members
        .iter()
        .find(|row| row.member_id == id)
        .unwrap_or_else(|| panic!("no row for {id}: {:?}", response.response.members))
}

fn assert_failed(response: &crate::PullHeadResponse, id: &str, path: &str) {
    let row = row(response, id);
    assert_eq!(row.status, MemberStatus::Failed, "{row:?}");
    let error = row.error.as_ref().expect("a failed row carries its error");
    assert_eq!(error.member_id.as_deref(), Some(id));
    assert_eq!(error.member_path.as_deref(), Some(path));
    assert!(!error.message.is_empty());
}

#[test]
fn a_member_failing_after_the_barrier_leaves_the_others_pulled_and_recorded() {
    for sync in [
        SyncBehavior::FfOnly,
        SyncBehavior::Merge,
        SyncBehavior::Rebase,
    ] {
        let ws = behind_workspace("partial-one-fails", &["a", "b", "c"]);
        let root = seed_root_fast_forward(&ws.backend, ws.root());
        hold_branch_locks(&[&ws.members[1]]);

        let (response, events) = ws.pull(sync);

        assert_eq!(
            response.response.meta.aggregate_status,
            AggregateStatus::Partial,
            "{sync:?}"
        );
        assert_eq!(row(&response, "mem_a").status, MemberStatus::Ok);
        assert_eq!(row(&response, "mem_c").status, MemberStatus::Ok);
        assert_failed(&response, "mem_b", "repos/b");
        assert_eq!(response.response.members.len(), 3);
        assert_eq!(
            ws.backend.head(ws.root()).unwrap().commit.as_deref(),
            Some(root.remote.as_str())
        );
        for moved in [0, 2] {
            assert_eq!(ws.head(moved), ws.members[moved].after);
            assert_eq!(ws.locked(moved), ws.members[moved].after);
        }
        assert_eq!(ws.head(1), ws.members[1].before);
        assert_eq!(ws.locked(1), ws.members[1].before);
        assert!(matches!(
            inspect_conf_integrity(ws.root()),
            ConfIntegrityVerdict::Verified
        ));
        assert_eq!(events.last(), Some(&crate::EventKind::OperationFinished));
        let status = ws.backend.status(ws.root()).unwrap();
        assert_eq!(status.unstaged, 0, "the lock is staged: {status:?}");
        let exclude = fs::read_to_string(ws.root().join(".git/info/exclude")).unwrap();
        assert!(exclude.contains("/repos/b/"), "{exclude}");
    }
}

#[test]
fn a_pull_in_which_nothing_moves_is_failed_and_with_a_moved_root_partial() {
    for move_root in [false, true] {
        let ws = behind_workspace("partial-none-moves", &["a", "b"]);
        let _root = move_root.then(|| seed_root_fast_forward(&ws.backend, ws.root()));
        hold_branch_locks(&[&ws.members[0], &ws.members[1]]);

        let (response, events) = ws.pull(SyncBehavior::FfOnly);

        assert_eq!(
            response.response.meta.aggregate_status,
            if move_root {
                AggregateStatus::Partial
            } else {
                AggregateStatus::Failed
            }
        );
        assert_failed(&response, "mem_a", "repos/a");
        assert_failed(&response, "mem_b", "repos/b");
        for index in [0, 1] {
            assert_eq!(ws.head(index), ws.members[index].before);
            assert_eq!(ws.locked(index), ws.members[index].before);
        }
        assert_eq!(events.last(), Some(&crate::EventKind::OperationFinished));
    }
}

// The lock rewrite that follows a root fast-forward reads every member. One it cannot
// read must not stop the pull there, with the root moved and no member attempted.
#[test]
fn a_member_that_cannot_be_read_keeps_its_lock_entry_and_stops_nothing() {
    let ws = behind_workspace("partial-unreadable", &["a", "b"]);
    let root = seed_root_fast_forward(&ws.backend, ws.root());
    let head_file = ws.members[0].path.join(".git/HEAD");
    Git2Backend::before_next_prepared_execution(move || {
        fs::write(&head_file, "not a head\n").unwrap();
    });

    let (response, events) = ws.pull(SyncBehavior::FfOnly);

    assert_eq!(
        response.response.meta.aggregate_status,
        AggregateStatus::Partial
    );
    assert_eq!(
        ws.backend.head(ws.root()).unwrap().commit.as_deref(),
        Some(root.remote.as_str())
    );
    assert_failed(&response, "mem_a", "repos/a");
    assert_eq!(row(&response, "mem_b").status, MemberStatus::Ok);
    // No member's entry could be refreshed in the root's new lock, so the root says so.
    assert_failed(&response, "@root", ".");
    assert_eq!(response.response.members.len(), 3);
    assert_eq!(ws.locked(0), ws.members[0].before);
    assert_eq!(ws.head(1), ws.members[1].after);
    assert_eq!(ws.locked(1), ws.members[1].after);
    assert_eq!(events.last(), Some(&crate::EventKind::OperationFinished));
}

// The lock itself cannot be written: the answer still names the members that moved, and
// the failure is the root's row.
#[test]
fn a_lock_that_cannot_be_written_is_the_roots_failed_row() {
    let ws = behind_workspace("partial-lock", &["a", "b"]);
    let lock = ws.root().join(LOCK_PATH);
    Git2Backend::before_next_prepared_execution(move || {
        fs::remove_file(&lock).unwrap();
        fs::create_dir_all(lock.join("in-the-way")).unwrap();
    });

    let (response, events) = ws.pull(SyncBehavior::FfOnly);

    assert_eq!(
        response.response.meta.aggregate_status,
        AggregateStatus::Partial
    );
    assert_failed(&response, "@root", ".");
    assert_eq!(
        row(&response, "@root").target_kind,
        Some(crate::TargetKind::Root)
    );
    for (index, id) in ["mem_a", "mem_b"].into_iter().enumerate() {
        assert_eq!(row(&response, id).status, MemberStatus::Ok);
        assert_eq!(ws.head(index), ws.members[index].after);
    }
    assert_eq!(events.last(), Some(&crate::EventKind::OperationFinished));
}

// A root update that fails before the root moves still refuses the whole pull: nothing
// has changed, and the members were planned against the root it would have had.
#[test]
fn a_root_that_fails_to_move_refuses_the_pull_and_still_finishes_the_events() {
    let ws = behind_workspace("partial-root-stays", &["a"]);
    let root = seed_root_fast_forward(&ws.backend, ws.root());
    let held = ws.root().join(".git/refs/heads/main.lock");
    before_next_pull_barrier(move || fs::write(held, "").unwrap());
    let lock_before = fs::read(ws.root().join(LOCK_PATH)).unwrap();
    let events = CollectingSink::default();

    let error = handle_pull_head_with_events(
        &ws.backend,
        &call(),
        ws.root(),
        pull_head_request_with_sync(SyncBehavior::FfOnly),
        "op_pull",
        &events,
    )
    .unwrap_err();

    assert_eq!(error.member_id.as_deref(), Some("@root"));
    assert_eq!(
        ws.backend.head(ws.root()).unwrap().commit.as_deref(),
        Some(root.before.as_str())
    );
    assert_eq!(ws.head(0), ws.members[0].before);
    assert_eq!(
        fs::read(ws.root().join(LOCK_PATH)).unwrap(),
        lock_before,
        "a refused pull wrote the lock"
    );
    assert_eq!(
        events.take().last().map(|event| event.kind),
        Some(crate::EventKind::OperationFinished)
    );
}
