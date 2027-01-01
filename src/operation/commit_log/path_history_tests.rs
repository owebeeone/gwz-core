//! The own walk shows what `git rev-list` shows, over histories of every shape.

use std::path::Path;
use std::process::Command;

use git2::{Oid, Repository, Signature, Time};

use super::WalkPlan;
use super::path_history::{FIRST_PORTION, PathHistory};

/// A small generator, so that a failure can be repeated by its seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % sides) as usize
    }
}

/// More find nothing more; 400 were tried once.
const SEEDS: u64 = 8;

const FILES: [&str; 6] = ["a", "b", "dir/c", "dir/sub/d", "dir-e", "x y/\u{e9}"];

/// Writes the tree of `files`: for each of `FILES` nothing (0), or a content and a mode.
fn tree(repository: &Repository, files: [u8; 6]) -> Oid {
    let mut update = git2::build::TreeUpdateBuilder::new();
    for (name, content) in FILES.iter().zip(files) {
        if content > 0 {
            let blob = repository.blob(&[content / 2]).unwrap();
            let mode = if content % 2 == 0 {
                0o100_644
            } else {
                0o100_755
            };
            update.upsert(*name, blob, mode_of(mode));
        }
    }
    let empty = repository.treebuilder(None).unwrap().write().unwrap();
    let empty = repository.find_tree(empty).unwrap();
    update.create_updated(repository, &empty).unwrap()
}

fn mode_of(mode: i32) -> git2::FileMode {
    if mode == 0o100_755 {
        git2::FileMode::BlobExecutable
    } else {
        git2::FileMode::Blob
    }
}

fn commit(
    repository: &Repository,
    number: i64,
    when: i64,
    files: [u8; 6],
    parents: &[(Oid, [u8; 6])],
) -> Oid {
    let who = Signature::new("n", "e", &Time::new(when, 0)).unwrap();
    let tree = repository.find_tree(tree(repository, files)).unwrap();
    let parents: Vec<_> = parents
        .iter()
        .map(|one| repository.find_commit(one.0).unwrap())
        .collect();
    let parents: Vec<_> = parents.iter().collect();
    let text = number.to_string();
    let id = repository.commit(None, &who, &who, &text, &tree, &parents);
    id.unwrap()
}

/// Merges, several roots, equal dates and, with `skewed`, clocks that go back.
fn history(repository: &Repository, dice: &mut Dice, count: usize, skewed: bool) -> Vec<Oid> {
    let mut made: Vec<(Oid, [u8; 6])> = Vec::new();
    for number in 0..count {
        let mut parents: Vec<(Oid, [u8; 6])> = Vec::new();
        let wanted = match dice.roll(20) {
            0 => 0,
            1..=12 => 1,
            13..=18 => 2,
            _ => 3,
        };
        for _ in 0..wanted.min(made.len()) {
            let near = dice.roll(made.len().min(6) as u64);
            let parent = made[made.len() - 1 - near];
            if parents.iter().all(|other| other.0 != parent.0) {
                parents.push(parent);
            }
        }
        // A merge takes each file from one of its parents, and sometimes changes it.
        let mut files = [0; 6];
        for (place, file) in files.iter_mut().enumerate() {
            if !parents.is_empty() {
                *file = parents[dice.roll(parents.len() as u64)].1[place];
            }
            if dice.roll(8) == 0 {
                *file = dice.roll(7) as u8;
            }
        }
        let back = if skewed && dice.roll(10) == 0 { 7 } else { 0 };
        let number = number as i64;
        let id = commit(
            repository,
            number,
            1_000 + number / 2 - back,
            files,
            &parents,
        );
        made.push((id, files));
    }
    made.into_iter().map(|one| one.0).collect()
}

fn of_git(path: &Path, plan: &WalkPlan, paths: &[String], first_parent: bool) -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(path)
        .arg("rev-list")
        .args(first_parent.then_some("--first-parent"))
        .args(plan.pushes.iter().map(ToString::to_string))
        .args(plan.hides.iter().map(|id| format!("^{id}")))
        .arg("--")
        .args(paths)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    text.lines().map(str::to_owned).collect()
}

fn of_gwz(mut history: PathHistory<'_>) -> Vec<String> {
    std::iter::from_fn(|| history.next())
        .map(|commit| commit.unwrap().id().to_string())
        .collect()
}

fn strings(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}

