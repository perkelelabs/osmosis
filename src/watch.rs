//! Which projects and conversations change, as the kernel tells it. A change that it does not tell is only
//! found later, by a run that looks at all.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{CString, OsStr, c_char, c_int, c_ulong};
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use crate::compare::Bytes;
use crate::folder::FOLDERS;
use crate::project::{Place, has_git, is_junk, is_skipped, join, os};
use crate::sync::{Kind, pack, unpack};

/// So long it waits for a `git init` that has begun. A broken repository has no end.
const EARLY: Duration = Duration::from_secs(20);
/// Changes come in groups: one answer for a whole one.
const QUIET: Duration = Duration::from_millis(250);
const LONGEST: Duration = Duration::from_secs(4);
/// Below a conversation of agy that is older, only its first directory is watched: they have many.
const RECENT: Duration = Duration::from_secs(14 * 24 * 60 * 60);

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}

unsafe extern "C" {
    fn inotify_init1(flags: c_int) -> c_int;
    fn inotify_add_watch(fd: c_int, path: *const c_char, mask: u32) -> c_int;
    fn poll(fds: *mut PollFd, count: c_ulong, timeout: c_int) -> c_int;
}

const MODIFY: u32 = 0x2;
const ATTRIB: u32 = 0x4;
const MOVED: u32 = 0xc0;
const CREATE: u32 = 0x100;
const DELETE: u32 = 0x200;
const OVERFLOW: u32 = 0x4000;
const IGNORED: u32 = 0x8000;
const ONLY_DIR: u32 = 0x0100_0000;
const NO_LINK: u32 = 0x0200_0000;
const IS_DIR: u32 = 0x4000_0000;
/// Close on exec, and a read never waits.
const FLAGS: c_int = 0o2_004_000;

#[derive(Debug, Default, PartialEq)]
pub struct Changes {
    /// Something was missed.
    pub all: bool,
    pub units: BTreeSet<Bytes>,
    /// By the place of the folder in `FOLDERS`: files and directories.
    pub files: Vec<(usize, Bytes)>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        !self.all && self.units.is_empty() && self.files.is_empty()
    }

    pub fn write(&self) -> Bytes {
        let mut parts: Vec<&[u8]> = vec![if self.all { b"all" } else { b"" }];
        for name in &self.units {
            parts.extend([&b""[..], name]);
        }
        for (folder, name) in &self.files {
            parts.extend([FOLDERS[*folder].name.as_bytes(), name]);
        }
        pack(&parts)
    }

    pub fn read(data: &[u8]) -> Result<Self, String> {
        let parts = unpack(data)?;
        let (all, rest) = parts.split_first().ok_or("the changes are cut off")?;
        let mut changes = Self {
            all: !all.is_empty(),
            ..Self::default()
        };
        for [folder, name] in rest.as_chunks().0 {
            let is_it = |each: &crate::folder::Folder| each.name.as_bytes() == *folder;
            match FOLDERS.iter().position(is_it) {
                Some(number) => changes.files.push((number, name.to_vec())),
                None => {
                    changes.units.insert(name.to_vec());
                }
            }
        }
        Ok(changes)
    }
}

/// What a directory is a part of. The path is below it.
#[derive(Clone, Debug, PartialEq)]
enum Of {
    /// A directory that has projects, and perhaps files, but is in none.
    Outside,
    Project(Arc<[u8]>),
    /// The repository of a project.
    Git(Arc<[u8]>),
    Folder(usize),
}

struct Dir {
    of: Of,
    /// Below the root, the project, the repository or the folder.
    below: Box<[u8]>,
}

pub struct Watcher {
    events: File,
    dirs: HashMap<c_int, Dir>,
    place: Place,
    home: PathBuf,
    is_full: bool,
    /// `git init` is not done there: no event says when it is, because nothing in it is watched yet.
    early: BTreeMap<Bytes, Instant>,
}

