//! Folders of files that each stand alone, such as the conversations of the agents and the logins of programs. A file that one side
//! deletes stays on the other one: the agents remove old conversations, each computer for itself.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Bound;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::apply::{self, inside, name_of, private, replace};
use crate::compare::Bytes;
use crate::project::{Hashes, LARGEST, at, os, shown, started};
use crate::scan::missing;
use crate::sync::{is_inside, pack, unpack};

/// The part of a file that is sent when a byte in it changed.
const BLOCK: usize = 128 * 1024;
/// Of the content in one message.
pub const PART: u64 = 16 * 1024 * 1024;

pub struct Folder {
    pub name: &'static str,
    /// Below the home directory.
    path: &'static str,
    /// Only the computer that made a file deletes it, and then all do.
    pub deletes: bool,
    /// Has very many directories, most of them old.
    pub is_wide: bool,
    /// The newer file does not win when both wrote: a person chooses. For what cannot be made again.
    pub asks: bool,
    /// What it has, for the monitor.
    pub what: &'static str,
}

pub const FOLDERS: [Folder; 11] = [
    folder("claude", ".claude/projects", false),
    folder("codex", ".codex/sessions", false),
    Folder {
        is_wide: true,
        ..folder("agy-files", ".gemini/antigravity-cli/brain", false)
    },
    folder(
        "agy-annotations",
        ".gemini/antigravity-cli/annotations",
        false,
    ),
    // Whole copies of the databases of agy, which `koppi-sync agy` makes and takes.
    folder("agy-copies", ".local/state/koppi-sync/agy", true),
    // The vaults of Finer Pass, encrypted. Its changes are files that nobody writes again, and only the keyring can
    // be on both. The key of the device is next to the vaults and stays on its computer.
    Folder {
        asks: true,
        ..login("pass", ".local/share/finer-pass/vaults")
    },
    login("mailbox", ".mailbox"),
    login("mailbox-config", ".config/mailbox"),
    login("gmail", ".gmail-mcp"),
    login("google-oauth", ".config/google-oauth"),
    // Whole copies of the browser profiles of web3, which `koppi-sync web3` makes and takes.
    Folder {
        deletes: true,
        ..login("web3-copies", ".local/state/koppi-sync/web3")
    },
];

const fn login(name: &'static str, path: &'static str) -> Folder {
    Folder {
        what: "logins",
        ..folder(name, path, false)
    }
}

const fn folder(name: &'static str, path: &'static str, deletes: bool) -> Folder {
    Folder {
        name,
        path,
        deletes,
        is_wide: false,
        asks: false,
        what: "conversations",
    }
}

impl Folder {
    pub fn root(&self, home: &Path) -> PathBuf {
        home.join(self.path)
    }
}

/// What a file has in it: its size and the hash of its kind and content.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub size: u64,
    pub hash: Name,
}

/// The tables of two computers and what both had are nearly the same, and have a hundred thousand names: each
/// name and hash is only once in memory.
pub type Name = Arc<[u8]>;

pub type Table = BTreeMap<Name, Entry>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// Nothing to do, and this is what both have.
    Same,
    /// One side deleted it: that is not told to the other one.
    Leave,
    Take,
    Give,
    DeleteHere,
    DeleteThere,
    /// Both wrote.
    Both,
}

/// What to do with one file. Pure.
pub fn step(
    base: Option<&Entry>,
    here: Option<&Entry>,
    there: Option<&Entry>,
    deletes: bool,
) -> Step {
    match (here, there) {
        _ if here == there => Step::Same,
        (None, _) if base == there => {
            if deletes {
                Step::DeleteThere
            } else {
                Step::Leave
            }
        }
        (_, None) if base == here => {
            if deletes {
                Step::DeleteHere
            } else {
                Step::Leave
            }
        }
        (None, _) => Step::Take,
        (_, None) => Step::Give,
        _ if base == here => Step::Take,
        _ if base == there => Step::Give,
        _ => Step::Both,
    }
}

pub fn write_table(table: &Table) -> Bytes {
    let mut parts = Vec::new();
    let sizes: Vec<_> = table.values().map(|each| each.size.to_be_bytes()).collect();
    for ((name, entry), size) in table.iter().zip(&sizes) {
        parts.extend([&name[..], &size[..], &entry.hash]);
    }
    pack(&parts)
}

