//! What the projects below a directory are now. Writes only its cache.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::compare::Bytes;
use crate::scan::{hash, missing};
use crate::sync::{Kind, SHALLOW, Snapshot, is_own, is_safe, pack, unpack};
use crate::{Git, JUNK, apply};

/// All parts of a project are in memory once.
pub const LARGEST: u64 = 1024 * 1024 * 1024;
const THREADS: usize = 6;
/// The unit of the files right in the root.
const ROOT: &[u8] = b".";

/// Git does something that is not finished, or a person has to go on with it.
const BUSY: [&str; 9] = [
    "index.lock",
    "HEAD.lock",
    "packed-refs.lock",
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "rebase-merge",
    "rebase-apply",
];

/// Another run can do it: nobody has to know until it takes long.
pub const LATER: &str = "later: ";

pub(crate) fn os(name: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(name))
}

pub(crate) fn shown(name: &[u8]) -> String {
    String::from_utf8_lossy(name).escape_debug().to_string()
}

pub(crate) fn at(path: &Path) -> impl Fn(std::io::Error) -> String {
    move |error| format!("{}: {error}", path.display())
}

/// The projects of this computer.
#[derive(Clone)]
pub struct Place {
    pub root: PathBuf,
    /// Where osmosis keeps what it knows.
    pub state: PathBuf,
    /// Paths below the root that are not synced.
    pub left_out: BTreeSet<Bytes>,
}

/// Where the repository of a project is.
pub(crate) struct Layout {
    pub kind: Kind,
    pub dir: PathBuf,
    pub common: PathBuf,
    pub of: Bytes,
}

#[derive(Clone, Default)]
pub struct Seen {
    pub snapshot: Snapshot,
    /// Projects inside of this one.
    nested: Vec<Bytes>,
    /// Files that are too large.
    pub notes: Vec<Bytes>,
}

/// A project in the list of all. Without its files: those of all projects take much memory.
pub struct Unit {
    /// Of its snapshot.
    pub hash: String,
    pub kind: Kind,
    /// Of files.
    pub count: usize,
    nested: Vec<Bytes>,
    pub notes: Vec<Bytes>,
}

impl Unit {
    fn of(seen: Seen) -> Self {
        Self {
            hash: seen.snapshot.hash(),
            kind: seen.snapshot.kind,
            count: seen.snapshot.files.len(),
            nested: seen.nested,
            notes: seen.notes,
        }
    }
}

/// Size, times, inode and mode: another content has another one of these.
type Stat = [u8; 40];

fn stat(about: &fs::Metadata) -> Stat {
    let mut all = [0; 40];
    let time = |seconds: i64, part: i64| (seconds * 1_000_000_000 + part).cast_unsigned();
    for (place, value) in all.chunks_mut(8).zip([
        about.len(),
        time(about.mtime(), about.mtime_nsec()),
        time(about.ctime(), about.ctime_nsec()),
        about.ino(),
        about.mode().into(),
    ]) {
        place.copy_from_slice(&value.to_be_bytes());
    }
    all
}

/// Hashes of files by their `Stat`, so that a file is read once.
#[derive(Default)]
pub(crate) struct Hashes {
    old: HashMap<Bytes, (Bytes, Bytes)>,
    new: Vec<(Bytes, Stat, Bytes)>,
}

impl Hashes {
    pub(crate) fn read(parts: &[&[u8]]) -> Self {
        let (each, _) = parts.as_chunks::<3>();
        Self {
            old: each
                .iter()
                .map(|[name, stat, sum]| (name.to_vec(), (stat.to_vec(), sum.to_vec())))
                .collect(),
            new: Vec::new(),
        }
    }

    /// Of a file that `about` was just read of.
    pub(crate) fn of(&mut self, root: &Path, name: &[u8], about: &fs::Metadata) -> Bytes {
        let now = stat(about);
        let known = self.old.remove(name).filter(|(was, _)| *was == now);
        let sum = known.map_or_else(|| hash(root, os(name)), |(_, sum)| sum);
        // A change in the same tick of the clock would have the same times.
        if sum.len() > 1 && about.ctime() < seconds() - 1 {
            self.new.push((name.to_vec(), now, sum.clone()));
        }
        sum
    }

    pub(crate) fn write<'a>(&'a self, parts: &mut Vec<&'a [u8]>) {
        for (name, stat, sum) in &self.new {
            parts.extend([name, &stat[..], sum]);
        }
    }

    /// Whether `write` would give something else than what was read.
    pub(crate) fn is_changed(&self, count: usize) -> bool {
        !self.old.is_empty() || self.new.len() != count
    }
}

