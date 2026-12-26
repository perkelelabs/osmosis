//! Reads and writes the state of one project.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Read, Seek};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::Git;
use crate::compare::Bytes;
use crate::project::{LATER, Place, at, is_junk, os, shown};
use crate::scan::{hash, missing};
use crate::stock::{self, Item, OBJECTS};
use crate::sync::{Kind, SHALLOW, Snapshot, pack, unpack};

const FREE_KB: u64 = 1024 * 1024;
const DAYS: u64 = 30;
const UNDO: &str = "refs/osmosis/undo";

/// What a computer with `there` needs from this one to be as `target`. `here` is the hash of the state that
/// the target was made of.
pub fn give(
    place: &Place,
    name: &[u8],
    here: &str,
    target: &Snapshot,
    there: &Snapshot,
) -> Result<Vec<Item>, String> {
    let old = place.snapshot(name)?;
    let changed = || format!("{LATER}the files change now");
    if old.hash() != here {
        return Err(changed());
    }
    let project = place.path(name)?;
    let mut items: Vec<_> = objects(place, name, target, there)?.into_iter().collect();
    let mut known = BTreeSet::new();
    for (file, sum) in &target.files {
        if old.files.get(file) == Some(sum)
            && there.files.get(file) != Some(sum)
            && known.insert(sum)
        {
            let path = project.join(os(file));
            let about = fs::symlink_metadata(&path).map_err(|_| changed())?;
            items.push(Item {
                id: sum.clone(),
                kind: match (about.is_symlink(), about.mode() & 0o100) {
                    (true, _) => b'l',
                    (_, 0) => b'-',
                    _ => b'x',
                },
                size: about.len(),
                path,
            });
        }
    }
    Ok(items)
}

/// Where the commits wait that go to the other computer.
fn given(place: &Place, name: &[u8]) -> PathBuf {
    place.state.join("given").join(name_of(name))
}

/// The other computer has all now.
pub fn forget(place: &Place, name: &[u8]) {
    let _ = fs::remove_dir_all(given(place, name));
}

/// The commits of `target` that are here, without what the other computer has.
fn objects(
    place: &Place,
    name: &[u8],
    target: &Snapshot,
    there: &Snapshot,
) -> Result<Option<Item>, String> {
    let layout = place.layout(name)?;
    if !matches!(layout.kind, Kind::Project | Kind::Worktree) {
        return Ok(None);
    }
    let project = place.path(name)?;
    let git = Git::open(&project);
    let has = |commit: &Bytes| {
        let commit = String::from_utf8_lossy(commit);
        git.run(&["cat-file", "-e", &commit], None).is_ok()
    };
    // With another start of the history the other computer can lack what is behind the commits that it has.
    let is_deeper = target.own.get(SHALLOW) != there.own.get(SHALLOW);
    let known = there.refs.values().filter(|_| !is_deeper);
    let known: BTreeSet<_> = known.collect();
    let new: BTreeSet<_> = target.refs.values().collect();
    let new: Vec<_> = new
        .difference(&known)
        .filter(|commit| has(commit))
        .collect();
    if new.is_empty() {
        return Ok(None);
    }
    const PART: &str = "has only a part of the files of its history: not synced";
    let mut wanted = String::new();
    for commit in new {
        wanted += &format!("{}\n", String::from_utf8_lossy(commit));
    }
    for commit in known.into_iter().filter(|commit| has(commit)) {
        wanted += &format!("^{}\n", String::from_utf8_lossy(commit));
    }
    // git does not always make the same pack: one that was sent in part is used again.
    let id = format!("objects-{}", name_of(wanted.as_bytes()).replace('\n', "-"));
    let dir = given(place, name);
    let path = dir.join(&id);
    if !path.exists() {
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(at(&dir))?;
        free(&place.state)?;
        let new = dir.join("new");
        let file = fs::File::create(&new).map_err(at(&new))?;
        private(&new)?;
        let args = ["pack-objects", "--revs", "--stdout", "-q"];
        let done = git.run_to(&args, Some(wanted.as_bytes()), file.into());
        done.map_err(|error| {
            let _ = fs::remove_dir_all(&dir);
            // Without some files: they would come from its server.
            let filter = [
                "config",
                "--get-regexp",
                r"^remote\..*\.(promisor|partialclonefilter)$",
            ];
            git.run(&filter, None).map_or(error, |_| PART.into())
        })?;
        fs::rename(&new, &path).map_err(at(&path))?;
    }
    let size = fs::metadata(&path).map_err(at(&path))?.len();
    Ok(Some(Item {
        id: id.into_bytes(),
        kind: OBJECTS,
        size,
        path,
    }))
}

fn read(path: &Path) -> Result<(u8, Bytes), String> {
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
    Ok((kind, fs::read(path).map_err(at(path))?))
}

