use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A new file above this is data or a build, and would stay in the repository for ever.
pub const LARGE: u64 = 20 * 1024 * 1024;
/// How deep a project can be below the directory.
const DEPTH: usize = 6;
/// Never the place of a project of the user.
const SKIPPED: [&str; 5] = ["node_modules", "target", ".venv", "venv", ".cache"];

#[derive(Debug, PartialEq)]
pub enum Kept {
    Same,
    New { commit: String, large: Vec<String> },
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

/// Commits the files of `project` as they are now to `refs/keep/<host>/<worktree>`. The branch,
/// the index and the files stay as they are.
pub fn keep(project: &Path, host: &str) -> Result<Kept, String> {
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
    let index = Temporary(dir.join(format!("tandem-index-{}", std::process::id())));
    match fs::copy(dir.join("index"), &index.0) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(format!("index: {error}"));
        }
        _ => {}
    }
    let git = Git {
        project,
        index: Some(&index.0),
        filters: git.filters,
    };

    let mut large = Vec::new();
    let mut paths = b".\0".to_vec();
    let new = git.run(&["ls-files", "--others", "--exclude-standard", "-z"], None)?;
    for file in new.split(|byte| *byte == 0).filter(|file| !file.is_empty()) {
        let text = String::from_utf8_lossy(file);
        let is_large = fs::symlink_metadata(project.join(&*text))
            .is_ok_and(|about| about.is_file() && about.len() > LARGE);
        if is_large {
            paths.extend_from_slice(b":(exclude,literal,top)");
            paths.extend_from_slice(file);
            paths.push(0);
            large.push(text.into_owned());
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
    Ok(Kept::New { commit, large })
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

impl Git<'_> {
    fn run<S: AsRef<OsStr>>(&self, args: &[S], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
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
            .env("LC_ALL", "C");
        for who in ["AUTHOR", "COMMITTER"] {
            command
                .env(format!("GIT_{who}_NAME"), "tandem")
                .env(format!("GIT_{who}_EMAIL"), "tandem@localhost");
        }
        if let Some(index) = self.index {
            command.env("GIT_INDEX_FILE", index);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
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
