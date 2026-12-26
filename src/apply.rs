//! Reads and writes the state of one project.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::Git;
use crate::compare::Bytes;
use crate::scan::hash;
use crate::sync::{Snapshot, pack, unpack};

/// All parts are in memory once.
const LARGEST: u64 = 200 * 1024 * 1024;
const FREE_KB: u64 = 1024 * 1024;
const DAYS: u64 = 30;
const UNDO: &str = "refs/tandem/undo";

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

fn os(name: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(name))
}

fn shown(name: &[u8]) -> String {
    String::from_utf8_lossy(name).escape_debug().to_string()
}

fn at(path: &Path) -> impl Fn(std::io::Error) -> String {
    move |error| format!("{}: {error}", path.display())
}

/// What `project` is now. An error when it is a kind of project that is not synced, or not now.
pub fn snapshot(project: &Path) -> Result<Snapshot, String> {
    let git = Git::open(project);
    let dir = project.join(".git");
    if !fs::symlink_metadata(&dir).is_ok_and(|about| about.is_dir()) {
        return Err("not the main directory of a git project".into());
    }
    if let Some(name) = BUSY.iter().find(|name| dir.join(name).exists()) {
        return Err(format!("git is not done here: {name}"));
    }
    for (name, what) in [
        ("worktrees", "linked worktrees"),
        ("modules", "submodules"),
        ("shallow", "only a part of the history"),
        ("info/sparse-checkout", "only a part of the files"),
        ("objects/info/alternates", "objects in another project"),
    ] {
        let path = dir.join(name);
        let is_empty = fs::read_dir(&path).is_ok_and(|mut each| each.next().is_none());
        if path.exists() && !is_empty {
            return Err(format!("has {what}: not synced yet"));
        }
    }
    let staged = git.run(&["ls-files", "--stage", "-z"], None)?;
    for entry in staged
        .split(|byte| *byte == 0)
        .filter(|each| !each.is_empty())
    {
        if entry.starts_with(b"160000") {
            return Err("has submodules: not synced yet".into());
        }
        let about = entry
            .split(|byte| *byte == b'\t')
            .next()
            .unwrap_or_default();
        if !about.ends_with(b" 0") {
            return Err("git is not done here: a conflict".into());
        }
    }

    // The index does not travel, so the other computer would not see that these are in it, or not.
    if has_commit(&git) {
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
        if !staged.is_empty()
            && let Ok(names) = git.run(&ignored, Some(&staged))
            && let Some(name) = names.split(|byte| *byte == 0).next()
        {
            return Err(format!("staged, but git ignores it: {}", shown(name)));
        }
    }

    let mut all = Snapshot {
        branch: git
            .line(&["symbolic-ref", "--quiet", "HEAD"])
            .unwrap_or_default()
            .into_bytes(),
        ..Snapshot::default()
    };
    if let Ok(head) = git.line(&["rev-parse", "--verify", "--quiet", "HEAD"]) {
        all.refs.insert(b"HEAD".to_vec(), head.into_bytes());
    }
    let refs = git.line(&[
        "for-each-ref",
        "--format=%(objectname) %(refname)",
        "refs/heads",
        "refs/tags",
    ])?;
    for (commit, name) in refs.lines().filter_map(|line| line.split_once(' ')) {
        all.refs.insert(name.into(), commit.into());
    }

    let known = &[
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
    ][..];
    let secret = &[
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "-z",
        "--",
        ":(top,glob)**/.env*",
    ][..];
    for (command, is_secret) in [(known, false), (secret, true)] {
        let names = git.run(command, None)?;
        for name in names
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
        {
            let skipped = |part: &[u8]| crate::SKIPPED.iter().any(|each| part == each.as_bytes());
            if is_secret && name.split(|byte| *byte == b'/').any(skipped) {
                continue;
            }
            let about = match fs::symlink_metadata(project.join(os(name))) {
                Ok(about) => about,
                Err(error) if crate::scan::missing(&error) => continue,
                Err(error) => return Err(format!("{}: {error}", shown(name))),
            };
            // A tracked file can have made place for a directory: then the file is gone.
            if about.is_dir() && !name.ends_with(b"/") {
                continue;
            }
            if about.is_dir() {
                return Err(format!("has a project in it: {}", shown(name)));
            }
            if about.len() > LARGEST {
                return Err(format!("too large: {}", shown(name)));
            }
            let sum = hash(project, os(name));
            if sum == b"-" {
                return Err("the files change now".into());
            }
            if sum == b"?" {
                return Err(format!("cannot be read: {}", shown(name)));
            }
            all.files.insert(name.to_vec(), sum);
        }
    }
    // What it cannot send must not look sent.
    Snapshot::read(&all.write())
}