impl Watcher {
    pub fn open(place: Place, home: PathBuf) -> Result<Self, String> {
        let mut watcher = Self {
            events: start()?,
            dirs: HashMap::new(),
            place,
            home,
            is_full: false,
            early: BTreeMap::new(),
        };
        watcher.watch_all()?;
        Ok(watcher)
    }

    fn watch_all(&mut self) -> Result<(), String> {
        self.outside(&Bytes::new());
        for name in self.place.units()?.into_keys() {
            // Those that are in another one: `outside` does not come there.
            self.project(&name);
        }
        for number in 0..FOLDERS.len() {
            self.folder(number, &Bytes::new());
        }
        Ok(())
    }

    pub fn count(&self) -> usize {
        self.dirs.len()
    }

    fn add(&mut self, path: &Path, of: &Of, below: &[u8]) -> bool {
        let Ok(name) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        let mask = MODIFY | ATTRIB | MOVED | CREATE | DELETE | ONLY_DIR | NO_LINK;
        // SAFETY: the name ends with a zero byte and lives longer than the call.
        let id = unsafe { inotify_add_watch(self.events.as_raw_fd(), name.as_ptr(), mask) };
        if id < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::StorageFull && !self.is_full {
                self.is_full = true;
                eprintln!(
                    "osmosis: more directories than fs.inotify.max_user_watches: slower there"
                );
            }
            return false;
        }
        let dir = Dir {
            of: of.clone(),
            below: below.into(),
        };
        self.dirs.insert(id, dir);
        true
    }

    fn outside(&mut self, below: &[u8]) {
        let path = self.place.root.join(os(below));
        if !below.is_empty() && has_git(&path) {
            self.project(below);
            return;
        }
        if !self.add(&path, &Of::Outside, below) {
            return;
        }
        self.look_again(below);
        for part in directories(&path) {
            let child = join(below, &part);
            if self.is_outside(below, &part) {
                self.outside(&child);
            }
        }
    }

    fn look_again(&mut self, name: &[u8]) {
        let path = self.place.root.join(os(name));
        if !name.is_empty() && path.join(".git").exists() && !has_git(&path) {
            let end = Instant::now() + EARLY;
            self.early.entry(name.to_vec()).or_insert(end);
        }
    }

    fn is_outside(&self, below: &[u8], part: &[u8]) -> bool {
        !is_junk(part)
            && !(below.is_empty() && part.starts_with(b"."))
            && !self.place.left_out.contains(&join(below, part))
    }

    fn project(&mut self, name: &[u8]) {
        let Ok(layout) = self.place.layout(name) else {
            return;
        };
        if !matches!(layout.kind, Kind::Project | Kind::Worktree) {
            self.look_again(name);
            return;
        }
        let of = Of::Git(name.into());
        self.add(&layout.dir, &of, b"");
        if layout.kind == Kind::Project {
            for part in ["hooks", "info", "refs/heads", "refs/tags", "refs/remotes"] {
                self.tree(&layout.dir, &of, part.as_bytes(), &BTreeSet::new());
            }
        }
        let ignored = self.place.ignored(name).into_iter().collect();
        let top = self.place.root.join(os(name));
        self.tree(&top, &Of::Project(name.into()), b"", &ignored);
    }

    fn tree(&mut self, top: &Path, of: &Of, below: &[u8], ignored: &BTreeSet<Bytes>) {
        let path = top.join(os(below));
        let is_other = matches!(of, Of::Project(_)) && !below.is_empty() && has_git(&path);
        if is_other || !self.add(&path, of, below) {
            return;
        }
        if let Of::Project(name) = of
            && !below.is_empty()
        {
            self.look_again(&join(name, below));
        }
        for part in directories(&path) {
            let child = join(below, &part);
            if part != b".git" && !is_junk(&part) && !ignored.contains(&child) {
                self.tree(top, of, &child, ignored);
            }
        }
    }

    fn folder(&mut self, number: usize, below: &[u8]) {
        let folder = &FOLDERS[number];
        let path = folder.root(&self.home).join(os(below));
        if !self.add(&path, &Of::Folder(number), below) {
            return;
        }
        let is_first = !below.is_empty() && !below.contains(&b'/');
        if is_first && folder.is_wide && !is_recent(&path) {
            return;
        }
        for part in directories(&path) {
            self.folder(number, &join(below, &part));
        }
    }

    /// Waits for changes. Empty when there were none.
    pub fn wait(&mut self, longest: Duration) -> Result<Changes, String> {
        let mut changes = Changes::default();
        let mut again = BTreeSet::new();
        let longest = if self.early.is_empty() {
            longest
        } else {
            longest.min(QUIET)
        };
        let is_ready = self.is_ready(longest)?;
        for (name, end) in std::mem::take(&mut self.early) {
            if has_git(&self.place.root.join(os(&name))) {
                again.insert(name);
            } else if Instant::now() < end {
                self.early.insert(name, end);
            }
        }
        if !is_ready && again.is_empty() {
            return Ok(changes);
        }
        let start = Instant::now();
        while start.elapsed() < LONGEST {
            self.read(&mut changes, &mut again)?;
            if changes.all || !self.is_ready(QUIET)? {
                break;
            }
        }
        if changes.all {
            // The kernel dropped some: begin again.
            self.events = self::start()?;
            self.dirs.clear();
            self.watch_all()?;
            return Ok(changes);
        }
        for name in again {
            // What is ignored is known only after git was asked.
            let _ = self.place.read(&name);
            self.project(&name);
            // A file can have come before the watch.
            changes.units.insert(name);
        }
        Ok(changes)
    }

    fn is_ready(&self, longest: Duration) -> Result<bool, String> {
        let mut each = PollFd {
            fd: self.events.as_raw_fd(),
            events: 1,
            revents: 0,
        };
        let time = c_int::try_from(longest.as_millis()).unwrap_or(c_int::MAX);
        // SAFETY: one valid structure, for the time of the call.
        match unsafe { poll(&raw mut each, 1, time) } {
            0 => Ok(false),
            1.. => Ok(true),
            _ => {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    Ok(false)
                } else {
                    Err(format!("poll: {error}"))
                }
            }
        }
    }

    fn read(&mut self, changes: &mut Changes, again: &mut BTreeSet<Bytes>) -> Result<(), String> {
        let mut data = vec![0; 1 << 16];
        let size = match self.events.read(&mut data) {
            Ok(size) => size,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) => return Err(format!("inotify: {error}")),
        };
        let mut left = &data[..size];
        while let Some((head, rest)) = left.split_first_chunk::<16>() {
            let number = |at: usize| [head[at], head[at + 1], head[at + 2], head[at + 3]];
            let id = c_int::from_ne_bytes(number(0));
            let mask = u32::from_ne_bytes(number(4));
            let length = u32::from_ne_bytes(number(12)) as usize;
            let (name, rest) = rest.split_at_checked(length).ok_or("a wrong event")?;
            left = rest;
            let name = name.split(|byte| *byte == 0).next().unwrap_or_default();
            if mask & OVERFLOW != 0 {
                changes.all = true;
            } else if mask & IGNORED != 0 {
                self.dirs.remove(&id);
            } else if !name.is_empty() {
                self.event(id, mask, name, changes, again);
            }
        }
        Ok(())
    }

    fn event(
        &mut self,
        id: c_int,
        mask: u32,
        part: &[u8],
        changes: &mut Changes,
        again: &mut BTreeSet<Bytes>,
    ) {
        let Some(Dir { of, below }) = self.dirs.get(&id) else {
            return;
        };
        let (of, below) = (of.clone(), below.to_vec());
        let is_dir = mask & IS_DIR != 0;
        // The times of a directory are not synced.
        if is_dir && mask & (CREATE | DELETE | MOVED) == 0 {
            return;
        }
        let path = join(&below, part);
        match of {
            Of::Outside => {
                if part == b".git" && !below.is_empty() {
                    again.insert(below);
                    return;
                }
                if !self.is_outside(&below, part) {
                    return;
                }
                if is_dir {
                    self.outside(&path);
                    let start = [&path[..], b"/"].concat();
                    for dir in self.dirs.values() {
                        if let Of::Project(name) = &dir.of
                            && (**name == *path || name.starts_with(&start))
                        {
                            changes.units.insert(name.to_vec());
                        }
                    }
                }
                let top = path.split(|byte| *byte == b'/').next().unwrap_or(&path);
                let is_root = below.is_empty() && !is_dir;
                changes
                    .units
                    .insert(if is_root { b"." } else { top }.to_vec());
            }
            Of::Project(name) => {
                let name = name.to_vec();
                if part == b".git" {
                    again.insert(name.clone());
                    again.insert(if below.is_empty() {
                        name
                    } else {
                        join(&name, &below)
                    });
                } else if is_dir && !is_junk(part) {
                    again.insert(name);
                } else if !is_dir && !is_skipped(part) {
                    // Now other directories can be ignored.
                    if part == b".gitignore" {
                        again.insert(name.clone());
                    }
                    changes.units.insert(name);
                }
            }
            Of::Git(name) => {
                let name = name.to_vec();
                let is_state = [
                    &b"HEAD"[..],
                    b"index",
                    b"packed-refs",
                    b"config",
                    b"shallow",
                    b"MERGE_HEAD",
                    b"rebase-merge",
                    b"rebase-apply",
                ]
                .contains(&part);
                if part.ends_with(b".lock") || below.is_empty() && !is_state {
                    return;
                }
                if is_dir && !below.is_empty() {
                    again.insert(name.clone());
                }
                changes.units.insert(name);
            }
            Of::Folder(number) => {
                if part.starts_with(b".syncthing.") {
                    return;
                }
                if is_dir {
                    self.folder(number, &path);
                }
                let first = path.split(|byte| *byte == b'/').next().unwrap_or(&path);
                if FOLDERS[number].is_wide && below == first {
                    // It was old, and somebody goes on with it.
                    let first = first.to_vec();
                    self.folder(number, &first);
                }
                changes.files.push((number, path));
            }
        }
    }
}

