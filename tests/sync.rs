use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Two(PathBuf);

/// The project of one of two computers, each a home directory.
impl Two {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("osmosis-sync-{name}-{}", std::process::id()));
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
        let program = Path::new(env!("CARGO_BIN_EXE_osmosis"));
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

    /// All projects and conversations.
    fn all(&self, more: &[&str]) -> (i32, String) {
        let home = format!("HOME={}", self.0.join("b").display());
        self.run(&[&["sync"], more, &["--", "env", &home]].concat())
    }

    /// Runs until there is nothing left to do.
    fn settle(&self) -> (i32, String) {
        for _ in 0..4 {
            let done = self.all(&[]);
            if done.1.is_empty() {
                return done;
            }
        }
        panic!("{}", self.all(&[]).1);
    }

    fn dev(&self, home: &str, path: &str) -> PathBuf {
        self.0.join(home).join("dev").join(path)
    }

    fn is_same(&self) {
        assert_eq!(state(&self.a("")), state(&self.b("")));
        assert_eq!(self.sync(&[]), (0, "p: the same\n".into()));
        for dir in [self.a(""), self.b("")] {
            git(&dir, &["fsck", "--strict"]);
            assert!(!dir.join(".git/index.lock").exists());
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

fn new_project(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    write(&dir.join("file"), "file");
    commit(dir);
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
    write(&two.a("two"), "a");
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
fn work_on_different_files_comes_together() {
    let two = Two::new("files");
    write(&two.a("one"), "a");
    commit(&two.a(""));
    write(&two.a("dir/a"), "a");
    write(&two.b("two"), "b");
    fs::remove_file(two.b("three")).unwrap();
    write(&two.b("dir/b"), "b");
    assert_eq!(two.sync(&[]), (0, "p: merged\n".into()));
    two.is_same();
    let status = " M two\n D three\n?? dir/\n";
    let now = git(&two.b(""), &["status", "--porcelain"]);
    assert_eq!(now.len(), status.len(), "{now}");
    assert_eq!(read(&two.b("one")), "a");
    assert_eq!(read(&two.a("dir/b")), "b");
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
fn it_waits_while_git_works() {
    let two = Two::new("busy");
    write(&two.a("one"), "a");
    let before = state(&two.b(""));
    for name in ["index.lock", "MERGE_HEAD"] {
        for dir in [two.a(""), two.b("")] {
            let path = dir.join(".git").join(name);
            write(&path, "");
            assert_eq!(two.sync(&[]).0, 1, "{name}");
            assert_eq!(two.all(&["--timer"]).0, 0, "{name}");
            fs::remove_file(&path).unwrap();
        }
    }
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
    // The hooks themselves are of the project.
    assert_eq!(two.sync(&[]).1, "p: taken from there\n");
    assert!(two.a(".git/hooks/pre-commit").exists());
    write(&two.a(".gitignore"), "");
    write(&two.a("build/x"), "x");
    fs::remove_dir_all(two.a(".git/hooks")).unwrap();
    commit(&two.a(""));
    let (code, text) = two.sync(&[]);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("not a directory"), "{text}");
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
    assert!(!mark.exists());
}

#[test]
fn the_timer_is_quiet_without_a_network() {
    let two = Two::new("timer");
    write(&two.a("one"), "a");
    assert_eq!(two.all(&["--dry-run"]), (0, "p: would be given\n".into()));
    assert_eq!(read(&two.b("one")), "one");
    assert_eq!(two.all(&["--timer"]), (0, "p: given\n".into()));
    assert_eq!(two.all(&["--timer"]), (0, String::new()));
    assert_eq!(two.run(&["status"]).0, 0);
    assert_eq!(two.run(&["sync", "--timer", "--", "false"]).0, 0);
    fs::remove_file(two.0.join("a/.local/state/osmosis/reached")).unwrap();
    assert_eq!(two.run(&["sync", "--timer", "--", "false"]).0, 1);
    let (code, text) = two.run(&["status"]);
    assert_eq!(code, 1);
    assert!(text.contains("does not answer"), "{text}");
}

#[test]
fn new_projects_come_and_those_left_out_do_not() {
    let two = Two::new("new");
    for (home, name) in [
        ("a", "group/x"),
        ("b", "y"),
        ("a", "old"),
        ("a", "group/old"),
    ] {
        let dir = two.dev(home, name);
        new_project(&dir);
        write(&dir.join("target/build"), "no");
        write(&dir.join(".git/info/exclude"), "# mine\ntarget\n");
        write(&dir.join(".env"), "yes");
        git(&dir, &["remote", "add", "origin", "https://localhost/x"]);
    }
    // No commit yet, and no git at all.
    fs::create_dir_all(two.dev("b", "empty")).unwrap();
    git(&two.dev("b", "empty"), &["init", "-qb", "start"]);
    write(&two.dev("b", "empty/file"), "x");
    write(&two.dev("a", "notes/deep/one"), "1");
    write(&two.dev("b", "README"), "root");
    write(
        &two.0.join("a/.config/osmosis/left-out"),
        "# mine\nold\ngroup/old/\n",
    );
    let (code, text) = two.all(&[]);
    assert_eq!(code, 0, "{text}");
    for name in ["group/x", "y"] {
        let [a, b] = ["a", "b"].map(|home| two.dev(home, name));
        assert_eq!(state(&a), state(&b));
        for dir in [a, b] {
            assert_eq!(read(&dir.join(".env")), "yes");
            assert_eq!(
                git(&dir, &["remote", "get-url", "origin"]),
                "https://localhost/x\n"
            );
        }
    }
    assert_eq!(read(&two.dev("a", "empty/file")), "x");
    assert_eq!(
        git(&two.dev("a", "empty"), &["symbolic-ref", "HEAD"]),
        "refs/heads/start\n"
    );
    assert_eq!(read(&two.dev("b", "notes/deep/one")), "1");
    assert_eq!(read(&two.dev("a", "README")), "root");
    assert!(!two.dev("b", "group/x/target").exists());
    assert!(!two.dev("b", "old").exists() && !two.dev("b", "group/old").exists());
    assert_eq!(two.all(&[]), (0, String::new()));

    // Someone makes a repository of the files.
    git(&two.dev("b", "notes"), &["init", "-qb", "main"]);
    commit(&two.dev("b", "notes"));
    assert_eq!(two.all(&[]), (0, "notes: taken from there\n".into()));
    assert_eq!(state(&two.dev("a", "notes")), state(&two.dev("b", "notes")));
    // And of a part of a directory.
    write(&two.dev("a", "more/one/f"), "1");
    write(&two.dev("a", "more/two"), "1");
    assert_eq!(two.all(&[]).1, "more: given\n");
    new_project(&two.dev("a", "more/one"));
    two.settle();
    assert_eq!(
        state(&two.dev("a", "more/one")),
        state(&two.dev("b", "more/one"))
    );
}

/// Its files are all that is left, and they are synced.
#[test]
fn a_repository_that_is_broken_is_only_files() {
    let two = Two::new("broken");
    for name in ["old", "group/old"] {
        write(&two.dev("a", name).join("file"), "x");
        write(
            &two.dev("a", name).join(".git/HEAD"),
            "ref: refs/heads/main\n",
        );
    }
    write(&two.dev("a", "tree/file"), "x");
    write(
        &two.dev("a", "tree/.git"),
        "gitdir: /not/here/.git/worktrees/tree\n",
    );
    let (code, text) = two.all(&[]);
    assert_eq!(
        (code, &text[..]),
        (0, "group: given\nold: given\ntree: given\n")
    );
    for name in ["old", "group/old", "tree"] {
        assert_eq!(read(&two.dev("b", name).join("file")), "x");
        assert!(!two.dev("b", name).join(".git").exists());
    }
    assert_eq!(two.all(&[]), (0, String::new()));
    write(&two.dev("b", "old/file"), "new");
    assert_eq!(two.all(&[]), (0, "old: taken from there\n".into()));
    assert!(two.dev("a", "old/.git/HEAD").exists());
}

#[test]
fn a_project_that_disappears_is_a_question() {
    let two = Two::new("gone");
    new_project(&two.dev("a", "x"));
    assert_eq!(two.all(&[]).0, 0);
    fs::remove_dir_all(two.dev("a", "x")).unwrap();
    let (code, text) = two.all(&[]);
    assert_eq!(code, 1);
    assert!(text.contains("x: is gone here"), "{text}");
    assert!(two.dev("b", "x/file").exists());
    let decide = |name: &str, side: &str| {
        let home = format!("HOME={}", two.0.join("b").display());
        two.run(&["sync", "--use", side, name, "--", "env", &home])
    };
    assert_eq!(decide("x", "there"), (0, "x: taken from there\n".into()));
    assert_eq!(state(&two.dev("a", "x")), state(&two.dev("b", "x")));

    fs::remove_dir_all(two.dev("b", "x")).unwrap();
    assert_eq!(two.all(&[]).0, 1);
    assert_eq!(decide("x", "there").0, 0);
    assert!(!two.dev("a", "x").exists());
    assert_eq!(two.all(&[]), (0, String::new()));
    // Also that can be undone, and is then a new project.
    assert_eq!(two.run(&["undo", "x"]).0, 0);
    assert_eq!(two.all(&[]), (0, "x: given\n".into()));
}

#[test]
fn work_on_two_branches_on_two_computers_comes_together() {
    let two = Two::new("branches");
    git(&two.a(""), &["branch", "topic"]);
    git(
        &two.a(""),
        &["worktree", "add", "-q", "../p-topic", "topic"],
    );
    write(&two.dev("a", "p-topic/.env"), "secret");
    let (code, text) = two.all(&[]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(text, "p: given\np-topic: given\n");
    assert_eq!(read(&two.dev("b", "p-topic/.env")), "secret");

    write(&two.a("one"), "main");
    commit(&two.a(""));
    write(&two.dev("b", "p-topic/two"), "topic");
    commit(&two.dev("b", "p-topic"));
    write(&two.dev("b", "p-topic/new"), "not committed");
    let (code, text) = two.all(&[]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(text, "p: merged\np-topic: taken from there\n");
    for name in ["p", "p-topic"] {
        assert_eq!(state(&two.dev("a", name)), state(&two.dev("b", name)));
    }
    assert_eq!(
        git(&two.dev("a", "p-topic"), &["status", "--porcelain"]),
        "?? new\n"
    );
    // A commit without a change in the files leaves the index right.
    commit(&two.dev("a", "p-topic"));
    assert_eq!(two.all(&[]).0, 0);
    assert_eq!(
        git(&two.dev("b", "p-topic"), &["status", "--porcelain"]),
        ""
    );
    // It goes with git, so nobody is asked.
    git(&two.a(""), &["worktree", "remove", "--force", "../p-topic"]);
    assert_eq!(two.all(&[]), (0, "p-topic: given\n".into()));
    assert!(!two.dev("b", "p-topic").exists());
    assert_eq!(two.all(&[]), (0, String::new()));
}

#[test]
fn projects_in_a_project_are_their_own() {
    let two = Two::new("inner");
    new_project(&two.dev("a", "lib"));
    let lib = two.dev("a", "lib").display().to_string();
    let add = ["-c", "protocol.file.allow=always", "submodule", "add", "-q"];
    git(&two.a(""), &[&add[..], &[&lib, "sub"]].concat());
    commit(&two.a(""));
    new_project(&two.a("scratch/inner"));
    new_project(&two.a("build/ignored"));
    let (code, text) = two.settle();
    assert_eq!(code, 0, "{text}");
    for name in ["p", "p/sub", "p/scratch/inner"] {
        assert_eq!(state(&two.dev("a", name)), state(&two.dev("b", name)));
    }
    assert!(!two.b("build").exists());
    write(&two.b("sub/file"), "changed");
    commit(&two.b("sub"));
    assert_eq!(two.settle().0, 0);
    assert_eq!(read(&two.a("sub/file")), "changed");
}

#[test]
fn a_new_project_that_was_cut_off_starts_again() {
    let two = Two::new("cut");
    assert_eq!(two.all(&[]).0, 0);
    new_project(&two.dev("a", "x"));
    // As after a power failure: half of the project, and the mark that it is not whole.
    write(&two.dev("b", "x/half"), "x");
    let marker = osmosis::apply::name_of(b"x");
    write(
        &two.0.join("b/.local/state/osmosis/making").join(marker),
        "",
    );
    let (code, text) = two.all(&[]);
    assert_eq!((code, &text[..]), (0, "x: given\n"));
    assert_eq!(state(&two.dev("a", "x")), state(&two.dev("b", "x")));
}

#[test]
fn conversations_go_on_on_the_other_computer() {
    let two = Two::new("talks");
    let of = |home: &str, name: &str| two.0.join(home).join(".claude/projects").join(name);
    let long = "0123456789abcde\n".repeat(30_000);
    write(&of("a", "p/long.jsonl"), &long);
    write(&of("b", "q/dir/x.jsonl"), "x");
    write(&of("a", "p/.git/x"), "");
    assert_eq!(two.all(&[]).0, 0);
    assert_eq!(read(&of("b", "p/long.jsonl")), long);
    assert_eq!(read(&of("a", "q/dir/x.jsonl")), "x");
    let time = |home| fs::metadata(of(home, "p/long.jsonl")).unwrap().modified();
    assert_eq!(time("a").unwrap(), time("b").unwrap());

    // It grows there, and a file that is deleted here does not go there.
    write(&of("b", "p/long.jsonl"), &format!("{long}more\n"));
    fs::remove_file(of("a", "q/dir/x.jsonl")).unwrap();
    assert_eq!(two.all(&[]), (0, "claude: 1 files\n".into()));
    assert_eq!(read(&of("a", "p/long.jsonl")), format!("{long}more\n"));
    assert!(of("b", "q/dir/x.jsonl").exists() && !of("a", "q/dir/x.jsonl").exists());
    assert_eq!(two.all(&[]), (0, String::new()));

    // Both start at the same place, and one goes on: the longer one has all.
    write(&of("a", "p/new.jsonl"), "one\ntwo\n");
    write(&of("b", "p/new.jsonl"), "one\n");
    write(&of("a", "p/other.jsonl"), "one\n");
    write(&of("b", "p/other.jsonl"), "one\ntwo\n");
    assert_eq!(two.all(&[]).0, 0);
    for home in ["a", "b"] {
        assert_eq!(read(&of(home, "p/new.jsonl")), "one\ntwo\n");
        assert_eq!(read(&of(home, "p/other.jsonl")), "one\ntwo\n");
    }

    // Both went on: the newer one stays, and the other one is kept.
    assert_eq!(two.all(&[]).0, 0);
    write(&of("a", "p/new.jsonl"), "one\ntwo\nhere\n");
    std::thread::sleep(std::time::Duration::from_millis(20));
    write(&of("b", "p/new.jsonl"), "one\ntwo\nthere\n");
    let (code, text) = two.all(&[]);
    assert_eq!(code, 0);
    let kept = text.split("the other is ").nth(1).unwrap();
    let kept = kept.lines().next().unwrap();
    assert_eq!(read(Path::new(kept)), "one\ntwo\nhere\n");
    assert_eq!(read(&of("a", "p/new.jsonl")), "one\ntwo\nthere\n");
    two.settle();
    assert_eq!(two.all(&[]), (0, String::new()));
}

#[test]
fn a_change_in_the_middle_of_a_large_file_arrives() {
    let two = Two::new("blocks");
    let of = |home: &str| {
        let dir = two.0.join(home).join(".local/state/koppi-sync/agy");
        dir.join("x@a.db")
    };
    let mut data: Vec<u8> = (0..700_000_u32)
        .map(|number| (number % 251) as u8)
        .collect();
    fs::create_dir_all(of("a").parent().unwrap()).unwrap();
    for change in 0..4 {
        match change {
            1 => data[300_000] = 255,
            2 => data.truncate(200_001),
            3 => data.extend([7; 300_000]),
            _ => {}
        }
        fs::write(of("a"), &data).unwrap();
        assert_eq!(two.all(&[]), (0, "agy-copies: 1 files\n".into()));
        assert!(fs::read(of("b")).unwrap() == data, "{change}");
    }
    // Here a deletion goes to the other side.
    fs::remove_file(of("a")).unwrap();
    assert_eq!(two.all(&[]).0, 0);
    assert!(!of("b").exists());
}

#[test]
fn logins_go_to_the_other_computer() {
    let two = Two::new("logins");
    let of = |home: &str, name: &str| two.0.join(home).join(name);
    let pass = ".local/share/finer-pass";
    let ring = format!("{pass}/vaults/personal/keyring.json");
    let op = |name: &str| format!("{pass}/vaults/personal/ops/{name}");
    write(&of("a", &ring), "ring");
    write(&of("a", &op("1.enc")), "1");
    write(&of("a", &op(".tmp-2")), "half");
    write(&of("a", &format!("{pass}/device.json")), "key of a");
    write(&of("a", ".mailbox/google/token.json"), "token");
    fs::set_permissions(
        of("a", ".mailbox/google/token.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert_eq!(two.all(&[]).0, 0);
    assert_eq!(read(&of("b", &ring)), "ring");
    assert_eq!(read(&of("b", &op("1.enc"))), "1");
    assert!(!of("b", &op(".tmp-2")).exists());
    assert!(!of("b", &format!("{pass}/device.json")).exists());
    let token = fs::metadata(of("b", ".mailbox/google/token.json")).unwrap();
    assert_eq!(token.permissions().mode() & 0o777, 0o600);

    // Both write, each its own change.
    write(&of("a", &op("2.enc")), "2");
    write(&of("b", &op("3.enc")), "3");
    assert_eq!(two.all(&[]), (0, "pass: 2 files\n".into()));
    assert_eq!(read(&of("a", &op("3.enc"))), "3");

    // Without its keyring a vault is lost: the newer one does not win.
    write(&of("a", &ring), "ring of a");
    write(&of("b", &ring), "ring of b");
    let (code, text) = two.all(&[]);
    assert!(
        code != 0 && text.contains("Move the wrong one away"),
        "{text}"
    );
    assert_eq!(read(&of("a", &ring)), "ring of a");
    assert_eq!(read(&of("b", &ring)), "ring of b");
    fs::remove_file(of("b", &ring)).unwrap();
    two.settle();
    assert_eq!(read(&of("b", &ring)), "ring of a");
}

/// The program that runs on, and that a test can wait for.
#[cfg(target_os = "linux")]
struct Watch(std::process::Child);

#[cfg(target_os = "linux")]
impl Watch {
    fn start(two: &Two) -> Self {
        let program = Path::new(env!("CARGO_BIN_EXE_osmosis"));
        let path = std::env::var("PATH").unwrap();
        let own = two.0.join("bin");
        let path = format!(
            "{}:{}:{path}",
            own.display(),
            program.parent().unwrap().display()
        );
        let child = Command::new(program)
            .args(["sync", "--watch", "--", "env"])
            .arg(format!("HOME={}", two.0.join("b").display()))
            .env("HOME", two.0.join("a"))
            .env("PATH", path)
            .spawn();
        Self(child.unwrap())
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        for _ in 0..200 {
            // In the middle of a write git finds no commit yet, and the test ends with a panic.
            let done = std::panic::AssertUnwindSafe(&done);
            if std::panic::catch_unwind(done).unwrap_or(false) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("not after 20 seconds: {what}");
    }
}

#[cfg(target_os = "linux")]
impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_change_goes_over_by_itself() {
    let two = Two::new("watch");
    let talk = |home: &str, name: &str| two.0.join(home).join(".claude/projects").join(name);
    write(&talk("a", "p/x.jsonl"), "one\n");
    write(&talk("b", "p/y.jsonl"), "one\n");
    let _watch = Watch::start(&two);
    let has = |path: PathBuf, text: &str| {
        let text = text.to_owned();
        move || fs::read_to_string(&path).is_ok_and(|now| now == text)
    };
    Watch::until("the first run", has(talk("b", "p/x.jsonl"), "one\n"));
    Watch::until("the first run", has(talk("a", "p/y.jsonl"), "one\n"));

    // Both ways, in new directories, and in projects that are new.
    write(&two.a("one"), "a");
    Watch::until("a file", has(two.b("one"), "a"));
    write(&two.b("new/deep/file"), "b");
    Watch::until("a new directory", has(two.a("new/deep/file"), "b"));
    write(&two.b("new/deep/file"), "again");
    Watch::until("a file in it", has(two.a("new/deep/file"), "again"));
    commit(&two.a(""));
    Watch::until("a commit", || state(&two.a("")) == state(&two.b("")));
    new_project(&two.dev("b", "group/fresh"));
    let fresh = |home| two.dev(home, "group/fresh");
    Watch::until("a new project", || {
        fresh("a").join("file").exists() && state(&fresh("a")) == state(&fresh("b"))
    });
    write(&fresh("a").join("file"), "changed");
    Watch::until("a file in it", has(fresh("b").join("file"), "changed"));
    git(
        &two.b(""),
        &["worktree", "add", "-qb", "topic", "../p-topic"],
    );
    let tree = |home| two.dev(home, "p-topic");
    Watch::until("a worktree", || {
        tree("a").join("one").exists() && state(&tree("a")) == state(&tree("b"))
    });

    // Conversations, also those that are new, and with another run in between.
    write(&talk("b", "p/x.jsonl"), "one\ntwo\n");
    Watch::until("a line", has(talk("a", "p/x.jsonl"), "one\ntwo\n"));
    write(&talk("a", "q/deep/z.jsonl"), "new\n");
    Watch::until("a new one", has(talk("b", "q/deep/z.jsonl"), "new\n"));
    write(&talk("a", "p/y.jsonl"), "one\ntwo\n");
    assert_eq!(two.all(&[]).0, 0);
    write(&talk("b", "p/y.jsonl"), "one\ntwo\nthree\n");
    Watch::until(
        "after another run",
        has(talk("a", "p/y.jsonl"), "one\ntwo\nthree\n"),
    );
}

/// Text that does not get much smaller in git.
fn noise(size: usize) -> String {
    let mut seed = 88_172_645_463_325_252_u64;
    let one = |_| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        char::from(b' ' + (seed % 90) as u8)
    };
    (0..size).map(one).collect()
}

/// Files of one content, a link, a program, an empty file and more than one message, both ways.
#[test]
fn a_large_project_goes_in_parts() {
    let two = Two::new("parts");
    let large = noise(9_000_000);
    for (home, name) in [("a", "x"), ("b", "y")] {
        let dir = two.dev(home, name);
        new_project(&dir);
        write(&dir.join("large"), &large);
        commit(&dir);
        write(&dir.join("again"), &large);
        write(&dir.join("empty"), "");
        write(&dir.join("new"), &noise(5_000_000));
        write(&dir.join("run"), "run");
        fs::set_permissions(dir.join("run"), fs::Permissions::from_mode(0o755)).unwrap();
        symlink("large", dir.join("link")).unwrap();
    }
    // A part of a commit from a run that was cut off, and one that nobody wants now.
    let stock = two.0.join("b/.local/state/osmosis/stock");
    write(
        &stock.join(osmosis::apply::name_of(b"x")).join("old"),
        "old",
    );
    let (code, text) = two.all(&[]);
    assert_eq!((code, &text[..]), (0, "x: given\ny: taken from there\n"));
    for name in ["x", "y"] {
        let [a, b] = ["a", "b"].map(|home| two.dev(home, name));
        assert_eq!(state(&a), state(&b));
        assert_eq!(read(&a.join("again")), read(&b.join("again")));
        assert_eq!(
            fs::read_link(a.join("link")).unwrap(),
            fs::read_link(b.join("link")).unwrap()
        );
        for dir in [a, b] {
            assert_eq!(read(&dir.join("large")), large);
            let mode = fs::metadata(dir.join("run")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
            git(&dir, &["fsck", "--strict"]);
        }
    }
    // Nothing stays behind.
    for home in ["a", "b"] {
        for name in ["stock", "given", "new"] {
            let dir = two.0.join(home).join(".local/state/osmosis").join(name);
            let count = fs::read_dir(&dir).map_or(0, |all| all.count());
            assert_eq!(count, 0, "{}", dir.display());
        }
    }
    assert_eq!(two.all(&[]), (0, String::new()));
}

/// Both computers work all the time, and the sync is killed at any moment. Each file has one writer, so there
/// is never a question: at the end the last write of each file is on both, or something was lost.
/// `OSMOSIS_TORTURE` has the seconds for each seed, and `OSMOSIS_SEEDS` how many there are at a time.
#[cfg(target_os = "linux")]
#[test]
fn nothing_is_lost_when_it_is_killed_all_the_time() {
    let number = |name: &str| std::env::var(name).ok().and_then(|text| text.parse().ok());
    let seconds = number("OSMOSIS_TORTURE").unwrap_or(12);
    let first = number("OSMOSIS_FIRST_SEED").unwrap_or(1);
    let count = number("OSMOSIS_SEEDS").unwrap_or(3);
    std::thread::scope(|scope| {
        for seed in first..first + count {
            scope.spawn(move || torture(seed, seconds));
        }
    });
}

#[cfg(target_os = "linux")]
fn dice(mut seed: u64) -> impl FnMut(u64) -> u64 {
    seed = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    move |below| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) % below
    }
}

/// What one computer wrote last: the files of the project, and the conversations.
#[cfg(target_os = "linux")]
type Wrote = std::collections::BTreeMap<PathBuf, Option<String>>;

#[cfg(target_os = "linux")]
fn work(home: &Path, side: &str, seed: u64, end: std::time::Instant) -> Wrote {
    let mut random = dice(seed);
    let mut wrote = Wrote::new();
    let project = home.join("dev/p");
    let mut step = 0;
    while std::time::Instant::now() < end {
        step += 1;
        let number = random(6);
        let name = match random(10) {
            0..6 => format!("dev/p/{side}{number}"),
            6 => format!("dev/p/dir/{side}/deep{number}"),
            7 => format!("dev/q-{side}{number}/file"),
            _ => format!(".claude/projects/talk/{side}{number}.jsonl"),
        };
        let path = home.join(&name);
        let text = format!("{side} {step} {}\n", "x".repeat(random(3000) as usize));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        if name.starts_with('.') {
            let old = wrote.get(Path::new(&name)).cloned().flatten();
            let text = old.unwrap_or_default() + &text;
            write(&path, &text);
            wrote.insert(name.into(), Some(text));
        } else if random(8) == 0 && name.starts_with("dev/p/") {
            let _ = fs::remove_file(&path);
            wrote.insert(name.into(), None);
        } else {
            if random(2) == 0 {
                write(&path, &text);
            } else {
                // As many editors do it.
                let new = path.with_extension("tmp~");
                write(&new, &text);
                fs::rename(&new, &path).unwrap();
            }
            wrote.insert(name.into(), Some(text));
        }
        // Only here: two that commit to one branch are a question.
        if side == "a" && random(12) == 0 {
            for args in [
                &["add", "--all"][..],
                &["commit", "-qm", "x", "--allow-empty"],
            ] {
                // The sync can have the index right now, as another git could.
                let _ = Command::new("git")
                    .args(["-c", "user.name=me", "-c", "user.email=me@localhost"])
                    .arg("-C")
                    .arg(&project)
                    .args(args)
                    .output();
            }
        }
        if side == "b" && random(25) == 0 {
            let branch = format!("b{step}");
            let _ = Command::new("git")
                .arg("-C")
                .arg(&project)
                .args(["branch", &branch])
                .output();
        }
        std::thread::sleep(std::time::Duration::from_millis(random(150)));
    }
    wrote
}

#[cfg(target_os = "linux")]
fn torture(seed: u64, seconds: u64) {
    use std::time::{Duration, Instant};

    let two = Two::new(&format!("torture-{seed}"));
    for home in ["a", "b"] {
        fs::create_dir_all(two.0.join(home).join(".claude/projects")).unwrap();
        let dir = two.0.join(home).join("dev/p");
        write(&dir.join(".git/info/exclude"), "*.tmp~\n");
    }
    let end = Instant::now() + Duration::from_secs(seconds);
    let mut wrote = Wrote::new();
    std::thread::scope(|scope| {
        let hands = ["a", "b"].map(|side| {
            let home = two.0.join(side);
            let seed = seed * 2 + u64::from(side == "b");
            scope.spawn(move || work(&home, side, seed, end))
        });
        let mut random = dice(seed + 1000);
        while Instant::now() < end {
            let watch = Watch::start(&two);
            std::thread::sleep(Duration::from_millis(300 + random(4000)));
            if random(2) == 0 {
                kill_children(watch.0.id());
                std::thread::sleep(Duration::from_millis(random(500)));
            }
        }
        for hand in hands {
            wrote.extend(hand.join().unwrap());
        }
    });

    // Then it has time to come to rest.
    let is_right = |home: &str, name: &Path, text: &Option<String>| {
        fs::read_to_string(two.0.join(home).join(name)).ok() == *text
    };
    let wrong = || {
        let mut all = Vec::new();
        for home in ["a", "b"] {
            for (name, text) in &wrote {
                if !is_right(home, name, text) {
                    all.push(format!("{home}: {}", name.display()));
                }
            }
        }
        all
    };
    let mut last = String::new();
    for _ in 0..12 {
        last = two.all(&[]).1;
        if wrong().is_empty() && last.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let problems = wrong();
    assert!(problems.is_empty(), "seed {seed}: {problems:#?}\n{last}");
    assert_eq!(last, "", "seed {seed}");
    // What is only staged stays on its computer.
    for dir in [two.a(""), two.b("")] {
        git(&dir, &["reset", "-q"]);
    }
    two.is_same();
}

#[cfg(target_os = "linux")]
fn kill_children(parent: u32) {
    for entry in fs::read_dir("/proc").unwrap().flatten() {
        let stat = fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
        let fields = stat.rsplit(") ").next().unwrap_or_default();
        if fields.split(' ').nth(1) == Some(&parent.to_string()) {
            let id = entry.file_name();
            let _ = Command::new("kill").arg("-9").arg(id).status();
        }
    }
}

/// After both wrote to one conversation it is settled: what comes next is a change like others.
#[test]
fn a_conversation_that_both_wrote_is_settled_once() {
    let two = Two::new("settled");
    let talk = |home: &str| two.0.join(home).join(".claude/projects/p/x.jsonl");
    write(&talk("a"), "one\n");
    two.all(&[]);
    write(&talk("a"), "one\nfrom a\n");
    write(&talk("b"), "one\nfrom b, longer\n");
    assert!(two.all(&[]).1.contains("changed on both"));
    let now = read(&talk("a"));
    assert_eq!(read(&talk("b")), now);
    for number in 0..3 {
        write(&talk("a"), &format!("{now}other text {number}\n"));
        assert_eq!(two.all(&[]), (0, "claude: 1 files\n".into()));
        assert_eq!(read(&talk("a")), read(&talk("b")));
    }
}

/// It is not in the list of files of its computer, so nobody would see that it is replaced.
#[test]
fn a_file_that_git_ignores_there_is_not_overwritten() {
    let two = Two::new("ignored");
    write(&two.a(".gitignore"), "*.log\n");
    assert_eq!(two.sync(&[]).0, 0);
    write(&two.a("x.log"), "from a");
    write(&two.b("x.log"), "from b");
    write(&two.a(".gitignore"), "");
    let (code, text) = two.sync(&[]);
    assert_eq!(code, 1);
    assert!(text.contains("git ignores another x.log here"), "{text}");
    assert_eq!(read(&two.a("x.log")), "from a");
    assert_eq!(read(&two.b("x.log")), "from b");
    fs::remove_file(two.b("x.log")).unwrap();
    assert_eq!(two.sync(&[]), (0, "p: given\n".into()));
    assert_eq!(read(&two.b("x.log")), "from a");
    two.is_same();
}

/// Its history begins later. New commits go over, and also the old ones when somebody gets them.
#[test]
fn a_shallow_clone_is_synced() {
    let two = Two::new("shallow");
    let server = two.0.join("server");
    new_project(&server);
    for text in ["2", "3", "4"] {
        write(&server.join("file"), text);
        commit(&server);
    }
    let from = format!("file://{}", server.display());
    git(&two.dev("a", ""), &["clone", "-q", "--depth=2", &from, "x"]);
    let [a, b] = ["a", "b"].map(|home| two.dev(home, "x"));
    let is_same = || {
        assert_eq!(state(&a), state(&b));
        let count = |dir| git(dir, &["rev-list", "--count", "HEAD"]);
        assert_eq!(count(&a), count(&b));
        git(&b, &["fsck", "--strict"]);
        assert_eq!(two.all(&[]), (0, String::new()));
        count(&a)
    };
    assert_eq!(two.all(&[]), (0, "x: given\n".into()));
    assert_eq!(is_same(), "2\n");
    write(&b.join("new"), "x");
    commit(&b);
    assert_eq!(two.all(&[]), (0, "x: taken from there\n".into()));
    assert_eq!(is_same(), "3\n");
    git(&b, &["fetch", "-q", "--unshallow"]);
    assert_eq!(two.all(&[]), (0, "x: taken from there\n".into()));
    let count = is_same();
    assert!(count.trim().parse::<u32>().unwrap() > 4, "{count}");
    assert!(!a.join(".git/shallow").exists());
    git(&a, &["fetch", "-q", "--depth=1"]);
    assert_eq!(two.all(&[]), (0, "x: given\n".into()));
    is_same();
}

/// git must not get the rest from the server for the sync.
#[test]
fn a_clone_without_all_files_stays_as_it_is() {
    let two = Two::new("filter");
    let server = two.0.join("server");
    new_project(&server);
    write(&server.join("file"), "second");
    commit(&server);
    git(&server, &["config", "uploadpack.allowFilter", "true"]);
    let from = format!("file://{}", server.display());
    git(
        &two.dev("a", ""),
        &["clone", "-q", "--filter=blob:none", &from, "x"],
    );
    let packs = || {
        fs::read_dir(two.dev("a", "x/.git/objects/pack"))
            .unwrap()
            .count()
    };
    let before = packs();
    let (code, text) = two.all(&[]);
    assert_eq!(code, 1);
    assert!(
        text.contains("x: here: has only a part of the files"),
        "{text}"
    );
    assert_eq!(packs(), before);
    assert!(!two.dev("b", "x").exists());
}

/// A note never, and a question once, also when the program starts again.
#[cfg(target_os = "linux")]
#[test]
fn it_does_not_say_the_same_again() {
    let two = Two::new("quiet");
    new_project(&two.dev("a", "part"));
    write(&two.dev("a", "part/file"), "x");
    commit(&two.dev("a", "part"));
    git(
        &two.dev("a", "part"),
        &["config", "uploadpack.allowFilter", "true"],
    );
    let from = format!("file://{}", two.dev("a", "part").display());
    git(
        &two.dev("a", ""),
        &["clone", "-q", "--filter=blob:none", &from, "short"],
    );
    for home in ["a", "b"] {
        write(&two.dev(home, "p/one"), home);
    }
    // In the place of the program that shows a notification.
    let said = two.0.join("said");
    let program = two.0.join("bin/notify-send");
    write(
        &program,
        &format!("#!/bin/sh\necho \"$@\" >> {}\n", said.display()),
    );
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let problems = two.0.join("a/.local/state/osmosis/problems");
    let both = || {
        let text = fs::read_to_string(&problems).unwrap_or_default();
        text.contains("p: changed on both") && text.contains("short: here: has only a part of")
    };
    for _ in 0..2 {
        let _watch = Watch::start(&two);
        Watch::until("both problems", both);
        std::thread::sleep(std::time::Duration::from_secs(3));
        assert!(both());
    }
    let said = read(&said);
    assert_eq!(said.matches("p: changed on both").count(), 1, "{said}");
    assert!(!said.contains("short"), "{said}");
}

/// What a person writes now does not wait for a project of many megabytes.
#[cfg(target_os = "linux")]
#[test]
fn small_changes_go_past_a_large_project() {
    let two = Two::new("past");
    let large = two.dev("a", "large");
    new_project(&large);
    write(&large.join("data"), &noise(24_000_000));
    let talk = |home: &str| two.0.join(home).join(".claude/projects/p/x.jsonl");
    write(&talk("a").with_file_name("old"), "old");
    let _watch = Watch::start(&two);
    let stock = two.0.join("b/.local/state/osmosis/stock");
    let is_there = |path: PathBuf| move || path.exists();
    Watch::until("the large one on its way", || {
        fs::read_dir(&stock).is_ok_and(|all| all.count() > 0)
    });
    write(&two.a("one"), "now");
    write(&talk("a"), "now");
    Watch::until("a file", || read(&two.b("one")) == "now");
    Watch::until("a conversation", is_there(talk("b")));
    assert!(
        !two.dev("b", "large/data").exists(),
        "the large one was faster"
    );

    // The monitor sees it.
    let (code, text) = two.run(&["monitor"]);
    assert_eq!(code, 0, "{text}");
    for part in ["large", " of 24 MB", "conversations of claude", "osmosis"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    Watch::until("the large one", is_there(two.dev("b", "large/data")));
}

/// Any work, in any order, on both computers: afterwards both have the same, and `git` finds no fault.
#[test]
fn a_long_history_stays_whole() {
    std::thread::scope(|scope| {
        for seed in [7, 11, 13, 17] {
            scope.spawn(move || history(seed));
        }
    });
}

fn history(seed: u64) {
    let two = Two::new(&format!("history-{seed}"));
    let mut seed = seed;
    let mut random = |below: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % below
    };
    let mut stops = 0;
    for step in 0..120 {
        let dir = if random(2) == 0 { two.a("") } else { two.b("") };
        let name = ["one", "two", "dir/x", "dir", ".env", "build/y"][random(6) as usize];
        let path = dir.join(name);
        match random(8) {
            0..=2 => {
                if path.is_dir() {
                    fs::remove_dir_all(&path).unwrap();
                }
                if path.parent().unwrap().is_file() {
                    fs::remove_file(path.parent().unwrap()).unwrap();
                }
                write(&path, &format!("step {step}"));
            }
            3 => {
                let _ = fs::remove_file(&path);
            }
            4 => {
                git(&dir, &["add", "--all"]);
                git(&dir, &["commit", "-qm", "step", "--allow-empty"]);
            }
            5 => {
                let name = format!("b{}", random(3));
                git(
                    &dir,
                    &["branch", "-f", &name, "HEAD~0"].map(|each| {
                        // The one that is checked out cannot move.
                        let now = git(&dir, &["symbolic-ref", "--short", "HEAD"]);
                        if each == name && now.trim() == name {
                            "other"
                        } else {
                            each
                        }
                    }),
                );
            }
            6 => {
                let name = format!("b{}", random(3));
                git(&dir, &["switch", "-qC", &name]);
            }
            _ => {
                if two.sync(&[]).0 != 0 {
                    stops += 1;
                    let side = ["here", "there"][random(2) as usize];
                    let (code, text) = two.sync(&["--use", side]);
                    assert_eq!(code, 0, "step {step}: {text}");
                }
                two.is_same();
            }
        }
    }
    assert!(stops > 0);
}