#[test]
fn the_own_walk_shows_the_same_commits_in_the_same_order_as_git() {
    let asked: [&[&str]; 11] = [
        &["a"],
        &["."],
        &["dir"],
        &["dir/"],
        &["dir/c"],
        &["a/"],
        &["dir/sub"],
        &["a", "dir/sub/d"],
        &["b", "dir-e", "nowhere"],
        &["x y/\u{e9}"],
        &["nowhere"],
    ];
    let mut shown = 0;
    for seed in 0..SEEDS {
        let folder = tempfile::tempdir().unwrap();
        let repository = Repository::init(folder.path()).unwrap();
        let mut dice = Dice(seed);
        let skewed = seed % 2 == 1;
        let made = history(&repository, &mut dice, 60, skewed);
        for round in 0..6 {
            let mut pick = || made[made.len() - 1 - dice.roll(made.len() as u64)];
            let mut plan = WalkPlan {
                pushes: vec![*made.last().unwrap()],
                hides: Vec::new(),
            };
            if round % 2 == 1 {
                plan.hides.push(pick());
            }
            if round >= 2 {
                plan.pushes.push(pick());
            }
            if round == 5 {
                plan.hides.push(pick());
            }
            for paths in asked {
                let paths = strings(paths);
                let first_parent = round == 4 || round == 3;
                let history = PathHistory::open(&repository, &plan, &paths, first_parent).unwrap();
                assert!(matches!(history, PathHistory::Walk(_)), "{paths:?}");
                let ours = of_gwz(history);
                let theirs = of_git(folder.path(), &plan, &paths, first_parent);
                assert_eq!(ours, theirs, "seed {seed}, round {round}, {paths:?}");
                shown += ours.len();
            }
        }
    }
    assert!(shown > 1_000, "only {shown} commits were shown");
}

#[test]
fn gits_special_forms_are_asked_of_git_in_growing_portions() {
    let folder = tempfile::tempdir().unwrap();
    let repository = Repository::init(folder.path()).unwrap();
    // One line, or it would end soon at a commit without parents.
    let mut dice = Dice(3);
    let (mut files, mut made) = ([0; 6], Vec::new());
    for number in 0..600 {
        files[dice.roll(6)] = dice.roll(7) as u8;
        let parents: Vec<_> = made.last().map(|id| (*id, files)).into_iter().collect();
        made.push(commit(&repository, number, 1_000 + number, files, &parents));
    }
    let plan = WalkPlan {
        pushes: vec![*made.last().unwrap()],
        hides: Vec::new(),
    };
    let mut most = 0;
    for paths in [
        &["dir*"][..],
        &[":(exclude)a"],
        &[":(icase)DIR"],
        &["dir//c"],
        &["./a"],
        &["dir/../a"],
        &["[ab]", "dir"],
    ] {
        let paths = strings(paths);
        let history = PathHistory::open(&repository, &plan, &paths, false).unwrap();
        assert!(matches!(history, PathHistory::RevList(_)), "{paths:?}");
        let ours = of_gwz(history);
        assert_eq!(
            ours,
            of_git(folder.path(), &plan, &paths, false),
            "{paths:?}"
        );
        most = most.max(ours.len());
    }
    assert!(most > FIRST_PORTION * 3, "{most}");
}

#[test]
fn replaced_commits_are_asked_of_git() {
    let folder = tempfile::tempdir().unwrap();
    let repository = Repository::init(folder.path()).unwrap();
    let mut made: Vec<(Oid, [u8; 6])> = Vec::new();
    for number in 0..7_u8 {
        let files = [number + 1; 6];
        let parents: Vec<_> = made.last().copied().into_iter().collect();
        let when = i64::from(number);
        let id = commit(&repository, when, 1_000 + when, files, &parents);
        made.push((id, files));
    }
    // As `git replace --graft`: the second last now has the third as its parent.
    let grafted = commit(&repository, 5, 1_005, made[5].1, &[made[2]]);
    let name = format!("refs/replace/{}", made[5].0);
    repository.reference(&name, grafted, false, "").unwrap();
    let plan = WalkPlan {
        pushes: vec![made[6].0],
        hides: Vec::new(),
    };
    let paths = strings(&["a"]);
    let ours = of_gwz(PathHistory::open(&repository, &plan, &paths, false).unwrap());
    assert_eq!(ours, of_git(folder.path(), &plan, &paths, false));
    assert_eq!(ours.len(), 5);
}

#[test]
fn a_submodule_and_a_link_are_contents_as_files_are() {
    let folder = tempfile::tempdir().unwrap();
    let repository = Repository::init(folder.path()).unwrap();
    let who = Signature::new("n", "e", &Time::new(1, 0)).unwrap();
    let blob = repository.blob(b"a").unwrap();
    let mut last: Option<Oid> = None;
    for (id, mode) in [
        (blob, 0o100_644),
        (blob, 0o120_000),
        (blob, 0o120_000),
        (Oid::from_str(&"1".repeat(40)).unwrap(), 0o160_000),
        (Oid::from_str(&"2".repeat(40)).unwrap(), 0o160_000),
        (blob, 0o100_755),
    ] {
        let mut tree = repository.treebuilder(None).unwrap();
        tree.insert("at", id, mode).unwrap();
        let tree = repository.find_tree(tree.write().unwrap()).unwrap();
        let parent = last.map(|id| repository.find_commit(id).unwrap());
        let parents: Vec<_> = parent.iter().collect();
        last = Some(
            repository
                .commit(None, &who, &who, "m", &tree, &parents)
                .unwrap(),
        );
    }
    let plan = WalkPlan {
        pushes: vec![last.unwrap()],
        hides: Vec::new(),
    };
    for (path, count) in [("at", 5), ("at/", 3)] {
        let paths = strings(&[path]);
        let ours = of_gwz(PathHistory::open(&repository, &plan, &paths, false).unwrap());
        assert_eq!(ours, of_git(folder.path(), &plan, &paths, false), "{path}");
        assert_eq!(ours.len(), count, "{path}");
    }
}