/// Makes the project as in `target`, with what the other computer gave, when it is still `before`.
pub fn take(
    place: &Place,
    name: &[u8],
    before: &str,
    target: &Snapshot,
    items: &[Item],
    mark: &[u8],
) -> Result<(), String> {
    let whole = |item| stock::whole(&place.state, name, item);
    let (objects, files): (Vec<_>, Vec<_>) = items.iter().partition(|item| item.kind == OBJECTS);
    let objects = objects.first().map(|item| whole(item)).transpose()?;
    let files: BTreeMap<_, _> = files.iter().map(|item| (&item.id, *item)).collect();
    let mut uses = BTreeMap::new();
    for sum in target.files.values() {
        *uses.entry(sum).or_insert(0) += 1;
    }
    let project = place.path(name)?;
    let marker = place.marker(name);
    if marker.exists() {
        // The last run ended in the middle of a new project.
        aside(place, name)?;
        fs::remove_file(&marker).map_err(at(&marker))?;
    }
    let old = place.snapshot(name)?;
    if old.hash() != before {
        return Err(format!("{LATER}the project changed meanwhile"));
    }
    let is_new = !project.exists();
    if is_new && target.kind != Kind::Absent {
        replace(&marker, b"")?;
    }
    // Each file only once in memory or on the disk, if it can be.
    let mut fetch = |file: &Bytes, sum: &Bytes, to: &Path| {
        let item = files
            .get(sum)
            .ok_or_else(|| format!("the content is missing: {}", shown(file)))?;
        let from = whole(item)?;
        if item.kind == b'l' {
            let content = fs::read(&from).map_err(at(&from))?;
            return write(to, item.kind, &content, file);
        }
        if uses.get(sum) == Some(&1) {
            fs::rename(&from, to).map_err(at(to))?;
        } else {
            fs::copy(&from, to).map_err(at(to))?;
        }
        set_mode(to, item.kind, file)
    };
    let done = start(place, name, &old, target, objects.as_deref())
        .and_then(|()| apply(place, name, &old, target, &mut fetch));
    if done.is_err() && !is_new && old.kind == Kind::Project {
        let _ = shallow(&project, target, &old);
    }
    // Also after an error: what was wrong must not be used again.
    let _ = fs::remove_dir_all(stock::dir(&place.state, name));
    if is_new && marker.exists() {
        if done.is_err() {
            aside(place, name)?;
        }
        fs::remove_file(&marker).map_err(at(&marker))?;
    }
    done?;
    flush(place);
    replace_sure(&got(place, name), mark)
}

/// Waits until all that was written is on the disk. Without it the notes of what both computers have could
/// be there after a power cut and the files not: then the old files would look like new work.
pub fn flush(place: &Place) {
    #[cfg(target_os = "linux")]
    for dir in [&place.root, &place.state] {
        unsafe extern "C" {
            fn syncfs(file: std::ffi::c_int) -> std::ffi::c_int;
        }
        if let Ok(dir) = fs::File::open(dir) {
            // SAFETY: the file is open for the time of the call.
            unsafe { syncfs(std::os::fd::AsRawFd::as_raw_fd(&dir)) };
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = place;
        unsafe extern "C" {
            fn sync();
        }
        // SAFETY: it takes and gives nothing.
        unsafe { sync() };
    }
}

/// The mark of what came last, when all of it is here.
pub fn got(place: &Place, name: &[u8]) -> PathBuf {
    place.state.join("got").join(name_of(name))
}

/// Half of a project. Somebody can have worked in it already, so it stays for 30 days.
fn aside(place: &Place, name: &[u8]) -> Result<(), String> {
    let project = place.path(name)?;
    if !project.exists() {
        return Ok(());
    }
    let dir = undo_dir(place, name).join(stamp()?);
    fs::create_dir_all(&dir).map_err(at(&dir))?;
    fs::rename(&project, dir.join("half")).map_err(at(&project))
}

fn stamp() -> Result<String, String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_err(|error| error.to_string())?;
    Ok(format!("{:013}", now.as_millis()))
}

/// Exists while the branches move and the index does not know it yet.
fn stale(place: &Place, name: &[u8]) -> PathBuf {
    place.state.join("index").join(name_of(name))
}