fn start() -> Result<File, String> {
    // SAFETY: no memory is passed.
    let id = unsafe { inotify_init1(FLAGS) };
    if id < 0 {
        return Err(format!("inotify: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: the kernel just gave this number, and nothing else has it.
    Ok(unsafe { File::from_raw_fd(id) })
}

fn directories(path: &Path) -> Vec<Bytes> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| OsStr::as_bytes(&entry.file_name()).to_vec())
        .collect()
}

/// Whether anything in the first directories changed lately.
fn is_recent(path: &Path) -> bool {
    let limit = SystemTime::now() - RECENT;
    let is_new = |path: &Path| {
        fs::symlink_metadata(path)
            .and_then(|about| about.modified())
            .is_ok_and(|time| time > limit)
    };
    is_new(path)
        || directories(path).iter().any(|part| {
            let path = path.join(os(part));
            is_new(&path)
                || directories(&path)
                    .iter()
                    .any(|part| is_new(&path.join(os(part))))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_come_back() {
        let changes = Changes {
            all: true,
            units: BTreeSet::from([b"p/q".to_vec(), b".".to_vec()]),
            files: vec![(0, b"x/y".to_vec()), (4, b"z".to_vec())],
        };
        assert_eq!(Changes::read(&changes.write()).unwrap(), changes);
        let none = Changes::default();
        assert!(none.is_empty() && Changes::read(&none.write()).unwrap().is_empty());
    }
}
