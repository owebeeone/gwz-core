//! What an init that records nothing takes back, and what it leaves alone.

use std::fs;
use std::path::Path;

use crate::EventKind;
use crate::git::Git2Backend;
use crate::model::{ErrorCode, ModelResult};
use crate::operation::{EventSink, NullSink};
use crate::test_backend::call;

use super::*;

/// Somebody else works in the folder when this event comes.
struct At<F>(EventKind, &'static str, F);

impl<F: Fn() + Send + Sync> EventSink for At<F> {
    fn deliver(&self, event: crate::OperationEvent) {
        if event.kind == self.0 && event.member_path.as_deref() == Some(self.1) {
            (self.2)();
        }
    }
}

/// One source at a time, in this order.
fn init(root: &Path, sources: &[(&str, &str)], events: &dyn EventSink) -> ModelResult<()> {
    let mut meta = request_meta();
    let policy = meta.policy.get_or_insert_default();
    policy.concurrency = Some(1);
    let sources = sources.iter().map(|(url, path)| crate::SourceUrl {
        url: (*url).to_owned(),
        path: Some((*path).to_owned()),
        remote_name: None,
        branch: None,
    });
    let request = crate::InitFromSourcesRequest {
        meta,
        workspace_root: root.to_string_lossy().into_owned(),
        sources: sources.collect(),
        target: None,
        workspace_id: Some("ws_ops".to_owned()),
    };
    let start = root.parent().unwrap();
    handle_init_from_sources(&Git2Backend::new(), &call(), start, request, "op", events).map(|_| ())
}

fn source(name: &str) -> RemoteFixture {
    let fixture = RemoteFixture::new(name);
    fixture.commit_and_push("README.md", "one", "initial", &Git2Backend::new());
    fixture
}

fn names(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn a_file_put_into_a_new_folder_during_the_clone_stays() {
    let source = source("rollback-foreign-source");
    let temp = TempDir::new("rollback-foreign");
    let missing = temp.path().join("missing.git");
    let sources = [
        (source.remote_url(), "x/a"),
        (missing.to_str().unwrap(), "y/b"),
    ];
    // In the new workspace, and in the folder above a member.
    for (folder, left) in [("", "mine"), ("x", "x")] {
        let root = temp.path().join(format!("new{folder}"));
        let mine = root.join(folder).join("mine");
        let put = At(EventKind::MemberFinished, "x/a", || {
            fs::write(&mine, "kept").unwrap();
        });
        init(&root, &sources, &put).unwrap_err();
        assert_eq!(fs::read_to_string(&mine).unwrap(), "kept");
        assert_eq!(names(&root), [left]);
        assert_eq!(names(mine.parent().unwrap()), ["mine"]);
    }
    // With nothing of anybody else, every folder that was made goes.
    init(&temp.path().join("over/new"), &sources, &NullSink).unwrap_err();
    assert!(!temp.path().join("over").exists());
}

#[test]
fn a_member_folder_of_somebody_else_stays() {
    let source = source("rollback-member-source");
    let temp = TempDir::new("rollback-member");
    let root = temp.path().join("new");
    let theirs = root.join("x/b/theirs");
    let put = At(EventKind::MemberFinished, "x/a", || {
        fs::create_dir(theirs.parent().unwrap()).unwrap();
        fs::write(&theirs, "kept").unwrap();
    });
    let sources = [(source.remote_url(), "x/a"), (source.remote_url(), "x/b")];
    let error = init(&root, &sources, &put).unwrap_err();
    assert_eq!(error.code, ErrorCode::PathCollision);
    assert_eq!(fs::read_to_string(&theirs).unwrap(), "kept");
    assert_eq!(
        (names(&root), names(&root.join("x"))),
        (vec!["x".into()], vec!["b".into()])
    );

    // Empty folders that were there before are there after.
    let old = temp.path().join("old");
    fs::create_dir_all(old.join("x/a")).unwrap();
    let missing = temp.path().join("missing.git");
    let sources = [
        (source.remote_url(), "x/a"),
        (missing.to_str().unwrap(), "x/b"),
    ];
    init(&old, &sources, &NullSink).unwrap_err();
    assert_eq!(names(&old), ["x"]);
    assert_eq!(names(&old.join("x")), ["a"]);
    assert!(names(&old.join("x/a")).is_empty());
}

#[test]
fn an_init_that_cannot_write_the_manifest_takes_back_the_clones() {
    let source = source("rollback-manifest-source");
    let temp = TempDir::new("rollback-manifest");
    let root = temp.path().join("new");
    let in_the_way = root.join("gwz.conf");
    let put = At(EventKind::MemberFinished, "a", || {
        fs::write(&in_the_way, "kept").unwrap();
    });
    init(&root, &[(source.remote_url(), "a")], &put).unwrap_err();
    assert_eq!(names(&root), ["gwz.conf"]);
    assert_eq!(fs::read_to_string(&in_the_way).unwrap(), "kept");
}

cfg_if::cfg_if! {
    if #[cfg(unix)] {
        #[test]
        fn a_symbolic_link_as_workspace_is_refused_before_anything_is_made() {
            let source = source("rollback-link-source");
            let temp = TempDir::new("rollback-link");
            let (real, link) = (temp.path().join("real"), temp.path().join("link"));
            fs::create_dir(&real).unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let error = init(&link, &[(source.remote_url(), "a")], &NullSink).unwrap_err();
            assert!(error.message.contains("symbolic link"), "{}", error.message);
            assert!(names(&real).is_empty());
        }
    }
}