/// Does what is left when the last run was killed at a bad moment.
pub fn repair(place: &Place) {
    // Content on its way that was not on the disk yet at a power cut can be empty now.
    let boots = place.state.join("boot");
    let boot = fs::read("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    if fs::read(&boots).unwrap_or_default() != boot {
        for dir in ["given", "stock", "new"] {
            let _ = fs::remove_dir_all(place.state.join(dir));
        }
        let _ = replace(&boots, &boot);
    }
    for entry in fs::read_dir(place.state.join("index"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let Ok(name) = fs::read(entry.path()) else {
            continue;
        };
        // Else somebody is at work, and does it.
        let Ok(_lock) = lock(&place.state, &name, false) else {
            continue;
        };
        if !entry.path().exists() {
            continue;
        }
        let reset = |path: &Path| {
            let git = Git::open(path);
            set_index(&git, &["reset", "-q"])
                .or_else(|_| set_index(&git, &["read-tree", "--empty"]))
        };
        if let (Ok(path), Ok(layout)) = (place.path(&name), place.layout(&name)) {
            let _ = reset(&path);
            for (_, path) in linked(&layout.common) {
                let _ = reset(&path);
            }
        }
        let _ = fs::remove_file(entry.path());
    }
}

/// Makes a repository when there is none, and puts the new commits in it.
fn start(
    place: &Place,
    name: &[u8],
    old: &Snapshot,
    target: &Snapshot,
    objects: Option<&Path>,
) -> Result<(), String> {
    let project = place.path(name)?;
    if target.kind == Kind::Absent {
        return Ok(());
    }
    free(&place.root)?;
    let is_git = |kind| matches!(kind, Kind::Project | Kind::Worktree);
    if !is_git(old.kind) {
        match target.kind {
            Kind::Worktree => {
                if project.exists() {
                    return Err("files are in the place of a worktree".into());
                }
                let main = place.path(&target.of)?;
                if !main.join(".git").exists() {
                    return Err(format!("{LATER}its project is not there yet"));
                }
                let git = Git::open(&main);
                index(&git, objects)?;
                let to = project.to_string_lossy();
                // With --force: git may still know a worktree that was there before.
                let add = [
                    "worktree",
                    "add",
                    "-q",
                    "--force",
                    "--no-checkout",
                    "--detach",
                ];
                let any = git.line(&["rev-list", "--all", "--max-count=1"])?;
                git.run(&[&add[..], &[&to, &any]].concat(), None)?;
                return Ok(());
            }
            Kind::Project => {
                fs::create_dir_all(&project).map_err(at(&project))?;
                let git = Git::open(&project);
                git.run(&["init", "-q", "--template="], None)?;
                let info = project.join(".git/info");
                fs::create_dir_all(&info).map_err(at(&info))?;
            }
            _ => fs::create_dir_all(&project).map_err(at(&project))?,
        }
    } else if !is_git(target.kind) {
        return Err("files cannot take the place of a repository".into());
    }
    if is_git(target.kind) {
        index(&Git::open(&project), objects)?;
        shallow(&project, old, target)?;
    }
    Ok(())
}

/// Before the check that all commits are there: git must know where the history begins.
fn shallow(project: &Path, old: &Snapshot, target: &Snapshot) -> Result<(), String> {
    let new = target.own.get(SHALLOW);
    if target.kind != Kind::Project || old.own.get(SHALLOW) == new {
        return Ok(());
    }
    let dir = Git::open(project).line(&["rev-parse", "--absolute-git-dir"])?;
    let path = Path::new(&dir).join("shallow");
    match new {
        Some(commits) => replace(&path, &[&commits[..], b"\n"].concat()),
        None => fs::remove_file(&path).map_err(at(&path)),
    }
}

/// Does the error say that git lost a part of the repository? After a power cut its newest files can be empty.
pub fn is_broken(error: &str) -> bool {
    const SIGNS: [&str; 7] = [
        " is empty",
        "loose object",
        "bad object",
        "unable to read",
        "Could not read",
        "missing ",
        "objects are not complete",
    ];
    SIGNS.iter().any(|sign| error.contains(sign))
}

/// All commits of a project, to repair it on the other computer.
pub fn whole(place: &Place, name: &[u8]) -> Result<(Snapshot, Vec<Item>), String> {
    let now = place.snapshot(name)?;
    let items = objects(place, name, &now, &Snapshot::default())?;
    Ok((now, items.into_iter().collect()))
}

/// Puts the objects of the other computer in the place of those that are lost. A branch with a commit that
/// nobody has any more goes back to the one of the other computer. The files of the project stay as they are.
pub fn heal(place: &Place, name: &[u8], items: &[Item], other: &Snapshot) -> Result<(), String> {
    let layout = place.layout(name)?;
    let project = place.path(name)?;
    let git = Git::open(&project);
    let objects = layout.common.join("objects");
    for dir in fs::read_dir(&objects).map_err(at(&objects))?.flatten() {
        if dir.file_name().len() == 2 {
            for file in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
                if file.metadata().is_ok_and(|about| about.len() == 0) {
                    let _ = fs::remove_file(file.path());
                }
            }
        }
    }
    let pack = items.iter().find(|item| item.kind == OBJECTS);
    let pack = pack.map(|item| stock::whole(&place.state, name, item));
    let done = index(&git, pack.transpose()?.as_deref());
    let _ = fs::remove_dir_all(stock::dir(&place.state, name));
    done?;
    let known: Vec<_> = other
        .refs
        .values()
        .map(|id| format!("^{}", shown(id)))
        .collect();
    let refs = git.line(&[
        "for-each-ref",
        "--format=%(objectname) %(refname)",
        "refs/heads",
        "refs/tags",
    ])?;
    for (commit, branch) in refs.lines().filter_map(|line| line.split_once(' ')) {
        let mut check = vec!["rev-list", "--objects", "--quiet", commit];
        check.extend(known.iter().map(String::as_str));
        if git.run(&check, None).is_ok() {
            continue;
        }
        let Some(theirs) = other.refs.get(branch.as_bytes()) else {
            return Err(format!(
                "a commit of {branch} is lost, and the other computer has no {branch}"
            ));
        };
        git.run(&["update-ref", branch, &shown(theirs)], None)?;
        eprintln!(
            "osmosis: {}: the last commit of {branch} was lost, its files are there",
            shown(name)
        );
    }
    set_index(&git, &["reset", "-q"])?;
    flush(place);
    Ok(())
}

fn index(git: &Git, objects: Option<&Path>) -> Result<(), String> {
    let Some(path) = objects else {
        return Ok(());
    };
    let mut file = fs::File::open(path).map_err(at(path))?;
    let mut head = [0; 12];
    file.read_exact(&mut head).map_err(at(path))?;
    // The number of objects.
    if head[8..] != [0; 4] {
        file.rewind().map_err(at(path))?;
        git.run_from(&["index-pack", "--stdin"], file.into())?;
    }
    Ok(())
}

/// Writes a file of osmosis itself, whole or not at all.
pub fn replace(path: &Path, content: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(at(dir))?;
    }
    let new = path.with_extension(format!("{}.new", std::process::id()));
    fs::write(&new, content).map_err(at(&new))?;
    private(&new)?;
    fs::rename(&new, path).map_err(at(path))
}

