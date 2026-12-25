use super::*;
use crate::test_backend::call;

#[test]
pub(crate) fn a_way_to_sign_in_that_gwz_does_not_know_is_refused() {
    // The caller has more to offer then, on Windows.
    let unusable = remote_credential(
        &call(),
        Some("https://github.com/example/repo.git"),
        None,
        git2::CredentialType::DEFAULT,
        CredentialHelperPolicy::AllowConfigured,
    );
    let error = unusable.err().unwrap();
    assert!(error.message().contains("no way to sign in"), "{error}");
}
