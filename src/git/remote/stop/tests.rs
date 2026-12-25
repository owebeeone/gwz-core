use gwz_connect::Cancel;

use super::*;

fn failed() -> ModelError {
    ModelError::new(ErrorCode::ConnectionLost, "lost")
}

#[test]
fn a_cancelled_operation_starts_no_call() {
    let call = CallContext::new(Cancel::new(), None);
    call.cancel().cancel();
    let error = run(&call, || -> ModelResult<()> { panic!("started") });
    assert_eq!(error.unwrap_err().code, ErrorCode::Cancelled);
}

#[test]
fn what_libgit2_answers_after_a_cancel_is_a_cancel_unless_it_is_final() {
    let ended = |result| {
        let call = CallContext::new(Cancel::new(), None);
        run(&call, || {
            call.cancel().cancel();
            result
        })
    };
    assert_eq!(ended(Ok(7)).unwrap(), 7);
    assert_eq!(ended(Err(failed())).unwrap_err().code, ErrorCode::Cancelled);
    let refused = ModelError::new(ErrorCode::RemoteRejected, "no");
    let error = ended(Err(refused)).unwrap_err();
    assert_eq!(error.code, ErrorCode::RemoteRejected);
}

#[test]
fn a_failure_without_a_cancel_stays_as_it_is() {
    let call = CallContext::new(Cancel::new(), None);
    let error = run(&call, || Err::<(), _>(failed()));
    assert_eq!(error.unwrap_err().message, "lost");
}