/// As `replace`, and it is on the disk at the end: a power cut does not bring the old one back.
pub fn replace_sure(path: &Path, content: &[u8]) -> Result<(), String> {
    let dir = path.parent().unwrap_or(path);
    fs::create_dir_all(dir).map_err(at(dir))?;
    let new = path.with_extension(format!("{}.new", std::process::id()));
    fs::write(&new, content).map_err(at(&new))?;
    private(&new)?;
    let sync = |path: &Path| fs::File::open(path).and_then(|file| file.sync_all());
    sync(&new).map_err(at(&new))?;
    fs::rename(&new, path).map_err(at(path))?;
    sync(dir).map_err(at(dir))
}

pub fn free(dir: &Path) -> Result<(), String> {
    free_for(dir, 0)
}

/// Is there place for `need` bytes more?
pub fn free_for(dir: &Path, need: u64) -> Result<(), String> {
    if left(dir)? >= FREE_KB + need / 1024 {
        Ok(())
    } else if need == 0 {
        Err("the disk is almost full".into())
    } else {
        Err(format!("the disk is too full for {} MB", need / 1_000_000))
    }
}

/// How much of the disk is free, in KB.
pub fn left(dir: &Path) -> Result<u64, String> {
    let out = Command::new("df").arg("-Pk").arg(dir).output();
    let out = out.map_err(|error| format!("df: {error}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .nth(1)
        .and_then(|line| line.split_whitespace().nth(3)?.parse().ok())
        .ok_or_else(|| "df did not say how much of the disk is free".into())
}

/// A name for the files about `about`, which is not the name of anything else.
pub fn name_of(about: &[u8]) -> String {
    let end = &about[about.len().saturating_sub(40)..];
    let is_plain = |byte: &u8| byte.is_ascii_alphanumeric();
    let plain = end
        .iter()
        .map(|byte| if is_plain(byte) { *byte as char } else { '-' });
    let sum = Sha256::digest(about);
    let sum: String = sum
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{}-{sum}", plain.collect::<String>())
}

/// Has one directory for each time that something was replaced.
fn undo_dir(place: &Place, name: &[u8]) -> PathBuf {
    place.state.join("undo").join(name_of(name))
}

/// Only one osmosis at a time works on a project. Ends with the value.
pub fn lock(state: &Path, name: &[u8], wait: bool) -> Result<fs::File, String> {
    let dir = state.join("lock");
    fs::create_dir_all(&dir).map_err(at(&dir))?;
    fs::set_permissions(state, fs::Permissions::from_mode(0o700)).map_err(at(state))?;
    let path = dir.join(name_of(name));
    let file = fs::File::create(&path).map_err(at(&path))?;
    if wait {
        file.lock().map_err(at(&path))?;
    } else {
        file.try_lock()
            .map_err(|_| format!("{LATER}another osmosis works on it"))?;
    }
    Ok(file)
}

/// Writes the content of a file, by its name and its hash, to a path.
type Fetch<'a> = &'a mut dyn FnMut(&Bytes, &Bytes, &Path) -> Result<(), String>;

fn apply(
    place: &Place,
    name: &[u8],
    old: &Snapshot,
    target: &Snapshot,
    fetch: Fetch,
) -> Result<(), String> {
    let project = &place.path(name)?;
    let stamp = stamp()?;
    let top = undo_dir(place, name);
    let undo = top.join(&stamp);
    if target.kind == Kind::Absent && matches!(old.kind, Kind::Project | Kind::Worktree) {
        return remove(project, old, &undo);
    }
    free(&place.root)?;
    let is_git = target.kind != Kind::Files && target.kind != Kind::Absent;
    let git = Git::open(project);
    // Check all before the first write.
    let commits: Vec<_> = target
        .refs
        .values()
        .map(|commit| String::from_utf8_lossy(commit).into_owned())
        .collect();
    if !commits.is_empty() {
        let mut check = vec!["rev-list", "--objects", "--quiet"];
        check.extend(commits.iter().map(String::as_str));
        check.extend(["--not", "--all"]);
        git.run(&check, None)
            .map_err(|error| format!("the objects are not complete: {error}"))?;
    }
    for name in target.refs.keys().filter(|name| *name != b"HEAD") {
        git.run(&["check-ref-format", &String::from_utf8_lossy(name)], None)
            .map_err(|_| format!("git does not take the name {}", shown(name)))?;
    }
    let new = place.state.join("new").join(name_of(name));
    let _ = fs::remove_dir_all(&new);
    fs::create_dir_all(&new).map_err(at(&new))?;
    let new = Directory(new);
    let mut ready = Vec::new();
    for (name, sum) in &target.files {
        if old.files.get(name) == Some(sum) {
            continue;
        }
        let part = PathBuf::from(ready.len().to_string());
        fetch(name, sum, &new.0.join(&part))?;
        if hash(&new.0, &part) != *sum {
            // It was written while it was read there.
            return Err(format!("{LATER}the content is wrong: {}", shown(name)));
        }
        let there = project.join(os(name));
        if fs::symlink_metadata(&there).is_ok_and(|about| about.is_dir())
            && !is_replaced(old, target, project, name)
        {
            return Err(format!("a directory is in the way: {}", shown(name)));
        }
        if !old.files.contains_key(name) && !is_free(project, name, sum) {
            return Err(format!(
                "git ignores another {} here: move or remove it, and it is synced",
                shown(name)
            ));
        }
        ready.push((name, part));
    }

    let kept = undo.join("files");
    fs::create_dir_all(&kept).map_err(at(&kept))?;
    let gone: Vec<_> = old
        .files
        .keys()
        .filter(|name| !target.files.contains_key(*name))
        .collect();
    let replaced = gone
        .iter()
        .copied()
        .chain(ready.iter().map(|(name, _)| *name));
    for (number, name) in replaced.enumerate() {
        let path = project.join(os(name));
        match fs::symlink_metadata(&path) {
            // Also what git ignores here.
            Ok(about) if !about.is_dir() => {
                let (kind, content) = read(&path)?;
                let part = kept.join(number.to_string());
                fs::write(&part, pack(&[name, &[kind], &content])).map_err(at(&part))?;
                private(&part)?;
            }
            _ => {}
        }
    }
    let mut commands = String::new();
    for (name, commit) in &old.refs {
        if target.refs.get(name) != Some(commit) {
            let [name, commit] = [name, commit].map(|each| String::from_utf8_lossy(each));
            let name = name.trim_start_matches("refs/");
            commands += &format!("create {UNDO}/{stamp}/{name} {commit}\n");
        }
    }
    if !commands.is_empty() {
        git.run(&["update-ref", "--stdin"], Some(commands.as_bytes()))?;
    }
    // Last: without it the directory is no complete undo.
    let snapshot_file = undo.join("snapshot");
    fs::write(&snapshot_file, old.write()).map_err(at(&snapshot_file))?;

    let unchanged = |name: &Bytes| {
        let now = hash(project, os(name));
        let was = old.files.get(name).map_or(&b"-"[..], |sum| sum);
        // Not in the old state: git ignores it here.
        let is_new = || {
            let sum = target.files.get(name);
            sum.is_none_or(|sum| is_free(project, name, sum))
        };
        if now == was || !old.files.contains_key(name) && is_new() {
            Ok(())
        } else {
            Err(format!("{LATER}changed meanwhile: {}", shown(name)))
        }
    };
    for name in gone {
        unchanged(name)?;
        let path = project.join(os(name));
        // Moved and not deleted, to look at it once more: somebody can write to it at this very moment.
        let out = new.0.join("out");
        match fs::rename(&path, &out) {
            Err(error) if !missing(&error) => return Err(at(&path)(error)),
            Err(_) => {}
            Ok(()) => {
                if old
                    .files
                    .get(name)
                    .is_some_and(|sum| hash(&new.0, Path::new("out")) != *sum)
                {
                    let _ = exchange::put_back(&out, &path);
                    return Err(format!("{LATER}changed meanwhile: {}", shown(name)));
                }
                fs::remove_file(&out).map_err(at(&out))?;
            }
        }
        let mut dir = path.parent();
        // Ends at the first directory that is not empty.
        while let Some(each) = dir.filter(|each| *each != project && fs::remove_dir(each).is_ok()) {
            dir = each.parent();
        }
    }
    // First the content, then the names: a power cut in between must not leave empty files.
    if !ready.is_empty() {
        flush(place);
    }
    let mut placed = BTreeMap::new();
    for (name, part) in ready {
        unchanged(name)?;
        let path = project.join(os(name));
        let parent = path.parent().unwrap_or(project);
        inside(project, parent)?;
        fs::create_dir_all(parent).map_err(at(parent))?;
        let part = new.0.join(part);
        if let Ok(about) = fs::symlink_metadata(&path)
            && about.is_file()
            && !part.is_symlink()
        {
            // Readable for the same people as before.
            let run = fs::metadata(&part).map_err(at(&part))?.mode() & 0o100;
            let mode = about.mode() & 0o666;
            let mode = if run != 0 {
                mode | (mode & 0o444) >> 2
            } else {
                mode
            };
            fs::set_permissions(&part, fs::Permissions::from_mode(mode)).map_err(at(&part))?;
        }
        if fs::symlink_metadata(&path).is_ok_and(|about| about.is_dir()) {
            remove_empty(&path).map_err(at(&path))?;
        }
        let about = fs::symlink_metadata(&part).map_err(at(&part))?;
        if exchange::swap(&part, &path) {
            // The old file is in the place of the new one now. Was it written in the last moment?
            let small = part.strip_prefix(&new.0).unwrap_or(&part);
            let sum = old.files.get(name).or_else(|| target.files.get(name));
            if sum.is_some_and(|sum| hash(&new.0, small) != *sum) {
                exchange::swap(&part, &path);
                return Err(format!("{LATER}changed meanwhile: {}", shown(name)));
            }
        } else if old.files.contains_key(name) || !exchange::IS_THERE {
            fs::rename(&part, &path).map_err(at(&path))?;
        } else if !exchange::put_back(&part, &path) {
            return Err(format!("{LATER}made meanwhile: {}", shown(name)));
        }
        placed.insert(name, written(&about));
    }
    if is_git {
        replace(&stale(place, name), name)?;
        refs(&git, old, target)?;
        own(place, name, &git, old, target)?;
        let head = |all: &Snapshot| all.refs.get(&b"HEAD"[..]).cloned();
        let is_worktree = target.kind == Kind::Worktree;
        if !target.branch.is_empty() && head(target).is_none() && !is_worktree {
            set_index(&git, &["read-tree", "--empty"])?;
        } else if head(old) != head(target) || is_worktree || old.kind == Kind::Files {
            set_index(&git, &["reset", "-q"])?;
        }
        worktrees(&place.layout(name)?.common, project, old, target);
        let _ = fs::remove_file(stale(place, name));
    }
    let marker = place.marker(name);
    let is_new = marker.exists();
    if is_new {
        fs::remove_file(&marker).map_err(at(&marker))?;
    }
    // Another git can be at work here already, such as the status of an editor. Each file was right before it
    // got its place, so without this check all is there too.
    let mut now = place.snapshot(name);
    for _ in 0..50 {
        if !now.as_ref().is_err_and(|error| error.starts_with(LATER)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        now = place.snapshot(name);
    }
    let Ok(now) = now else {
        return Ok(());
    };
    // Anything else that differs is a new change, by somebody who works here now.
    let is_edited = |name: &Bytes| {
        let about = fs::symlink_metadata(project.join(os(name))).ok();
        placed
            .get(name)
            .is_some_and(|placed| about.is_none_or(|about| written(&about) != *placed))
    };
    if let Some(what) = not_written(old, &now, target, is_edited) {
        if is_new {
            replace(&marker, b"")?;
        }
        return Err(format!(
            "it is not as on the other computer after the write: {what}. `osmosis undo` brings the state before back"
        ));
    }
    clean(&git, &top);
    Ok(())
}

/// Moves a project away as it is. Without what a build makes again.
fn remove(project: &Path, old: &Snapshot, undo: &Path) -> Result<(), String> {
    fs::create_dir_all(undo).map_err(at(undo))?;
    let gone = undo.join("gone");
    fs::rename(project, &gone).map_err(at(project))?;
    without_junk(&gone);
    let snapshot = undo.join("snapshot");
    fs::write(&snapshot, old.write()).map_err(at(&snapshot))
}

fn without_junk(dir: &Path) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) && entry.file_name() != ".git" {
            if is_junk(entry.file_name().as_bytes()) {
                let _ = fs::remove_dir_all(entry.path());
            } else {
                without_junk(&entry.path());
            }
        }
    }
}

