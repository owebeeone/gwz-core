//! The user's own settings for GWZ: `.gwz.conf/config` in the home folder, in the format of
//! Git's configuration. They are about the user's passwords, so nothing that a workspace or
//! a repository brings along can set them.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::path::Path;

use gwz_connect::{Failure, FailureKind, NameAlone, RefusedSession, SignInRules};

const REFUSED_SESSION: &str = "https.refusedWindowsSession";
const NAME_ALONE: &str = "https.nameWithoutPassword";
const PROCESS: &str = "core.process";
const CLONE_HOSTS: &str = "core.cloneHosts";
const COMMITS: &str = "git.commits";

/// Where the core of GWZ runs, which works on repositories and holds no credential.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoreProcess {
    /// In the process of the program that the user started.
    #[default]
    Inside,
    /// In a process of its own, for the commands that reach remotes.
    Child,
}

/// The hosts that a core in a process of its own may reach for a new repository.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloneHosts {
    /// Those of an address that the command or the workspace already names.
    #[default]
    SameHost,
    /// Any that a workspace names which is only being cloned.
    Any,
}

/// Who makes commits and tags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Commits {
    /// GWZ, where the result is exactly Git's, and else the program `git`.
    #[default]
    Auto,
    /// Always the program `git`.
    Program,
}

/// What the user has settled about signing in over HTTPS. Where there is no such file yet, one
/// is written that says what holds. If that cannot be done, or there is no home folder, or
/// one that this user may not look into, the same holds without a file.
pub fn sign_in_rules(home: Option<&Path>) -> Result<SignInRules, Failure> {
    let usual = SignInRules::default();
    if let Some(home) = absolute(home) {
        write_if_missing(home, &text(usual));
    }
    Ok(SignInRules {
        refused_session: setting(
            home,
            REFUSED_SESSION,
            usual.refused_session,
            &REFUSED_SESSIONS,
        )?,
        name_alone: setting(home, NAME_ALONE, usual.name_alone, &NAMES_ALONE)?,
    })
}

/// What the user has settled about a core in a process of its own, in the same file, which
/// this does not write.
pub fn core_process(home: Option<&Path>) -> Result<(CoreProcess, CloneHosts), Failure> {
    let (process, hosts) = Default::default();
    Ok((
        setting(home, PROCESS, process, &PROCESSES)?,
        setting(home, CLONE_HOSTS, hosts, &HOSTS)?,
    ))
}

/// What the user has settled about commits and tags, in the same file, which this does
/// not write.
pub(crate) fn commits(home: Option<&Path>) -> Result<Commits, Failure> {
    setting(home, COMMITS, Commits::default(), &COMMITTERS)
}

/// A home that is not absolute would be a folder of whatever workspace this runs in.
fn absolute(home: Option<&Path>) -> Option<&Path> {
    home.filter(|home| home.is_absolute())
}

fn write_if_missing(home: &Path, text: &str) {
    let folder = home.join(".gwz.conf");
    let file = folder.join("config");
    let there = fs::symlink_metadata(&file);
    if there.is_err_and(|error| error.kind() == ErrorKind::NotFound) {
        // Another gwz may write the same at the same time; the file that is there stays.
        let _ = fs::create_dir(&folder);
        let new = OpenOptions::new().write(true).create_new(true).open(&file);
        let _ = new.and_then(|mut new| new.write_all(text.as_bytes()));
    }
}

/// The value of `key` in the user's file, or `usual`.
fn setting<T: Copy>(
    home: Option<&Path>,
    key: &str,
    usual: T,
    words: &[(&str, T); 2],
) -> Result<T, Failure> {
    let Some(home) = absolute(home) else {
        return Ok(usual);
    };
    let folder = home.join(".gwz.conf");
    let file = folder.join("config");
    let unread = |error| {
        let text = format!("~/.gwz.conf/config cannot be read: {error}");
        Failure::new(FailureKind::BadSetting, text)
    };
    // A link that leads nowhere is there, and is told below as a file that cannot be read.
    if let Err(error) = fs::symlink_metadata(&file) {
        if fs::symlink_metadata(&folder).is_ok_and(|folder| folder.is_symlink()) {
            fs::metadata(&folder).map_err(unread)?;
        }
        return match error.kind() {
            ErrorKind::NotFound | ErrorKind::PermissionDenied | ErrorKind::NotADirectory => {
                Ok(usual)
            }
            _ => Err(unread(error)),
        };
    }
    // The library takes a file that is not there for an empty one.
    fs::metadata(&file).map_err(unread)?;
    let unusable = |error| unusable(error, home);
    let config = git2::Config::open(&file).map_err(unusable)?;
    one_of(&config, key, usual, words, unusable)
}