/// When the computer was started, in seconds. 0 when nobody knows.
pub(crate) fn started() -> i64 {
    let all = fs::read_to_string("/proc/stat").unwrap_or_default();
    let line = all.lines().find_map(|line| line.strip_prefix("btime "));
    line.and_then(|time| time.parse().ok()).unwrap_or(0)
}

/// Removes the lock of a program that ended with a power cut: it is older than the start of the computer.
pub(crate) fn is_left(lock: &Path) -> bool {
    let about = fs::symlink_metadata(lock);
    about.is_ok_and(|about| about.mtime() < started() - 1) && fs::remove_file(lock).is_ok()
}

fn seconds() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs().cast_signed())
}

pub(crate) fn is_junk(name: &[u8]) -> bool {
    JUNK.iter().any(|each| name == each.as_bytes())
}

/// Made again by a build, or by a database that runs now.
pub(crate) fn is_skipped(name: &[u8]) -> bool {
    let file = name.rsplit(|byte| *byte == b'/').next().unwrap_or(name);
    name.split(|byte| *byte == b'/').any(is_junk)
        || [&b".db"[..], b".sqlite", b".sqlite3"].iter().any(|kind| {
            [&b"-wal"[..], b"-shm"]
                .iter()
                .any(|end| file.ends_with(&[kind, *end].concat()))
        })
}

fn joined(names: &[Bytes]) -> Bytes {
    pack(&names.iter().map(Vec::as_slice).collect::<Vec<_>>())
}

fn split(data: &[u8]) -> Option<Vec<Bytes>> {
    let all = unpack(data).ok()?;
    Some(all.into_iter().map(<[u8]>::to_vec).collect())
}

fn fields(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|byte| *byte == 0)
        .filter(|each| !each.is_empty())
}

impl Place {
    pub fn path(&self, name: &[u8]) -> Result<PathBuf, String> {
        if name == ROOT {
            return Ok(self.root.clone());
        }
        if !is_safe(name) {
            return Err(format!("not a path below ~/dev: {}", shown(name)));
        }
        Ok(self.root.join(os(name)))
    }

    /// Exists while a new project is written: what is there is not whole.
    pub(crate) fn marker(&self, name: &[u8]) -> PathBuf {
        self.state.join("making").join(apply::name_of(name))
    }

    pub(crate) fn layout(&self, name: &[u8]) -> Result<Layout, String> {
        let path = self.path(name)?;
        let of = |kind, dir: PathBuf| Layout {
            kind,
            common: dir.clone(),
            dir,
            of: Bytes::new(),
        };
        let git = path.join(".git");
        if self.marker(name).exists() || !path.is_dir() {
            return Ok(of(Kind::Absent, git));
        }
        let about = match fs::symlink_metadata(&git) {
            Err(error) if missing(&error) => return Ok(of(Kind::Files, git)),
            about => about.map_err(at(&git))?,
        };
        if !has_git(&path) {
            return Ok(of(Kind::Files, git));
        }
        if about.is_dir() {
            return Ok(of(Kind::Project, git));
        }
        let text = fs::read(&git).map_err(at(&git))?;
        let to = text.strip_prefix(b"gitdir: ").ok_or("a wrong .git file")?;
        let lost = |_| "its repository is not here".to_owned();
        let dir = fs::canonicalize(path.join(os(to.trim_ascii_end()))).map_err(lost)?;
        let Ok(common) = fs::read(dir.join("commondir")) else {
            // A submodule is a project like others.
            return Ok(of(Kind::Project, dir));
        };
        let common = fs::canonicalize(dir.join(os(common.trim_ascii_end()))).map_err(lost)?;
        let root = fs::canonicalize(&self.root).map_err(at(&self.root))?;
        let of = common
            .strip_prefix(root)
            .ok()
            .filter(|path| path.ends_with(".git"))
            .and_then(Path::parent)
            .ok_or("a worktree of a project that is not below ~/dev")?;
        Ok(Layout {
            kind: Kind::Worktree,
            of: of.as_os_str().as_bytes().to_vec(),
            dir,
            common,
        })
    }

    /// The directories that git ignored when the project was read last.
    pub(crate) fn ignored(&self, name: &[u8]) -> Vec<Bytes> {
        let cache = self.state.join("cache").join(apply::name_of(name));
        let data = fs::read(cache).unwrap_or_default();
        let parts = unpack(&data).unwrap_or_default();
        parts
            .get(4)
            .and_then(|part| split(part))
            .unwrap_or_default()
    }

