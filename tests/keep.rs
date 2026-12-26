use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use tandem::{Kept, LARGE, find, keep, push};

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "tandem-{}-{}",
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
            .any(|e| e.file_name().to_string_lossy().contains("tandem"))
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
    let Kept::New { large, .. } = keep(&project, "box").unwrap() else {
        panic!("nothing was kept");
    };
    assert_eq!(large, ["large [1].bin"]);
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
fn the_service_has_all_and_forgets_nothing() {
    let dir = Dir::new();
    let project = dir.project();
    let service = dir.0.join("it's a service");
    fs::create_dir(&service).unwrap();
    let send = || {
        push(
            &project,
            "company/project",
            service.to_str().unwrap(),
            "box",
        )
        .unwrap()
    };
    assert!(!send(), "nothing is there yet");
    commit(&project, "one");
    commit(&project, "two");
    fs::write(project.join("file"), "not committed").unwrap();
    keep(&project, "box").unwrap();
    let two = git(&project, &["rev-parse", "HEAD"]);
    assert!(send());
    assert!(!send(), "all is there");

    let there = service.join("company/project.git");
    let show = |what: &str| git(&there, &["show", what]);
    assert_eq!(show("refs/computers/box/heads/main:file"), "two");
    assert_eq!(show("refs/computers/box/keep/main:file"), "not committed");

    // A branch that went back, and one that is gone.
    git(&project, &["branch", "topic"]);
    assert!(send());
    git(&project, &["reset", "-q", "--hard", "HEAD~1"]);
    git(&project, &["branch", "-qD", "topic"]);
    assert!(send());
    assert_eq!(show("refs/computers/box/heads/main:file"), "one");
    assert_eq!(
        git(&there, &["rev-parse", "refs/computers/box/heads/main@{1}"]),
        two
    );
    git(&there, &["gc", "-q", "--prune=now"]);
    assert_eq!(show(&format!("{two}:file")), "two");

    // Another computer with the same project has its own place.
    push(
        &project,
        "company/project",
        service.to_str().unwrap(),
        "other",
    )
    .unwrap();
    assert_eq!(show("refs/computers/other/heads/main:file"), "one");
    assert_eq!(show("refs/computers/box/keep/main:file"), "not committed");
}