const REFUSED_SESSIONS: [(&str, RefusedSession); 2] = [
    ("stop", RefusedSession::Stop),
    ("askHelper", RefusedSession::AskHelper),
];
const NAMES_ALONE: [(&str, NameAlone); 2] =
    [("try", NameAlone::Try), ("askHelper", NameAlone::AskHelper)];
const PROCESSES: [(&str, CoreProcess); 2] = [
    ("inside", CoreProcess::Inside),
    ("child", CoreProcess::Child),
];
const HOSTS: [(&str, CloneHosts); 2] =
    [("sameHost", CloneHosts::SameHost), ("any", CloneHosts::Any)];

const COMMITTERS: [(&str, Commits); 2] = [("auto", Commits::Auto), ("program", Commits::Program)];

/// The library names the file with its folder, which has the user's name in it.
fn unusable(error: git2::Error, home: &Path) -> Failure {
    let forward = home.to_string_lossy().replace('\\', "/");
    let said = error.message().replace(&*home.to_string_lossy(), "~");
    let said = said.replace(&forward, "~");
    let text = format!("~/.gwz.conf/config cannot be read as a file of Git's format: {said}");
    Failure::new(FailureKind::BadSetting, text)
}

/// The value of `key`, which is one of two words.
fn one_of<T: Copy>(
    config: &git2::Config,
    key: &str,
    usual: T,
    words: &[(&str, T); 2],
    unusable: impl Fn(git2::Error) -> Failure,
) -> Result<T, Failure> {
    let value = match config.get_string(key) {
        Ok(value) => value,
        Err(error) if error.code() == git2::ErrorCode::NotFound => return Ok(usual),
        Err(error) => return Err(unusable(error)),
    };
    let mut known = words.iter();
    let known = known.find(|(word, _)| word.eq_ignore_ascii_case(&value));
    known.map(|(_, meaning)| *meaning).ok_or_else(|| {
        let [(one, _), (other, _)] = words;
        let text = format!("{key} in ~/.gwz.conf/config has to be {one} or {other}");
        Failure::new(FailureKind::BadSetting, text)
    })
}

fn word<T: PartialEq>(meaning: T, words: &[(&'static str, T)]) -> &'static str {
    let mut known = words.iter();
    known
        .find(|(_, one)| *one == meaning)
        .map_or("", |(word, _)| word)
}

/// The file as GWZ writes it.
fn text(rules: SignInRules) -> String {
    let refused_session = word(rules.refused_session, &REFUSED_SESSIONS);
    let name_alone = word(rules.name_alone, &NAMES_ALONE);
    let process = word(CoreProcess::default(), &PROCESSES);
    let hosts = word(CloneHosts::default(), &HOSTS);
    let commits = word(Commits::default(), &COMMITTERS);
    format!(
        "\
# Your settings for gwz and gwz-py. gwz wrote this file because there was none, and does not
# change it. It has the format of Git's configuration, so this changes a setting too, in
# PowerShell and in a shell like bash:
#   git config --file \"$HOME/.gwz.conf/config\" https.refusedWindowsSession askHelper

[https]
\t# On Windows, a server may ask for the account that you are signed in with, refuse it, and
\t# also take a password. (Where a server asks only for a password, the helper is asked.)
\t#   stop       end with an error, and ask nobody for a password
\t#   askHelper  ask the Git credential helper for a password, as git does
\trefusedWindowsSession = {refused_session}

\t# The address of a remote has a user name and no password, as https://NAME@HOST/.
\t#   try        send the name without a password first, as git does: some servers take a token
\t#              that way. A server may count it as a failed sign-in.
\t#   askHelper  ask the Git credential helper for the password at once
\tnameWithoutPassword = {name_alone}

[core]
\t# Where the part of gwz runs that works on your repositories and has no credentials, for
\t# commands that reach remotes.
\t#   inside  in the same process, which starts faster
\t#   child   in a process of its own, which gets only what the command needs from remotes
\tprocess = {process}

\t# With process = child: where new repositories may be cloned from.
\t#   sameHost  hosts of an address that you or the workspace have named before
\t#   any       any host that the workspace names, also one that is only being cloned
\tcloneHosts = {hosts}

[git]
\t# Who makes commits and tags.
\t#   auto     gwz, where the result is exactly what git makes. Where a hook has to run, a
\t#            signature is asked for, or something else needs it, git does
\t#   program  always the program git
\tcommits = {commits}
"
    )
}

cfg_if::cfg_if! {
    if #[cfg(test)] {
        mod tests;
    }
}
