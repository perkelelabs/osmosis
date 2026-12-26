use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Two(PathBuf);

impl Two {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("osmosis-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a/dev")).unwrap();
        fs::create_dir_all(dir.join("b/dev")).unwrap();
        Self(dir)
    }

    fn a(&self, path: &str) -> PathBuf {
        self.0.join("a/dev").join(path)
    }

    fn b(&self, path: &str) -> PathBuf {
        self.0.join("b/dev").join(path)
    }

    /// Makes b the same as a, as Syncthing does.
    fn sync(&self) {
        fs::remove_dir_all(self.b("")).unwrap();
        let done = Command::new("cp")
            .arg("-a")
            .args([self.a(""), self.0.join("b/dev")])
            .status();
        assert!(done.unwrap().success());
    }

    fn compare(&self) -> (i32, String) {
        let program = Path::new(env!("CARGO_BIN_EXE_osmosis"));
        let path = std::env::var("PATH").unwrap();
        let path = format!("{}:{path}", program.parent().unwrap().display());
        let out: Output = Command::new(program)
            .args(["compare", "--all", "--", "env"])
            .arg(format!("HOME={}", self.0.join("b").display()))
            .env("HOME", self.0.join("a"))
            .env("PATH", path)
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(error, "", "{text}");
        (out.status.code().unwrap(), text)
    }
}

impl Drop for Two {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) {
    let done = Command::new("git")
        .args(["-c", "user.name=me", "-c", "user.email=me@localhost", "-C"])
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "git {args:?}: {error}");
}

fn project(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    fs::write(dir.join(".gitignore"), ".env\nbuild\n").unwrap();
    fs::write(dir.join("file"), "one").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "one"]);
}

#[test]
fn the_same_projects_do_not_differ() {
    let two = Two::new("same");
    project(&two.a("group/p"));
    fs::write(two.a("group/p/file"), "changed").unwrap();
    fs::write(two.a("group/p/.env"), "secret").unwrap();
    fs::write(two.a("loose"), "loose").unwrap();
    fs::create_dir(two.a("notes")).unwrap();
    fs::write(two.a("notes/n"), "n").unwrap();
    two.sync();
    // What git ignores and what is built stays on its computer.
    fs::create_dir(two.a("group/p/build")).unwrap();
    fs::write(two.a("group/p/build/x"), "x").unwrap();
    // The same content with another time.
    fs::write(two.b("notes/n"), "n").unwrap();
    fs::write(two.b("group/p/file"), "changed").unwrap();
    let index = fs::read(two.a("group/p/.git/index")).unwrap();
    let (code, text) = two.compare();
    assert_eq!((code, text.lines().count()), (0, 1), "{text}");
    assert!(text.starts_with("3 on both computers, 0 "), "{text}");
    assert_eq!(fs::read(two.a("group/p/.git/index")).unwrap(), index);
}

#[test]
fn differences_are_listed() {
    let two = Two::new("differ");
    for name in ["newer", "split", "files", "here"] {
        project(&two.a(name));
    }
    two.sync();
    fs::remove_dir_all(two.b("here")).unwrap();
    git(
        &two.a("newer"),
        &["commit", "-q", "--allow-empty", "-m", "two"],
    );
    git(
        &two.a("split"),
        &["commit", "-q", "--allow-empty", "-m", "a"],
    );
    git(
        &two.b("split"),
        &["commit", "-q", "--allow-empty", "-m", "b"],
    );
    fs::write(two.a("files/file"), "a").unwrap();
    fs::write(two.a("files/.env"), "a").unwrap();
    fs::write(two.b("files/new"), "b").unwrap();
    fs::create_dir(two.b("notes")).unwrap();
    fs::write(two.b("notes/\u{1b}[31mn"), "n").unwrap();
    let (code, text) = two.compare();
    assert_eq!(code, 1, "{text}");
    for line in [
        "only here: 1\n  here\n",
        "only there: 1\n  notes\n",
        "files\n  only here: .env\n  differs: file\n  only there: new\n",
        "split\n  HEAD: differs, and the commit from there is not here\n",
        "3 on both computers, 3 of them differ\n",
    ] {
        assert!(text.contains(line), "{line:?} is not in:\n{text}");
    }
    assert!(!text.contains('\u{1b}'));
}

#[test]
fn a_failure_there_is_not_an_empty_computer() {
    let two = Two::new("fail");
    project(&two.a("p"));
    let program = env!("CARGO_BIN_EXE_osmosis");
    for other in [&["false"][..], &["echo"], &["true"], &["/none"]] {
        let out = Command::new(program)
            .args(["compare", "--"])
            .args(other)
            .env("HOME", two.0.join("a"))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{other:?}");
        assert!(out.stdout.is_empty());
    }
}
