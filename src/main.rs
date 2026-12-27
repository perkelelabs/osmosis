//! `osmosis keep`: a version of each git project as it is now, with what is not committed.
//! See docs/keep.md. `osmosis compare`: what differs between two computers. See docs/compare.md.
//! `osmosis sync`: makes a project the same on both. See docs/sync.md.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use osmosis::compare::{Bytes, Difference, Side, State, differences, questions};
use osmosis::sync::Use;
use osmosis::{Kept, find, keep, keep_changed, relation, scan};

mod monitor;
mod run;

const HELP: &str = "\
osmosis keep [--quiet] [DIR...]   keep the state of each git project below DIR (~/dev)
osmosis unkept [DIR]              list the directories in DIR that are in no git project
osmosis compare [--all] [DIR] -- COMMAND...
                                 list what differs between DIR and ~/dev of another computer, where
                                 COMMAND starts a program, such as: ssh box, or koppi run main --
                                 (--all: each file). Writes nothing; ends with 1 on a difference
osmosis sync [PROJECT...] -- COMMAND...
                                 make all projects in ~/dev and the conversations of the agents the same
                                 here and there. With PROJECT: only these
            --use here|there     which side counts for one PROJECT that changed on both
            --conversations      the conversations too, with a PROJECT
            --dry-run            only say what it would do
            --watch              run on, and do each change within seconds
            --timer              quiet; shows a notification when something needs a person
osmosis status                    what needs a person, and when the other computer answered last
osmosis monitor                   the same and all that goes on, live. q ends it
osmosis undo PROJECT              bring back what the last sync replaced here
osmosis state [DIR], osmosis hash [DIR], osmosis serve
                                 what compare and sync start on the other computer";

fn main() -> ExitCode {
    osmosis::thrifty();
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_default();
    let (mut quiet, mut all) = (false, false);
    let (mut is_timer, mut conversations, mut is_dry) = (false, false, false);
    let mut is_watch = false;
    let mut choice = None;
    let mut other = Vec::new();
    let mut dirs = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--quiet" => quiet = true,
            "--all" => all = true,
            "--dry-run" if command == "sync" => is_dry = true,
            "--watch" if command == "sync" => is_watch = true,
            "--timer" if command == "sync" => is_timer = true,
            "--conversations" if command == "sync" => conversations = true,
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
        #[cfg(target_os = "linux")]
        "sync" if is_watch && !other.is_empty() && dirs.is_empty() => {
            return result(run::watch(&other));
        }
        "sync" if !is_watch && !other.is_empty() && (choice.is_none() || dirs.len() == 1) => {
            let what = run::What {
                conversations: conversations || dirs.is_empty(),
                names: dirs
                    .into_iter()
                    .map(|dir| dir.into_os_string().into_vec())
                    .collect(),
                choice,
                is_timer,
                is_dry,
            };
            return result(run::sync(what, &other));
        }
        "undo" if dirs.len() == 1 => return result(run::undo(dirs[0].as_os_str().as_bytes())),
        "serve" if dirs.is_empty() => return result(run::serve()),
        "status" if dirs.is_empty() => return result(run::status()),
        "monitor" if dirs.is_empty() => return result(run::monitor()),
        "sync" | "undo" | "serve" | "status" | "monitor" => {
            eprintln!("{HELP}");
            return ExitCode::from(2);
        }
        _ => {}
    }
    if dirs.is_empty() {
        let Some(home) = std::env::home_dir() else {
            eprintln!("osmosis: there is no home directory");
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
        eprintln!("osmosis: {error}");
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
        .args(["osmosis", command])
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
        Err(format!("`osmosis {command}` failed on the other computer"))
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
    let host = osmosis::host();
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| Some(std::env::home_dir()?.join(".cache")));
    let seen = cache.map(|dir| dir.join("osmosis/keep"));
    let mut failed = 0;
    let (mut new, mut same) = (0, 0);
    for project in dirs.iter().flat_map(|dir| find(dir).projects) {
        let kept = match &seen {
            Some(seen) => keep_changed(&project, &host, seen),
            None => keep(&project, &host),
        };
        match kept {
            Ok(Kept::Same) => same += 1,
            Ok(Kept::New { commit, left_out }) => {
                new += 1;
                if !quiet {
                    println!("{} {}", &commit[..12.min(commit.len())], project.display());
                    for file in left_out {
                        println!(
                            "             not kept, too large or a project without a commit: {file}"
                        );
                    }
                }
            }
            Err(error) => {
                failed += 1;
                eprintln!("osmosis: {}: {error}", project.display());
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
