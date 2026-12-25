use super::*;
use crate::git::{CallContext, Cancel, check};

#[test]
fn a_cancel_lets_the_running_repository_end_and_contacts_no_other() {
    let cancel = Cancel::new();
    let call = CallContext::new(cancel.clone(), None);
    let targets = [".", "a", "b", "c"].map(|path| Target {
        path: Path::new("/ws").join(path),
        host: None,
        work: path,
    });
    let request = crate::TagRequest {
        meta: crate::RequestMeta {
            policy: Some(crate::OperationPolicy {
                concurrency: Some(1),
                ..Default::default()
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut done = Vec::new();
    let contact = |_: &Path, name| {
        check(&call)?;
        match name {
            "." => Err(ModelError::new(ErrorCode::ConnectionLost, "lost")),
            "a" => {
                cancel.cancel();
                Ok(())
            }
            _ => panic!("contacted {name}"),
        }
    };
    let result = each(
        &request,
        Path::new("/ws"),
        targets.into(),
        &mut done,
        contact,
    );
    // The cancel gives the code, though another failure came first.
    let error = result.unwrap_err();
    assert_eq!(error.code, ErrorCode::Cancelled);
    assert!(error.message.starts_with("@root: lost; b: "), "{error:?}");
    assert_eq!(done, ["a"]);
}
