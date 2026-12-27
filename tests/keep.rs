use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use osmosis::{Kept, LARGE, find, keep, keep_changed};

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "osmosis-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn project(&self) -> PathBuf {
        let project = self.0.join("project");
        fs::create_dir(&project).unwrap();
        git(&project, &["init", "-q", "-b", "main"]);
        project
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=me", "-c", "user.email=me@localhost", "-C"])
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {error}");
    String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
}

fn commit(dir: &Path, text: &str) {
    fs::write(dir.join("file"), text).unwrap();
    git(dir, &["add", "file"]);
    git(dir, &["commit", "-qm", text]);
}

const REF: &str = "refs/keep/box/main";

fn is_new(kept: &Kept) -> bool {
    matches!(kept, Kept::New { .. })
}

#[test]
fn keeps_what_is_not_committed_and_changes_nothing() {
    let dir = Dir::new();
    let project = dir.project();
    fs::write(project.join(".gitignore"), "ignored\n").unwrap();
    git(&project, &["add", ".gitignore"]);
    commit(&project, "one");
    fs::write(project.join("staged"), "staged").unwrap();
    git(&project, &["add", "staged"]);
    fs::write(project.join("file"), "changed").unwrap();
    fs::write(project.join("new å \" name"), "new").unwrap();
    fs::write(project.join("ignored"), "ignored").unwrap();
    let index = fs::read(project.join(".git/index")).unwrap();
    let state = |p: &Path| {
        (
            git(p, &["status", "--porcelain"]),
            git(p, &["rev-parse", "HEAD"]),
        )
    };
    let before = state(&project);

    assert!(is_new(&keep(&project, "box").unwrap()));
    assert_eq!(fs::read(project.join(".git/index")).unwrap(), index);
    assert_eq!(state(&project), before);
    assert_eq!(git(&project, &["show", &format!("{REF}:file")]), "changed");
    let files = git(&project, &["ls-tree", "-r", "-z", "--name-only", REF]);
    let files: Vec<_> = files.split('\0').filter(|name| !name.is_empty()).collect();
    assert_eq!(files, [".gitignore", "file", "new å \" name", "staged"]);
    let rest = fs::read_dir(project.join(".git")).unwrap().flatten();
    assert!(
        !rest
            .into_iter()
            .any(|e| e.file_name().to_string_lossy().contains("osmosis"))
    );

    assert_eq!(keep(&project, "box").unwrap(), Kept::Same);
}

#[test]
fn each_version_stays() {
    let dir = Dir::new();
    let project = dir.project();
    commit(&project, "one");
    assert_eq!(
        keep(&project, "box").unwrap(),
        Kept::Same,
        "all is committed"
    );
    for text in ["a", "b", "c"] {
        fs::write(project.join("file"), text).unwrap();
        assert!(is_new(&keep(&project, "box").unwrap()), "{text}");
        assert_eq!(keep(&project, "box").unwrap(), Kept::Same, "{text} again");
    }
    // A mistake: all of it goes, and comes back.
    git(&project, &["reset", "-q", "--hard"]);
    let old = |n: u32| git(&project, &["show", &format!("{REF}~{n}:file")]);
    assert_eq!([old(0), old(1), old(2)], ["c", "b", "a"]);
}

#[test]
fn a_commit_that_a_rebase_dropped_stays() {
    let dir = Dir::new();
    let project = dir.project();
    commit(&project, "one");
    commit(&project, "two");
    let two = git(&project, &["rev-parse", "HEAD"]);
    fs::write(project.join("file"), "more").unwrap();
    assert!(is_new(&keep(&project, "box").unwrap()));
    git(&project, &["reset", "-q", "--hard", "HEAD~1"]);
    keep(&project, "box").unwrap();
    git(&project, &["merge-base", "--is-ancestor", &two, REF]);
}

#[test]
fn a_project_without_a_commit_is_kept() {
    let dir = Dir::new();
    let project = dir.project();
    fs::write(project.join("file"), "first").unwrap();
    assert!(is_new(&keep(&project, "box").unwrap()));
    assert_eq!(keep(&project, "box").unwrap(), Kept::Same);
    fs::write(project.join("file"), "second").unwrap();
    assert!(is_new(&keep(&project, "box").unwrap()));
    assert_eq!(git(&project, &["show", &format!("{REF}~1:file")]), "first");
}