/// The branch has moved already: with the old index the next commit would take the new one back. So this
/// waits for another git that has the index right now, such as `git status` of an editor.
fn set_index(git: &Git, args: &[&str]) -> Result<(), String> {
    for _ in 0..200 {
        match git.run(args, None) {
            Err(error) if error.contains("index.lock") => {
                std::thread::sleep(Duration::from_millis(100));
            }
            other => return other.map(|_| ()),
        }
    }
    git.run(args, None).map(|_| ())
}

/// The HEAD and the path of each linked worktree.
fn linked(common: &Path) -> Vec<(Bytes, PathBuf)> {
    let mut all = Vec::new();
    for entry in fs::read_dir(common.join("worktrees"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let [head, link] = ["HEAD", "gitdir"].map(|name| fs::read(entry.path().join(name)));
        if let (Ok(head), Ok(link)) = (head, link)
            && let Some(path) = os(link.trim_ascii_end()).parent()
            && path.join(".git").exists()
        {
            all.push((head, path.to_owned()));
        }
    }
    all
}

/// A branch that moved can be checked out in a linked worktree: its index is that of the old commit.
fn worktrees(common: &Path, project: &Path, old: &Snapshot, target: &Snapshot) {
    for (head, path) in linked(common) {
        let branch = head.strip_prefix(b"ref: ").unwrap_or_default();
        let branch = branch.trim_ascii_end();
        if old.refs.get(branch) != target.refs.get(branch)
            && target.refs.contains_key(branch)
            && path != project
        {
            let _ = set_index(&Git::open(&path), &["reset", "-q"]);
        }
    }
}

/// Remotes and other settings that belong to the project.
fn own(
    place: &Place,
    name: &[u8],
    git: &Git,
    old: &Snapshot,
    target: &Snapshot,
) -> Result<(), String> {
    let dir = place.layout(name)?.common;
    for name in old.own.keys().chain(target.own.keys()) {
        let new = target.own.get(name);
        if old.own.get(name) == new {
            continue;
        }
        if let Some(key) = name.strip_prefix(b"config/") {
            let key = OsStr::from_bytes(key);
            let config = |action: &str, value: &[u8]| {
                let mut args = vec![OsStr::new("config"), OsStr::new("--local")];
                args.extend([OsStr::new(action), key]);
                args.extend((!value.is_empty()).then(|| OsStr::from_bytes(value)));
                git.run(&args, None)
            };
            // It fails when there is none.
            let _ = config("--unset-all", b"");
            for value in new.iter().flat_map(|new| new.split(|byte| *byte == b'\n')) {
                config("--add", value)?;
            }
            continue;
        }
        if name == SHALLOW {
            // An undo comes here without new commits.
            let path = dir.join("shallow");
            match new {
                Some(commits) => replace(&path, &[&commits[..], b"\n"].concat())?,
                None => {
                    let _ = fs::remove_file(&path);
                }
            }
            continue;
        }
        let path = match name.strip_prefix(b"hook/") {
            Some(hook) => dir.join("hooks").join(os(hook)),
            None => dir.join("info/exclude"),
        };
        match new {
            Some(content) => {
                replace(&path, content)?;
                let mode = if name == b"exclude" { 0o644 } else { 0o755 };
                fs::set_permissions(&path, fs::Permissions::from_mode(mode)).map_err(at(&path))?;
            }
            None => match fs::remove_file(&path) {
                Err(error) if !missing(&error) => return Err(at(&path)(error)),
                _ => {}
            },
        }
    }
    Ok(())
}

/// Nothing is at `name`, or the same already.
fn is_free(project: &Path, name: &[u8], sum: &[u8]) -> bool {
    match fs::symlink_metadata(project.join(os(name))) {
        Ok(about) => about.is_dir() || hash(project, os(name)) == *sum,
        Err(_) => true,
    }
}

/// The directory at `name` has no files when all is removed that goes.
fn is_replaced(old: &Snapshot, target: &Snapshot, project: &Path, name: &[u8]) -> bool {
    let Ok(mut entries) = fs::read_dir(project.join(os(name))) else {
        return false;
    };
    entries.all(|entry| {
        let Ok(entry) = entry else { return false };
        let each = [name, entry.file_name().as_bytes()].join(&b'/');
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            is_replaced(old, target, project, &each)
        } else {
            old.files.contains_key(&each) && !target.files.contains_key(&each)
        }
    })
}