    pub fn snapshot(&self, name: &[u8]) -> Result<Snapshot, String> {
        Ok(self.read(name)?.snapshot)
    }

    /// What the project `name` is now. An error when it cannot be synced, or not now.
    pub fn read(&self, name: &[u8]) -> Result<Seen, String> {
        let layout = self.layout(name)?;
        let path = self.path(name)?;
        let cache = self.state.join("cache").join(apply::name_of(name));
        let data = fs::read(&cache).unwrap_or_default();
        let parts = unpack(&data).unwrap_or_default();
        match layout.kind {
            Kind::Absent => Ok(Seen::default()),
            Kind::Files => {
                let mut hashes = Hashes::read(parts.get(5..).unwrap_or_default());
                let known = hashes.old.len();
                let mut all = Vec::new();
                self.loose(&path, name, &Bytes::new(), &mut all)?;
                let mut seen = Seen::default();
                for (file, about) in all {
                    add(&mut seen, &mut hashes, &path, &file, &about)?;
                }
                if !seen.snapshot.files.is_empty() {
                    seen.snapshot.kind = Kind::Files;
                }
                if hashes.is_changed(known) {
                    store(&cache, &[b"", b"", b"", b"", b""], &hashes);
                }
                Ok(seen)
            }
            Kind::Project | Kind::Worktree => {
                let is_busy = |name: &&&str| {
                    let path = layout.dir.join(name);
                    path.exists() && !(name.ends_with(".lock") && is_left(&path))
                };
                if let Some(name) = BUSY.iter().find(is_busy) {
                    return Err(format!("{LATER}git is not done here: {name}"));
                }
                if let [state, snapshot, nested, notes, ignored, ..] = &parts[..]
                    && !state.is_empty()
                    && let (Some(nested), Some(notes), Some(ignored)) =
                        (split(nested), split(notes), split(ignored))
                    && let Ok(snapshot) = Snapshot::read(snapshot)
                    && fingerprint(&path, &layout, &ignored, &snapshot).0 == *state
                {
                    return Ok(Seen {
                        snapshot,
                        nested,
                        notes,
                    });
                }
                let hashes = Hashes::read(parts.get(5..).unwrap_or_default());
                read_git(&path, &layout, hashes, &cache)
            }
        }
    }

    /// The files of a directory that are in no project.
    fn loose(
        &self,
        top: &Path,
        name: &[u8],
        below: &[u8],
        all: &mut Vec<(Bytes, fs::Metadata)>,
    ) -> Result<(), String> {
        let dir = top.join(os(below));
        for entry in fs::read_dir(&dir).map_err(at(&dir))? {
            let entry = entry.map_err(at(&dir))?;
            let part = entry.file_name().as_bytes().to_vec();
            let path = join(below, &part);
            // What is left of a repository.
            if part == b".git" {
                continue;
            }
            let Ok(about) = entry.metadata() else {
                continue;
            };
            if about.is_dir() {
                let is_out = self.left_out.contains(&join(name, &path));
                if name != ROOT && !is_junk(&part) && !is_out && !has_git(&entry.path()) {
                    self.loose(top, name, &path, all)?;
                }
            } else if !is_skipped(&part) && !(name == ROOT && part.starts_with(b".")) {
                all.push((path, about));
            }
        }
        Ok(())
    }

    /// All that is synced: projects, and the files that are in none by their first directory.
    pub fn units(&self) -> Result<BTreeMap<Bytes, Result<Unit, String>>, String> {
        // An unreadable root must not look like an empty one.
        fs::read_dir(&self.root).map_err(at(&self.root))?;
        let mut names = BTreeSet::from([ROOT.to_vec()]);
        self.walk(&Bytes::new(), &mut names)?;
        let mut all = BTreeMap::new();
        while !names.is_empty() {
            let left = Mutex::new(std::mem::take(&mut names).into_iter());
            let done = Mutex::new(Vec::new());
            std::thread::scope(|scope| {
                for _ in 0..THREADS {
                    scope.spawn(|| {
                        loop {
                            let next = left.lock().unwrap().next();
                            let Some(name) = next else { break };
                            let seen = self.read(&name).map(Unit::of);
                            done.lock().unwrap().push((name, seen));
                        }
                    });
                }
            });
            for (name, seen) in done.into_inner().unwrap() {
                for inner in seen.iter().flat_map(|seen| &seen.nested) {
                    let inner = join(&name, inner);
                    let is_out = self.left_out.contains(&inner);
                    if !is_out && !all.contains_key(&inner) {
                        names.insert(inner);
                    }
                }
                if !matches!(&seen, Ok(seen) if seen.kind == Kind::Absent) {
                    all.insert(name, seen);
                }
            }
        }
        Ok(all)
    }

