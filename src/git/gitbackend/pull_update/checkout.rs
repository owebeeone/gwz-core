//! The checkouts pull runs, with the libgit2 flags git2 0.21 cannot name.

use std::collections::HashSet;

use git2::Binding;
use libgit2_sys::git_checkout_options;

/// libgit2 `GIT_CHECKOUT_DONT_REMOVE_EXISTING`. Under `core.ignorecase` (the macOS and
/// Windows default) a safe checkout that finds something where it writes a file removes
/// it, a directory with everything in it, and does not call that a conflict. With this
/// flag the write fails instead. git2 0.21 has no builder method for it, and libgit2-sys
/// 0.18 names no constant.
const GIT_CHECKOUT_DONT_REMOVE_EXISTING: u32 = 1 << 22;

cfg_if::cfg_if! {
    if #[cfg(unix)] {
        /// How a checkout opens the files it writes: libgit2's own flags, and never through
        /// a symbolic link. Where nothing is removed first, a link that has just appeared
        /// would lead the write to a file outside the repository.
        const FILE_OPEN_FLAGS: i32 =
            libc::O_CREAT | libc::O_TRUNC | libc::O_WRONLY | libc::O_NOFOLLOW;
    } else {
        /// Zero is libgit2's own choice; its `open` on Windows knows no flag for links.
        const FILE_OPEN_FLAGS: i32 = 0;
    }
}

/// Check `object` out over the worktree as pull does: nothing that is not tracked is
/// overwritten or removed.
pub(in crate::git::gitbackend) fn checkout_keeping(
    repo: &git2::Repository,
    object: &git2::Object<'_>,
) -> Result<(), git2::Error> {
    let strategy = keeping_strategy(repo, &object.peel_to_tree()?)?;
    checkout_with(repo, object, &mut pull_checkout(), strategy)
}

/// Start the rebase of HEAD onto `upstream`, every checkout of which is pull's.
pub(in crate::git::gitbackend) fn rebase_keeping<'repo>(
    repo: &'repo git2::Repository,
    upstream: &git2::AnnotatedCommit<'_>,
) -> Result<git2::Rebase<'repo>, git2::Error> {
    let strategy = keeping_strategy(repo, &repo.find_commit(upstream.id())?.tree()?)?;
    rebase_with(repo, upstream, pull_checkout(), strategy)
}

/// `git_rebase_init` with `strategy` added to the flags `checkout` sets.
pub(super) fn rebase_with<'repo>(
    repo: &'repo git2::Repository,
    upstream: &git2::AnnotatedCommit<'_>,
    checkout: git2::build::CheckoutBuilder<'_>,
    strategy: u32,
) -> Result<git2::Rebase<'repo>, git2::Error> {
    let mut options = git2::RebaseOptions::new();
    options.checkout_options(checkout);
    let mut rebase = std::ptr::null_mut();
    // SAFETY: `options` owns everything the copied struct points at and outlives the
    // call, in which libgit2 copies the struct. libgit2 uses the copy for later steps too, so
    // `checkout` must point at nothing that ends with this call, as pull's does not.
    // `repo` and `upstream` are live handles of the same repository, and the null branch
    // and onto mean HEAD and `upstream`. On success the rebase is a new handle, owned by
    // the returned value, that borrows `repo`.
    unsafe {
        let mut raw = std::ptr::read(options.raw());
        raw.checkout_options.checkout_strategy |= strategy;
        raw.checkout_options.file_open_flags = FILE_OPEN_FLAGS;
        let code = libgit2_sys::git_rebase_init(
            &mut rebase,
            repo.raw(),
            std::ptr::null(),
            upstream.raw(),
            std::ptr::null(),
            &raw,
        );
        if code < 0 {
            return Err(git2::Error::last_error(code));
        }
        Ok(git2::Rebase::from_raw(rebase))
    }
}

/// The flag that keeps a directory's untracked content, when the update from HEAD to
/// `target` writes a file where a tracked directory is. Any other update goes without:
/// with the flag libgit2 writes over an existing file instead of replacing it, which
/// fails on a read-only one.
pub(super) fn keeping_strategy(
    repo: &git2::Repository,
    target: &git2::Tree<'_>,
) -> Result<u32, git2::Error> {
    let head = match repo.head() {
        Ok(head) => head.peel_to_tree()?,
        Err(error) if error.code() == git2::ErrorCode::UnbornBranch => return Ok(0),
        Err(error) => return Err(error),
    };
    let diff = repo.diff_tree_to_tree(Some(&head), Some(target), None)?;
    let folded = |file: git2::DiffFile<'_>| {
        file.path_bytes()
            .map(|path| String::from_utf8_lossy(path).to_lowercase())
    };
    let mut directories = HashSet::new();
    for path in diff
        .deltas()
        .filter(|delta| delta.status() == git2::Delta::Deleted)
        .filter_map(|delta| folded(delta.old_file()))
    {
        directories.extend(
            path.match_indices('/')
                .map(|(end, _)| path[..end].to_owned()),
        );
    }
    let replaces_directory = diff
        .deltas()
        .filter(|delta| delta.status() == git2::Delta::Added)
        .filter_map(|delta| folded(delta.new_file()))
        .any(|path| directories.contains(&path));
    Ok(if replaces_directory {
        GIT_CHECKOUT_DONT_REMOVE_EXISTING
    } else {
        0
    })
}

/// A safe checkout that overwrites no ignored entry: one at a path it writes is a
/// conflict, which libgit2 finds before it writes or removes anything.
fn pull_checkout() -> git2::build::CheckoutBuilder<'static> {
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.safe().overwrite_ignored(false);
    checkout
}

/// `git_checkout_tree` with `strategy` added to the flags `builder` sets.
pub(super) fn checkout_with(
    repo: &git2::Repository,
    object: &git2::Object<'_>,
    builder: &mut git2::build::CheckoutBuilder<'_>,
    strategy: u32,
) -> Result<(), git2::Error> {
    // SAFETY: `options` is initialized by libgit2 before use; `builder`, whose callbacks
    // and strings `configure` points at, outlives the call; `repo` and `object` are live
    // handles of the same repository.
    let code = unsafe {
        let mut options = std::mem::MaybeUninit::<git_checkout_options>::zeroed();
        let init = libgit2_sys::git_checkout_init_options(
            options.as_mut_ptr(),
            libgit2_sys::GIT_CHECKOUT_OPTIONS_VERSION,
        );
        if init < 0 {
            return Err(git2::Error::last_error(init));
        }
        let options = options.assume_init_mut();
        builder.configure(options);
        options.checkout_strategy |= strategy;
        options.file_open_flags = FILE_OPEN_FLAGS;
        libgit2_sys::git_checkout_tree(repo.raw(), object.raw(), options)
    };
    if code < 0 {
        return Err(git2::Error::last_error(code));
    }
    Ok(())
}
