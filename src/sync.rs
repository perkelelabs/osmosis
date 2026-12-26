//! What to do with a project that two computers have. Pure: snapshots in, plan out.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use crate::compare::Bytes;

const MAGIC: &[u8] = b"osmosis-project2";
/// A project that loses this many files, and more than half, without a commit, stops.
const MANY: usize = 10;

/// The setting with the commits where a clone without the old history begins.
pub const SHALLOW: &[u8] = b"shallow";
/// What the last fetch saw. Not work: when both computers fetched, one of the two is right enough.
const REMOTES: &[u8] = b"refs/remotes/";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// Not on this computer.
    #[default]
    Absent,
    /// Files without git.
    Files,
    Project,
    /// A linked worktree. Its branches are those of its project.
    Worktree,
}

/// All that is synced of a project.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub kind: Kind,
    /// Of a worktree: the path of its project.
    pub of: Bytes,
    /// The branch, or nothing when HEAD is on no branch.
    pub branch: Bytes,
    /// Branches, tags, those of the remotes, and `HEAD`. Of a worktree only a `HEAD` that is on no branch.
    pub refs: BTreeMap<Bytes, Bytes>,
    /// Settings that belong to the project, such as `config/remote.origin.url`, with their values.
    pub own: BTreeMap<Bytes, Bytes>,
    /// All files that git does not ignore, and `.env*`, with the hash of their kind and content.
    pub files: BTreeMap<Bytes, Bytes>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Plan {
    Same,
    /// Both sides become this.
    Make(Box<Snapshot>),
    Stop(Why),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Why {
    /// Both changed the same file, or the branch that is checked out, since they were the same.
    Both,
    /// They differ, and were never seen the same.
    Never,
    /// More than half of the files would go.
    Deletes,
    /// The project, or its repository, disappeared on one side.
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Use {
    Here,
    There,
}

/// The one that changed. Nothing when both did, and not to the same.
fn changed<T: PartialEq>(base: T, here: T, there: T) -> Option<T> {
    if here == there || there == base {
        Some(here)
    } else if here == base {
        Some(there)
    } else {
        None
    }
}

fn changed_names(
    base: &BTreeMap<Bytes, Bytes>,
    here: &BTreeMap<Bytes, Bytes>,
    there: &BTreeMap<Bytes, Bytes>,
) -> Option<BTreeMap<Bytes, Bytes>> {
    let mut all = BTreeMap::new();
    for name in here.keys().chain(there.keys()) {
        let value = changed(base.get(name), here.get(name), there.get(name));
        let any = || name.starts_with(REMOTES).then_some(here.get(name));
        if let Some(value) = value.or_else(any)? {
            all.insert(name.clone(), value.clone());
        }
    }
    Some(all)
}

/// A system has no room for both `a` and `a/b`.
fn has_both_kinds(all: &BTreeMap<Bytes, Bytes>) -> bool {
    all.keys().any(|name| {
        let below = [name, &b"/"[..]].concat();
        let mut next = all.range(below.clone()..);
        next.next()
            .is_some_and(|(next, _)| next.starts_with(&below))
    })
}

/// Each file, branch and tag for itself, as git merges files that only one side changed. What is checked out
/// comes from one side. The same file changed on both sides is a question for a person.
fn merge(base: &Snapshot, here: &Snapshot, there: &Snapshot) -> Option<Snapshot> {
    let head = &b"HEAD"[..];
    let parts = |all: &Snapshot| {
        let mut rest = all.refs.clone();
        let head = rest.remove(head);
        ((all.kind, all.of.clone(), all.branch.clone(), head), rest)
    };
    let [
        (base_out, base_refs),
        (here_out, here_refs),
        (there_out, there_refs),
    ] = [base, here, there].map(parts);
    let (kind, of, branch, commit) = changed(base_out, here_out, there_out)?;
    let files = changed_names(&base.files, &here.files, &there.files)?;
    let mut refs = changed_names(&base_refs, &here_refs, &there_refs)?;
    if kind == Kind::Project && !branch.is_empty() && refs.get(&branch) != commit.as_ref() {
        return None;
    }
    if has_both_kinds(&files) || has_both_kinds(&refs) {
        return None;
    }
    if let Some(commit) = commit {
        refs.insert(head.to_vec(), commit);
    }
    Some(Snapshot {
        kind,
        of,
        branch,
        refs,
        own: changed_names(&base.own, &here.own, &there.own)?,
        files,
    })
}

/// What was sent last. It may be there, in part, or not at all: a connection or a computer can end at any time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sent {
    /// Its own mark. A computer that has all of it says the same mark.
    pub mark: Bytes,
    pub target: Snapshot,
    /// What both had before, here and there.
    pub before: [Snapshot; 2],
}

impl Sent {
    pub fn write(&self) -> Bytes {
        let states = [&self.target, &self.before[0], &self.before[1]].map(Snapshot::write);
        pack(&[&self.mark, &states[0], &states[1], &states[2]])
    }

    pub fn read(data: &[u8]) -> Result<Self, String> {
        let [mark, target, here, there] = unpack(data)?[..] else {
            return Err("the mark is cut off".into());
        };
        Ok(Self {
            mark: mark.to_vec(),
            target: Snapshot::read(target)?,
            before: [Snapshot::read(here)?, Snapshot::read(there)?],
        })
    }

    /// The state from which both went on. Each file and branch that both got is as it was sent, all others are
    /// as in `base`. `is_whole` says which side has all of it.
    pub fn base(
        &self,
        base: Option<&Snapshot>,
        now: [&Snapshot; 2],
        is_whole: [bool; 2],
    ) -> Snapshot {
        let none = Snapshot::default();
        let old = base.unwrap_or(&none);
        if is_whole == [true; 2] {
            return self.target.clone();
        }
        let is_there = |has: &dyn Fn(&Snapshot) -> bool| {
            (0..2).all(|side| is_whole[side] || has(&self.before[side]) || has(now[side]))
        };
        let names = |part: fn(&Snapshot) -> &BTreeMap<Bytes, Bytes>| {
            let (new, old) = (part(&self.target), part(old));
            let mut all = BTreeMap::new();
            for name in new.keys().chain(old.keys()) {
                let is_new = is_there(&|state| part(state).get(name) == new.get(name));
                let value = if is_new { new.get(name) } else { old.get(name) };
                if let Some(value) = value {
                    all.insert(name.clone(), value.clone());
                }
            }
            all
        };
        let head = &b"HEAD"[..];
        let out = |all: &Snapshot| {
            let commit = all.refs.get(head).cloned();
            (all.kind, all.of.clone(), all.branch.clone(), commit)
        };
        let is_new = is_there(&|state| out(state) == out(&self.target));
        let (kind, of, branch, commit) = out(if is_new { &self.target } else { old });
        let mut refs = names(|state| &state.refs);
        refs.remove(head);
        refs.extend(commit.map(|commit| (head.to_vec(), commit)));
        Snapshot {
            kind,
            of,
            branch,
            refs,
            own: names(|state| &state.own),
            files: names(|state| &state.files),
        }
    }
}

/// `base` is the last state that both had. `choice` is what a person said.
pub fn plan(
    base: Option<&Snapshot>,
    here: &Snapshot,
    there: &Snapshot,
    choice: Option<Use>,
) -> Plan {
    if here == there {
        return Plan::Same;
    }
    let make = |all: &Snapshot| Plan::Make(Box::new(all.clone()));
    match choice {
        Some(Use::Here) => return make(here),
        Some(Use::There) => return make(there),
        None => {}
    }
    let Some(base) = base.filter(|base| base.kind != Kind::Absent) else {
        for (new, old) in [(here, there), (there, here)] {
            let is_part = old
                .files
                .iter()
                .all(|(name, sum)| new.files.get(name) == Some(sum));
            match old.kind {
                Kind::Absent => return make(new),
                // Someone made a repository of these files.
                Kind::Files if new.kind == Kind::Project && is_part => return make(new),
                _ => {}
            }
        }
        return Plan::Stop(Why::Never);
    };
    for (gone, other) in [(here, there), (there, here)] {
        if gone.kind == Kind::Absent {
            // The commits of a worktree are in its project, and it is often removed.
            return if base.kind == Kind::Worktree && other == base {
                make(gone)
            } else {
                Plan::Stop(Why::Gone)
            };
        }
        if gone.kind == Kind::Files && other.kind != Kind::Files && base.kind != Kind::Files {
            return Plan::Stop(Why::Gone);
        }
    }
    let Some(target) = merge(base, here, there) else {
        return Plan::Stop(Why::Both);
    };
    for old in [here, there] {
        let gone = old.files.keys();
        let gone = gone.filter(|name| !target.files.contains_key(*name));
        let gone = gone.count();
        let is_commit = old.refs.get(&b"HEAD"[..]) != target.refs.get(&b"HEAD"[..]);
        if gone >= MANY && gone * 2 > old.files.len() && !is_commit {
            return Plan::Stop(Why::Deletes);
        }
    }
    make(&target)
}

/// A path that stays in the project and is not of git.
pub fn is_safe(path: &[u8]) -> bool {
    !path.is_empty()
        && path.split(|byte| *byte == b'/').all(|part| {
            !part.is_empty() && part != b"." && part != b".." && !part.eq_ignore_ascii_case(b".git")
        })
}

/// A path that does not lead out of its directory.
pub fn is_inside(path: &[u8]) -> bool {
    path.split(|byte| *byte == b'/')
        .all(|part| !part.is_empty() && part != b"." && part != b"..")
}

fn is_commit(id: &[u8]) -> bool {
    matches!(id.len(), 40 | 64) && id.iter().all(u8::is_ascii_hexdigit)
}

/// Git checks the rest of the name. Nothing here goes to the versions or to another part of `refs`.
fn is_ref(name: &[u8]) -> bool {
    [&b"refs/heads/"[..], b"refs/tags/", REMOTES]
        .iter()
        .any(|kind| name.starts_with(kind))
        && !name
            .iter()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
}

impl Snapshot {
    pub fn hash(&self) -> String {
        hash(&self.write())
    }

    pub fn write(&self) -> Bytes {
        let kind: &[u8] = match self.kind {
            Kind::Absent => b"absent",
            Kind::Files => b"files",
            Kind::Project => b"project",
            Kind::Worktree => b"worktree",
        };
        let mut fields: Vec<&[u8]> = vec![MAGIC, kind, &self.of, &self.branch];
        for (what, map) in [
            (&b"ref"[..], &self.refs),
            (b"own", &self.own),
            (b"file", &self.files),
        ] {
            for (name, value) in map {
                fields.extend([what, name, value]);
            }
        }
        fields.push(b"end");
        let mut out = fields.join(&0);
        out.push(0);
        out
    }

    /// Also checks that nothing in it leads out of the project.
    pub fn read(data: &[u8]) -> Result<Self, String> {
        let mut fields = data.split(|byte| *byte == 0);
        let mut next = || fields.next().ok_or("the snapshot is cut off");
        if next()? != MAGIC {
            return Err("the answer is no snapshot of this version of osmosis".into());
        }
        let kind = match next()? {
            b"absent" => Kind::Absent,
            b"files" => Kind::Files,
            b"project" => Kind::Project,
            b"worktree" => Kind::Worktree,
            _ => return Err("the snapshot has a wrong kind".into()),
        };
        let mut all = Self {
            kind,
            of: next()?.to_vec(),
            branch: next()?.to_vec(),
            ..Self::default()
        };
        if !all.branch.is_empty() && !is_ref(&all.branch) {
            return Err("the snapshot has a wrong branch".into());
        }
        if (kind == Kind::Worktree) != is_safe(&all.of) {
            return Err("the snapshot has a wrong project".into());
        }
        loop {
            let what = next()?;
            if what == b"end" {
                return Ok(all);
            }
            let (name, value) = (next()?.to_vec(), next()?.to_vec());
            match what {
                b"ref" if (name == b"HEAD" || is_ref(&name)) && is_commit(&value) => {
                    all.refs.insert(name, value);
                }
                b"own" if is_own(&name) => {
                    all.own.insert(name, value);
                }
                b"file" if is_safe(&name) => {
                    all.files.insert(name, value);
                }
                _ => {
                    let name = String::from_utf8_lossy(&name).escape_debug().to_string();
                    return Err(format!("the snapshot has a wrong name: {name}"));
                }
            }
        }
    }
}

/// Settings that are about the project and not about the computer. None of them starts a program, but the
/// hooks do when git runs: they are code of the project like all other code in it.
pub fn is_own(name: &[u8]) -> bool {
    if let Some(key) = name.strip_prefix(b"config/") {
        let last = key.rsplit(|byte| *byte == b'.').next().unwrap_or_default();
        return match key.split(|byte| *byte == b'.').next() {
            Some(b"remote") => [&b"url"[..], b"fetch", b"pushurl", b"tagopt"].contains(&last),
            Some(b"branch") => [&b"remote"[..], b"merge", b"rebase", b"pushremote"].contains(&last),
            Some(b"user") => [&b"name"[..], b"email"].contains(&last),
            _ => false,
        };
    }
    match name.strip_prefix(b"hook/") {
        Some(hook) => {
            !hook.is_empty()
                && hook
                    .iter()
                    .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        }
        None => name == b"exclude" || name == SHALLOW,
    }
}

/// Of a snapshot as it was written.
pub fn hash(data: &[u8]) -> String {
    let sum = Sha256::digest(data);
    sum.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Parts of any content, one after the other.
pub fn pack(parts: &[&[u8]]) -> Bytes {
    let mut out = Bytes::new();
    for part in parts {
        out.extend_from_slice(&(part.len() as u64).to_be_bytes());
        out.extend_from_slice(part);
    }
    out
}

pub fn unpack(mut data: &[u8]) -> Result<Vec<&[u8]>, String> {
    let mut parts = Vec::new();
    while !data.is_empty() {
        let (size, rest) = data.split_first_chunk().ok_or("the data is cut off")?;
        let size = usize::try_from(u64::from_be_bytes(*size)).map_err(|error| error.to_string())?;
        let (part, rest) = rest.split_at_checked(size).ok_or("the data is cut off")?;
        parts.push(part);
        data = rest;
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_knows_where_it_stopped() {
        let old = files(&[("x", "1"), ("y", "1"), ("z", "1")]);
        // `x` changed here and `z` there, so each side gets one.
        let here = files(&[("x", "2"), ("y", "1"), ("z", "1")]);
        let there = files(&[("x", "1"), ("y", "1"), ("z", "2")]);
        let target = files(&[("x", "2"), ("y", "1"), ("z", "2")]);
        let sent = Sent {
            mark: b"m".to_vec(),
            target: target.clone(),
            before: [here.clone(), there.clone()],
        };
        assert_eq!(Sent::read(&sent.write()), Ok(sent.clone()));
        let base = |now, is_whole| sent.base(Some(&old), now, is_whole);
        assert_eq!(base([&here, &there], [false; 2]), old);
        assert_eq!(base([&here, &target], [false; 2]), here);
        assert_eq!(base([&here, &there], [true; 2]), target);
        // `x` went on here after the other side got it: no question.
        let on = files(&[("x", "3"), ("y", "1"), ("z", "1")]);
        let base = base([&on, &target], [false, true]);
        let all = files(&[("x", "3"), ("y", "1"), ("z", "2")]);
        assert_eq!(
            plan(Some(&base), &on, &target, None),
            Plan::Make(Box::new(all))
        );
        assert_eq!(plan(Some(&old), &on, &target, None), Plan::Stop(Why::Both));
        // A new project that is there now, or not yet.
        let new = Sent {
            mark: Bytes::new(),
            target: here.clone(),
            before: [here.clone(), Snapshot::default()],
        };
        assert_eq!(new.base(None, [&on, &here], [false, true]), here);
        let none = Snapshot::default();
        assert_eq!(new.base(None, [&on, &none], [false; 2]).kind, Kind::Absent);
    }

    fn files(names: &[(&str, &str)]) -> Snapshot {
        let each =
            |(name, hash): &(&str, &str)| (name.as_bytes().to_vec(), hash.as_bytes().to_vec());
        Snapshot {
            kind: Kind::Files,
            files: names.iter().map(each).collect(),
            ..Snapshot::default()
        }
    }

    fn made(plan: Plan) -> Snapshot {
        match plan {
            Plan::Make(all) => *all,
            other => panic!("{other:?}"),
        }
    }

    fn project(branch: &str, refs: &[(&str, &str)], names: &[(&str, &str)]) -> Snapshot {
        let mut all = files(names);
        all.kind = Kind::Project;
        all.branch = branch.into();
        for (name, commit) in refs {
            all.refs.insert((*name).into(), (*commit).into());
        }
        if let Some(commit) = all.refs.get(&all.branch).cloned() {
            all.refs.insert(b"HEAD".to_vec(), commit);
        }
        all
    }

    #[test]
    fn the_table() {
        let (a, b, c) = (
            files(&[("f", "1")]),
            files(&[("f", "2")]),
            files(&[("f", "3")]),
        );
        let base = Some(&a);
        assert_eq!(plan(base, &a, &a, None), Plan::Same);
        assert_eq!(made(plan(base, &a, &b, None)), b);
        assert_eq!(made(plan(base, &b, &a, None)), b);
        assert_eq!(plan(base, &b, &c, None), Plan::Stop(Why::Both));
        assert_eq!(plan(base, &b, &b, None), Plan::Same);
        assert_eq!(plan(None, &a, &b, None), Plan::Stop(Why::Never));
        for base in [base, None] {
            assert_eq!(made(plan(base, &b, &c, Some(Use::Here))), b);
            assert_eq!(made(plan(base, &b, &c, Some(Use::There))), c);
        }
    }

    #[test]
    fn a_new_one_comes_and_one_that_disappears_is_a_question() {
        let (a, none) = (files(&[("f", "1")]), Snapshot::default());
        assert_eq!(made(plan(None, &a, &none, None)), a);
        assert_eq!(made(plan(None, &none, &a, None)), a);
        for (here, there) in [(&a, &none), (&none, &a)] {
            assert_eq!(plan(Some(&a), here, there, None), Plan::Stop(Why::Gone));
        }
        assert_eq!(made(plan(Some(&a), &none, &a, Some(Use::Here))), none);

        let mut tree = a.clone();
        (tree.kind, tree.of) = (Kind::Worktree, b"p".to_vec());
        assert_eq!(made(plan(Some(&tree), &none, &tree, None)), none);
        let mut other = tree.clone();
        other.files.insert(b"new".to_vec(), b"1".to_vec());
        assert_eq!(
            plan(Some(&tree), &none, &other, None),
            Plan::Stop(Why::Gone)
        );
    }

    #[test]
    fn files_can_become_a_project_but_a_project_not_files() {
        let old = files(&[("f", "1")]);
        let new = project("refs/heads/m", &[("refs/heads/m", "1")], &[("f", "1")]);
        assert_eq!(made(plan(None, &old, &new, None)), new);
        assert_eq!(made(plan(Some(&old), &old, &new, None)), new);
        assert_eq!(plan(Some(&new), &old, &new, None), Plan::Stop(Why::Gone));
        let other = files(&[("f", "2")]);
        assert_eq!(plan(None, &other, &new, None), Plan::Stop(Why::Never));
    }

    #[test]
    fn two_branches_on_two_computers_are_no_conflict() {
        let (m, x, y) = ("refs/heads/m", "refs/heads/x", "refs/heads/y");
        let base = project(m, &[(m, "1"), (x, "1")], &[("f", "1")]);
        let here = project(m, &[(m, "2"), (x, "1")], &[("f", "2")]);
        let there = project(m, &[(m, "1"), (x, "3"), (y, "3")], &[("f", "1")]);
        let both = project(m, &[(m, "2"), (x, "3"), (y, "3")], &[("f", "2")]);
        assert_eq!(made(plan(Some(&base), &here, &there, None)), both);
        assert_eq!(made(plan(Some(&base), &there, &here, None)), both);

        // A commit there, and work that is not committed here.
        let here = project(m, &[(m, "1"), (x, "1")], &[("f", "1"), ("g", "2")]);
        let there = project(m, &[(m, "2"), (x, "1")], &[("f", "2")]);
        let both = project(m, &[(m, "2"), (x, "1")], &[("f", "2"), ("g", "2")]);
        assert_eq!(made(plan(Some(&base), &here, &there, None)), both);

        // Commits on the same branch, or the same file.
        let one = project(m, &[(m, "3"), (x, "1")], &[("f", "1")]);
        let two = project(m, &[(m, "1"), (x, "1")], &[("f", "3")]);
        // A file here, and a directory with its name there.
        let deep = project(m, &[(m, "1"), (x, "1")], &[("f", "1"), ("g/h", "1")]);
        for (a, b) in [(&one, &there), (&two, &there), (&here, &deep)] {
            assert_eq!(plan(Some(&base), a, b, None), Plan::Stop(Why::Both));
            assert_eq!(plan(Some(&base), b, a, None), Plan::Stop(Why::Both));
        }
        // Both fetched.
        let [here, there] = ["2", "3"].map(|commit| {
            let mut all = base.clone();
            all.refs.insert(b"refs/remotes/o/m".to_vec(), commit.into());
            all
        });
        assert_eq!(made(plan(Some(&base), &here, &there, None)), here);
        // The two names cannot be in one repository.
        let here = project(
            m,
            &[(m, "1"), (x, "1"), ("refs/heads/y-", "1"), (y, "1")],
            &[("f", "1")],
        );
        let there = project(
            m,
            &[(m, "1"), (x, "1"), ("refs/heads/y/z", "1")],
            &[("f", "1")],
        );
        assert_eq!(
            plan(Some(&base), &here, &there, None),
            Plan::Stop(Why::Both)
        );
    }

    #[test]
    fn a_plan_that_empties_a_project_stops() {
        let names: Vec<_> = (0..20).map(|number| number.to_string()).collect();
        let some = |count: usize| {
            let names: Vec<_> = names[..count].iter().map(|name| (&name[..], "1")).collect();
            files(&names)
        };
        let (old, half, less) = (some(20), some(10), some(9));
        assert_eq!(made(plan(Some(&old), &old, &half, None)), half);
        for (a, b) in [(&old, &less), (&less, &old)] {
            assert_eq!(plan(Some(&old), a, b, None), Plan::Stop(Why::Deletes));
        }
    }

    /// Two people change, sync, or change on both sides, in any order: a change is never lost
    /// without a stop.
    #[test]
    fn no_history_loses_a_change() {
        for steps in 0..4_u32.pow(7) {
            let (mut here, mut there) = (files(&[("f", "0")]), files(&[("f", "0")]));
            let mut base = here.clone();
            let mut unseen = [false, false];
            for step in 0..7 {
                let text = format!("step {step}");
                match steps / 4_u32.pow(step) % 4 {
                    0 => (here, unseen[0]) = (files(&[("f", &text)]), true),
                    1 => (there, unseen[1]) = (files(&[("f", &text)]), true),
                    _ => {
                        match plan(Some(&base), &here, &there, None) {
                            Plan::Make(target) => {
                                assert!(!unseen[0] || *target == here);
                                assert!(!unseen[1] || *target == there);
                                (here, there) = (*target.clone(), *target);
                            }
                            Plan::Same => {}
                            Plan::Stop(why) => {
                                assert_eq!((why, unseen), (Why::Both, [true, true]));
                                continue;
                            }
                        }
                        base = here.clone();
                        unseen = [false, false];
                    }
                }
            }
        }
    }

    #[test]
    fn a_snapshot_comes_back_and_a_wrong_one_does_not() {
        let mut all = files(&[("a/b\n", "1"), (".env", "2")]);
        all.branch = b"refs/heads/main".to_vec();
        all.refs.insert(b"HEAD".to_vec(), vec![b'a'; 40]);
        all.own
            .insert(b"config/remote.a.b.url".to_vec(), b"x\ny".to_vec());
        let data = all.write();
        assert_eq!(Snapshot::read(&data).unwrap(), all);
        for end in 0..data.len() - 1 {
            assert!(Snapshot::read(&data[..end]).is_err());
        }
        for name in [
            "../a",
            "/a",
            "a//b",
            ".git/config",
            "a/.GIT/hooks/x",
            "",
            ".",
            "a/..",
        ] {
            assert!(
                Snapshot::read(&files(&[(name, "1")]).write()).is_err(),
                "{name}"
            );
        }
        for (name, id) in [
            ("refs/keep/x", "a".repeat(40)),
            ("refs/heads/a b", "a".repeat(40)),
            ("refs/heads/a", "--all".to_owned()),
        ] {
            let mut all = files(&[]);
            all.refs.insert(name.into(), id.into());
            assert!(Snapshot::read(&all.write()).is_err(), "{name}");
        }
    }

    #[test]
    fn a_setting_that_starts_a_program_does_not_travel() {
        for name in [
            "config/remote.o.url",
            "config/branch.a.b.merge",
            "hook/pre-commit",
            "exclude",
        ] {
            assert!(is_own(name.as_bytes()), "{name}");
        }
        for name in [
            "config/core.fsmonitor",
            "config/remote.o.uploadpack",
            "config/filter.x.clean",
            "config/include.path",
            "hook/../config",
            "hook/",
            "x",
        ] {
            assert!(!is_own(name.as_bytes()), "{name}");
        }
    }

    #[test]
    fn parts_come_back() {
        let data = pack(&[b"", b"ab", &[0; 300]]);
        assert_eq!(unpack(&data).unwrap(), [&b""[..], b"ab", &[0; 300]]);
        assert!(unpack(&data[..data.len() - 1]).is_err());
        assert!(unpack(&[255; 8]).is_err());
    }
}
