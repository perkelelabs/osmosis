//! What differs between two computers. Pure: states and hashes in, differences out.

use std::collections::{BTreeMap, BTreeSet};

/// The first field of a state, with its version.
const MAGIC: &[u8] = b"osmosis-state1";

/// A path or a name as the file system and git have it: it need not be UTF-8.
pub type Bytes = Vec<u8>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    /// Projects, and directories without one, by their path below the root. The files right in the root have
    /// an empty path.
    pub units: BTreeMap<Bytes, Unit>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Unit {
    pub kind: Kind,
    /// The branch, or nothing when HEAD is on no branch.
    pub branch: Bytes,
    /// Branches, tags, the stash and `HEAD`.
    pub refs: BTreeMap<Bytes, Bytes>,
    /// Of a project the files that are not as in the commit, else all files.
    pub files: BTreeMap<Bytes, File>,
    /// What was not looked at, and why.
    pub notes: Vec<Bytes>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Project,
    Files,
    /// A project that was not looked at: its first note says why.
    Unknown,
}

/// What a scan knows of a file without reading it.
#[derive(Clone, Debug, PartialEq)]
pub enum File {
    Deleted,
    /// Size, time in nanoseconds, and `x` for a program, `l` for a link or `-`.
    There(u64, i128, u8),
}

#[derive(Debug, PartialEq)]
pub enum Difference {
    OnlyHere,
    OnlyThere,
    /// Not known to be the same, on one computer or both.
    NotCompared,
    Both {
        /// The branch here and there, when it is not the same one.
        branch: Option<(Bytes, Bytes)>,
        /// The commits here and there. Empty: there is no such ref.
        refs: Vec<(Bytes, Bytes, Bytes)>,
        files: Vec<(Bytes, Side)>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Side {
    OnlyHere,
    OnlyThere,
    Differs,
    /// A computer could not read it.
    Unknown,
}

/// The files that only their content can tell apart: (unit, file).
pub fn questions(here: &State, there: &State) -> BTreeSet<(Bytes, Bytes)> {
    let mut all = BTreeSet::new();
    for (path, a, b) in both(here, there) {
        for name in a.files.keys().chain(b.files.keys()) {
            // The other computer may have the file as in its commit, so it is not in the state.
            if a.files.get(name) != b.files.get(name) {
                all.insert((path.clone(), name.clone()));
            }
        }
    }
    all
}

/// `hashes` has the answers for `questions`: here and there.
pub fn differences(
    here: &State,
    there: &State,
    hashes: &BTreeMap<(Bytes, Bytes), (Bytes, Bytes)>,
) -> BTreeMap<Bytes, Difference> {
    let mut all = BTreeMap::new();
    for path in here.units.keys() {
        if !there.units.contains_key(path) {
            all.insert(path.clone(), Difference::OnlyHere);
        }
    }
    for path in there.units.keys() {
        if !here.units.contains_key(path) {
            all.insert(path.clone(), Difference::OnlyThere);
        }
    }
    for (path, a, b) in both(here, there) {
        if [a.kind, b.kind].contains(&Kind::Unknown) {
            all.insert(path.clone(), Difference::NotCompared);
            continue;
        }
        let names: BTreeSet<_> = a.refs.keys().chain(b.refs.keys()).collect();
        let refs: Vec<_> = names
            .into_iter()
            .map(|name| {
                let of = |unit: &Unit| unit.refs.get(name).cloned().unwrap_or_default();
                (name.clone(), of(a), of(b))
            })
            .filter(|(_, a, b)| a != b)
            .collect();
        let names: BTreeSet<_> = a.files.keys().chain(b.files.keys()).collect();
        let files: Vec<_> = names
            .into_iter()
            .filter(|name| a.files.get(*name) != b.files.get(*name))
            .filter_map(|name| {
                let side = match hashes.get(&(path.clone(), name.clone())) {
                    Some((a, b)) if a == b"?" || b == b"?" => Side::Unknown,
                    Some((a, b)) if a == b => return None,
                    Some((_, b)) if b == b"-" => Side::OnlyHere,
                    Some((a, _)) if a == b"-" => Side::OnlyThere,
                    Some(_) => Side::Differs,
                    None => Side::Unknown,
                };
                Some((name.clone(), side))
            })
            .collect();
        let branch = (a.branch != b.branch).then(|| (a.branch.clone(), b.branch.clone()));
        if branch.is_some() || !refs.is_empty() || !files.is_empty() {
            let both = Difference::Both {
                branch,
                refs,
                files,
            };
            all.insert(path.clone(), both);
        }
    }
    all
}

fn both<'a>(
    here: &'a State,
    there: &'a State,
) -> impl Iterator<Item = (&'a Bytes, &'a Unit, &'a Unit)> {
    here.units
        .iter()
        .filter_map(|(path, a)| Some((path, a, there.units.get(path)?)))
}

impl State {
    /// Fields that each end with a zero byte: no path has one.
    pub fn write(&self) -> Bytes {
        let mut out = Bytes::new();
        let mut put = |fields: &[&[u8]]| {
            for field in fields {
                out.extend_from_slice(field);
                out.push(0);
            }
        };
        put(&[MAGIC]);
        for (path, unit) in &self.units {
            let kind: &[u8] = match unit.kind {
                Kind::Project => b"project",
                Kind::Files => b"files",
                Kind::Unknown => b"unknown",
            };
            put(&[b"unit", kind, path, &unit.branch]);
            for (name, commit) in &unit.refs {
                put(&[b"ref", name, commit]);
            }
            for (name, file) in &unit.files {
                match file {
                    File::Deleted => put(&[b"deleted", name]),
                    File::There(size, time, kind) => put(&[
                        b"file",
                        name,
                        size.to_string().as_bytes(),
                        time.to_string().as_bytes(),
                        &[*kind],
                    ]),
                }
            }
            for note in &unit.notes {
                put(&[b"note", note]);
            }
        }
        put(&[b"end"]);
        out
    }