pub fn read_table(data: &[u8]) -> Result<Table, String> {
    let mut all = Table::new();
    for each in unpack(data)?.chunks(3) {
        let [name, size, hash] = each else {
            return Err("the list is cut off".into());
        };
        let size = <[u8; 8]>::try_from(*size).map_err(|_| "the list has a wrong size")?;
        if !is_inside(name) {
            return Err(format!("the list has a wrong name: {}", shown(name)));
        }
        let (size, hash) = (u64::from_be_bytes(size), Name::from(*hash));
        all.insert(Name::from(*name), Entry { size, hash });
    }
    Ok(all)
}

/// What is in no table: a change that takes the entry away.
pub fn gone() -> Entry {
    Entry {
        size: 0,
        hash: Name::from(&b""[..]),
    }
}

/// The entries of `new` that are not in `old`, and `gone` for those that went.
pub fn changes(old: &Table, new: &Table) -> Table {
    let mut all: Table = new
        .iter()
        .filter(|(name, entry)| old.get(*name) != Some(*entry))
        .map(|(name, entry)| (name.clone(), entry.clone()))
        .collect();
    let went = old.keys().filter(|name| !new.contains_key(*name));
    all.extend(went.map(|name| (name.clone(), gone())));
    all
}

/// Those of `names` themselves, and all below them.
pub fn below<'a>(
    table: &'a Table,
    names: &'a BTreeSet<Bytes>,
) -> impl Iterator<Item = (&'a Name, &'a Entry)> {
    names.iter().flat_map(|name| {
        let start = [name, &b"/"[..]].concat();
        let end = [name, &b"0"[..]].concat(); // The byte after the slash.
        let itself = table.get_key_value(&name[..]);
        let all = (Bound::Included(&start[..]), Bound::Excluded(&end[..]));
        itself.into_iter().chain(table.range::<[u8], _>(all))
    })
}

/// The last state that both computers had. A change is written behind the others, not all again.
#[derive(Default)]
pub struct Base {
    pub table: Table,
    /// Changes with each entry, in any order. The same on both computers when the tables are.
    sum: [u64; 4],
    path: PathBuf,
    written: usize,
    added: usize,
}

impl Base {
    fn load(path: PathBuf) -> Self {
        let mut all = Self {
            path,
            ..Self::default()
        };
        let data = fs::read(&all.path).unwrap_or_default();
        let Ok(parts) = unpack(&data) else {
            // Cut off: as if there was none, and then both sides compare all.
            return all;
        };
        for (number, part) in parts.iter().enumerate() {
            let Ok(changes) = read_table(part) else {
                all.clear();
                return all;
            };
            all.set(changes);
            if number == 0 {
                all.written = part.len();
            } else {
                all.added += part.len();
            }
        }
        all
    }

    pub fn id(&self) -> Bytes {
        self.sum
            .iter()
            .flat_map(|part| part.to_be_bytes())
            .collect()
    }

    /// In memory only.
    pub fn clear(&mut self) {
        self.table.clear();
        self.sum = [0; 4];
        (self.written, self.added) = (0, 0);
    }

    fn count(&mut self, name: &[u8], entry: &Entry, add: bool) {
        let mut sum = Sha256::new();
        sum.update((name.len() as u64).to_be_bytes());
        sum.update(name);
        sum.update(entry.size.to_be_bytes());
        sum.update(&entry.hash);
        for (all, part) in self.sum.iter_mut().zip(sum.finalize().as_chunks().0) {
            let part = u64::from_be_bytes(*part);
            *all = if add {
                all.wrapping_add(part)
            } else {
                all.wrapping_sub(part)
            };
        }
    }

    fn set(&mut self, changes: Table) {
        for (name, entry) in changes {
            if let Some(old) = self.table.remove(&name) {
                self.count(&name, &old, false);
            }
            if !entry.hash.is_empty() {
                self.count(&name, &entry, true);
                self.table.insert(name, entry);
            }
        }
    }

    pub fn change(&mut self, changes: Table) -> Result<(), String> {
        let part = write_table(&changes);
        self.set(changes);
        self.added += part.len();
        if self.written == 0 || self.added > (self.written / 2).max(1 << 16) {
            let all = write_table(&self.table);
            (self.written, self.added) = (all.len(), 0);
            return replace(&self.path, &pack(&[&all]));
        }
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .map_err(at(&self.path))?;
        file.write_all(&pack(&[&part])).map_err(at(&self.path))
    }
}

