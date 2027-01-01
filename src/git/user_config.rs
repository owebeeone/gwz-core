//! The user's own settings for GWZ: `.gwz.conf/config` in the home folder, in the format of
//! Git's configuration. They are about the user's passwords, so nothing that a workspace or
//! a repository brings along can set them.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;

use gwz_connect::{Failure, FailureKind, NameAlone, RefusedSession, SignInRules};

const REFUSED_SESSION: &str = "https.refusedWindowsSession";
const NAME_ALONE: &str = "https.nameWithoutPassword";

/// What the user has settled about signing in over HTTPS. Where there is no such file yet, one
/// is written that says what holds. If that cannot be done, or there is no home folder, the
/// same holds without a file.
pub fn sign_in_rules(home: Option<&Path>) -> Result<SignInRules, Failure> {
    let usual = SignInRules::default();
    let Some(home) = home else {
        return Ok(usual);
    };
    let folder = home.join(".gwz.conf");
    let file = folder.join("config");
    if let Ok(false) = file.try_exists() {
        // Another gwz may write the same at the same time; the file that is there stays.
        let _ = fs::create_dir(&folder);
        let new = OpenOptions::new().write(true).create_new(true).open(&file);
        let _ = new.and_then(|mut new| new.write_all(text(usual).as_bytes()));
    }
    if let Ok(false) = file.try_exists() {
        return Ok(usual);
    }
    let config = git2::Config::open(&file).map_err(unusable)?;
    Ok(SignInRules {
        refused_session: one_of(
            &config,
            REFUSED_SESSION,
            usual.refused_session,
            &REFUSED_SESSIONS,
        )?,
        name_alone: one_of(&config, NAME_ALONE, usual.name_alone, &NAMES_ALONE)?,
    })
}

const REFUSED_SESSIONS: [(&str, RefusedSession); 2] = [
    ("stop", RefusedSession::Stop),
    ("askHelper", RefusedSession::AskHelper),
];
const NAMES_ALONE: [(&str, NameAlone); 2] =
    [("try", NameAlone::Try), ("askHelper", NameAlone::AskHelper)];

fn unusable(error: git2::Error) -> Failure {
    let text = format!(
        "~/.gwz.conf/config cannot be read as a file of Git's format: {}",
        error.message()
    );
    Failure::new(FailureKind::BadSetting, text)
}

/// The value of `key`, which is one of two words.
fn one_of<T: Copy>(
    config: &git2::Config,
    key: &str,
    usual: T,
    words: &[(&str, T); 2],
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
    format!(
        "\
# Your settings for gwz and gwz-py. gwz wrote this file because there was none, and does not
# change it. It has the format of Git's configuration, so this changes a setting too:
#   git config --file ~/.gwz.conf/config https.refusedWindowsSession askHelper

[https]
\t# On Windows, a server may refuse the account that you are signed in with and also take a
\t# password.
\t#   stop       end with an error
\t#   askHelper  ask the Git credential helper for a password, as git does. Somebody between
\t#              you and the server whose certificate your machine trusts could then make the
\t#              first sign-in fail and get the password.
\trefusedWindowsSession = {refused_session}

\t# The address of a remote has a user name and no password, as https://NAME@HOST/.
\t#   try        send the name without a password first, as git does: some servers take a token
\t#              that way. A server may count it as a failed sign-in.
\t#   askHelper  ask the Git credential helper for the password at once
\tnameWithoutPassword = {name_alone}
"
    )
}

cfg_if::cfg_if! {
    if #[cfg(test)] {
        mod tests;
    }
}
