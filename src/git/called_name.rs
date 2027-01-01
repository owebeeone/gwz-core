//! The name by which the user knows a folder, where that is not its real one.
//!
//! The system knows only the real name of the folder that GWZ runs in. If the user came
//! there through a link, `PWD` has the other name, and Git goes by both: a section of its
//! configuration can be meant for a folder (`[includeIf "gitdir:~/work/"]`) that is named
//! in either way.

use std::path::{Path, PathBuf};
use std::{env, fs};

/// One folder with both of its names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CalledName {
    real: PathBuf,
    called: PathBuf,
}

impl CalledName {
    /// Of the folder that this process runs in, or `None` if it goes by its real name.
    pub(crate) fn of_this_process() -> Option<Self> {
        // On Windows a shell like that of Git has a name there that only it understands.
        let called = env::var_os("PWD").filter(|_| cfg!(unix))?;
        Self::new(env::current_dir().ok()?, called.into())
    }

    /// The highest folder above `real` that is known by another name, which `called` ends in.
    fn new(mut real: PathBuf, mut called: PathBuf) -> Option<Self> {
        let plain = called.components().collect::<PathBuf>().as_os_str() == called.as_os_str();
        let steps = called.components().any(|part| part.as_os_str() == "..");
        if !called.is_absolute() || !plain || steps || called == real || !same(&called, &real) {
            return None;
        }
        while let (Some(one), Some(other)) = (real.parent(), called.parent())
            && real.file_name() == called.file_name()
            && one != other
            && same(one, other)
        {
            (real, called) = (one.to_path_buf(), other.to_path_buf());
        }
        Some(Self { real, called })
    }

    /// The name of `path` that the user knows it by.
    pub(crate) fn name(&self, path: &Path) -> PathBuf {
        match path.strip_prefix(&self.real) {
            Ok(rest) if rest.as_os_str().is_empty() => self.called.clone(),
            Ok(rest) => self.called.join(rest),
            Err(_) => path.to_path_buf(),
        }
    }
}

fn same(one: &Path, other: &Path) -> bool {
    matches!((fs::canonicalize(one), fs::canonicalize(other)), (Ok(one), Ok(other)) if one == other)
}

cfg_if::cfg_if! {
    if #[cfg(all(test, unix))] {
        mod tests;
    }
}