/// One folder of this computer.
pub struct Local {
    pub root: PathBuf,
    state: PathBuf,
    pub base: Base,
    pub now: Table,
}

impl Local {
    /// `peer` is the computer that it is synced with.
    pub fn base(folder: &Folder, state: &Path, peer: &str) -> Base {
        let name = format!("{}.{}", folder.name, name_of(peer.as_bytes()));
        Base::load(state.join("folders").join(name))
    }

    pub fn open(folder: &Folder, home: &Path, state: &Path, base: Base) -> Result<Self, String> {
        let root = folder.root(home);
        let state = state.join("folders");
        fs::create_dir_all(&state).map_err(at(&state))?;
        let cache = state.join(format!("{}.files", folder.name));
        let data = fs::read(&cache).unwrap_or_default();
        let parts = unpack(&data).unwrap_or_default();
        let mut hashes = Hashes::read(&parts);
        let mut now = Table::new();
        let boots = state.join(format!("{}.boot", folder.name));
        let boot = fs::read("/proc/sys/kernel/random/boot_id").unwrap_or_default();
        let is_new = fs::read(&boots).unwrap_or_default() != boot;
        if is_new && root.exists() {
            mend(&root);
        }
        if root.exists() {
            walk(&root, &Bytes::new(), &mut hashes, &mut now)?;
        }
        // Most are as in the base.
        let mut shared = Table::new();
        while let Some((name, entry)) = now.pop_first() {
            match base.table.get_key_value(&name) {
                Some((name, same)) if *same == entry => shared.insert(name.clone(), same.clone()),
                _ => shared.insert(name, entry),
            };
        }
        let now = shared;
        if hashes.is_changed(parts.len() / 3) {
            let mut parts = Vec::new();
            hashes.write(&mut parts);
            replace(&cache, &pack(&parts))?;
        }
        if is_new {
            replace(&boots, &boot)?;
        }
        Ok(Self {
            root,
            base,
            state,
            now,
        })
    }

    /// Looks again at some files, and at all below them when they are directories.
    pub fn refresh(&mut self, names: &BTreeSet<Bytes>) -> Result<(), String> {
        let old: Vec<_> = below(&self.now, names)
            .map(|(name, _)| name.clone())
            .collect();
        for name in old {
            self.now.remove(&name);
        }
        for name in names {
            let Ok(about) = fs::symlink_metadata(self.path(name)?) else {
                continue;
            };
            let hashes = &mut Hashes::default();
            if about.is_dir() {
                walk(&self.root, name, hashes, &mut self.now)?;
            } else {
                look(&self.root, name, &about, hashes, &mut self.now);
            }
        }
        Ok(())
    }

    fn path(&self, name: &[u8]) -> Result<PathBuf, String> {
        if !is_inside(name) {
            return Err(format!("a wrong name: {}", shown(name)));
        }
        Ok(self.root.join(os(name)))
    }

    /// The hash of each block of a file, so that the other side sends only what is new. Empty when there is
    /// no such file.
    pub fn blocks(&self, name: &[u8]) -> Bytes {
        let Some(entry) = self.now.get(name) else {
            return Bytes::new();
        };
        let Ok((kind, content)) = self.path(name).and_then(|path| read(&path, entry.size)) else {
            return Bytes::new();
        };
        let mut out = vec![kind];
        out.extend(entry.size.to_be_bytes());
        for block in content.chunks(BLOCK) {
            out.extend(&Sha256::digest(block)[..16]);
        }
        out
    }

