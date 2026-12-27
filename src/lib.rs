/// Makes glibc give memory back: large parts come from the kernel and go there at once, and all threads share one
/// heap. Without it the service has twice the memory after a full run. For the start of the program.
pub fn thrifty() {
    #[cfg(target_env = "gnu")]
    {
        use std::ffi::c_int;
        unsafe extern "C" {
            fn mallopt(what: c_int, value: c_int) -> c_int;
        }
        const TRIM_THRESHOLD: c_int = -1;
        const MMAP_THRESHOLD: c_int = -3;
        const ARENA_MAX: c_int = -8;
        for (what, value) in [
            (ARENA_MAX, 1),
            (MMAP_THRESHOLD, 64 << 10),
            (TRIM_THRESHOLD, 128 << 10),
        ] {
            // SAFETY: it only sets a number of the allocator, before there are other threads.
            unsafe { mallopt(what, value) };
        }
    }
}

/// Gives the memory back that a full run took. Only glibc keeps it.
pub fn trim() {
    #[cfg(target_env = "gnu")]
    {
        unsafe extern "C" {
            fn malloc_trim(keep: usize) -> std::ffi::c_int;
        }
        // SAFETY: it touches only memory that is free.
        unsafe { malloc_trim(0) };
    }
}

/// The same after small work, but not all the time: many small changes leave holes too.
pub fn trim_sometimes() {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let mut last = LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if last.is_none_or(|time| time.elapsed().as_secs() >= 60) {
        trim();
        *last = Some(std::time::Instant::now());
    }
}

pub mod apply;
pub mod board;
pub mod compare;
pub mod folder;
pub mod link;
pub mod project;
pub mod scan;
pub mod stock;
pub mod sync;
#[cfg(target_os = "linux")]
pub mod watch;

use std::ffi::OsStr;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A new file above this is data or a build, and would stay in the repository for ever.
pub const LARGE: u64 = 20 * 1024 * 1024;
/// How deep a project can be below the directory.
const DEPTH: usize = 6;
/// Never the place of a project of the user.
const SKIPPED: [&str; 5] = ["node_modules", "target", ".venv", "venv", ".cache"];
/// Never synced, unless git tracks it: a build makes them again, and they fit one computer only.
const JUNK: [&str; 18] = [
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
    ".next",
    ".turbo",
    ".gradle",
    ".zig-cache",
    "zig-out",
    "DerivedData",
    ".terraform",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".DS_Store",
    ".stfolder",
];

#[derive(Debug, PartialEq)]
pub enum Kept {
    Same,
    New {
        commit: String,
        left_out: Vec<String>,
    },
}

#[derive(Debug, Default)]
pub struct Found {
    pub projects: Vec<PathBuf>,
    /// Directories right below the root with files but no project in them.
    pub without: Vec<PathBuf>,
}

/// The git projects below `root`, also linked worktrees. Not what is inside of a project.
pub fn find(root: &Path) -> Found {
    let mut found = Found::default();
    if root.join(".git").exists() {
        found.projects.push(root.to_owned());
        return found;
    }
    for dir in directories(root) {
        let before = found.projects.len();
        search(&dir, 1, &mut found.projects);
        if found.projects.len() == before {
            found.without.push(dir);
        }
    }
    found
}

fn search(dir: &Path, depth: usize, projects: &mut Vec<PathBuf>) {
    if dir.join(".git").exists() {
        projects.push(dir.to_owned());
    } else if depth < DEPTH {
        for each in directories(dir) {
            search(&each, depth + 1, projects);
        }
    }
}

/// Without links: they can go in a circle, or out of the root.
fn directories(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut all: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| !SKIPPED.iter().any(|name| entry.file_name() == *name))
        .map(|entry| entry.path())
        .collect();
    all.sort();
    all
}

