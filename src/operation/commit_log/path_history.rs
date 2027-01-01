//! The commits that changed some paths, newest first, as `git log -- PATH` shows them.
//!
//! Git leaves out a commit that has the same content in these paths as a parent, and then
//! follows only that parent ("history simplification" in git-rev-list(1)). For plain paths
//! this walks the history itself. For Git's special forms (`*.rs`, `:(exclude)`) it asks
//! `git rev-list`, and so it does in a repository with replaced objects.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::rc::Rc;

use git2::{Commit, FileMode, ObjectType, Oid, Repository, Tree};
use gwz_connect::{CallContext, Cancel};
use gwz_process::Program;

use super::WalkPlan;
use crate::git::programs::{OUTPUT_LIMIT, reason};

pub(super) enum PathHistory<'repo> {
    Walk(Box<Walk<'repo>>),
    RevList(RevList<'repo>),
}

impl<'repo> PathHistory<'repo> {
    pub(super) fn open(
        repository: &'repo Repository,
        plan: &WalkPlan,
        pathspecs: &[String],
        first_parent: bool,
    ) -> Result<Self, String> {
        let plain: Option<Vec<_>> = pathspecs.iter().map(|spec| PlainPath::of(spec)).collect();
        // With this variable Git compares names without regard to case.
        let plain = plain.filter(|_| std::env::var_os("GIT_ICASE_PATHSPECS").is_none());
        let replaced = has_replacements(repository)
            .map_err(|error| format!("could not read the references: {}", error.message()))?;
        let Some(paths) = plain.filter(|_| !replaced) else {
            return Ok(Self::RevList(RevList {
                repository,
                plan: plan.clone(),
                pathspecs: pathspecs.to_vec(),
                first_parent,
                ready: VecDeque::new(),
                taken: 0,
                portion: FIRST_PORTION,
            }));
        };
        Walk::open(repository, plan, paths, first_parent)
            .map(|walk| Self::Walk(Box::new(walk)))
            .map_err(|error| format!("could not start the history: {}", error.message()))
    }

    pub(super) fn next(&mut self) -> Option<Result<Commit<'repo>, String>> {
        match self {
            Self::Walk(walk) => walk.next().map(|commit| {
                commit.map_err(|error| format!("could not read the history: {}", error.message()))
            }),
            Self::RevList(list) => list.next(),
        }
    }
}

/// Whether `git replace` was used. `git rev-list` then goes by other parents and trees than
/// those that the commits have.
fn has_replacements(repository: &Repository) -> Result<bool, git2::Error> {
    let mut replacements = repository.references_glob("refs/replace/*")?;
    Ok(replacements.names().next().is_some())
}

/// A path that means to Git just the file or folder of that name.
struct PlainPath {
    /// Empty for the whole repository.
    path: String,
    /// It ended with `/`: a folder (or a submodule), not a file.
    folder: bool,
}

impl PlainPath {
    fn of(spec: &str) -> Option<Self> {
        if spec == "." {
            return Some(Self {
                path: String::new(),
                folder: true,
            });
        }
        let (path, folder) = match spec.strip_suffix('/') {
            Some(path) => (path, true),
            None => (spec, false),
        };
        // Git composes the accents of names that macOS gives it in parts.
        let composed = !cfg!(target_os = "macos") || unicode_normalization::is_nfc(path);
        let special = spec.starts_with(':') || spec.contains(['*', '?', '[', '\\']);
        let odd = |part| matches!(part, "" | "." | "..");
        (composed && !special && !path.split('/').any(odd)).then(|| Self {
            path: path.to_owned(),
            folder,
        })
    }

