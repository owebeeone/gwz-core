use std::path::PathBuf;

use super::*;

/// A home folder with `config` as its file, and that file.
fn home(config: Option<&str>) -> (tempfile::TempDir, PathBuf) {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join(".gwz.conf/config");
    if let Some(config) = config {
        fs::create_dir(home.path().join(".gwz.conf")).unwrap();
        fs::write(&file, config).unwrap();
    }
    (home, file)
}

#[test]
fn a_missing_file_is_written_once_and_says_what_holds() {
    let (home, file) = home(None);
    let usual = SignInRules::default();
    assert_eq!(usual.refused_session, RefusedSession::Stop);
    assert_eq!(sign_in_rules(Some(home.path())).unwrap(), usual);
    let written = fs::read_to_string(&file).unwrap();
    assert!(
        written.contains("\trefusedWindowsSession = stop\n"),
        "{written}"
    );
    assert_eq!(sign_in_rules(Some(home.path())).unwrap(), usual);
    assert_eq!(fs::read_to_string(&file).unwrap(), written);
    // What is written is read, and not only what is not there.
    for (refused_session, name_alone) in [
        (RefusedSession::AskHelper, NameAlone::Try),
        (RefusedSession::Stop, NameAlone::AskHelper),
    ] {
        let rules = SignInRules {
            refused_session,
            name_alone,
        };
        fs::write(&file, text(rules)).unwrap();
        assert_eq!(sign_in_rules(Some(home.path())).unwrap(), rules);
    }
}

#[test]
fn a_file_of_the_user_is_read_as_git_reads_it_and_not_changed() {
    let usual = SignInRules::default();
    let asks = SignInRules {
        refused_session: RefusedSession::AskHelper,
        ..usual
    };
    for (config, rules) in [
        ("", usual),
        ("[https]\n\tother = 1\n[more]\n\tx = y\n", usual),
        (
            "[HTTPS]\n  refusedwindowssession = \"AskHelper\" ; why\n",
            asks,
        ),
        (
            "[https]\nrefusedWindowsSession = stop\nrefusedWindowsSession = askHelper\n",
            asks,
        ),
    ] {
        let (home, file) = home(Some(config));
        assert_eq!(
            sign_in_rules(Some(home.path())).unwrap(),
            rules,
            "{config:?}"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), config);
    }
}

#[test]
fn a_file_that_cannot_be_understood_is_told_and_not_passed_over() {
    for (config, part) in [
        (
            "[https]\n\trefusedWindowsSession = ask\n",
            "has to be stop or askHelper",
        ),
        (
            "[https]\n\tnameWithoutPassword = no\n",
            "has to be try or askHelper",
        ),
        ("[https\n", "cannot be read"),
    ] {
        let (home, _) = home(Some(config));
        let failure = sign_in_rules(Some(home.path())).unwrap_err();
        assert_eq!(failure.kind(), FailureKind::BadSetting);
        let text = failure.to_string();
        assert!(text.contains(part), "{text}");
        assert!(text.contains("~/.gwz.conf/config"), "{text}");
    }
}

#[test]
fn nothing_is_written_where_nothing_can_be() {
    let usual = SignInRules::default();
    assert_eq!(sign_in_rules(None).unwrap(), usual);
    let (home, _) = home(None);
    let gone = home.path().join("gone");
    assert_eq!(sign_in_rules(Some(&gone)).unwrap(), usual);
    assert!(!gone.exists());
}