#[test]
fn a_project_without_a_commit_inside_does_not_stop_the_rest() {
    let dir = Dir::new();
    let project = dir.project();
    commit(&project, "one");
    let inside = project.join("inside [1]");
    fs::create_dir(&inside).unwrap();
    git(&inside, &["init", "-q"]);
    fs::write(inside.join("own"), "own").unwrap();
    fs::write(project.join("new"), "new").unwrap();
    let Kept::New { left_out, .. } = keep(&project, "box").unwrap() else {
        panic!("nothing new");
    };
    assert_eq!(left_out, ["inside [1]/"]);
    assert_eq!(git(&project, &["show", &format!("{REF}:new")]), "new");
}

#[test]
fn deleted_files_are_in_the_version_before() {
    let dir = Dir::new();
    let project = dir.project();
    fs::write(project.join("file"), "text").unwrap();
    keep(&project, "box").unwrap();
    fs::remove_file(project.join("file")).unwrap();
    assert!(is_new(&keep(&project, "box").unwrap()));
    assert_eq!(git(&project, &["ls-tree", "--name-only", REF]), "");
    assert_eq!(git(&project, &["show", &format!("{REF}~1:file")]), "text");
}

#[test]
fn large_new_files_are_left_out_and_named() {
    let dir = Dir::new();
    let project = dir.project();
    fs::write(project.join("small"), "small").unwrap();
    let large = fs::File::create(project.join("large [1].bin")).unwrap();
    large.set_len(LARGE + 1).unwrap();
    let Kept::New { left_out, .. } = keep(&project, "box").unwrap() else {
        panic!("nothing was kept");
    };
    assert_eq!(left_out, ["large [1].bin"]);
    assert_eq!(git(&project, &["ls-tree", "--name-only", REF]), "small");
}

#[test]
fn hooks_do_not_run_and_a_locked_index_does_not_matter() {
    let dir = Dir::new();
    let project = dir.project();
    commit(&project, "one");
    let hook = project.join(".git/hooks/reference-transaction");
    fs::write(&hook, "#!/bin/sh\ntouch hook-ran\n").unwrap();
    Command::new("chmod").arg("+x").arg(&hook).status().unwrap();
    fs::write(project.join(".git/index.lock"), "").unwrap();
    fs::write(project.join("file"), "two").unwrap();
    assert!(is_new(&keep(&project, "box").unwrap()));
    assert!(!project.join("hook-ran").exists());
}

#[test]
fn programs_that_the_repository_names_do_not_run() {
    let dir = Dir::new();
    let project = dir.project();
    commit(&project, "one");
    fs::write(project.join(".gitattributes"), "* filter=bad\n").unwrap();
    for (name, value) in [
        ("filter.bad.clean", "touch ran; cat"),
        ("filter.bad.process", "touch ran"),
        ("filter.bad.required", "true"),
        ("core.fsmonitor", "touch ran"),
    ] {
        git(&project, &["config", name, value]);
    }
    fs::write(project.join("file"), "two").unwrap();
    assert!(is_new(&keep(&project, "box").unwrap()));
    assert!(!project.join("ran").exists());
    git(&project, &["config", "--unset-all", "core.fsmonitor"]);
    assert_eq!(git(&project, &["show", &format!("{REF}:file")]), "two");
}

#[test]
fn a_merge_with_conflicts_is_kept() {
    let dir = Dir::new();
    let project = dir.project();
    commit(&project, "one");
    git(&project, &["switch", "-qc", "other"]);
    commit(&project, "theirs");
    git(&project, &["switch", "-q", "main"]);
    commit(&project, "ours");
    let merge = Command::new("git")
        .args(["-c", "user.name=me", "-c", "user.email=me@localhost", "-C"])
        .arg(&project)
        .args(["merge", "other"])
        .output();
    assert!(!merge.unwrap().status.success());
    assert!(is_new(&keep(&project, "box").unwrap()));
    assert!(git(&project, &["show", &format!("{REF}:file")]).contains("<<<<<<<"));
    assert!(git(&project, &["ls-files", "--unmerged"]).contains("file"));
}

