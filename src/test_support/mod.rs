//! Support the crate's tests share.
//!
//! `temp_dir.rs` holds no tests and names nothing outside std, so an
//! integration test under `tests/` reaches the same file by `#[path]`
//! (`tests/diff_render_spike.rs` does).

mod temp_dir;
mod tests;

cfg_if::cfg_if! {
    if #[cfg(unix)] {
        // Only Unix rows serve a repository with git-daemon.
        mod fixture_port;
        mod git_daemon;
        mod git_daemon_tests;

        pub(crate) use fixture_port::fixture_port;
        pub(crate) use git_daemon::GitDaemon;
    }
}

pub(crate) use temp_dir::{TempDir, unique_dir};