    /// What `tree` has there.
    fn content(&self, tree: &Tree<'_>) -> Result<Option<(Oid, FileMode)>, git2::Error> {
        if self.path.is_empty() {
            return Ok((!tree.is_empty()).then(|| (tree.id(), FileMode::Tree)));
        }
        match tree.get_path(self.path.as_ref()) {
            Ok(entry) if self.folder && entry.kind() == Some(ObjectType::Blob) => Ok(None),
            // As a number, since `filemode` takes old modes for the one that Git has now.
            Ok(entry) => Ok(Some((entry.id(), mode(entry.filemode())))),
            Err(error) if error.code() == git2::ErrorCode::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

fn mode(number: i32) -> FileMode {
    match number {
        0o040000 => FileMode::Tree,
        0o120000 => FileMode::Link,
        0o160000 => FileMode::Commit,
        number if number & 0o100 != 0 => FileMode::BlobExecutable,
        _ => FileMode::Blob,
    }
}

type Contents = Rc<[Option<(Oid, FileMode)>]>;

/// What is known of a commit so far.
#[derive(Default)]
struct Mark {
    /// Reached from what the range leaves out.
    outside: bool,
    /// Named as what the range leaves out.
    end: bool,
    /// It was in the queue.
    came: bool,
    /// The parents, once they were looked at; only one if that has the same content.
    parents: Option<Vec<Oid>>,
}

impl Mark {
    /// Whether a comparison with this commit counts.
    fn counts(&self) -> bool {
        !self.outside || self.end
    }
}

/// How many commits outside of a range Git looks at after it has nothing else left, in case
/// of clocks that went wrong.
const SLOP: usize = 5;

pub(super) struct Walk<'repo> {
    repository: &'repo Repository,
    paths: Vec<PlainPath>,
    first_parent: bool,
    /// The commits to look at, by date, and with equal dates in the order they came.
    queue: BinaryHeap<(i64, Reverse<u64>, Oid)>,
    came: u64,
    marks: HashMap<Oid, Mark>,
    /// What is to be shown of a range.
    range: Option<VecDeque<Oid>>,
    /// Of commits that were compared with a child and not yet with their parents.
    contents: HashMap<Oid, Contents>,
}

impl<'repo> Walk<'repo> {
    fn open(
        repository: &'repo Repository,
        plan: &WalkPlan,
        paths: Vec<PlainPath>,
        first_parent: bool,
    ) -> Result<Self, git2::Error> {
        let mut walk = Self {
            repository,
            paths,
            first_parent,
            queue: BinaryHeap::new(),
            came: 0,
            marks: HashMap::new(),
            range: None,
            contents: HashMap::new(),
        };
        let commit = |id: &Oid| repository.find_object(*id, None)?.peel_to_commit();
        for id in &plan.pushes {
            walk.add(&commit(id)?);
        }
        for id in &plan.hides {
            let commit = commit(id)?;
            walk.add(&commit);
            let mark = walk.mark(commit.id());
            (mark.outside, mark.end) = (true, true);
            mark.parents.get_or_insert(commit.parent_ids().collect());
            walk.parents_are_outside(commit.id());
        }
        if !plan.hides.is_empty() {
            walk.range = Some(walk.range()?);
        }
        Ok(walk)
    }

    fn mark(&mut self, id: Oid) -> &mut Mark {
        self.marks.entry(id).or_default()
    }

    fn add(&mut self, commit: &Commit<'_>) {
        let id = commit.id();
        if !std::mem::replace(&mut self.mark(id).came, true) {
            self.came += 1;
            let place = (commit.time().seconds(), Reverse(self.came), id);
            self.queue.push(place);
        }
    }

    /// Marks what is known of the history before `id`.
    fn parents_are_outside(&mut self, id: Oid) {
        let known = |mark: &Mark| mark.parents.clone().unwrap_or_default();
        let mut left = known(self.mark(id));
        while let Some(id) = left.pop() {
            let mark = self.mark(id);
            if !std::mem::replace(&mut mark.outside, true) {
                left.extend(known(mark));
            }
        }
    }

    /// Goes through a range as Git does, all at once. What is outside becomes known only
    /// on the way, by date, and what Git shows depends on what it knew when it looked at a
    /// commit. So this must not know more either.
    fn range(&mut self) -> Result<VecDeque<Oid>, git2::Error> {
        let mut inside = Vec::new();
        let mut last = i64::MAX;
        let mut slop = SLOP;
        let mut waits = None;
        while let Some((date, _, id)) = self.queue.pop() {
            if !self.mark(id).outside {
                if let Some(commit) = self.look(id)? {
                    inside.push(commit.id());
                }
                last = date;
                continue;
            }
            let commit = self.repository.find_commit(id)?;
            let parents: Vec<Oid> = commit.parent_ids().collect();
            self.mark(id).parents.get_or_insert(parents.clone());
            for parent in parents {
                self.mark(parent).outside = true;
                // A shallow clone may not have it.
                if let Ok(parent) = self.repository.find_commit(parent) {
                    let parents = parent.parent_ids().collect();
                    self.mark(parent.id()).parents.get_or_insert(parents);
                    self.parents_are_outside(parent.id());
                    self.add(&parent);
                }
            }
            let Some(next) = self.queue.peek() else {
                break;
            };
            let is_inside = |id: &Oid| self.marks.get(id).is_none_or(|mark| !mark.outside);
            // The one that was found last is usually still there.
            let still = |id: &Oid| *id != next.2 && is_inside(id);
            if !waits.as_ref().is_some_and(still) {
                waits = self.queue.iter().map(|one| one.2).find(is_inside);
            }
            slop = match last <= next.0 || waits.is_some() {
                true => SLOP,
                false => slop - 1,
            };
            if slop == 0 {
                break;
            }
        }
        inside.retain(|id| self.marks.get(id).is_none_or(|mark| !mark.outside));
        Ok(inside.into())
    }

    fn contents(&mut self, commit: &Commit<'_>) -> Result<Contents, git2::Error> {
        if let Some(known) = self.contents.get(&commit.id()) {
            return Ok(known.clone());
        }
        let tree = commit.tree()?;
        let found: Result<Contents, _> =
            self.paths.iter().map(|path| path.content(&tree)).collect();
        let found = found?;
        self.contents.insert(commit.id(), found.clone());
        Ok(found)
    }

    /// Looks at the next commit: itself if it is to be shown.
    fn look(&mut self, id: Oid) -> Result<Option<Commit<'repo>>, git2::Error> {
        let commit = self.repository.find_commit(id)?;
        let own = self.contents(&commit)?;
        self.contents.remove(&id);
        let parents: Vec<Oid> = commit.parent_ids().collect();
        if parents.is_empty() {
            let changed = own.iter().any(Option::is_some);
            return Ok(changed.then_some(commit));
        }
        // One outside of the range says nothing, unless there are only such. Git looks for
        // that at the second parent too, even if it follows only the first ones.
        let counting = if self.first_parent { 2 } else { usize::MAX };
        let counting = parents.iter().take(counting);
        let some = counting.fold(false, |some, id| some | self.mark(*id).counts());
        let count = if self.first_parent { 1 } else { usize::MAX };
        let mut changed = [false; 2];
        let mut compared = Vec::new();
        for parent in parents.iter().take(count) {
            let parent = self.repository.find_commit(*parent)?;
            let same = self.contents(&parent)? == own;
            let counts = self.mark(parent.id()).counts();
            if same && counts {
                self.mark(id).parents = Some(vec![parent.id()]);
                self.add(&parent);
                return Ok(None);
            }
            changed[usize::from(counts)] |= !same;
            compared.push(parent);
        }
        self.mark(id).parents = Some(parents);
        for parent in &compared {
            self.add(parent);
        }
        Ok(changed[usize::from(some)].then_some(commit))
    }

    fn next(&mut self) -> Option<Result<Commit<'repo>, git2::Error>> {
        if let Some(range) = &mut self.range {
            return range.pop_front().map(|id| self.repository.find_commit(id));
        }
        while let Some((_, _, id)) = self.queue.pop() {
            if let Some(commit) = self.look(id).transpose() {
                return Some(commit);
            }
        }
        None
    }
}

