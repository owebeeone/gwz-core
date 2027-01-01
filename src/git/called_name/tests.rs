use std::os::unix::fs::symlink;

use super::*;

#[test]
fn every_folder_below_a_link_has_the_name_that_the_user_knows() {
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let real = folder.join("real");
    fs::create_dir_all(real.join("ws/repos/app")).unwrap();
    symlink(&real, folder.join("link")).unwrap();
    symlink("repos/app", real.join("ws/short")).unwrap();
    let known = |real: &str, called: &str| {
        CalledName::new(folder.join(real), folder.join(called)).map(|found| {
            let name = |path: &str| {
                let name = found.name(&folder.join(path));
                name.strip_prefix(&folder)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned()
            };
            [name("real/ws"), name("real/ws/repos/app"), name("other")]
        })
    };
    let through_the_link = ["link/ws", "link/ws/repos/app", "other"].map(str::to_owned);
    for from in ["", "/ws", "/ws/repos", "/ws/repos/app"] {
        let found = known(&format!("real{from}"), &format!("link{from}"));
        assert_eq!(found.as_ref(), Some(&through_the_link), "{from}");
    }
    // Only what is below this link has another name.
    let short = ["real/ws", "real/ws/short", "other"].map(str::to_owned);
    assert_eq!(known("real/ws/repos/app", "real/ws/short"), Some(short));
    // The real name, another folder, one that is not there, and what is no plain name.
    for called in [
        "real/ws",
        "link",
        "nowhere/ws",
        "link/../link/ws",
        "link/ws/",
    ] {
        assert_eq!(known("real/ws", called), None, "{called}");
    }
    assert_eq!(CalledName::new(real, "link".into()), None);
}
