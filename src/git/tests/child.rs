//! Runs one test again in its own process, for what libgit2 reads once per
//! process: the home directory and the transport timeout.

use std::ffi::OsStr;
use std::process::Command;

const MARKER: &str = "GWZ_TEST_CHILD";

/// In the parent: run `test` (its path without the crate name) alone in a child
/// with `envs`, require that it passed, and return false. In that child: true.
pub(crate) fn in_child(test: &str, envs: &[(&str, &OsStr)]) -> bool {
    if std::env::var(MARKER).is_ok_and(|running| running == test) {
        return true;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env(MARKER, test)
        .envs(envs.iter().copied())
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}"
    );
    false
}
