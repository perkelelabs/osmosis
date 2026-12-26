//! `tandem keep`: a version of each git project as it is now, with what is not committed.
//! See docs/keep.md. `tandem compare`: what differs between two computers. See docs/compare.md.
//! `tandem sync`: makes a project the same on both. See docs/sync.md.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use tandem::compare::{Bytes, Difference, Side, State, differences, questions};
use tandem::sync::{Plan, Snapshot, Use, Why, is_safe, pack, plan, unpack};
use tandem::{Kept, apply, find, keep, keep_changed, relation, scan};

const HELP: &str = "\
tandem keep [--quiet] [DIR...]   keep the state of each git project below DIR (~/dev)
tandem unkept [DIR]              list the directories in DIR that are in no git project
tandem compare [--all] [DIR] -- COMMAND...
                                 list what differs between DIR and ~/dev of another computer, where
                                 COMMAND starts a program, such as: ssh box, or koppi run main --
                                 (--all: each file). Writes nothing; ends with 1 on a difference
tandem sync [--use here|there] [PROJECT...] -- COMMAND...
                                 make projects below ~/dev the same here and there. One that changed on
                                 both stops, until --use says which side counts. Without PROJECT:
                                 those in ~/.config/tandem/projects, for a timer
tandem undo PROJECT              bring back what the last sync replaced here
tandem state [DIR], tandem hash [DIR], tandem serve
                                 what compare and sync start on the other computer";

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_default();
    let (mut quiet, mut all) = (false, false);
    let mut choice = None;
    let mut other = Vec::new();
    let mut dirs = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--quiet" => quiet = true,
            "--all" => all = true,
            "--use" if command == "sync" => {
                choice = match args.next().as_deref() {
                    Some("here") => Some(Use::Here),
                    Some("there") => Some(Use::There),
                    _ => {
                        eprintln!("{HELP}");
                        return ExitCode::from(2);
                    }
                }
            }
            "--" => other.extend(args.by_ref()),
            _ if arg.starts_with('-') => {
                eprintln!("{HELP}");
                return ExitCode::from(2);
            }
            _ => dirs.push(PathBuf::from(arg)),
        }
    }
    match command.as_str() {
        "sync" if !other.is_empty() && (choice.is_none() || dirs.len() == 1) => {
            return result(run_sync(&dirs, &other, choice));
        }
        "undo" if dirs.len() == 1 => return result(run_undo(&dirs[0])),
        "serve" if dirs.is_empty() => return result(run_serve()),
        "sync" | "undo" | "serve" => {
            eprintln!("{HELP}");
            return ExitCode::from(2);
        }
        _ => {}
    }
    if dirs.is_empty() {
        let Some(home) = std::env::home_dir() else {
            eprintln!("tandem: there is no home directory");
            return ExitCode::FAILURE;
        };
        dirs.push(home.join("dev"));
    }
    match command.as_str() {
        "keep" => run_keep(&dirs, quiet),
        "unkept" => {
            for dir in &dirs {
                for path in find(dir).without {
                    println!("{}", path.display());
                }
            }
            ExitCode::SUCCESS
        }
        "compare" if dirs.len() == 1 && !other.is_empty() => {
            result(run_compare(&dirs[0], &other, all))
        }
        "state" if dirs.len() == 1 => result(run_state(&dirs[0])),
        "hash" if dirs.len() == 1 => result(run_hash(&dirs[0])),
        _ => {
            eprintln!("{HELP}");
            ExitCode::from(2)
        }
    }
}

fn result(done: Result<ExitCode, String>) -> ExitCode {
    done.unwrap_or_else(|error| {
        eprintln!("tandem: {error}");
        ExitCode::from(2)
    })
}

fn put(data: &[u8]) -> Result<ExitCode, String> {
    let done = std::io::stdout().write_all(data);
    done.map_err(|error| error.to_string())?;
    Ok(ExitCode::SUCCESS)
}

fn run_state(root: &Path) -> Result<ExitCode, String> {
    put(&scan::state(root)?.write())
}

/// Paths in, hashes out, each with a zero byte at its end.
fn run_hash(root: &Path) -> Result<ExitCode, String> {
    let mut names = Vec::new();
    let read = std::io::stdin().read_to_end(&mut names);
    read.map_err(|error| error.to_string())?;
    put(&joined(&scan::hashes(root, &split(&names))))
}

fn split(data: &[u8]) -> Vec<Bytes> {
    let mut all: Vec<_> = data.split(|byte| *byte == 0).map(<[u8]>::to_vec).collect();
    all.pop();
    all
}