    fn walk(&self, below: &[u8], names: &mut BTreeSet<Bytes>) -> Result<(), String> {
        let dir = self.root.join(os(below));
        for entry in fs::read_dir(&dir).map_err(at(&dir))? {
            let entry = entry.map_err(at(&dir))?;
            let part = entry.file_name().as_bytes().to_vec();
            let path = join(below, &part);
            let kind = entry.file_type().map_err(at(&dir))?;
            if self.left_out.contains(&path) || is_junk(&part) {
                continue;
            }
            if !kind.is_dir() {
                let top = path.split(|byte| *byte == b'/').next();
                names.extend(top.filter(|_| !below.is_empty()).map(<[u8]>::to_vec));
            } else if has_git(&entry.path()) {
                names.insert(path);
            } else if !(below.is_empty() && part.starts_with(b".")) {
                self.walk(&path, names)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn join(a: &[u8], b: &[u8]) -> Bytes {
    if a.is_empty() || a == ROOT {
        b.to_vec()
    } else {
        [a, b].join(&b'/')
    }
}

/// Is there a repository, as git sees it? Of one that lost its parts only the files are left, and a linked
/// worktree can come from a computer where its project was somewhere else.
pub(crate) fn has_git(dir: &Path) -> bool {
    let git = dir.join(".git");
    match fs::symlink_metadata(&git) {
        Ok(about) if about.is_dir() => {
            let parts = ["HEAD", "objects", "refs"];
            parts.iter().all(|part| git.join(part).exists())
        }
        Ok(_) => fs::read(&git).is_ok_and(|text| {
            text.strip_prefix(b"gitdir: ")
                .is_none_or(|to| dir.join(os(to.trim_ascii_end())).exists())
        }),
        Err(_) => false,
    }
}

fn add(
    seen: &mut Seen,
    hashes: &mut Hashes,
    root: &Path,
    name: &[u8],
    about: &fs::Metadata,
) -> Result<(), String> {
    if about.len() > LARGEST {
        seen.notes.push(name.to_vec());
        return Ok(());
    }
    if !about.is_file() && !about.is_symlink() {
        return Ok(());
    }
    if !is_safe(name) {
        return Err(format!("a wrong name: {}", shown(name)));
    }
    let sum = hashes.of(root, name, about);
    match &sum[..] {
        b"-" => Err(format!("{LATER}the files change now")),
        b"?" => Err(format!("cannot be read: {}", shown(name))),
        _ => {
            seen.snapshot.files.insert(name.to_vec(), sum);
            Ok(())
        }
    }
}

/// Without it the next run only does more.
fn store(cache: &Path, first: &[&[u8]], hashes: &Hashes) {
    let mut parts = first.to_vec();
    hashes.write(&mut parts);
    let _ = apply::replace(cache, &pack(&parts));
}

/// Changes when anything changes that a snapshot depends on. Reads no files of the project, and starts no
/// git: most projects did not change since the last time. Also the time of the newest change.
fn fingerprint(
    project: &Path,
    layout: &Layout,
    ignored: &[Bytes],
    last: &Snapshot,
) -> (Bytes, i64) {
    let mut sum = Sum::default();
    // Another one when a snapshot has more in it than before.
    sum.file(b"2", None);
    let ignored: BTreeSet<_> = ignored.iter().map(Vec::as_slice).collect();
    walk_work(project, &Bytes::new(), &ignored, &mut sum);
    // Tracked, although they are in a directory of builds.
    for name in last.files.keys().filter(|name| is_skipped(name)) {
        sum.file(name, fs::symlink_metadata(project.join(os(name))).ok());
    }
    let home = std::env::home_dir().unwrap_or_default();
    let places = [
        (&layout.dir, "HEAD"),
        (&layout.dir, "index"),
        (&layout.dir, "shallow"),
        (&layout.dir, "info/sparse-checkout"),
        (&layout.common, "info/exclude"),
        (&layout.common, "config"),
        (&home, ".config/git/ignore"),
    ];
    for (dir, name) in places {
        let path = dir.join(name);
        sum.file(
            path.as_os_str().as_bytes(),
            fs::symlink_metadata(&path).ok(),
        );
    }
    if layout.kind == Kind::Project {
        for name in [
            "packed-refs",
            "refs/heads",
            "refs/tags",
            "refs/remotes",
            "hooks",
        ] {
            walk_all(&layout.dir.join(name), &mut sum);
        }
    }
    let Sum { all, newest } = sum;
    (all.to_be_bytes().to_vec(), newest)
}

#[derive(Default)]
struct Sum {
    /// The order of the files does not matter.
    all: u64,
    newest: i64,
}

impl Sum {
    fn file(&mut self, name: &[u8], about: Option<fs::Metadata>) {
        let mut one = DefaultHasher::new();
        (name, about.as_ref().map(stat)).hash(&mut one);
        self.all = self.all.wrapping_add(one.finish());
        self.newest = self.newest.max(about.map_or(0, |about| about.ctime()));
    }
}

fn walk_all(path: &Path, sum: &mut Sum) {
    let about = fs::symlink_metadata(path).ok();
    if about.as_ref().is_some_and(fs::Metadata::is_dir) {
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            walk_all(&entry.path(), sum);
        }
    } else {
        sum.file(path.as_os_str().as_bytes(), about);
    }
}

fn walk_work(project: &Path, below: &[u8], ignored: &BTreeSet<&[u8]>, sum: &mut Sum) {
    let entries = fs::read_dir(project.join(os(below)));
    for entry in entries.into_iter().flatten().flatten() {
        let part = entry.file_name();
        let part = part.as_bytes();
        let path = join(below, part);
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if part == b".git" || is_junk(part) || ignored.contains(&path[..]) {
                continue;
            }
            if has_git(&entry.path()) {
                sum.file(&path, None);
            } else {
                walk_work(project, &path, ignored, sum);
            }
        } else if !is_skipped(part) {
            sum.file(&path, entry.metadata().ok());
        }
    }
}

fn read_git(
    project: &Path,
    layout: &Layout,
    mut hashes: Hashes,
    cache: &Path,
) -> Result<Seen, String> {
    let git = Git::open(project);
    let start = seconds();
    let list = |more: &[&str]| {
        let mut command = vec!["ls-files", "--others", "--exclude-standard", "-z"];
        command.extend(more);
        git.run(&command, None)
    };
    let ignored: Vec<_> = fields(&list(&["--ignored", "--directory"])?)
        .filter_map(|name| Some(name.strip_suffix(b"/")?.to_vec()))
        .collect();
    let before = fingerprint(project, layout, &ignored, &Snapshot::default());

    for (name, what) in [
        ("info/sparse-checkout", "only a part of the files"),
        ("objects/info/alternates", "objects in another project"),
    ] {
        if layout.common.join(name).exists() {
            return Err(format!("has {what}: not synced"));
        }
    }
    let mut seen = Seen {
        snapshot: read_refs(&git, layout)?,
        ..Seen::default()
    };

    let mut names = BTreeSet::new();
    let staged = git.run(&["ls-files", "--stage", "-z"], None)?;
    for entry in fields(&staged) {
        let place = entry.iter().position(|byte| *byte == b'\t');
        let (about, name) = entry.split_at(place.ok_or("git gave a wrong list")?);
        if !about.ends_with(b" 0") {
            return Err(format!("{LATER}git is not done here: a conflict"));
        }
        names.insert(name[1..].to_vec());
    }
    let tracked = names.clone();
    names.extend(
        fields(&list(&[])?)
            .filter(|name| !is_skipped(name))
            .map(<[u8]>::to_vec),
    );
    // Git ignores these, but a project does not run without them.
    names.extend(
        fields(&list(&["--ignored", "--", ":(top,glob)**/.env*"])?)
            // It also has each project that git ignores.
            .filter(|name| !is_skipped(name) && !name.ends_with(b"/"))
            .map(<[u8]>::to_vec),
    );
    // The index does not travel, so the other computer would not see that these are in it.
    if git
        .line(&["rev-parse", "--verify", "--quiet", "HEAD"])
        .is_ok()
    {
        let staged = [
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "--diff-filter=AD",
            "-z",
        ];
        let staged = git.run(&staged, None)?;
        let ignored = ["check-ignore", "--no-index", "--stdin", "-z"];
        let ignored = if staged.is_empty() {
            Bytes::new()
        } else {
            // It fails when git ignores none.
            git.run(&ignored, Some(&staged)).unwrap_or_default()
        };
        let skipped = fields(&staged).filter(|name| is_skipped(name));
        if let Some(name) = fields(&ignored).chain(skipped).next() {
            let name = shown(name);
            return Err(format!("{LATER}staged, but git ignores it: {name}"));
        }
    }

    for name in names {
        let path = project.join(os(&name));
        let about = match fs::symlink_metadata(&path) {
            Ok(about) => about,
            Err(error) if missing(&error) => continue,
            Err(error) => return Err(at(&path)(error)),
        };
        if about.is_dir() {
            // A project in the project, or a submodule. A tracked file can also have made place for a
            // directory: then the file is gone.
            let inner = name.strip_suffix(b"/").unwrap_or(&name);
            if (tracked.contains(&name) || inner.len() < name.len()) && has_git(&path) {
                seen.nested.push(inner.to_vec());
            }
            continue;
        }
        add(&mut seen, &mut hashes, project, &name, &about)?;
    }
    // What it cannot send must not look sent.
    seen.snapshot = Snapshot::read(&seen.snapshot.write())?;

    // Nothing came, changed or went while it was read, also not in the same tick of the clock.
    let after = fingerprint(project, layout, &ignored, &Snapshot::default());
    let (state, newest) = fingerprint(project, layout, &ignored, &seen.snapshot);
    let is_quiet = newest < start - 1 && before == after;
    let state = if is_quiet { state } else { Bytes::new() };
    let first = [
        state,
        seen.snapshot.write(),
        joined(&seen.nested),
        joined(&seen.notes),
        joined(&ignored),
    ];
    store(cache, &first.each_ref().map(Vec::as_slice), &hashes);
    Ok(seen)
}

fn read_refs(git: &Git, layout: &Layout) -> Result<Snapshot, String> {
    let mut all = Snapshot {
        kind: layout.kind,
        of: layout.of.clone(),
        branch: git
            .line(&["symbolic-ref", "--quiet", "HEAD"])
            .unwrap_or_default()
            .into_bytes(),
        ..Snapshot::default()
    };
    let head = git.line(&["rev-parse", "--verify", "--quiet", "HEAD"]);
    if let Ok(head) = head
        && (layout.kind == Kind::Project || all.branch.is_empty())
    {
        all.refs.insert(b"HEAD".to_vec(), head.into_bytes());
    }
    if layout.kind == Kind::Worktree {
        return Ok(all);
    }
    let refs = git.line(&[
        "for-each-ref",
        "--format=%(objectname) %(refname)%(if)%(symref)%(then) link%(end)",
        "refs/heads",
        "refs/tags",
        "refs/remotes",
    ])?;
    let refs = refs.lines().filter(|line| !line.ends_with(" link"));
    for (commit, name) in refs.filter_map(|line| line.split_once(' ')) {
        all.refs.insert(name.into(), commit.into());
    }
    let settings = git.run(&["config", "--local", "--list", "-z"], None)?;
    for entry in fields(&settings) {
        let Some(end) = entry.iter().position(|byte| *byte == b'\n') else {
            continue;
        };
        let (key, value) = (&entry[..end], &entry[end + 1..]);
        let name = [b"config/", key].concat();
        if is_own(&name) && !value.starts_with(b"-") {
            let values: &mut Bytes = all.own.entry(name).or_default();
            if !values.is_empty() {
                values.push(b'\n');
            }
            values.extend_from_slice(value);
        }
    }
    let exclude = fs::read(layout.dir.join("info/exclude")).unwrap_or_default();
    let exclude: Vec<_> = exclude
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.trim_ascii().is_empty() && !line.starts_with(b"#"))
        .collect();
    if !exclude.is_empty() {
        all.own.insert(b"exclude".to_vec(), exclude.join(&b'\n'));
    }
    if let Ok(commits) = fs::read(layout.dir.join("shallow")) {
        let mut commits: Vec<_> = commits.trim_ascii().split(|byte| *byte == b'\n').collect();
        commits.sort_unstable();
        all.own.insert(SHALLOW.to_vec(), commits.join(&b'\n'));
    }
    let hooks = fs::read_dir(layout.dir.join("hooks"));
    for entry in hooks.into_iter().flatten().flatten() {
        let name = [b"hook/", entry.file_name().as_bytes()].concat();
        if is_own(&name)
            && let Ok(content) = fs::read(entry.path())
            && content.len() < 1 << 16
            && !content.contains(&0)
        {
            all.own.insert(name, content);
        }
    }
    all.own.retain(|_, value| !value.is_empty());
    Ok(all)
}
