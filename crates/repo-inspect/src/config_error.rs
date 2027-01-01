//! libgit2 repeats the rest of a configuration line in one of its parse errors
//! (`invalid escape at <text>`), and a line can hold a password. The text is
//! replaced by the file and line that hold it.

use std::path::{Path, PathBuf};

const INVALID_ESCAPE: &str = "invalid escape at ";

/// The message of `error` as it may be shown or logged. `near` is the
/// repository or configuration file being read, when the caller knows it; the
/// global and system files are always searched.
pub fn safe_git_message(error: &git2::Error, near: Option<&Path>) -> String {
    safe_message(error.message(), near)
}

/// [`safe_git_message`] for the message alone.
pub fn safe_message(message: &str, near: Option<&Path>) -> String {
    let Some(at) = message.find(INVALID_ESCAPE) else {
        return message.to_owned();
    };
    let rest = &message[at + INVALID_ESCAPE.len()..];
    let mut files = near.map(repository_files).unwrap_or_default();
    files.extend(
        [
            git2::Config::find_system(),
            git2::Config::find_xdg(),
            git2::Config::find_global(),
        ]
        .into_iter()
        .filter_map(Result::ok),
    );
    redacted(rest, files)
}

fn redacted(rest: &str, files: Vec<PathBuf>) -> String {
    let place = match locate(rest, files) {
        Some((file, line)) => format!("(in {}:{line})", file.display()),
        None => "in a Git configuration file (`git config --list --show-origin` names the file \
                 and line)"
            .to_owned(),
    };
    format!(
        "failed to parse config file: invalid escape {place}; the line is not shown because it \
         can hold a password"
    )
}

/// The first line, in `files` and what they include, that holds a backslash
/// followed by `rest`.
fn locate(rest: &str, mut files: Vec<PathBuf>) -> Option<(PathBuf, usize)> {
    let needle = format!("\\{rest}");
    let mut next = 0;
    // The bound stops an include cycle.
    while next < files.len() && next < 64 {
        let file = files[next].clone();
        next += 1;
        let Ok(bytes) = std::fs::read(&file) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let mut including = false;
        for (index, line) in text.lines().enumerate() {
            if line.contains(&needle) {
                return Some((file, index + 1));
            }
            let line = line.trim();
            if line.starts_with('[') {
                including = line.to_ascii_lowercase().starts_with("[include");
            } else if including
                && let Some((key, value)) = line.split_once('=')
                && key.trim().eq_ignore_ascii_case("path")
            {
                files.extend(included(&file, value.trim().trim_matches('"')));
            }
        }
    }
    None
}

/// An `include.path` value as git reads it: `~/` is the home folder, and a
/// relative path starts at the including file.
fn included(from: &Path, value: &str) -> Option<PathBuf> {
    if let Some(below) = value.strip_prefix("~/") {
        return std::env::var_os("HOME").map(|home| PathBuf::from(home).join(below));
    }
    from.parent().map(|parent| parent.join(value))
}

/// The configuration files of the repository at `path`: a worktree, a git
/// directory, or one configuration file.
fn repository_files(path: &Path) -> Vec<PathBuf> {
    if path.is_file() {
        return vec![path.to_path_buf()];
    }
    let dot_git = path.join(".git");
    let mut directories = vec![path.to_path_buf(), dot_git.clone()];
    if let Ok(text) = std::fs::read_to_string(&dot_git)
        && let Some(target) = text.trim().strip_prefix("gitdir:")
    {
        directories.push(path.join(target.trim()));
    }
    let common: Vec<PathBuf> = directories
        .iter()
        .filter_map(|directory| {
            std::fs::read_to_string(directory.join("commondir"))
                .ok()
                .map(|target| directory.join(target.trim()))
        })
        .collect();
    directories.extend(common);
    directories
        .iter()
        .flat_map(|directory| [directory.join("config"), directory.join("config.worktree")])
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    #[test]
    fn an_included_file_is_named_and_the_line_is_not_repeated() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        std::fs::write(&config, "[include]\n\tpath = extra\n").unwrap();
        std::fs::write(
            temp.path().join("extra"),
            "[http]\n\tproxy = http://CORP\\jdoe:dummy@proxy.invalid\n",
        )
        .unwrap();
        let message = redacted("jdoe:dummy@proxy.invalid", vec![config]);
        assert!(!message.contains("dummy"), "{message}");
        let extra = temp.path().join("extra");
        assert!(
            message.contains(&format!("(in {}:2)", extra.display())),
            "{message}"
        );
    }

    #[test]
    fn a_line_that_cannot_be_found_is_still_not_repeated() {
        let message = redacted("jdoe:dummy@proxy.invalid", Vec::new());
        assert!(!message.contains("dummy"), "{message}");
        assert!(message.contains("--show-origin"), "{message}");
    }
}
