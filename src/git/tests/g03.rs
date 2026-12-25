use super::*;
use crate::test_backend::call;

#[test]
pub(crate) fn remote_credentials_support_ssh_agent_and_username_auth() {
    let ssh = remote_credential(
        &call(),
        Some("ssh://github.com/example/repo.git"),
        Some("git"),
        git2::CredentialType::SSH_KEY,
        CredentialHelperPolicy::Disabled,
        &mut 0u32,
    )
    .unwrap();
    assert!(ssh.has_username());

    let username = remote_credential(
        &call(),
        Some("ssh://github.com/example/repo.git"),
        None,
        git2::CredentialType::USERNAME,
        CredentialHelperPolicy::Disabled,
        &mut 0u32,
    )
    .unwrap();
    assert!(username.has_username());

    // The caller has more to offer then, on Windows.
    let unusable = remote_credential(
        &call(),
        Some("https://github.com/example/repo.git"),
        None,
        git2::CredentialType::DEFAULT,
        CredentialHelperPolicy::AllowConfigured,
        &mut 0u32,
    );
    let error = unusable.err().unwrap();
    assert!(error.message().contains("no way to sign in"), "{error}");
}