/// Only directories: it stops at a file.
fn remove_empty(dir: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        remove_empty(&entry?.path())?;
    }
    fs::remove_dir(dir)
}

/// A part of `target` that `old` did not have, and that is not there now.
/// `is_edited` says if a file was written, and then changed by somebody else before this check.
fn not_written(
    old: &Snapshot,
    now: &Snapshot,
    target: &Snapshot,
    is_edited: impl Fn(&Bytes) -> bool,
) -> Option<String> {
    if (old.kind, &old.branch) != (target.kind, &target.branch)
        && (now.kind, &now.branch) != (target.kind, &target.branch)
    {
        return Some("the branch".into());
    }
    for (are_files, old, now, target) in [
        (true, &old.files, &now.files, &target.files),
        (false, &old.refs, &now.refs, &target.refs),
        (false, &old.own, &now.own, &target.own),
    ] {
        for name in old.keys().chain(target.keys()) {
            let new = target.get(name);
            if old.get(name) != new && now.get(name) != new && !(are_files && is_edited(name)) {
                return Some(shown(name));
            }
        }
    }
    None
}

/// Differs when somebody wrote the file again, also in place.
fn written(about: &fs::Metadata) -> (u64, u64, i64, i64) {
    (about.ino(), about.len(), about.mtime(), about.mtime_nsec())
}

