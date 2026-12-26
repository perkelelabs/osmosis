use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Two(PathBuf);

/// The project of one of two computers, each a home directory.
impl Two {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("tandem-sync-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a/dev/p")).unwrap();
        fs::create_dir_all(dir.join("b/dev")).unwrap();
        let two = Self(dir);
        git(&two.a(""), &["init", "-q", "-b", "main"]);
        for name in [".gitignore", "one", "two", "three"] {
            let text = if name == ".gitignore" {
                ".env\nbuild\n"
            } else {
                name
            };
            write(&two.a(name), text);
        }
        commit(&two.a(""));
        let done = Command::new("cp")
            .arg("-a")
            .args([two.0.join("a/dev/p"), two.0.join("b/dev/p")])
            .status();
        assert!(done.unwrap().success());
        assert_eq!(two.sync(&[]), (0, "p: the same\n".into()));
        two
    }

    fn a(&self, path: &str) -> PathBuf {
        self.0.join("a/dev/p").join(path)
    }

    fn b(&self, path: &str) -> PathBuf {
        self.0.join("b/dev/p").join(path)
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        let program = Path::new(env!("CARGO_BIN_EXE_tandem"));
        let path = std::env::var("PATH").unwrap();
        let path = format!("{}:{path}", program.parent().unwrap().display());
        let out = Command::new(program)
            .args(args)
            .env("HOME", self.0.join("a"))
            .env("PATH", path)
            .output()
            .unwrap();
        let text = [out.stdout, out.stderr].concat();
        (out.status.code().unwrap(), String::from_utf8(text).unwrap())
    }

    fn sync(&self, choice: &[&str]) -> (i32, String) {
        let home = format!("HOME={}", self.0.join("b").display());
        self.run(&[&["sync"], choice, &["p", "--", "env", &home]].concat())
    }

    fn is_same(&self) {
        assert_eq!(state(&self.a("")), state(&self.b("")));
        assert_eq!(self.sync(&[]), (0, "p: the same\n".into()));
        for dir in [self.a(""), self.b("")] {
            git(&dir, &["fsck", "--strict"]);
            assert!(!dir.join(".git/tandem-new").exists());
        }
    }
}

impl Drop for Two {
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
    String::from_utf8(out.stdout).unwrap()
}

