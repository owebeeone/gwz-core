//! An init that fails takes back its clones, and leaves alone what is not its own.

use std::fs;
use std::path::Path;

use crate::EventKind;
use crate::git::Git2Backend;
use crate::model::{ErrorCode, ModelResult};
use crate::operation::EventSink;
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
fn a_failed_init_deletes_nothing_but_its_clones() {
    let source = source("rollback-foreign-source");
    let temp = TempDir::new("rollback-foreign");
    let root = temp.path().join("new");
    let missing = temp.path().join("missing.git");
    // Somebody else works in the new workspace while the sources are cloned.
    let theirs = ["mine", "x/mine", ".git/mine", ".gwz/mine"].map(|name| root.join(name));
    let put = At(EventKind::MemberFinished, "x/a", || {
        for file in &theirs {
            fs::write(file, "kept").unwrap();
        }
    });
    let sources = [
        (source.remote_url(), "x/a"),
        (missing.to_str().unwrap(), "y/b"),
    ];
    init(&root, &sources, &put).unwrap_err();
    for file in &theirs {
        assert_eq!(fs::read_to_string(file).unwrap(), "kept");
    }
    assert!(root.join(".git/HEAD").is_file());
    assert_eq!(names(&root.join("x")), ["mine"]);
    assert!(!root.join("y/b").exists() && !root.join("gwz.conf").exists());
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
    assert_eq!(names(&root.join("x")), ["b"]);
}
