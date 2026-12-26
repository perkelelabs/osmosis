//! Reads the state of this computer. Writes nothing.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use sha2::{Digest, Sha256};

use crate::compare::{Bytes, File, Kind, State, Unit};
use crate::{Git, SKIPPED};

/// Of Syncthing, for itself.
const SYNCTHING: [&str; 3] = [".stfolder", ".stversions", ".stignore"];
const THREADS: usize = 6;

/// The state of all below `root`.
pub fn state(root: &Path) -> Result<State, String> {
    let mut state = State::default();
    let mut projects = Vec::new();
    // An unreadable root must not look like an empty one.
    fs::read_dir(root).map_err(|error| format!("{}: {error}", root.display()))?;
    walk(root, root, &mut state, &mut projects);

    let left = Mutex::new(projects.into_iter());
    let done = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| {
                loop {
                    let next = left.lock().unwrap().next();
                    let Some(path) = next else { break };
                    let unit = project(&path).unwrap_or_else(|error| {
                        let mut unit = Unit::new(Kind::Unknown);
                        unit.notes.push(error.into_bytes());
                        unit
                    });
                    done.lock().unwrap().push((below(root, &path), unit));
                }
            });
        }
    });
    state.units.extend(done.into_inner().unwrap());
    Ok(state)
}

fn below(root: &Path, path: &Path) -> Bytes {
    let path = path.strip_prefix(root).unwrap_or(path);
    path.as_os_str().as_bytes().to_vec()
}

fn walk(root: &Path, dir: &Path, state: &mut State, projects: &mut Vec<PathBuf>) {
    let relative = below(root, dir);
    // Files are together by the directory right below the root.
    let top = relative
        .split(|byte| *byte == b'/')
        .next()
        .unwrap_or_default();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            let note = format!("{}: {error}", dir.display());
            files_of(state, top).notes.push(note.into_bytes());
            return;
        }
    };
    let mut dirs = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                let note = format!("{}: {error}", dir.display());
                files_of(state, top).notes.push(note.into_bytes());
                continue;
            }
        };
        let (name, path) = (entry.file_name(), entry.path());
        let is = |names: &[&str]| names.iter().any(|each| name == *each);
        let Ok(about) = fs::symlink_metadata(&path) else {
            continue;
        };
        if about.is_dir() {
            if !is(&SKIPPED) && !is(&SYNCTHING) {
                dirs.push(path);
            }
        } else if !is(&SYNCTHING) {
            let name = if top.is_empty() {
                below(root, &path)
            } else {
                below(&root.join(OsStr::from_bytes(top)), &path)
            };
            files_of(state, top).files.insert(name, file(&about));
        }
    }
    for dir in dirs {
        if dir.join(".git").exists() {
            projects.push(dir);
        } else {
            walk(root, &dir, state, projects);
        }
    }
}

fn files_of<'a>(state: &'a mut State, top: &[u8]) -> &'a mut Unit {
    let unit = state.units.entry(top.to_vec());
    unit.or_insert_with(|| Unit::new(Kind::Files))
}

fn file(about: &fs::Metadata) -> File {
    let kind = if about.is_symlink() {
        b'l'
    } else if about.mode() & 0o100 != 0 {
        b'x'
    } else {
        b'-'
    };
    let time = i128::from(about.mtime()) * 1_000_000_000 + i128::from(about.mtime_nsec());
    File::There(about.len(), time, kind)
}

fn project(path: &Path) -> Result<Unit, String> {
    let git = Git::open(path);
    let mut unit = Unit::new(Kind::Project);
    if path.join(".git").is_file() {
        unit.kind = Kind::Unknown;
        unit.notes
            .push(b"a linked worktree or a submodule".to_vec());
        return Ok(unit);
    }
    git.line(&["rev-parse", "--git-dir"])?;
    unit.branch = git
        .line(&["symbolic-ref", "--quiet", "HEAD"])
        .unwrap_or_default()
        .into_bytes();
    if let Ok(head) = git.line(&["rev-parse", "--verify", "--quiet", "HEAD"]) {
        unit.refs.insert(b"HEAD".to_vec(), head.into_bytes());
    }
    let refs = git.line(&[
        "for-each-ref",
        "--format=%(objectname) %(refname)",
        "refs/heads",
        "refs/tags",
        "refs/stash",
    ])?;
    for line in refs.lines() {
        if let Some((commit, name)) = line.split_once(' ') {
            unit.refs.insert(name.into(), commit.into());
        }
    }

    // Compares the content when only the times differ, and does not write the index.
    let status = git.run(
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--ignore-submodules=dirty",
        ],
        None,
    )?;
    // Git ignores these, but a project does not run without them.
    let secrets = git.run(
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
            "--",
            ":(top,glob)**/.env*",
        ],
        None,
    )?;
    let changed = status
        .split(|byte| *byte == 0)
        .filter_map(|entry| entry.get(3..));
    let secrets = secrets.split(|byte| *byte == 0).filter(|name| {
        !name
            .split(|byte| *byte == b'/')
            .any(|part| SKIPPED.iter().any(|each| part == each.as_bytes()))
    });
    for name in changed.chain(secrets).filter(|name| !name.is_empty()) {
        match fs::symlink_metadata(path.join(OsStr::from_bytes(name))) {
            Ok(about) if about.is_dir() => {
                let mut note = b"a project in the project, not compared: ".to_vec();
                note.extend_from_slice(name);
                unit.notes.push(note);
            }
            Ok(about) => {
                unit.files.insert(name.to_vec(), file(&about));
            }
            Err(_) => {
                unit.files.insert(name.to_vec(), File::Deleted);
            }
        }
    }
    Ok(unit)
}

/// The content of each file below `root`: `-` when there is none, `?` when it cannot be read.
pub fn hashes(root: &Path, files: &[Bytes]) -> Vec<Bytes> {
    let mut same = BTreeMap::new();
    let one = |name: &Bytes| hash(root, Path::new(OsStr::from_bytes(name)));
    files
        .iter()
        .map(|name| same.entry(name).or_insert_with(|| one(name)).clone())
        .collect()
}

pub(crate) fn hash(root: &Path, name: &Path) -> Bytes {
    let inside = name
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    if !inside {
        return b"?".to_vec();
    }
    let path = root.join(name);
    let about = match fs::symlink_metadata(&path) {
        Ok(about) => about,
        Err(error) if missing(&error) => return b"-".to_vec(),
        Err(_) => return b"?".to_vec(),
    };
    let mut sum = Sha256::new();
    let File::There(_, _, kind) = file(&about) else {
        return b"?".to_vec();
    };
    sum.update([kind]);
    let done = if about.is_symlink() {
        fs::read_link(&path).map(|to| sum.update(to.as_os_str().as_bytes()))
    } else if about.is_file() {
        fs::File::open(&path).and_then(|mut file| {
            let mut part = vec![0; 1 << 20];
            loop {
                match file.read(&mut part)? {
                    0 => return Ok(()),
                    count => sum.update(&part[..count]),
                }
            }
        })
    } else {
        return b"?".to_vec();
    };
    match done {
        Ok(()) => sum
            .finalize()
            .iter()
            .flat_map(|byte| format!("{byte:02x}").into_bytes())
            .collect(),
        Err(_) => b"?".to_vec(),
    }
}

pub(crate) fn missing(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    matches!(error.kind(), NotFound | NotADirectory)
}