fn commit(dir: &Path) {
    git(dir, &["add", "--all"]);
    git(dir, &["commit", "-qm", "commit"]);
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

/// What git says, from the outside.
fn state(dir: &Path) -> [String; 4] {
    [
        git(dir, &["status", "--porcelain=v1", "--branch"]),
        git(dir, &["for-each-ref", "refs/heads", "refs/tags"]),
        git(dir, &["log", "--format=%H", "HEAD", "--branches", "--tags"]),
        git(dir, &["diff", "HEAD"]),
    ]
}

#[test]
fn commits_and_files_go_both_ways() {
    let two = Two::new("both-ways");
    write(&two.a("one"), "changed");
    write(&two.a("dir/new å\n"), "new");
    write(&two.a(".env"), "secret");
    write(&two.a("build/x"), "build");
    fs::remove_file(two.a("two")).unwrap();
    symlink("one", two.a("link")).unwrap();
    fs::set_permissions(two.a("three"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(two.sync(&[]), (0, "p: given\n".into()));
    assert_eq!(read(&two.b("dir/new å\n")), "new");
    assert_eq!(read(&two.b(".env")), "secret");
    assert_eq!(
        fs::metadata(two.b(".env")).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(fs::read_link(two.b("link")).unwrap(), Path::new("one"));
    assert!(!two.b("two").exists() && !two.b("build").exists());
    two.is_same();

    commit(&two.b(""));
    git(&two.b(""), &["tag", "-am", "tag", "v1"]);
    git(&two.b(""), &["switch", "-qc", "topic/x"]);
    fs::remove_dir_all(two.b("dir")).unwrap();
    commit(&two.b(""));
    assert_eq!(two.sync(&[]), (0, "p: taken from there\n".into()));
    assert!(!two.a("dir").exists());
    assert_eq!(read(&two.a("build/x")), "build");
    two.is_same();

    // The branch goes, and another one takes its directory. HEAD is on no branch.
    git(&two.a(""), &["switch", "-q", "--detach", "main"]);
    git(&two.a(""), &["branch", "-qD", "topic/x"]);
    git(&two.a(""), &["branch", "topic"]);
    assert_eq!(two.sync(&[]).1, "p: given\n");
    two.is_same();

    // A new history.
    git(&two.b(""), &["switch", "-q", "main"]);
    git(&two.b(""), &["commit", "-q", "--amend", "-m", "other"]);
    assert_eq!(two.sync(&[]).1, "p: taken from there\n");
    two.is_same();
}

#[test]
fn a_directory_and_a_file_change_places() {
    let two = Two::new("places");
    fs::remove_file(two.a("one")).unwrap();
    write(&two.a("one/deep/file"), "x");
    assert_eq!(two.sync(&[]).1, "p: given\n");
    two.is_same();
    fs::remove_dir_all(two.b("one")).unwrap();
    write(&two.b("one"), "file");
    assert_eq!(two.sync(&[]).1, "p: taken from there\n");
    two.is_same();
}

#[test]
fn a_change_on_both_stops_and_a_person_decides() {
    let two = Two::new("decide");
    write(&two.a("one"), "a");
    write(&two.b("two"), "b");
    let before = (state(&two.a("")), state(&two.b("")));
    let (code, text) = two.sync(&[]);
    assert_eq!(code, 1);
    assert!(text.contains("changed on both"), "{text}");
    assert_eq!((state(&two.a("")), state(&two.b(""))), before);

    assert_eq!(two.sync(&["--use", "there"]).1, "p: taken from there\n");
    assert_eq!(
        (read(&two.a("one")), read(&two.a("two"))),
        ("one".into(), "b".into())
    );
    two.is_same();

    // What was replaced comes back, and is then a change like each other one.
    let (code, text) = two.run(&["undo", "p"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(state(&two.a("")), before.0);
    assert_eq!(two.sync(&[]).1, "p: given\n");
    two.is_same();
    assert_eq!(read(&two.b("one")), "a");
}

#[test]
fn undo_brings_back_commits() {
    let two = Two::new("undo");
    write(&two.a("one"), "a");
    commit(&two.a(""));
    let mine = state(&two.a(""));
    write(&two.b("one"), "b");
    commit(&two.b(""));
    assert_eq!(two.sync(&[]).0, 1);
    assert_eq!(two.sync(&["--use", "there"]).0, 0);
    git(&two.a(""), &["reflog", "expire", "--expire=now", "--all"]);
    git(&two.a(""), &["gc", "-q", "--prune=now"]);
    assert_eq!(two.run(&["undo", "p"]).0, 0);
    assert_eq!(state(&two.a("")), mine);
}

#[test]
fn what_git_ignores_here_is_kept_when_it_is_replaced() {
    let two = Two::new("ignored");
    write(&two.b("build"), "mine");
    write(&two.a(".gitignore"), ".env\n");
    write(&two.a("build"), "theirs");
    assert_eq!(two.sync(&[]).1, "p: given\n");
    assert_eq!(read(&two.b("build")), "theirs");
    let mut found = false;
    let mut left = vec![two.0.join("b/.local/state/tandem/undo")];
    while let Some(dir) = left.pop() {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            if entry.path().is_dir() {
                left.push(entry.path());
            } else {
                found |= fs::read(entry.path()).unwrap().ends_with(b"mine");
            }
        }
    }
    assert!(found);
}

#[test]
fn it_waits_while_git_works_and_leaves_out_what_it_cannot_do() {
    let two = Two::new("busy");
    write(&two.a("one"), "a");
    let before = state(&two.b(""));
    for name in [
        "index.lock",
        "MERGE_HEAD",
        "worktrees/x/HEAD",
        "modules/x/HEAD",
    ] {
        for dir in [two.a(""), two.b("")] {
            let path = dir.join(".git").join(name);
            write(&path, "");
            assert_eq!(two.sync(&[]).0, 1, "{name}");
            fs::remove_file(&path).unwrap();
            if name.contains('/') {
                fs::remove_dir(path.parent().unwrap()).unwrap();
            }
        }
    }
    assert_eq!(state(&two.b("")), before);
    fs::remove_dir_all(two.a("")).unwrap();
    let (code, text) = two.sync(&[]);
    assert_eq!(code, 1);
    assert!(text.contains("is not there"), "{text}");
    assert_eq!(state(&two.b("")), before);
}

#[test]
fn hooks_do_not_run_and_links_do_not_lead_out() {
    let two = Two::new("hooks");
    let mark = two.0.join("mark");
    for name in [
        "post-checkout",
        "reference-transaction",
        "post-index-change",
        "pre-commit",
    ] {
        let hook = two.b(".git/hooks").join(name);
        write(&hook, &format!("#!/bin/sh\ntouch {}\n", mark.display()));
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let out = two.0.join("out");
    fs::create_dir(&out).unwrap();
    // Ignored there, so it is not in the state.
    symlink(&out, two.b("build")).unwrap();
    write(&two.a(".gitignore"), "");
    write(&two.a("build/x"), "x");
    commit(&two.a(""));
    let (code, text) = two.sync(&[]);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("not a directory"), "{text}");
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
    assert!(!mark.exists());
}

#[test]
fn the_timer_reads_the_list_and_is_quiet_without_a_network() {
    let two = Two::new("timer");
    write(&two.0.join("a/.config/tandem/projects"), "# mine\n\np\n");
    write(&two.a("one"), "a");
    let home = format!("HOME={}", two.0.join("b").display());
    let run = |other: &[&str]| two.run(&[&["sync", "--"], other].concat());
    assert_eq!(run(&["env", &home]), (0, "p: given\n".into()));
    assert_eq!(run(&["env", &home]), (0, String::new()));
    assert_eq!(run(&["false"]).0, 0);
    fs::remove_file(two.0.join("a/.local/state/tandem/reached")).unwrap();
    assert_eq!(run(&["false"]).0, 1);
}