/// The name of this computer, as a part of a ref.
pub fn host() -> String {
    let name = fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or_else(|| {
            let out = Command::new("hostname").output().ok()?;
            String::from_utf8(out.stdout).ok()
        })
        .unwrap_or_default();
    ref_part(name.trim().split('.').next().unwrap_or_default())
}

fn ref_part(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    if name.is_empty() {
        "unknown".to_owned()
    } else {
        name
    }
}

/// Like `keep`, but does nothing when nothing changed since the last run that wrote to `seen`, a
/// directory outside of the project.
///
/// `git add` sets the time of each object that it would write, also when the object is there. In a
/// directory that is synced, all of them would go to the other computers after each run.
pub fn keep_changed(project: &Path, host: &str, seen: &Path) -> Result<Kept, String> {
    let git = Git::open(project);
    let mut path = DefaultHasher::new();
    (project, host).hash(&mut path);
    let seen = seen.join(format!("{:016x}", path.finish()));
    // Before the files are read: what changes meanwhile is a change for the next run.
    let files = git.files()?;
    let state = |git: &Git| format!("{files:016x}\n{}", git.refs(host));
    if fs::read_to_string(&seen).is_ok_and(|last| last == state(&git)) {
        return Ok(Kept::Same);
    }
    let kept = keep(project, host)?;
    // Without it the next run only does more.
    if let Some(dir) = seen.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(&seen, state(&git));
    Ok(kept)
}

/// Commits the files of `project` as they are now to `refs/keep/<host>/<worktree>`. The branch,
/// the index and the files stay as they are.
pub fn keep(project: &Path, host: &str) -> Result<Kept, String> {
    let git = Git::open(project);
    let dir = PathBuf::from(git.line(&["rev-parse", "--absolute-git-dir"])?);
    if git.line(&["rev-parse", "--is-inside-work-tree"])? != "true" {
        return Ok(Kept::Same);
    }
    let common = git.line(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let worktree = if dir == Path::new(&common) {
        "main".to_owned()
    } else {
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        format!("worktree-{}", ref_part(&name))
    };
    let name = format!("refs/keep/{host}/{worktree}");

    // A copy of the index knows which files did not change, so git does not read them again.
    let index = Temporary(dir.join(format!("osmosis-index-{}", std::process::id())));
    match fs::copy(dir.join("index"), &index.0) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(format!("index: {error}"));
        }
        Err(_) => {}
        Ok(_) => {
            // git reads a file again when it is as new as the index. A newer copy would hide a
            // change in the same second that left the size as it was.
            let time = fs::metadata(dir.join("index")).and_then(|about| about.modified());
            time.and_then(|time| {
                let copy = fs::OpenOptions::new().write(true).open(&index.0)?;
                copy.set_modified(time)
            })
            .map_err(|error| format!("index: {error}"))?;
        }
    }
    let git = Git {
        project,
        index: Some(&index.0),
        filters: git.filters,
    };

    let mut left_out = Vec::new();
    let mut paths = b".\0".to_vec();
    let new = git.run(&["ls-files", "--others", "--exclude-standard", "-z"], None)?;
    for file in new.split(|byte| *byte == 0).filter(|file| !file.is_empty()) {
        let text = String::from_utf8_lossy(file);
        let is_large = fs::symlink_metadata(project.join(&*text))
            .is_ok_and(|about| about.is_file() && about.len() > LARGE);
        // A project in this one goes in as its commit. Git refuses all files when it has none.
        let is_empty_project = file.ends_with(b"/")
            && Git::open(&project.join(&*text))
                .line(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
                .is_err();
        if is_large || is_empty_project {
            paths.extend_from_slice(b":(exclude,literal,top)");
            paths.extend_from_slice(file);
            paths.push(0);
            left_out.push(text.into_owned());
        }
    }
    git.run(
        &[
            "add",
            "--all",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ],
        Some(&paths),
    )?;
    let tree = git.line(&["write-tree"])?;

    let known = |what: &str| git.line(&["rev-parse", "--verify", "--quiet", what]).ok();
    let head = known("HEAD^{commit}");
    let last = known(&name);
    if last.is_some() {
        // What was kept last, and the commit that it was on.
        let same_tree = known(&format!("{name}^{{tree}}")).as_ref() == Some(&tree);
        let base = known(&format!("{name}^2")).or_else(|| {
            // The first one has no version before it.
            let only = known(&format!("{name}^1"));
            only.filter(|only| Some(only) == head.as_ref())
        });
        if same_tree && base == head {
            return Ok(Kept::Same);
        }
    }
    // Everything is in the commit of the user.
    if known("HEAD^{tree}").as_ref() == Some(&tree) {
        let is_known = last.as_ref().is_some_and(|last| {
            head.as_ref().is_some_and(|head| {
                git.run(&["merge-base", "--is-ancestor", head, last], None)
                    .is_ok()
            })
        });
        if last.is_none() || is_known {
            return Ok(Kept::Same);
        }
    }
    let mut args = vec!["commit-tree", &tree, "-m", "keep"];
    for parent in [&last, &head].into_iter().flatten() {
        args.extend(["-p", parent]);
    }
    let commit = git.line(&args)?;
    // Only when no other run was faster.
    let old = last.unwrap_or_else(|| "0".repeat(commit.len()));
    git.run(&["update-ref", &name, &commit, &old], None)?;
    Ok(Kept::New { commit, left_out })
}