#[test]
fn a_push_does_not_take_the_versions_along() {
    let dir = Dir::new();
    let project = dir.project();
    commit(&project, "one");
    fs::write(project.join("file"), "secret").unwrap();
    keep(&project, "box").unwrap();
    let remote = dir.0.join("remote.git");
    git(&dir.0, &["init", "-q", "--bare", "remote.git"]);
    git(&project, &["push", "-q", "--all", remote.to_str().unwrap()]);
    git(
        &project,
        &["push", "-q", "--tags", remote.to_str().unwrap()],
    );
    assert_eq!(
        git(&remote, &["for-each-ref", "--format=%(refname)"]),
        "refs/heads/main"
    );
}

#[test]
fn finds_projects_worktrees_and_what_is_in_none() {
    let dir = Dir::new();
    let project = dir.project();
    commit(&project, "one");
    let inside = dir.0.join("company/deep");
    fs::create_dir_all(&inside).unwrap();
    git(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            inside.join("tree").to_str().unwrap(),
        ],
    );
    fs::create_dir_all(dir.0.join("notes/more")).unwrap();
    fs::create_dir_all(dir.0.join("other/node_modules/package/.git")).unwrap();
    let found = find(&dir.0);
    assert_eq!(found.projects, [inside.join("tree"), project.clone()]);
    assert_eq!(found.without, [dir.0.join("notes"), dir.0.join("other")]);

    fs::write(inside.join("tree/file"), "in the worktree").unwrap();
    assert!(is_new(&keep(&inside.join("tree"), "box").unwrap()));
    assert_eq!(keep(&project, "box").unwrap(), Kept::Same);
    let kept = git(&project, &["show", "refs/keep/box/worktree-tree:file"]);
    assert_eq!(kept, "in the worktree");
}

#[test]
fn a_run_without_a_change_does_not_touch_the_objects() {
    let dir = Dir::new();
    let project = dir.project();
    let seen = dir.0.join("seen");
    commit(&project, "one");
    fs::write(project.join("file"), "changed").unwrap();
    fs::write(project.join("new"), "new").unwrap();
    let run = || keep_changed(&project, "box", &seen).unwrap();
    assert!(is_new(&run()));

    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    let object = |name: &str| {
        let id = git(&project, &["rev-parse", &format!("{REF}:{name}")]);
        project.join(format!(".git/objects/{}/{}", &id[..2], &id[2..]))
    };
    let objects = [object("file"), object("new")];
    for path in &objects {
        // Objects are read-only. The owner may set the time all the same.
        let set = Command::new("touch")
            .args(["-d", "@1000000000"])
            .arg(path)
            .status();
        assert!(set.unwrap().success());
    }
    assert_eq!(run(), Kept::Same);
    for path in &objects {
        assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), old);
    }
}

#[test]
fn each_kind_of_change_is_seen() {
    let dir = Dir::new();
    let project = dir.project();
    let seen = dir.0.join("seen");
    commit(&project, "one");
    fs::create_dir(project.join("sub")).unwrap();
    let run = || keep_changed(&project, "box", &seen).unwrap();
    let new = |what: &str| {
        assert!(is_new(&run()), "{what}");
        assert_eq!(run(), Kept::Same, "after: {what}");
    };
    assert_eq!(run(), Kept::Same);
    fs::write(project.join("file"), "two").unwrap();
    new("a changed file");
    fs::write(project.join("file"), "six").unwrap();
    new("the same size");
    fs::write(project.join("sub/new"), "a").unwrap();
    new("a new file");
    fs::write(project.join("sub/new"), "b").unwrap();
    new("a new file that changed");
    git(&project, &["add", "."]);
    fs::remove_file(project.join("file")).unwrap();
    new("a removed file");
    fs::write(project.join(".gitignore"), "sub\n").unwrap();
    git(&project, &["rm", "-rq", "--cached", "sub"]);
    new("a file that is ignored now");
    git(&project, &["add", "--all"]);
    git(&project, &["commit", "-qm", "all"]);
    run();
    assert_eq!(run(), Kept::Same, "a commit");

    let inner = project.join("inner");
    fs::create_dir(&inner).unwrap();
    git(&inner, &["init", "-q", "-b", "main"]);
    commit(&inner, "one");
    new("a project in the project");
    commit(&inner, "two");
    new("a commit in it");

    git(&project, &["update-ref", "-d", REF]);
    new("the version is gone");
}
