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
        let folder = home.path().file_name().unwrap().to_str().unwrap();
        assert!(!text.contains(folder), "the home folder is told: {text}");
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
    // Relative to whatever folder the program runs in, it would be no home of the user's.
    let workspace = Path::new("no-home-of-a-user");
    assert_eq!(sign_in_rules(Some(workspace)).unwrap(), usual);
    assert!(!workspace.exists());
}

cfg_if::cfg_if! {
    if #[cfg(unix)] {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        #[test]
        fn a_link_that_leads_nowhere_is_told() {
            let (home, file) = home(Some(""));
            fs::remove_file(&file).unwrap();
            let folder = file.parent().unwrap();
            symlink(home.path().join("gone"), &file).unwrap();
            let failure = sign_in_rules(Some(home.path())).unwrap_err();
            assert_eq!(failure.kind(), FailureKind::BadSetting, "{failure}");
            fs::remove_dir_all(folder).unwrap();
            symlink(home.path().join("gone"), folder).unwrap();
            let failure = sign_in_rules(Some(home.path())).unwrap_err();
            assert_eq!(failure.kind(), FailureKind::BadSetting, "{failure}");
        }

        /// As in a container that runs as another user than the one whose home is set.
        #[test]
        fn a_home_of_somebody_else_counts_for_nothing() {
            let (home, file) = home(Some("[https]\n\trefusedWindowsSession = ask\n"));
            let set = |mode| fs::set_permissions(home.path(), fs::Permissions::from_mode(mode));
            set(0o000).unwrap();
            let closed = fs::symlink_metadata(&file).is_err();
            let rules = sign_in_rules(Some(home.path()));
            set(0o700).unwrap();
            // Root may look into every folder.
            if closed {
                assert_eq!(rules.unwrap(), SignInRules::default());
            }
        }
    }
}

#[test]
fn a_process_of_its_own_for_the_core_is_a_setting_of_the_same_file() {
    let usual = (CoreProcess::Inside, CloneHosts::SameHost);
    let (empty, file) = home(None);
    assert_eq!(core_process(Some(empty.path())).unwrap(), usual);
    assert!(!file.exists(), "only what reaches a server writes it");
    sign_in_rules(Some(empty.path())).unwrap();
    let written = fs::read_to_string(&file).unwrap();
    assert!(written.contains("\tprocess = inside\n"), "{written}");
    assert!(written.contains("\tcloneHosts = sameHost\n"), "{written}");
    assert_eq!(core_process(Some(empty.path())).unwrap(), usual);

    // As gwz 1.2.0 wrote it, or anybody else.
    for (config, expected) in [
        ("[https]\n\tnameWithoutPassword = try\n", usual),
        (
            "[core]\n\tprocess = child\n\tcloneHosts = ANY\n",
            (CoreProcess::Child, CloneHosts::Any),
        ),
    ] {
        let (home, _) = home(Some(config));
        assert_eq!(core_process(Some(home.path())).unwrap(), expected);
    }
    let (home, _) = home(Some("[core]\n\tprocess = two\n"));
    let failure = core_process(Some(home.path())).unwrap_err().to_string();
    assert!(failure.contains("has to be inside or child"), "{failure}");
}

#[test]
fn who_makes_commits_is_a_setting_of_the_same_file() {
    let (home, file) = home(None);
    assert_eq!(commits(Some(home.path())).unwrap(), Commits::Auto);
    assert!(!file.exists(), "only what reaches a server writes it");
    sign_in_rules(Some(home.path())).unwrap();
    let written = fs::read_to_string(&file).unwrap();
    assert!(written.contains("\n[git]\n"), "{written}");
    assert!(written.contains("\tcommits = auto\n"), "{written}");
    fs::write(
        &file,
        written.replace("commits = auto", "commits = program"),
    )
    .unwrap();
    assert_eq!(commits(Some(home.path())).unwrap(), Commits::Program);
    assert_eq!(commits(None).unwrap(), Commits::Auto);
}