    /// A state that was cut off is an error: what is missing would look deleted.
    pub fn read(data: &[u8]) -> Result<Self, String> {
        let mut fields = data.split(|byte| *byte == 0);
        let mut next = || fields.next().ok_or("the state is cut off");
        if next()? != MAGIC {
            return Err("the answer is no state of this version of osmosis".into());
        }
        let mut state = Self::default();
        let mut last: Option<(Bytes, Unit)> = None;
        loop {
            let what = next()?;
            if matches!(what, b"unit" | b"end")
                && let Some((path, unit)) = last.take()
            {
                state.units.insert(path, unit);
            }
            match what {
                b"end" => return Ok(state),
                b"unit" => {
                    let kind = match next()? {
                        b"project" => Kind::Project,
                        b"files" => Kind::Files,
                        b"unknown" => Kind::Unknown,
                        _ => return Err("the state has an unknown kind".into()),
                    };
                    let path = next()?.to_vec();
                    let unit = Unit {
                        branch: next()?.to_vec(),
                        ..Unit::new(kind)
                    };
                    last = Some((path, unit));
                    continue;
                }
                _ => {}
            }
            let (_, unit) = last.as_mut().ok_or("the state starts without a unit")?;
            let name = next()?.to_vec();
            match what {
                b"ref" => {
                    unit.refs.insert(name, next()?.to_vec());
                }
                b"deleted" => {
                    unit.files.insert(name, File::Deleted);
                }
                b"file" => {
                    let (size, time, kind) = (next()?, next()?, next()?);
                    let file = number(size)
                        .zip(number(time))
                        .zip(kind.first())
                        .map(|((size, time), kind)| File::There(size, time, *kind))
                        .ok_or("the state has a wrong number")?;
                    unit.files.insert(name, file);
                }
                b"note" => unit.notes.push(name),
                _ => return Err("the state has an unknown field".into()),
            }
        }
    }
}

fn number<T: std::str::FromStr>(field: &[u8]) -> Option<T> {
    std::str::from_utf8(field).ok()?.parse().ok()
}

impl Unit {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            branch: Bytes::new(),
            refs: BTreeMap::new(),
            files: BTreeMap::new(),
            notes: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(files: &[(&str, File)], refs: &[(&str, &str)]) -> State {
        let mut unit = Unit::new(Kind::Project);
        unit.branch = b"refs/heads/main".to_vec();
        for (name, file) in files {
            unit.files.insert(name.as_bytes().to_vec(), file.clone());
        }
        for (name, commit) in refs {
            unit.refs
                .insert(name.as_bytes().to_vec(), commit.as_bytes().to_vec());
        }
        State {
            units: BTreeMap::from([(b"p".to_vec(), unit)]),
        }
    }