/// What the commit `here` is to the commit `there`, as far as this computer knows both.
pub fn relation(project: &Path, here: &[u8], there: &[u8]) -> String {
    let [a, b] = [here, there].map(|commit| String::from_utf8_lossy(commit).into_owned());
    if a.is_empty() || b.is_empty() {
        return if a.is_empty() {
            "only there"
        } else {
            "only here"
        }
        .to_owned();
    }
    // They go to git as arguments.
    let is_hash = |commit: &str| commit.bytes().all(|byte| byte.is_ascii_hexdigit());
    let git = Git::open(project);
    let range = format!("{a}...{b}");
    let counts = (is_hash(&a) && is_hash(&b))
        .then(|| {
            git.line(&["rev-list", "--left-right", "--count", &range])
                .ok()
        })
        .flatten();
    match counts.as_deref().and_then(|counts| counts.split_once('\t')) {
        None => "differs, and the commit from there is not here".to_owned(),
        Some((ahead, "0")) => format!("{ahead} commits newer here"),
        Some(("0", behind)) => format!("{behind} commits newer there"),
        Some((ahead, behind)) => format!("split: {ahead} commits only here, {behind} only there"),
    }
}

struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let mut lock = self.0.clone().into_os_string();
        lock.push(".lock");
        let _ = fs::remove_file(lock);
    }
}

struct Git<'a> {
    project: &'a Path,
    index: Option<&'a Path>,
    /// Settings that turn the filters off.
    filters: Vec<String>,
}

impl<'a> Git<'a> {
    fn open(project: &'a Path) -> Self {
        let mut git = Git {
            project,
            index: None,
            filters: Vec::new(),
        };
        // A filter is a program that the settings of the repository name. An agent that can only change
        // its project must not start one here. More commands than `add` run them.
        let names = git
            .run(
                &["config", "--name-only", "--get-regexp", r"^filter\."],
                None,
            )
            .unwrap_or_default();
        for name in String::from_utf8_lossy(&names).lines() {
            let value = if name.ends_with(".required") {
                "false"
            } else {
                ""
            };
            git.filters.push(format!("{name}={value}"));
        }
        git
    }