    /// What a computer with `blocks` needs to have the file as it is in the list here. The second value is
    /// true when the file there is the start of this one.
    pub fn give(&self, name: &[u8], blocks: &[u8]) -> Result<(Bytes, bool), String> {
        let entry = self.now.get(name).ok_or("the file is gone")?;
        let path = self.path(name)?;
        let about = fs::symlink_metadata(&path).map_err(at(&path))?;
        let (kind, content) = read(&path, entry.size)?;
        let mut size = 0;
        let mut known: &[u8] = &[];
        let mut is_there = false;
        if let Some((there, rest)) = blocks.split_first()
            && let Some((length, hashes)) = rest.split_first_chunk()
            && *there == kind
            && kind != b'l'
        {
            size = usize::try_from(u64::from_be_bytes(*length)).unwrap_or(usize::MAX);
            known = hashes;
            is_there = true;
        }
        // An empty file is the start of each one.
        let mut is_start = is_there && size <= content.len();
        let mut pieces: Vec<([u8; 8], &[u8])> = Vec::new();
        for (number, block) in content.chunks(BLOCK).enumerate() {
            let from = number * BLOCK;
            // The last block there can be a part of this one.
            let length = size.saturating_sub(from).min(BLOCK);
            let same = known.get(number * 16..number * 16 + 16);
            let is_same = length > 0
                && length <= block.len()
                && same == Some(&Sha256::digest(&block[..length])[..16]);
            is_start &= is_same || length == 0;
            let skip = if is_same { length } else { 0 };
            if skip < block.len() {
                pieces.push((((from + skip) as u64).to_be_bytes(), &block[skip..]));
            }
        }
        let time = i128::from(about.mtime()) * 1_000_000_000 + i128::from(about.mtime_nsec());
        let about = [&[kind][..], &(about.mode() & 0o777).to_be_bytes()].concat();
        let (time, size) = (time.to_be_bytes(), entry.size.to_be_bytes());
        let mut parts: Vec<&[u8]> = vec![&about, &time, &size, &entry.hash];
        for (from, piece) in &pieces {
            parts.extend([from, *piece]);
        }
        Ok((pack(&parts), is_start))
    }

    /// Writes a file that the other side gave, when the one here is still `before`. False: not now.
    pub fn take(
        &mut self,
        name: &[u8],
        before: Option<&Entry>,
        given: &[u8],
    ) -> Result<bool, String> {
        let path = self.path(name)?;
        let parts = unpack(given)?;
        let [about, time, size, hash, pieces @ ..] = &parts[..] else {
            return Err("the data is cut off".into());
        };
        let wrong = "the data is wrong";
        let (kind, mode) = about.split_first().ok_or(wrong)?;
        let mode = u32::from_be_bytes(mode.try_into().map_err(|_| wrong)?);
        let time = i128::from_be_bytes((*time).try_into().map_err(|_| wrong)?);
        let size = u64::from_be_bytes((*size).try_into().map_err(|_| wrong)?);

        let dir = path.parent().ok_or(wrong)?;
        inside(&self.root, dir)?;
        let make = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir);
        make.map_err(at(dir))?;
        if !self.is_still(name, before)? {
            return Ok(false);
        }
        let new = self.state.join(format!("new-{}", std::process::id()));
        let _ = fs::remove_file(&new);
        if *kind == b'l' {
            let to = pieces.get(1).ok_or(wrong)?;
            symlink(os(to), &new).map_err(at(&new))?;
        } else {
            // Shares the blocks with the old file where the file system can.
            if before.is_some_and(|before| before.size > 0) && !path.is_symlink() {
                fs::copy(&path, &new).map_err(at(&new))?;
                private(&new)?;
            } else {
                fs::write(&new, b"").map_err(at(&new))?;
            }
            let mut file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&new)
                .map_err(at(&new))?;
            file.set_len(size).map_err(at(&new))?;
            for piece in pieces.chunks(2) {
                let [from, content] = piece else {
                    return Err(wrong.into());
                };
                let from = u64::from_be_bytes((*from).try_into().map_err(|_| wrong)?);
                file.seek(SeekFrom::Start(from)).map_err(at(&new))?;
                file.write_all(content).map_err(at(&new))?;
            }
            let time = u64::try_from(time).unwrap_or_default();
            let set = file.set_modified(UNIX_EPOCH + Duration::from_nanos(time));
            set.map_err(at(&new))?;
            let mode = fs::Permissions::from_mode(mode & 0o777 | 0o600);
            fs::set_permissions(&new, mode).map_err(at(&new))?;
        }
        let part = os(new.file_name().ok_or(wrong)?.as_bytes());
        if crate::scan::hash(&self.state, part) != *hash {
            // It changed on the other side after the list.
            let _ = fs::remove_file(&new);
            return Ok(false);
        }
        if !self.is_still(name, before)? {
            let _ = fs::remove_file(&new);
            return Ok(false);
        }
        fs::rename(&new, &path).map_err(at(&path))?;
        let hash = hash.to_vec();
        let hash = hash.into();
        self.now.insert(name.into(), Entry { size, hash });
        Ok(true)
    }

    fn is_still(&self, name: &[u8], before: Option<&Entry>) -> Result<bool, String> {
        let path = self.path(name)?;
        match (fs::symlink_metadata(&path), before) {
            (Err(error), None) if missing(&error) => Ok(true),
            (Ok(about), Some(before)) if !about.is_dir() => Ok(about.len() == before.size
                && crate::scan::hash(&self.root, os(name))[..] == before.hash[..]),
            _ => Ok(false),
        }
    }

    pub fn delete(&mut self, name: &[u8], before: &Entry) -> Result<bool, String> {
        let path = self.path(name)?;
        let done = self.is_still(name, Some(before))? && fs::remove_file(path).is_ok();
        if done {
            self.now.remove(name);
        }
        Ok(done)
    }

    pub fn modified(&self, name: &[u8]) -> i128 {
        let about = self.path(name).ok().and_then(|path| {
            let about = fs::symlink_metadata(path).ok()?;
            Some(i128::from(about.mtime()) * 1_000_000_000 + i128::from(about.mtime_nsec()))
        });
        about.unwrap_or_default()
    }

    /// Both computers wrote to a file: the one that is replaced stays for 30 days.
    pub fn keep(&self, name: &[u8]) -> Result<PathBuf, String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_err(|error| error.to_string())?.as_millis();
        let to = self.state.join("replaced").join(format!("{now:013}"));
        let from = self.path(name)?;
        let to = to.join(from.file_name().unwrap_or_default());
        fs::create_dir_all(to.parent().unwrap_or(&to)).map_err(at(&to))?;
        fs::copy(&from, &to).map_err(at(&to))?;
        private(&to)?;
        apply::expire(&self.state.join("replaced"), 30);
        Ok(to)
    }
}