    fn ask(here: &State, there: &State, a: &str, b: &str) -> BTreeMap<Bytes, Difference> {
        let answer = (a.as_bytes().to_vec(), b.as_bytes().to_vec());
        let hashes = questions(here, there)
            .into_iter()
            .map(|each| (each, answer.clone()))
            .collect();
        differences(here, there, &hashes)
    }

    #[test]
    fn a_state_comes_back_as_it_was_and_a_part_of_it_is_an_error() {
        let mut state = state(
            &[
                ("new\nline", File::There(3, -5, b'x')),
                ("gone", File::Deleted),
            ],
            &[("HEAD", "abc")],
        );
        let unit = state.units.get_mut(b"p".as_slice()).unwrap();
        unit.files.insert(vec![0xff, b'a'], File::There(1, 2, b'l'));
        unit.notes.push(b"note".to_vec());
        state.units.insert(Bytes::new(), Unit::new(Kind::Files));
        let data = state.write();
        assert_eq!(State::read(&data).unwrap(), state);
        for end in 0..data.len() - 1 {
            assert!(State::read(&data[..end]).is_err(), "cut at {end}");
        }
        assert!(State::read(b"Welcome!\n").is_err());
    }

    #[test]
    fn the_same_state_has_no_questions() {
        let a = state(&[("f", File::There(1, 1, b'-'))], &[("HEAD", "a")]);
        assert!(questions(&a, &a).is_empty());
        assert!(ask(&a, &a, "", "").is_empty());
    }

    #[test]
    fn the_content_decides_and_not_the_time() {
        let a = state(&[("f", File::There(1, 1, b'-'))], &[]);
        let later = state(&[("f", File::There(1, 2, b'-'))], &[]);
        // As in the commit there, so not in the state.
        let clean = state(&[], &[]);
        for b in [&later, &clean] {
            assert_eq!(questions(&a, b).len(), 1);
            assert!(ask(&a, b, "same", "same").is_empty());
            for (x, y, side) in [
                ("1", "2", Side::Differs),
                ("1", "-", Side::OnlyHere),
                ("-", "1", Side::OnlyThere),
                ("?", "?", Side::Unknown),
            ] {
                let Difference::Both { files, .. } = &ask(&a, b, x, y)[b"p".as_slice()] else {
                    panic!();
                };
                assert_eq!(files, &[(b"f".to_vec(), side)]);
            }
            // Without an answer it is never the same.
            assert_eq!(differences(&a, b, &BTreeMap::new()).len(), 1);
        }
    }

    #[test]
    fn what_was_not_read_is_never_the_same() {
        let mut a = state(&[], &[]);
        a.units.get_mut(b"p".as_slice()).unwrap().kind = Kind::Unknown;
        assert_eq!(State::read(&a.write()).unwrap(), a);
        let b = state(&[], &[]);
        for (a, b) in [(&a, &b), (&b, &a), (&a, &a)] {
            let all = differences(a, b, &BTreeMap::new());
            assert_eq!(all[b"p".as_slice()], Difference::NotCompared);
        }
    }

    #[test]
    fn refs_branches_and_units_differ() {
        let a = state(&[], &[("HEAD", "1"), ("refs/tags/t", "1")]);
        let mut b = state(&[], &[("HEAD", "2")]);
        b.units.get_mut(b"p".as_slice()).unwrap().branch = Bytes::new();
        b.units.insert(b"q".to_vec(), Unit::new(Kind::Files));
        let all = differences(&a, &b, &BTreeMap::new());
        assert_eq!(all[b"q".as_slice()], Difference::OnlyThere);
        let Difference::Both { branch, refs, .. } = &all[b"p".as_slice()] else {
            panic!();
        };
        assert!(branch.is_some());
        assert_eq!(refs.len(), 2);
        assert_eq!(
            differences(&b, &a, &BTreeMap::new())[b"q".as_slice()],
            Difference::OnlyHere
        );
    }
}