fn joined(fields: &[Bytes]) -> Bytes {
    fields
        .iter()
        .flat_map(|each| [each, &[0][..]].concat())
        .collect()
}

fn start(other: &[String], command: &str, input: &[u8]) -> Result<Bytes, String> {
    let error = |error: std::io::Error| format!("{}: {error}", other[0]);
    let mut child = Command::new(&other[0])
        .args(&other[1..])
        .args(["tandem", command])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(error)?;
    // The other side reads all before it answers.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input);
    }
    let out = child.wait_with_output().map_err(error)?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!("`tandem {command}` failed on the other computer"))
    }
}

fn run_compare(root: &Path, other: &[String], all: bool) -> Result<ExitCode, String> {
    let (here, there) = std::thread::scope(|scope| {
        let there = scope.spawn(|| State::read(&start(other, "state", b"")?));
        let here = scan::state(root);
        let there = there.join().unwrap_or(Err("the thread failed".into()));
        Ok::<_, String>((here?, there?))
    })?;
    let questions = Vec::from_iter(questions(&here, &there));
    let path = |(unit, file): &(Bytes, Bytes)| {
        if unit.is_empty() {
            file.clone()
        } else {
            [unit, file].map(Vec::as_slice).join(&b'/')
        }
    };
    let names: Vec<_> = questions.iter().map(path).collect();
    let mut hashes = BTreeMap::new();
    if !names.is_empty() {
        let (a, b) = std::thread::scope(|scope| {
            let there = scope.spawn(|| start(other, "hash", &joined(&names)));
            let here = scan::hashes(root, &names);
            (
                here,
                there.join().unwrap_or(Err("the thread failed".into())),
            )
        });
        let b = split(&b?);
        if b.len() != names.len() {
            return Err("the other computer did not answer for each file".into());
        }
        hashes.extend(questions.into_iter().zip(a.into_iter().zip(b)));
    }
    let found = differences(&here, &there, &hashes);
    report(root, &here, &there, &found, all);
    Ok(if found.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// A name can have characters that change the terminal.
fn text(name: &[u8]) -> String {
    let name = String::from_utf8_lossy(name);
    let safe = |c: char| if c.is_control() { '?' } else { c };
    name.chars().map(safe).collect()
}

fn report(
    root: &Path,
    here: &State,
    there: &State,
    found: &BTreeMap<Bytes, Difference>,
    all: bool,
) {
    let name = |path: &Bytes| match text(path) {
        name if name.is_empty() => "(files in the root)".to_owned(),
        name => name,
    };
    for (what, only) in [
        ("only here", Difference::OnlyHere),
        ("only there", Difference::OnlyThere),
        ("not compared", Difference::NotCompared),
    ] {
        let names: Vec<_> = found.iter().filter(|(_, each)| **each == only).collect();
        if !names.is_empty() {
            println!("{what}: {}", names.len());
            for (path, _) in names {
                println!("  {}", name(path));
            }
        }
    }
    for (path, each) in found {
        let Difference::Both {
            branch,
            refs,
            files,
        } = each
        else {
            continue;
        };
        println!("{}", name(path));
        if let Some((a, b)) = branch {
            let of = |name: &Bytes| match text(name) {
                name if name.is_empty() => "no branch".to_owned(),
                name => name.trim_start_matches("refs/heads/").to_owned(),
            };
            println!("  on {} here, on {} there", of(a), of(b));
        }
        for (name, a, b) in refs {
            let project = root.join(String::from_utf8_lossy(path).as_ref());
            println!("  {}: {}", text(name), relation(&project, a, b));
        }
        let shown = if all { files.len() } else { 5 };
        for (name, side) in files.iter().take(shown) {
            let side = match side {
                Side::OnlyHere => "only here",
                Side::OnlyThere => "only there",
                Side::Differs => "differs",
                Side::Unknown => "cannot be read",
            };
            println!("  {side}: {}", text(name));
        }
        if files.len() > shown {
            println!("  and {} files more", files.len() - shown);
        }
    }
    let mut notes = 0;
    for (state, side) in [(here, "here"), (there, "there")] {
        for (path, unit) in &state.units {
            notes += unit.notes.len();
            for note in unit.notes.iter().filter(|_| all) {
                println!("note, {side}: {}: {}", name(path), text(note));
            }
        }
    }
    if notes > 0 && !all {
        println!("{notes} notes on what was not looked at: --all");
    }
    let both = here
        .units
        .keys()
        .filter(|path| there.units.contains_key(*path));
    let both = both.count();
    let differ = found
        .values()
        .filter(|each| matches!(each, Difference::Both { .. }));
    println!(
        "{both} on both computers, {} of them differ",
        differ.count()
    );
}

fn run_keep(dirs: &[PathBuf], quiet: bool) -> ExitCode {
    let host = tandem::host();
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| Some(std::env::home_dir()?.join(".cache")));
    let seen = cache.map(|dir| dir.join("tandem/keep"));
    let mut failed = 0;
    let (mut new, mut same) = (0, 0);
    for project in dirs.iter().flat_map(|dir| find(dir).projects) {
        let kept = match &seen {
            Some(seen) => keep_changed(&project, &host, seen),
            None => keep(&project, &host),
        };
        match kept {
            Ok(Kept::Same) => same += 1,
            Ok(Kept::New { commit, large }) => {
                new += 1;
                if !quiet {
                    println!("{} {}", &commit[..12.min(commit.len())], project.display());
                    for file in large {
                        println!("             too large, not kept: {file}");
                    }
                }
            }
            Err(error) => {
                failed += 1;
                eprintln!("tandem: {}: {error}", project.display());
            }
        }
    }
    if !quiet {
        println!("{new} kept, {same} without a change, {failed} failed");
    }
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

struct Places {
    dev: PathBuf,
    state: PathBuf,
    projects: PathBuf,
}

fn places() -> Result<Places, String> {
    let home = std::env::home_dir().ok_or("there is no home directory")?;
    Ok(Places {
        dev: home.join("dev"),
        state: home.join(".local/state/tandem"),
        projects: home.join(".config/tandem/projects"),
    })
}

fn project(places: &Places, name: &[u8]) -> Result<PathBuf, String> {
    if !is_safe(name) {
        return Err(format!("not a path below ~/dev: {}", text(name)));
    }
    let path = places.dev.join(std::ffi::OsStr::from_bytes(name));
    if !path.is_dir() {
        return Err("the project is not there. Copy it first".into());
    }
    Ok(path)
}

/// One question on standard input, one answer on standard output.
fn run_serve() -> Result<ExitCode, String> {
    let mut question = Vec::new();
    let read = std::io::stdin().read_to_end(&mut question);
    read.map_err(|error| error.to_string())?;
    put(&match answer(&question) {
        Ok(data) => pack(&[b"ok", &data]),
        Err(error) => pack(&[b"error", error.as_bytes()]),
    })
}

fn answer(question: &[u8]) -> Result<Bytes, String> {
    let places = places()?;
    let parts = unpack(question)?;
    let [what, name, rest @ ..] = &parts[..] else {
        return Err("the question is cut off".into());
    };
    let project = project(&places, name)?;
    let _lock = apply::lock(&places.state, &project)?;
    match (*what, rest) {
        (b"snapshot", []) => Ok(apply::snapshot(&project)?.write()),
        (b"give", [there]) => apply::give(&project, &Snapshot::read(there)?),
        (b"take", [before, given]) => {
            let before = String::from_utf8_lossy(before);
            apply::take(&project, &before, given, &places.state)?;
            Ok(Bytes::new())
        }
        _ => Err("the tandem on the other computer does not know the question".into()),
    }
}

enum Failed {
    /// The other computer did not answer at all.
    Away(String),
    There(String),
}

fn ask(other: &[String], question: &[&[u8]]) -> Result<Bytes, Failed> {
    let answer = start(other, "serve", &pack(question)).map_err(Failed::Away)?;
    match unpack(&answer).as_deref() {
        Ok([b"ok", data]) => Ok(data.to_vec()),
        Ok([b"error", error]) => Err(Failed::There(format!("there: {}", text(error)))),
        _ => Err(Failed::Away(
            "the other computer gave a wrong answer".into(),
        )),
    }
}

/// What was done, or why nothing was.
fn sync_one(
    places: &Places,
    name: &[u8],
    other: &[String],
    choice: Option<Use>,
) -> Result<&'static str, Failed> {
    let mine = Failed::There;
    let project = project(places, name).map_err(mine)?;
    let _lock = apply::lock(&places.state, &project).map_err(mine)?;
    let there = ask(other, &[b"snapshot", name])?;
    let there = Snapshot::read(&there).map_err(mine)?;
    let here = apply::snapshot(&project).map_err(|error| mine(format!("here: {error}")))?;

    let dir = places.state.join("base");
    let about = [other.join(" ").as_bytes(), name].join(&0);
    let path = dir.join(apply::name_of(&about));
    let base = std::fs::read_to_string(&path).ok();
    let (done, new) = match plan(base.as_deref(), &here, &there, choice) {
        Plan::Same if base == Some(here.hash()) => return Ok("the same"),
        Plan::Same => ("the same", &here),
        Plan::Take => {
            let given = ask(other, &[b"give", name, &here.write()])?;
            apply::take(&project, &here.hash(), &given, &places.state).map_err(mine)?;
            // The other side can have changed since the plan: what came is what counts.
            let now = apply::snapshot(&project).map_err(mine)?;
            save(&dir, &path, &now.hash()).map_err(mine)?;
            return Ok("taken from there");
        }
        Plan::Give => {
            let given = apply::give(&project, &there).map_err(mine)?;
            let sent = unpack(&given).and_then(|parts| Snapshot::read(parts[0]));
            let before = there.hash();
            ask(other, &[b"take", name, before.as_bytes(), &given])?;
            save(&dir, &path, &sent.map_err(mine)?.hash()).map_err(mine)?;
            return Ok("given");
        }
        Plan::Stop(why) => {
            return Err(mine(
                match why {
                    Why::Both => "changed on both computers",
                    Why::Never => "differs, and was never the same",
                    Why::Deletes => "more than half of the files would be deleted",
                }
                .to_owned()
                    + ". Nothing was written. `tandem compare` shows the difference, --use here or \
                       --use there decides",
            ));
        }
    };
    save(&dir, &path, &new.hash()).map_err(mine)?;
    Ok(done)
}

fn save(dir: &Path, path: &Path, hash: &str) -> Result<(), String> {
    let new = path.with_extension("new");
    std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&new, hash))
        .and_then(|()| std::fs::rename(&new, path))
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn run_sync(names: &[PathBuf], other: &[String], choice: Option<Use>) -> Result<ExitCode, String> {
    let places = places()?;
    let is_timer = names.is_empty();
    let mut names: Vec<_> = names
        .iter()
        .map(|name| name.clone().into_os_string().into_vec())
        .collect();
    if is_timer {
        let list = std::fs::read(&places.projects)
            .map_err(|error| format!("{}: {error}", places.projects.display()))?;
        let lines = list.split(|byte| *byte == b'\n').map(<[u8]>::trim_ascii);
        let lines = lines.filter(|line| !line.is_empty() && !line.starts_with(b"#"));
        names = lines.map(<[u8]>::to_vec).collect();
    }
    let mut problems = Vec::new();
    let reached = places.state.join("reached");
    for name in &names {
        match sync_one(&places, name, other, choice) {
            Ok("the same") if is_timer => {}
            Ok(done) => println!("{}: {done}", text(name)),
            Err(Failed::There(error)) => problems.push(format!("{}: {error}", text(name))),
            Err(Failed::Away(error)) => {
                // A laptop is often without a network. Only a long time is a problem.
                let last = std::fs::metadata(&reached).and_then(|about| about.modified());
                let is_new = last
                    .ok()
                    .and_then(|time| time.elapsed().ok())
                    .is_some_and(|time| time.as_secs() < 60 * 60);
                if is_timer && is_new {
                    return Ok(ExitCode::SUCCESS);
                }
                // Without the text of the error: it can change each time.
                eprintln!("tandem: {error}");
                problems.push("the other computer does not answer".to_owned());
                break;
            }
        }
        let _ = std::fs::write(&reached, "");
    }
    let problems = problems.join("\n");
    for line in problems.lines() {
        eprintln!("tandem: {line}");
    }
    if is_timer {
        tell(&places, &problems);
    }
    Ok(if problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Each problem once, not at each run of the timer.
fn tell(places: &Places, problems: &str) {
    let path = places.state.join("said");
    if std::fs::read_to_string(&path).unwrap_or_default() == problems {
        return;
    }
    let _ = std::fs::write(&path, problems);
    if !problems.is_empty() {
        let _ = Command::new("notify-send")
            .args(["--app-name=tandem", "--", "Sync stopped", problems])
            .status();
    }
}

fn run_undo(name: &Path) -> Result<ExitCode, String> {
    let places = places()?;
    let project = project(&places, name.as_os_str().as_bytes())?;
    let _lock = apply::lock(&places.state, &project)?;
    apply::undo(&project, &places.state)?;
    println!("{}: as before the last sync", name.display());
    Ok(ExitCode::SUCCESS)
}
