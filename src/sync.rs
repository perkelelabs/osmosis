//! What to do with a project that two computers have. Pure: snapshots in, plan out.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use crate::compare::Bytes;

const MAGIC: &[u8] = b"tandem-project 1";

/// All that is synced of a project.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    /// The branch, or nothing when HEAD is on no branch.
    pub branch: Bytes,
    /// Branches, tags and `HEAD`.
    pub refs: BTreeMap<Bytes, Bytes>,
    /// All files that git does not ignore, and `.env*`, with the hash of their kind and content.
    pub files: BTreeMap<Bytes, Bytes>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Plan {
    Same,
    /// The state from here goes there.
    Give,
    /// The state from there comes here.
    Take,
    Stop(Why),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Why {
    /// Both changed since they were the same.
    Both,
    /// They differ, and were never seen the same.
    Never,
    /// More than half of the files would go.
    Deletes,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Use {
    Here,
    There,
}

/// `base` is the hash of the last state that both had. `choice` is what a person said.
pub fn plan(base: Option<&str>, here: &Snapshot, there: &Snapshot, choice: Option<Use>) -> Plan {
    let (a, b) = (here.hash(), there.hash());
    if a == b {
        return Plan::Same;
    }
    match choice {
        Some(Use::Here) => return Plan::Give,
        Some(Use::There) => return Plan::Take,
        None => {}
    }
    let (plan, new, old) = match base {
        None => return Plan::Stop(Why::Never),
        Some(base) if base == a => (Plan::Take, there, here),
        Some(base) if base == b => (Plan::Give, here, there),
        Some(_) => return Plan::Stop(Why::Both),
    };
    let gone = old
        .files
        .keys()
        .filter(|name| !new.files.contains_key(*name));
    if gone.count() * 2 > old.files.len() {
        return Plan::Stop(Why::Deletes);
    }
    plan
}

/// A path that stays in the project and is not of git.
pub fn is_safe(path: &[u8]) -> bool {
    !path.is_empty()
        && path.split(|byte| *byte == b'/').all(|part| {
            !part.is_empty() && part != b"." && part != b".." && !part.eq_ignore_ascii_case(b".git")
        })
}

fn is_commit(id: &[u8]) -> bool {
    matches!(id.len(), 40 | 64) && id.iter().all(u8::is_ascii_hexdigit)
}

/// Git checks the rest of the name. Nothing here goes to the versions or to another part of `refs`.
fn is_ref(name: &[u8]) -> bool {
    (name.starts_with(b"refs/heads/") || name.starts_with(b"refs/tags/"))
        && !name
            .iter()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
}

impl Snapshot {
    pub fn hash(&self) -> String {
        let sum = Sha256::digest(self.write());
        sum.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    pub fn write(&self) -> Bytes {
        let mut fields: Vec<&[u8]> = vec![MAGIC, &self.branch];
        for (what, map) in [(&b"ref"[..], &self.refs), (b"file", &self.files)] {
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
            return Err("the answer is no snapshot of this version of tandem".into());
        }
        let mut all = Self {
            branch: next()?.to_vec(),
            ..Self::default()
        };
        if !all.branch.is_empty() && !is_ref(&all.branch) {
            return Err("the snapshot has a wrong branch".into());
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
                b"file" if is_safe(&name) => {
                    all.files.insert(name, value);
                }
                _ => return Err("the snapshot has a wrong name".into()),
            }
        }
    }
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

    fn files(names: &[(&str, &str)]) -> Snapshot {
        let each =
            |(name, hash): &(&str, &str)| (name.as_bytes().to_vec(), hash.as_bytes().to_vec());
        Snapshot {
            files: names.iter().map(each).collect(),
            ..Snapshot::default()
        }
    }

    #[test]
    fn the_table() {
        let (a, b, c) = (
            files(&[("f", "1")]),
            files(&[("f", "2")]),
            files(&[("f", "3")]),
        );
        let base = a.hash();
        let base = Some(base.as_str());
        assert_eq!(plan(base, &a, &a, None), Plan::Same);
        assert_eq!(plan(base, &a, &b, None), Plan::Take);
        assert_eq!(plan(base, &b, &a, None), Plan::Give);
        assert_eq!(plan(base, &b, &c, None), Plan::Stop(Why::Both));
        assert_eq!(plan(base, &b, &b, None), Plan::Same);
        assert_eq!(plan(None, &a, &b, None), Plan::Stop(Why::Never));
        for base in [base, None] {
            assert_eq!(plan(base, &b, &c, Some(Use::Here)), Plan::Give);
            assert_eq!(plan(base, &b, &c, Some(Use::There)), Plan::Take);
        }
    }

    #[test]
    fn a_plan_that_empties_a_project_stops() {
        let old = files(&[("a", "1"), ("b", "1"), ("c", "1"), ("d", "1")]);
        let base = old.hash();
        let half = files(&[("a", "1"), ("b", "1")]);
        let less = files(&[("a", "1"), ("new", "1")]);
        assert_eq!(plan(Some(&base), &old, &half, None), Plan::Take);
        assert_eq!(
            plan(Some(&base), &old, &less, None),
            Plan::Stop(Why::Deletes)
        );
        assert_eq!(
            plan(Some(&base), &less, &old, None),
            Plan::Stop(Why::Deletes)
        );
    }

    /// Two people change, sync, or change on both sides, in any order: a change is never lost
    /// without a stop.
    #[test]
    fn no_history_loses_a_change() {
        for steps in 0..4_u32.pow(7) {
            let (mut here, mut there) = (files(&[("f", "0")]), files(&[("f", "0")]));
            let mut base = here.hash();
            let mut unseen = [false, false];
            for step in 0..7 {
                let text = format!("step {step}");
                match steps / 4_u32.pow(step) % 4 {
                    0 => (here, unseen[0]) = (files(&[("f", &text)]), true),
                    1 => (there, unseen[1]) = (files(&[("f", &text)]), true),
                    _ => {
                        match plan(Some(&base), &here, &there, None) {
                            Plan::Take => {
                                assert!(!unseen[0]);
                                here = there.clone();
                            }
                            Plan::Give => {
                                assert!(!unseen[1]);
                                there = here.clone();
                            }
                            Plan::Same => {}
                            Plan::Stop(why) => {
                                assert_eq!((why, unseen), (Why::Both, [true, true]));
                                continue;
                            }
                        }
                        base = here.hash();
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
    fn parts_come_back() {
        let data = pack(&[b"", b"ab", &[0; 300]]);
        assert_eq!(unpack(&data).unwrap(), [&b""[..], b"ab", &[0; 300]]);
        assert!(unpack(&data[..data.len() - 1]).is_err());
        assert!(unpack(&[255; 8]).is_err());
    }
}