fn has_commit(git: &Git) -> bool {
    git.line(&["rev-parse", "--verify", "--quiet", "HEAD"])
        .is_ok()
}

/// All that a computer with `there` needs to be as `project` is now.
pub fn give(project: &Path, there: &Snapshot) -> Result<Bytes, String> {
    let here = snapshot(project)?;
    let git = Git::open(project);
    let mut wanted = String::new();
    for commit in here.refs.values() {
        wanted += &format!("{}\n", String::from_utf8_lossy(commit));
    }
    for commit in there.refs.values() {
        let commit = String::from_utf8_lossy(commit);
        if git.run(&["cat-file", "-e", &commit], None).is_ok() {
            wanted += &format!("^{commit}\n");
        }
    }
    let objects = if here.refs.is_empty() {
        Bytes::new()
    } else {
        git.run(
            &["pack-objects", "--revs", "--stdout", "-q"],
            Some(wanted.as_bytes()),
        )?
    };
    let state = here.write();
    let mut files = Vec::new();
    for (name, sum) in &here.files {
        if there.files.get(name) != Some(sum) {
            let (kind, content) = read(&project.join(os(name)))?;
            files.push((name, [kind], content));
        }
    }
    if snapshot(project)? != here {
        return Err("the files change now".into());
    }
    let mut parts: Vec<&[u8]> = vec![&state, &objects];
    for (name, kind, content) in &files {
        parts.extend([&name[..], kind, content]);
    }
    Ok(pack(&parts))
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

/// Makes `project` as in `given`, when it is still `before`.
pub fn take(project: &Path, before: &str, given: &[u8], state: &Path) -> Result<(), String> {
    let parts = unpack(given)?;
    let [target, objects, files @ ..] = &parts[..] else {
        return Err("the data is cut off".into());
    };
    let target = Snapshot::read(target)?;
    let mut contents = BTreeMap::new();
    for file in files.chunks(3) {
        let [name, [kind], content] = file else {
            return Err("the data is cut off".into());
        };
        contents.insert(name.to_vec(), (*kind, content.to_vec()));
    }
    let old = snapshot(project)?;
    if old.hash() != before {
        return Err("the project changed meanwhile".into());
    }
    let git = Git::open(project);
    // The number of objects is in the header.
    if objects.get(8..12).is_some_and(|count| count != [0; 4]) {
        git.run(&["index-pack", "--stdin"], Some(objects))?;
    }
    apply(project, &old, &target, &mut contents, state)
}

fn free(dir: &Path) -> Result<(), String> {
    let out = Command::new("df").arg("-Pk").arg(dir).output();
    let out = out.map_err(|error| format!("df: {error}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let left = text
        .lines()
        .nth(1)
        .and_then(|line| line.split_whitespace().nth(3)?.parse::<u64>().ok());
    match left {
        Some(left) if left >= FREE_KB => Ok(()),
        Some(_) => Err("the disk is almost full".into()),
        None => Err("df did not say how much of the disk is free".into()),
    }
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
fn undo_dir(state: &Path, project: &Path) -> PathBuf {
    state
        .join("undo")
        .join(name_of(project.as_os_str().as_bytes()))
}

/// Only one tandem at a time works on a project. Ends with the value.
pub fn lock(state: &Path, project: &Path) -> Result<fs::File, String> {
    let dir = state.join("lock");
    fs::create_dir_all(&dir).map_err(at(&dir))?;
    fs::set_permissions(state, fs::Permissions::from_mode(0o700)).map_err(at(state))?;
    let path = dir.join(name_of(project.as_os_str().as_bytes()));
    let file = fs::File::create(&path).map_err(at(&path))?;
    file.try_lock()
        .map_err(|_| "another tandem works on it".to_owned())?;
    Ok(file)
}

fn apply(
    project: &Path,
    old: &Snapshot,
    target: &Snapshot,
    contents: &mut BTreeMap<Bytes, (u8, Bytes)>,
    state: &Path,
) -> Result<(), String> {
    let git = Git::open(project);
    free(project)?;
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
    let new = project.join(".git").join("tandem-new");
    let _ = fs::remove_dir_all(&new);
    fs::create_dir(&new).map_err(at(&new))?;
    let new = Directory(new);
    let mut ready = Vec::new();
    for (name, sum) in &target.files {
        if old.files.get(name) == Some(sum) {
            continue;
        }
        let (kind, content) = contents
            .remove(name)
            .ok_or_else(|| format!("the content is missing: {}", shown(name)))?;
        let part = PathBuf::from(ready.len().to_string());
        write(&new.0.join(&part), kind, &content, name)?;
        if hash(&new.0, &part) != *sum {
            return Err(format!("the content is wrong: {}", shown(name)));
        }
        let there = project.join(os(name));
        if fs::symlink_metadata(&there).is_ok_and(|about| about.is_dir())
            && !is_replaced(old, target, name)
        {
            return Err(format!("a directory is in the way: {}", shown(name)));
        }
        ready.push((name, part));
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?;
    let stamp = format!("{:013}", now.as_millis());
    let top = undo_dir(state, project);
    let undo = top.join(&stamp);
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
    let index = undo.join("index");
    let _ = fs::copy(project.join(".git/index"), index);
    let mut commands = String::new();
    for (name, commit) in &old.refs {
        if target.refs.get(name) != Some(commit) {
            let [name, commit] = [name, commit].map(|each| String::from_utf8_lossy(each));
            let name = name.trim_start_matches("refs/");
            commands += &format!("create {UNDO}/{stamp}/{name} {commit}\n");
        }
    }
    git.run(&["update-ref", "--stdin"], Some(commands.as_bytes()))?;
    // Last: without it the directory is no complete undo.
    let snapshot_file = undo.join("snapshot");
    fs::write(&snapshot_file, old.write()).map_err(at(&snapshot_file))?;

    let unchanged = |name: &Bytes| {
        let now = hash(project, os(name));
        let was = old.files.get(name).map_or(&b"-"[..], |sum| sum);
        // Not in the old state: ignored here, and kept above.
        if now == was || !old.files.contains_key(name) {
            Ok(())
        } else {
            Err(format!("changed meanwhile: {}", shown(name)))
        }
    };
    for name in gone {
        unchanged(name)?;
        let path = project.join(os(name));
        match fs::remove_file(&path) {
            Err(error) if !crate::scan::missing(&error) => return Err(at(&path)(error)),
            _ => {}
        }
        let mut dir = path.parent();
        // Ends at the first directory that is not empty.
        while let Some(each) = dir.filter(|each| *each != project && fs::remove_dir(each).is_ok()) {
            dir = each.parent();
        }
    }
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
        fs::rename(&part, &path).map_err(at(&path))?;
    }
    refs(&git, old, target)?;
    if old.refs.get(&b"HEAD"[..]) != target.refs.get(&b"HEAD"[..]) {
        if target.refs.contains_key(&b"HEAD"[..]) {
            git.run(&["reset", "-q"], None)?;
        } else {
            git.run(&["read-tree", "--empty"], None)?;
        }
    }
    let now = snapshot(project)?;
    if now != *target {
        return Err(format!(
            "it is not as on the other computer after the write: {}. `tandem undo` brings the state before back",
            first_difference(&now, target)
        ));
    }
    clean(&git, &top);
    Ok(())
}

/// The directory at `name` is empty when all is removed that goes.
fn is_replaced(old: &Snapshot, target: &Snapshot, name: &[u8]) -> bool {
    let below = [name, b"/"].concat();
    let mut inside = old.files.keys().filter(|each| each.starts_with(&below));
    inside.clone().next().is_some() && inside.all(|each| !target.files.contains_key(each))
}

fn first_difference(a: &Snapshot, b: &Snapshot) -> String {
    if a.branch != b.branch {
        return "the branch".into();
    }
    for (a, b) in [(&a.files, &b.files), (&a.refs, &b.refs)] {
        for name in a.keys().chain(b.keys()) {
            if a.get(name) != b.get(name) {
                return shown(name);
            }
        }
    }
    "nothing".into()
}

/// No directory on the way is a link: it could lead out of the project.
fn inside(project: &Path, dir: &Path) -> Result<(), String> {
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

fn private(path: &Path) -> Result<(), String> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(at(path))
}

fn write(path: &Path, kind: u8, content: &[u8], name: &[u8]) -> Result<(), String> {
    if kind == b'l' {
        return symlink(OsStr::from_bytes(content), path).map_err(at(path));
    }
    fs::write(path, content).map_err(at(path))?;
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
        if !old.branch.is_empty() || head(old) != head(target) {
            git.run(
                &["update-ref", "--no-deref", "HEAD", &text(&head(target))],
                None,
            )?;
        }
    } else if old.branch != target.branch {
        git.run(&["symbolic-ref", "HEAD", &text(&target.branch)], None)?;
    }
    Ok(())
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
pub fn undo(project: &Path, state: &Path) -> Result<(), String> {
    let top = undo_dir(state, project);
    let mut all: Vec<_> = fs::read_dir(&top)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.join("snapshot").exists())
        .collect();
    all.sort();
    let last = all.pop().ok_or("nothing was replaced here")?;
    let target = fs::read(last.join("snapshot")).map_err(at(&last))?;
    let target = Snapshot::read(&target)?;
    let old = snapshot(project)?;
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
    apply(project, &old, &target, &mut contents, state)
}

struct Directory(PathBuf);

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