/// The first `size` bytes: the file can have grown since the list.
fn read(path: &Path, size: u64) -> Result<(u8, Bytes), String> {
    let about = fs::symlink_metadata(path).map_err(at(path))?;
    if about.is_symlink() {
        let to = fs::read_link(path).map_err(at(path))?;
        return Ok((b'l', to.as_os_str().as_bytes().to_vec()));
    }
    let kind = if about.mode() & 0o100 != 0 {
        b'x'
    } else {
        b'-'
    };
    let mut content = Vec::new();
    let file = fs::File::open(path).map_err(at(path))?;
    file.take(size)
        .read_to_end(&mut content)
        .map_err(at(path))?;
    Ok((kind, content))
}

/// After a power cut the end of a file that was written last can be only zeros. No line of a conversation has
/// them. Without them the file is the start of the one on the other computer, which has the rest.
fn mend(dir: &Path) {
    let (end, day) = (started(), 24 * 60 * 60);
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let (path, Ok(about)) = (entry.path(), entry.metadata()) else {
            continue;
        };
        if about.is_dir() {
            mend(&path);
        } else if about.is_file()
            && (end - day..=end).contains(&about.mtime())
            && path.extension().is_some_and(|kind| kind == "jsonl")
            && let Ok(content) = fs::read(&path)
        {
            let size = content
                .iter()
                .rposition(|byte| *byte != 0)
                .map_or(0, |last| last + 1);
            if size < content.len()
                && let Ok(file) = fs::OpenOptions::new().write(true).open(&path)
            {
                let time = about.modified();
                let _ = file.set_len(size as u64);
                let _ = time.and_then(|time| file.set_modified(time));
            }
        }
    }
}

fn walk(root: &Path, below: &[u8], hashes: &mut Hashes, all: &mut Table) -> Result<(), String> {
    let dir = root.join(os(below));
    let entries = match fs::read_dir(&dir) {
        // The agents make and remove directories all the time.
        Err(error) if missing(&error) && !below.is_empty() => return Ok(()),
        entries => entries.map_err(at(&dir))?,
    };
    for entry in entries {
        let entry = entry.map_err(at(&dir))?;
        let part = entry.file_name().as_bytes().to_vec();
        let of_syncthing = [&b".stignore"[..], b".stfolder"].contains(&&part[..]);
        if of_syncthing || part.starts_with(b".syncthing.") {
            continue;
        }
        let name = if below.is_empty() {
            part
        } else {
            [below, &part].join(&b'/')
        };
        let Ok(about) = entry.metadata() else {
            continue;
        };
        if about.is_dir() {
            walk(root, &name, hashes, all)?;
        } else {
            look(root, &name, &about, hashes, all);
        }
    }
    Ok(())
}

/// Programs write a new file under such a name first. A deletion is not told, so it would stay on the other side.
fn is_temporary(name: &[u8]) -> bool {
    let last = name.rsplit(|byte| *byte == b'/').next().unwrap_or(name);
    last.starts_with(b".tmp-") || last.windows(5).any(|part| part == b".tmp.")
}

