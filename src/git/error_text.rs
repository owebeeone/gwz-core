//! What a libgit2 failure says to the user.

use std::path::Path;

pub(crate) use gwz_repo_inspect::safe_git_message;

/// libssh2 on Windows without `LIBSSH2_ECDSA_WINCNG` offers no key exchange
/// that current servers accept. `build_lacks_it` is what `build.rs` saw.
pub(crate) fn key_exchange_advice(message: String, build_lacks_it: bool) -> String {
    if !build_lacks_it || !message.contains("Unable to exchange encryption keys") {
        return message;
    }
    format!(
        "{message}. This gwz build lacks the Windows setting LIBSSH2_ECDSA_WINCNG, so it cannot \
         offer the key exchanges SSH servers now require. Rebuild with \
         CFLAGS_x86_64_pc_windows_msvc=-DLIBSSH2_ECDSA_WINCNG set, or use the released gwz \
         binaries."
    )
}

/// The message for a failure of an operation on the repository at `near`.
pub(crate) fn message(error: &git2::Error, near: Option<&Path>) -> String {
    key_exchange_advice(
        safe_git_message(error, near),
        option_env!("GWZ_LIBSSH2_ECDSA_WINCNG_MISSING").is_some(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_build_without_the_setting_is_told_to_set_it() {
        let failed = "failed to start SSH session: Unable to exchange encryption keys";
        let advised = key_exchange_advice(failed.to_owned(), true);
        for text in [
            failed,
            "CFLAGS_x86_64_pc_windows_msvc=-DLIBSSH2_ECDSA_WINCNG",
            "released gwz binaries",
        ] {
            assert!(advised.contains(text), "{advised}");
        }
        assert_eq!(key_exchange_advice(failed.to_owned(), false), failed);
        assert_eq!(key_exchange_advice("other".to_owned(), true), "other");
    }
}