    /// Changes when the index, or a file that is not as in the index, changes. Reads no files.
    fn files(&self) -> Result<u64, String> {
        let mut state = DefaultHasher::new();
        for name in ["index", "config", "info/attributes"] {
            let path = self.line(&["rev-parse", "--path-format=absolute", "--git-path", name])?;
            fs::read(path).ok().hash(&mut state);
        }
        // "dirty" would run git in the submodules, with their settings.
        let changed = [
            "diff-files",
            "--name-only",
            "--no-relative",
            "--ignore-submodules=dirty",
            "-z",
        ];
        let new = ["ls-files", "--others", "--exclude-standard", "-z"];
        for command in [&changed[..], &new[..]] {
            let out = self.run(command, None)?;
            for file in out.split(|byte| *byte == 0).filter(|file| !file.is_empty()) {
                file.hash(&mut state);
                let path = self.project.join(OsStr::from_bytes(file));
                let Ok(about) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if about.is_dir() {
                    // A project in the project: only its commit is kept.
                    let inner = Git {
                        project: &path,
                        index: None,
                        filters: Vec::new(),
                    };
                    inner.line(&["rev-parse", "HEAD"]).ok().hash(&mut state);
                    continue;
                }
                (about.ino(), about.mode(), about.len()).hash(&mut state);
                (about.mtime(), about.mtime_nsec()).hash(&mut state);
                (about.ctime(), about.ctime_nsec()).hash(&mut state);
            }
        }
        Ok(state.finish())
    }

    /// Where HEAD and the versions of this computer are.
    fn refs(&self, host: &str) -> String {
        let head = self.line(&["rev-parse", "--verify", "--quiet", "HEAD"]);
        let kept = self.line(&["for-each-ref", &format!("refs/keep/{host}/")]);
        format!("{}\n{}", head.unwrap_or_default(), kept.unwrap_or_default())
    }
}

impl Git<'_> {
    fn run<S: AsRef<OsStr>>(&self, args: &[S], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
        self.start(args, Stdio::piped(), input, Stdio::piped())
    }

    /// With the output in a file: a pack can be larger than the memory.
    fn run_to(&self, args: &[&str], input: Option<&[u8]>, to: Stdio) -> Result<(), String> {
        self.start(args, Stdio::piped(), input, to).map(|_| ())
    }

    fn run_from(&self, args: &[&str], from: Stdio) -> Result<(), String> {
        self.start(args, from, None, Stdio::piped()).map(|_| ())
    }

    fn start<S: AsRef<OsStr>>(
        &self,
        args: &[S],
        from: Stdio,
        input: Option<&[u8]>,
        to: Stdio,
    ) -> Result<Vec<u8>, String> {
        let mut command = Command::new("git");
        // A hook of the project must not run each time.
        command
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
            ])
            .args([
                "-c",
                "advice.addEmbeddedRepo=false",
                "-c",
                "core.safecrlf=false",
            ])
            .args(["-c", "commit.gpgSign=false", "-c", "gc.auto=0"])
            .args(self.filters.iter().flat_map(|filter| ["-c", filter]))
            .arg("-C")
            .arg(self.project)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            // A clone without all files would get them from its server, into the project of the user.
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("LC_ALL", "C");
        for who in ["AUTHOR", "COMMITTER"] {
            command
                .env(format!("GIT_{who}_NAME"), "osmosis")
                .env(format!("GIT_{who}_EMAIL"), "osmosis@localhost");
        }
        if let Some(index) = self.index {
            command.env("GIT_INDEX_FILE", index);
        }
        let mut child = command
            .stdin(from)
            .stdout(to)
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("git: {error}"))?;
        if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
            // git tells itself why it ended early.
            let _ = stdin.write_all(input);
        }
        let out = child
            .wait_with_output()
            .map_err(|error| format!("git: {error}"))?;
        if out.status.success() {
            return Ok(out.stdout);
        }
        let error = String::from_utf8_lossy(&out.stderr);
        let error = error.trim();
        Err(if error.is_empty() {
            "git failed"
        } else {
            error
        }
        .to_owned())
    }

    fn line<S: AsRef<OsStr>>(&self, args: &[S]) -> Result<String, String> {
        let out = self.run(args, None)?;
        Ok(String::from_utf8_lossy(&out).trim_end().to_owned())
    }
}
