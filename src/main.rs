//! `tandem keep`: a version of each git project as it is now, with what is not committed.
//! See docs/keep.md.

use std::path::PathBuf;
use std::process::ExitCode;

use tandem::{Kept, find, keep, push};

const HELP: &str = "\
tandem keep [--quiet] [DIR...]   keep the state of each git project below DIR (~/dev)
tandem push [--quiet] [DIR]      keep, and send all to the git service in ~/.config/tandem/service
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
        "push" => {
            let kept = run_keep(&dirs, quiet);
            let pushed = run_push(&dirs, quiet);
            if kept == ExitCode::SUCCESS {
                pushed
            } else {
                kept
            }
        }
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
    let mut failed = 0;
    let (mut new, mut same) = (0, 0);
    for project in dirs.iter().flat_map(|dir| find(dir).projects) {
        match keep(&project, &host) {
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

/// The first line of `~/.config/tandem/service`: a directory, or `computer:directory`.
fn service() -> Option<String> {
    let file = std::env::home_dir()?.join(".config/tandem/service");
    let text = std::fs::read_to_string(file).ok()?;
    let line = text.lines().next()?.trim();
    (!line.is_empty()).then(|| line.to_owned())
}

fn run_push(dirs: &[PathBuf], quiet: bool) -> ExitCode {
    let Some(service) = service() else {
        eprintln!("tandem: ~/.config/tandem/service has no git service, so nothing was sent");
        return ExitCode::FAILURE;
    };
    let host = tandem::host();
    let (mut sent, mut failed) = (0, 0);
    for dir in dirs {
        for project in find(dir).projects {
            // The refs of a worktree are in its repository.
            if project.join(".git").is_file() {
                continue;
            }
            let name = project.strip_prefix(dir).unwrap_or(&project);
            match push(&project, &name.to_string_lossy(), &service, &host) {
                Ok(true) => sent += 1,
                Ok(false) => {}
                Err(error) => {
                    failed += 1;
                    eprintln!("tandem: {}: {error}", project.display());
                }
            }
        }
    }
    if !quiet {
        println!("{sent} sent, {failed} failed");
    }
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