/// No directory on the way is a link: it could lead out of the project.
pub(crate) fn inside(project: &Path, dir: &Path) -> Result<(), String> {
    for each in dir.ancestors().take_while(|each| *each != project) {
        match fs::symlink_metadata(each) {
            Ok(about) if !about.is_dir() => {
                return Err(format!("not a directory: {}", each.display()));
            }
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(at(each)(error)),
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn private(path: &Path) -> Result<(), String> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(at(path))
}

fn write(path: &Path, kind: u8, content: &[u8], name: &[u8]) -> Result<(), String> {
    if kind == b'l' {
        return symlink(OsStr::from_bytes(content), path).map_err(at(path));
    }
    fs::write(path, content).map_err(at(path))?;
    set_mode(path, kind, name)
}

fn set_mode(path: &Path, kind: u8, name: &[u8]) -> Result<(), String> {
    let is_secret = os(name)
        .file_name()
        .is_some_and(|name| name.as_bytes().starts_with(b".env"));
    let mode = match (kind, is_secret) {
        (b'x', true) => 0o700,
        (b'x', false) => 0o755,
        (_, true) => 0o600,
        _ => 0o644,
    };
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(at(path))
}

/// All branches and tags at once, or none.
fn refs(git: &Git, old: &Snapshot, target: &Snapshot) -> Result<(), String> {
    let head = |all: &Snapshot| all.refs.get(&b"HEAD"[..]).cloned().unwrap_or_default();
    let text = |each: &Bytes| String::from_utf8_lossy(each).into_owned();
    let mut commands = String::new();
    // A branch `a` that goes must be gone before `a/b` comes.
    for (name, commit) in old.refs.iter().filter(|(name, _)| *name != b"HEAD") {
        if !target.refs.contains_key(name) {
            commands += &format!("delete {} {}\n", text(name), text(commit));
        }
    }
    git.run(
        &["update-ref", "--no-deref", "--stdin"],
        Some(commands.as_bytes()),
    )?;
    let mut commands = String::new();
    for (name, commit) in target.refs.iter().filter(|(name, _)| *name != b"HEAD") {
        match old.refs.get(name) {
            Some(was) if was == commit => {}
            Some(was) => {
                commands += &format!("update {} {} {}\n", text(name), text(commit), text(was));
            }
            None => commands += &format!("create {} {}\n", text(name), text(commit)),
        }
    }
    git.run(
        &["update-ref", "--no-deref", "--stdin"],
        Some(commands.as_bytes()),
    )?;
    if target.branch.is_empty() {
        if old.kind != target.kind || !old.branch.is_empty() || head(old) != head(target) {
            git.run(
                &["update-ref", "--no-deref", "HEAD", &text(&head(target))],
                None,
            )?;
        }
    } else if old.kind != target.kind || old.branch != target.branch {
        git.run(&["symbolic-ref", "HEAD", &text(&target.branch)], None)?;
    }
    Ok(())
}

/// Two files change their places in one step, so that nothing is lost between a look and a write.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod exchange {
    use std::ffi::{CString, c_char, c_int, c_long, c_uint};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    unsafe extern "C" {
        fn syscall(number: c_long, ...) -> c_long;
    }

    pub const IS_THERE: bool = true;
    const RENAMEAT2: c_long = if cfg!(target_arch = "x86_64") {
        316
    } else {
        276
    };
    const HERE: c_int = -100;
    const NO_REPLACE: c_uint = 1;
    const EXCHANGE: c_uint = 2;

    fn rename(from: &Path, to: &Path, how: c_uint) -> bool {
        let paths = [from, to].map(|path| CString::new(path.as_os_str().as_bytes()));
        let [Ok(from), Ok(to)] = paths else {
            return false;
        };
        let [from, to]: [*const c_char; 2] = [from.as_ptr(), to.as_ptr()];
        // SAFETY: both are texts that end with a zero and live until the call is over.
        unsafe { syscall(RENAMEAT2, HERE, from, HERE, to, how) == 0 }
    }

    /// Not when one of the two is not there.
    pub fn swap(a: &Path, b: &Path) -> bool {
        rename(a, b, EXCHANGE)
    }

    /// Only when there is nothing at `to`.
    pub fn put_back(from: &Path, to: &Path) -> bool {
        // Some file systems, such as 9p, cannot do it in one step.
        rename(from, to, NO_REPLACE)
            || std::fs::symlink_metadata(to).is_err() && std::fs::rename(from, to).is_ok()
    }
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
mod exchange {
    use std::path::Path;

    pub const IS_THERE: bool = false;

    pub fn swap(_: &Path, _: &Path) -> bool {
        false
    }

    pub fn put_back(from: &Path, to: &Path) -> bool {
        !to.exists() && std::fs::rename(from, to).is_ok()
    }
}

/// Forgets what was replaced long ago.
fn clean(git: &Git, top: &Path) {
    let limit = SystemTime::now() - Duration::from_secs(DAYS * 24 * 60 * 60);
    let limit = limit.duration_since(UNIX_EPOCH).unwrap_or_default();
    for entry in fs::read_dir(top).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name
            .parse()
            .is_ok_and(|time: u128| time < limit.as_millis())
        {
            let old = git.line(&[
                "for-each-ref",
                "--format=%(refname)",
                &format!("{UNDO}/{name}"),
            ]);
            for name in old.unwrap_or_default().lines() {
                let _ = git.run(&["update-ref", "-d", name], None);
            }
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Brings back what the last write replaced. That too can be undone.
pub fn undo(place: &Place, name: &[u8]) -> Result<(), String> {
    let project = place.path(name)?;
    let top = undo_dir(place, name);
    let mut all: Vec<_> = fs::read_dir(&top)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.join("snapshot").exists())
        .collect();
    all.sort();
    let last = all.pop().ok_or("nothing was replaced here")?;
    let gone = last.join("gone");
    if gone.exists() {
        if project.exists() {
            return Err("another project is in its place".into());
        }
        fs::rename(&gone, &project).map_err(at(&project))?;
        return fs::remove_dir_all(&last).map_err(at(&last));
    }
    let target = fs::read(last.join("snapshot")).map_err(at(&last))?;
    let target = Snapshot::read(&target)?;
    let old = place.snapshot(name)?;
    let mut contents = BTreeMap::new();
    for entry in fs::read_dir(last.join("files")).map_err(at(&last))? {
        let path = entry.map_err(at(&last))?.path();
        let data = fs::read(&path).map_err(at(&path))?;
        let [name, [kind], content] = unpack(&data)?[..] else {
            return Err(format!("{}: wrong content", path.display()));
        };
        contents.insert(name.to_vec(), (*kind, content.to_vec()));
    }
    // What a person changed after the write and that is as before in `old` needs no content.
    let mut fetch = |file: &Bytes, _: &Bytes, to: &Path| {
        let (kind, content) = contents
            .remove(file)
            .ok_or_else(|| format!("the content is missing: {}", shown(file)))?;
        write(to, kind, &content, file)
    };
    apply(place, name, &old, &target, &mut fetch)
}

/// Forgets the directories in `dir` that are older, by the time in their name.
pub fn expire(dir: &Path, days: u64) {
    let limit = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
    let limit = limit.duration_since(UNIX_EPOCH).unwrap_or_default();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let time = entry.file_name().to_string_lossy().parse::<u128>();
        if time.is_ok_and(|time| time < limit.as_millis()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

struct Directory(PathBuf);

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_index_waits_for_another_git() {
        let dir = std::env::temp_dir().join(format!("osmosis-index-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let git = Git::open(&dir);
        git.run(&["init", "-q"], None).unwrap();
        let lock = dir.join(".git/index.lock");
        fs::write(&lock, "").unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(400));
                fs::remove_file(&lock).unwrap();
            });
            set_index(&git, &["read-tree", "--empty"]).unwrap();
        });
        assert!(dir.join(".git/index").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_edit_after_the_write_is_no_fault() {
        let with = |content: &[u8]| {
            let mut all = Snapshot {
                kind: Kind::Project,
                ..Snapshot::default()
            };
            all.files.insert(b"file".to_vec(), content.to_vec());
            all
        };
        let [old, target, edited] = [&b"old"[..], b"new", b"edited"].map(with);
        assert_eq!(not_written(&old, &target, &target, |_| false), None);
        assert_eq!(not_written(&old, &edited, &target, |_| true), None);
        assert!(not_written(&old, &edited, &target, |_| false).is_some());
        assert!(not_written(&old, &old, &target, |_| false).is_some());

        let path = std::env::temp_dir().join(format!("osmosis-written-{}", std::process::id()));
        fs::write(&path, "new").unwrap();
        let before = written(&fs::symlink_metadata(&path).unwrap());
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&path, "abc").unwrap();
        assert_ne!(before, written(&fs::symlink_metadata(&path).unwrap()));
        fs::remove_file(&path).unwrap();
    }
}
