//! `tandem keep`: a version of each git project as it is now, with what is not committed.
//! See docs/keep.md.

use std::path::PathBuf;
use std::process::ExitCode;

use tandem::{Kept, find, keep, keep_changed};

const HELP: &str = "\
tandem keep [--quiet] [DIR...]   keep the state of each git project below DIR (~/dev)
tandem unkept [DIR]              list the directories in DIR that are in no git project";

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_default();
    let mut quiet = false;
    let mut dirs = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--quiet" => quiet = true,
            _ if arg.starts_with('-') => {
                eprintln!("{HELP}");
                return ExitCode::from(2);
            }
            _ => dirs.push(PathBuf::from(arg)),
        }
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
        _ => {
            eprintln!("{HELP}");
            ExitCode::from(2)
        }
    }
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