fn look(root: &Path, name: &[u8], about: &fs::Metadata, hashes: &mut Hashes, all: &mut Table) {
    if is_temporary(name) {
        return;
    }
    if (about.is_file() || about.is_symlink()) && about.len() <= LARGEST {
        let hash = hashes.of(root, name, about);
        // Gone, or not readable.
        if hash.len() > 1 {
            let size = about.len();
            let hash = hash.into();
            all.insert(name.into(), Entry { size, hash });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(text: &str) -> Entry {
        Entry {
            size: text.len() as u64,
            hash: text.as_bytes().into(),
        }
    }

    #[test]
    fn the_table() {
        let (a, b, c) = (entry("a"), entry("b"), entry("c"));
        let of = |base: Option<&Entry>, here, there| {
            [false, true].map(|deletes| step(base, here, there, deletes))
        };
        let (a, b, c) = (Some(&a), Some(&b), Some(&c));
        for (base, here, there, want) in [
            (a, a, a, Step::Same),
            (a, b, b, Step::Same),
            (a, None, None, Step::Same),
            (a, a, b, Step::Take),
            (a, b, a, Step::Give),
            (None, None, a, Step::Take),
            (None, a, None, Step::Give),
            // It went on after the other side deleted it.
            (a, None, b, Step::Take),
            (a, b, None, Step::Give),
            (a, b, c, Step::Both),
            (None, a, b, Step::Both),
        ] {
            assert_eq!(of(base, here, there), [want; 2]);
        }
        assert_eq!(of(a, None, a), [Step::Leave, Step::DeleteThere]);
        assert_eq!(of(a, a, None), [Step::Leave, Step::DeleteHere]);
    }

    #[test]
    fn temporary_names() {
        for name in [".tmp-1", "personal/ops/.tmp-a1", "google/token.json.tmp.77"] {
            assert!(is_temporary(name.as_bytes()), "{name}");
        }
        for name in ["a.tmp", "tmp-1", ".tmp-1/a", "x.tmp.d/a"] {
            assert!(!is_temporary(name.as_bytes()), "{name}");
        }
    }

    #[test]
    fn below_is_the_name_and_what_is_in_it() {
        let names = ["a", "a-", "a/b", "a/b/c", "a0", "b"];
        let table: Table = names
            .map(|name| (name.as_bytes().into(), entry("1")))
            .into();
        let of = |name: &str| {
            let names = BTreeSet::from([name.into()]);
            let all: Vec<_> = below(&table, &names)
                .map(|(name, _)| String::from_utf8_lossy(name).into_owned())
                .collect();
            all
        };
        assert_eq!(of("a"), ["a", "a/b", "a/b/c"]);
        assert_eq!(of("a/b"), ["a/b", "a/b/c"]);
        assert!(of("x").is_empty());
    }

    #[test]
    fn a_table_comes_back_from_its_changes() {
        let old = Table::from([(b"a"[..].into(), entry("1")), (b"b"[..].into(), entry("1"))]);
        let new = Table::from([
            (b"b/c"[..].into(), entry("2")),
            (b"b"[..].into(), entry("2")),
        ]);
        assert_eq!(read_table(&write_table(&new)).unwrap(), new);
        let path = std::env::temp_dir().join(format!("osmosis-base-{}", std::process::id()));
        let mut all = Base::load(path.clone());
        all.change(old.clone()).unwrap();
        let sent = read_table(&write_table(&changes(&old, &new))).unwrap();
        all.change(sent).unwrap();
        assert_eq!(all.table, new);
        // Behind the first part in the file, and with the same id in another order.
        let again = Base::load(path.clone());
        assert_eq!((&again.table, again.id()), (&new, all.id()));
        assert!(again.added > 0);
        fs::remove_file(&path).unwrap();
        let mut other = Base::load(path.clone());
        other.change(new.clone()).unwrap();
        assert_eq!(other.id(), all.id());
        let data = fs::read(&path).unwrap();
        fs::write(&path, &data[..data.len() - 1]).unwrap();
        assert!(Base::load(path.clone()).table.is_empty());
        fs::remove_file(&path).unwrap();
        let wrong = Table::from([(b"../a"[..].into(), entry("1"))]);
        assert!(read_table(&write_table(&wrong)).is_err());
    }
}