/// How many commits `git` is asked for first. Each time it starts again from the newest,
/// and is asked for twice as many: one look at a short history is fast, and a long one
/// takes some twenty starts at most.
pub(super) const FIRST_PORTION: usize = 64;

pub(super) struct RevList<'repo> {
    repository: &'repo Repository,
    plan: WalkPlan,
    pathspecs: Vec<String>,
    first_parent: bool,
    ready: VecDeque<Oid>,
    taken: usize,
    portion: usize,
}

impl<'repo> RevList<'repo> {
    fn next(&mut self) -> Option<Result<Commit<'repo>, String>> {
        if self.ready.is_empty() {
            if self.portion == 0 {
                return None;
            }
            if let Err(error) = self.ask() {
                return Some(Err(error));
            }
        }
        let id = self.ready.pop_front()?;
        Some(self.repository.find_commit(id).map_err(|error| {
            let why = error.message();
            format!("could not read path history commit {id}: {why}")
        }))
    }

    fn ask(&mut self) -> Result<(), String> {
        // The child's directory is explicit: it never inherits the host's.
        let mut command = Program::new("git")
            .current_dir(self.repository.path())
            .arg("--git-dir")
            .arg(self.repository.path())
            .arg("rev-list")
            .arg(format!("--max-count={}", self.portion))
            .arg(format!("--skip={}", self.taken));
        if self.first_parent {
            command = command.arg("--first-parent");
        }
        let output = command
            .args(self.plan.pushes.iter().map(ToString::to_string))
            .args(self.plan.hides.iter().map(|oid| format!("^{oid}")))
            .arg("--")
            .args(&self.pathspecs)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            // Nobody cancels it: it ends with GWZ.
            .run(&CallContext::new(Cancel::new(), None), OUTPUT_LIMIT)
            .map_err(|error| {
                let paths = self.pathspecs.join(" ");
                let why = reason(&error);
                format!("only Git can look for \"{paths}\", and it could not be run: {why}")
            })?;
        if !output.status.success() {
            let status = output.status;
            return Err(format!("local path history cursor exited with {status}"));
        }
        let ids: Option<VecDeque<_>> = std::str::from_utf8(&output.stdout)
            .ok()
            .and_then(|text| text.lines().map(|line| Oid::from_str(line).ok()).collect());
        self.ready = ids.ok_or("local path history cursor returned an invalid object id")?;
        self.taken += self.ready.len();
        self.portion = if self.ready.len() < self.portion {
            0
        } else {
            self.portion * 2
        };
        Ok(())
    }
}
