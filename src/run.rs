//! `osmosis sync`, the `osmosis serve` that answers it, `status` and `undo`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use osmosis::apply;
use osmosis::compare::Bytes;
use osmosis::folder::{self, Entry, FOLDERS, Folder, Local, PART, Step, Table};
use osmosis::link::{self, Failed, Link, VERSION};
use osmosis::project::{LATER, Place, Seen};
use osmosis::sync::{Kind, Plan, Snapshot, Use, Why, is_safe, pack, plan, unpack};

use crate::text;

const NO_PROJECT: &str = "there is no such project";
const HOUR: u64 = 60 * 60;
/// Files in one message.
const COUNT: usize = 500;

pub struct What {
    /// Nothing: all.
    pub names: Vec<Bytes>,
    pub conversations: bool,
    pub choice: Option<Use>,
    pub is_timer: bool,
    /// Writes nothing but the cache.
    pub is_dry: bool,
}

fn home() -> Result<PathBuf, String> {
    std::env::home_dir().ok_or_else(|| "there is no home directory".into())
}

fn place() -> Result<Place, String> {
    let home = home()?;
    let list = home.join(".config/osmosis/left-out");
    let list = match fs::read(&list) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(format!("{}: {error}", list.display()));
        }
        list => list.unwrap_or_default(),
    };
    let lines = list.split(|byte| *byte == b'\n').map(<[u8]>::trim_ascii);
    let lines = lines.filter(|line| !line.is_empty() && !line.starts_with(b"#"));
    let state = home.join(".local/state/osmosis");
    fs::create_dir_all(&state).map_err(|error| format!("{}: {error}", state.display()))?;
    Ok(Place {
        root: home.join("dev"),
        state,
        left_out: lines
            .map(|line| line.strip_suffix(b"/").unwrap_or(line).to_vec())
            .collect(),
    })
}

/// Stays the same when the name of the computer changes. Containers with the same home are one computer.
fn id(place: &Place) -> Result<String, String> {
    let path = place.state.join("id");
    if let Ok(id) = fs::read_to_string(&path) {
        return Ok(id);
    }
    let about = format!("{}{}", std::process::id(), now().as_nanos());
    let id = format!("{}-{}", osmosis::host(), apply::name_of(about.as_bytes()));
    apply::replace(&path, id.as_bytes())?;
    Ok(id)
}

fn now() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

// The other side.

struct Server {
    place: Place,
    peer: String,
    folders: HashMap<Bytes, Local>,
    #[cfg(target_os = "linux")]
    watcher: Option<osmosis::watch::Watcher>,
}

pub fn serve() -> Result<ExitCode, String> {
    let mut server = Server {
        place: place()?,
        peer: String::new(),
        folders: HashMap::new(),
        #[cfg(target_os = "linux")]
        watcher: None,
    };
    let (mut input, mut output) = (std::io::stdin().lock(), std::io::stdout().lock());
    let error = |error: std::io::Error| error.to_string();
    while let Some(question) = link::receive(&mut input).map_err(error)? {
        let answer = match server.answer(&question) {
            Ok(data) => pack(&[b"ok", &data]),
            Err(error) => pack(&[b"error", error.as_bytes()]),
        };
        link::send(&mut output, &answer, false).map_err(error)?;
    }
    Ok(ExitCode::SUCCESS)
}

impl Server {
    fn answer(&mut self, question: &[u8]) -> Result<Bytes, String> {
        let parts = unpack(question)?;
        let (what, rest) = parts.split_first().ok_or("the question is empty")?;
        let place = &self.place;
        let text = |hash: &[u8]| String::from_utf8_lossy(hash).into_owned();
        match (*what, rest) {
            (b"hello", [version, ..]) if *version != VERSION => {
                Err("the two computers have different versions of osmosis".into())
            }
            (b"hello", [_, peer, left_out]) => {
                self.peer = text(peer);
                let id = id(place)?;
                let names = unpack(left_out)?;
                self.place
                    .left_out
                    .extend(names.into_iter().map(<[u8]>::to_vec));
                Ok(id.into_bytes())
            }
            (b"units", []) => {
                let units = place.units()?;
                let mut out = Vec::new();
                for (name, seen) in &units {
                    let item = match seen {
                        Ok(seen) => Item::of(seen),
                        Err(error) => Item {
                            error: error.clone().into(),
                            ..Item::default()
                        },
                    };
                    let is_worktree: &[u8] = if item.is_worktree { b"w" } else { b"" };
                    let notes: Vec<_> = item.notes.iter().map(Vec::as_slice).collect();
                    let notes = pack(&notes);
                    out.push(pack(&[name, &item.hash, is_worktree, &item.error, &notes]));
                }
                Ok(pack(&out.iter().map(Vec::as_slice).collect::<Vec<_>>()))
            }
            (b"snapshot", [name]) => Ok(place.snapshot(name)?.write()),
            (b"give", [name, here, target, there]) => {
                let _lock = apply::lock(&place.state, name, false)?;
                let (target, there) = (Snapshot::read(target)?, Snapshot::read(there)?);
                apply::give(place, name, &text(here), &target, &there)
            }
            (b"take", [name, before, target, given]) => {
                let _lock = apply::lock(&place.state, name, false)?;
                let target = Snapshot::read(target)?;
                apply::take(place, name, &text(before), &target, given)?;
                Ok(Bytes::new())
            }
            (b"folder", [name, base]) => {
                let folder = FOLDERS.iter().find(|each| each.name.as_bytes() == *name);
                let folder = folder.ok_or("there is no such folder")?;
                let mine = Local::base(folder, &place.state, &self.peer);
                let mut local = Local::open(folder, &home()?, &place.state, mine)?;
                let out = if local.base.id() == *base {
                    let changes = folder::changes(&local.base.table, &local.now);
                    pack(&[b"changes", &folder::write_table(&changes)])
                } else {
                    local.base.clear();
                    pack(&[b"all", &folder::write_table(&local.now)])
                };
                self.folders.insert(name.to_vec(), local);
                Ok(out)
            }
            #[cfg(target_os = "linux")]
            (b"watch", [seconds]) => {
                let seconds = text(seconds).parse().map_err(|_| "a wrong time")?;
                if let Some(watcher) = &mut self.watcher {
                    return Ok(watcher.wait(Duration::from_secs(seconds))?.write());
                }
                let watcher = osmosis::watch::Watcher::open(place.clone(), home()?)?;
                let count = watcher.count().to_string();
                self.watcher = Some(watcher);
                Ok(count.into_bytes())
            }
            (what, [name, data @ ..]) => {
                let _lock = apply::lock(&place.state, b"folders", true)?;
                let local = self.folders.get_mut(*name).ok_or("a wrong question")?;
                answer_files(place, what, local, data)
            }
            _ => Err("a wrong question".into()),
        }
    }
}

fn answer_files(
    place: &Place,
    what: &[u8],
    local: &mut Local,
    data: &[&[u8]],
) -> Result<Bytes, String> {
    let list = |all: Vec<Bytes>| pack(&all.iter().map(Vec::as_slice).collect::<Vec<_>>());
    match (what, data) {
        (b"files", names) => {
            let names = names.iter().map(|name| name.to_vec()).collect();
            local.refresh(&names)?;
            let all = folder::below(&local.now, &names);
            let all = all.map(|(name, entry)| (name.clone(), entry.clone()));
            Ok(folder::write_table(&all.collect()))
        }
        (b"modified", [name]) => Ok(local.modified(name).to_be_bytes().to_vec()),
        (b"blocks", names) => Ok(list(names.iter().map(|name| local.blocks(name)).collect())),
        (b"fetch", files) => {
            let mut out = Vec::new();
            for [name, blocks] in files.as_chunks().0 {
                // A file that went away meanwhile: another time.
                let (given, is_start) = local.give(name, blocks).unwrap_or_default();
                out.push(given);
                out.push(vec![is_start.into()]);
            }
            Ok(list(out))
        }
        (b"put", files) => {
            apply::free(&place.state)?;
            let mut out = Vec::new();
            for [name, before, keep, given] in files.as_chunks().0 {
                if *keep == b"keep" {
                    local.keep(name)?;
                }
                let before = one(before)?;
                out.push(vec![local.take(name, before.as_ref(), given)?.into()]);
            }
            Ok(list(out))
        }
        (b"delete", [name, before]) => {
            let before = one(before)?.ok_or("a wrong question")?;
            Ok(vec![local.delete(name, &before)?.into()])
        }
        (b"done", [changes]) => {
            local.base.change(folder::read_table(changes)?)?;
            Ok(local.base.id())
        }
        _ => Err("a wrong question".into()),
    }
}

fn some(entry: Option<&Entry>) -> Bytes {
    let one = entry.map(|entry| (b"-".to_vec(), entry.clone()));
    folder::write_table(&one.into_iter().collect())
}

fn one(data: &[u8]) -> Result<Option<Entry>, String> {
    Ok(folder::read_table(data)?.into_values().next())
}

/// A project as the list of the other computer has it.
#[derive(Default)]
struct Item {
    hash: Bytes,
    is_worktree: bool,
    error: Bytes,
    notes: Vec<Bytes>,
}

impl Item {
    fn of(seen: &Seen) -> Self {
        Self {
            hash: seen.snapshot.hash().into_bytes(),
            is_worktree: seen.snapshot.kind == Kind::Worktree,
            error: Bytes::new(),
            notes: seen.notes.clone(),
        }
    }

    fn read(data: &[u8]) -> Result<(Bytes, Self), String> {
        let [name, hash, is_worktree, error, notes] = unpack(data)?[..] else {
            return Err("the list is cut off".into());
        };
        let item = Self {
            hash: hash.to_vec(),
            is_worktree: !is_worktree.is_empty(),
            error: error.to_vec(),
            notes: unpack(notes)?.into_iter().map(<[u8]>::to_vec).collect(),
        };
        Ok((name.to_vec(), item))
    }
}

// This side.

struct Client {
    place: Place,
    link: Link,
    peer: String,
    is_timer: bool,
    is_dry: bool,
    folders: HashMap<&'static str, Local>,
    /// By what they are about.
    problems: BTreeMap<Bytes, Vec<String>>,
}

pub fn sync(what: What, other: &[String]) -> Result<ExitCode, String> {
    let place = place()?;
    let lock = apply::lock(&place.state, b"sync", !what.is_timer);
    let Ok(_lock) = lock else {
        return Ok(ExitCode::SUCCESS);
    };
    turn(&place)?;
    let (state, is_timer) = (place.state.clone(), what.is_timer);
    let done = Client::open(place, other, &what).and_then(|mut client| {
        client.run(&what)?;
        Ok(client.problems())
    });
    let is_all = what.names.is_empty() && !what.is_dry;
    let problems = match done {
        Ok(problems) => {
            if is_all {
                reached(&state);
            }
            problems
        }
        Err(Failed::Here(error)) => vec![error],
        Err(Failed::Away(error)) => {
            eprintln!("osmosis: the other computer does not answer: {error}");
            // A laptop is often without a network. Only a long time is a problem.
            if is_timer && !is_away_long(&state) {
                return Ok(ExitCode::SUCCESS);
            }
            vec![AWAY.to_owned()]
        }
    };
    for problem in &problems {
        eprintln!("osmosis: {}", problem.replace(LATER, ""));
    }
    if is_all {
        tell(&state, &problems, is_timer);
        forget(&state);
    }
    // The next run of a timer does what only has to wait.
    let is_open = |problem: &String| !(is_timer && problem.contains(LATER));
    Ok(if problems.iter().any(is_open) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

const AWAY: &str = "the other computer does not answer";

fn reached(state: &Path) {
    let _ = fs::write(state.join("reached"), "");
}

fn is_away_long(state: &Path) -> bool {
    age(&state.join("reached")).is_none_or(|age| age >= HOUR)
}

fn forget(state: &Path) {
    for entry in fs::read_dir(state.join("undo"))
        .into_iter()
        .flatten()
        .flatten()
    {
        // `apply` forgets those of a project that is still there, with their commits.
        apply::expire(&entry.path(), 40);
    }
}

/// A mark of this run. One that runs on sees by it that another one was here meanwhile.
fn turn(place: &Place) -> Result<String, String> {
    let mark = format!("{} {}", std::process::id(), now().as_nanos());
    apply::replace(&place.state.join("turn"), mark.as_bytes())?;
    Ok(mark)
}

/// Runs on, and does each change within seconds.
#[cfg(target_os = "linux")]
pub fn watch(other: &[String]) -> Result<ExitCode, String> {
    use osmosis::watch::Watcher;
    use std::sync::mpsc;

    let place = place()?;
    let state = place.state.clone();
    let _only = apply::lock(&state, b"watch", false).map_err(|_| "it runs already")?;
    let mut watcher = Watcher::open(place, home()?)?;
    eprintln!("osmosis: watches {} directories here", watcher.count());
    let (send, changes) = mpsc::channel();
    let mine = send.clone();
    std::thread::spawn(move || {
        loop {
            let done = watcher.wait(Duration::from_secs(3600));
            let is_end = done.is_err();
            if mine.send((0, done)).is_err() || is_end {
                return;
            }
        }
    });
    let mut wait = 5;
    for session in 1.. {
        let start = std::time::Instant::now();
        match watch_once(other, session, &send, &changes) {
            Failed::Here(error) => return Err(error),
            Failed::Away(error) => eprintln!("osmosis: {AWAY}: {error}"),
        }
        // The connection was there: probably it is soon again.
        wait = if start.elapsed().as_secs() > 60 {
            5
        } else {
            (wait * 2).min(60)
        };
        if is_away_long(&state) {
            tell(&state, &[AWAY.to_owned()], true);
        }
        std::thread::sleep(Duration::from_secs(wait));
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(target_os = "linux")]
type Heard = (u32, Result<osmosis::watch::Changes, String>);

/// Until the connection ends.
#[cfg(target_os = "linux")]
fn watch_once(
    other: &[String],
    session: u32,
    send: &std::sync::mpsc::Sender<Heard>,
    changes: &std::sync::mpsc::Receiver<Heard>,
) -> Failed {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let what = What {
        names: Vec::new(),
        conversations: true,
        choice: None,
        is_timer: true,
        is_dry: false,
    };
    let open = || Client::open(place().map_err(Failed::Here)?, other, &what);
    let (ears, client) = match (open(), open()) {
        (Ok(ears), Ok(client)) => (ears, client),
        (Err(error), _) | (_, Err(error)) => return error,
    };
    let mut link = ears.link;
    // From here on no change there is missed: then a run that looks at all.
    match link.ask(&[b"watch", b"0"]) {
        Ok(count) => eprintln!("osmosis: and {} there", text(&count)),
        Err(error) => return error,
    }
    let send = send.clone();
    let is_over = Arc::new(AtomicBool::new(false));
    let is_end_of_all = Arc::clone(&is_over);
    std::thread::spawn(move || {
        while !is_end_of_all.load(Ordering::Relaxed) {
            let done = link.ask(&[b"watch", b"60"]).and_then(|data| {
                let changes = osmosis::watch::Changes::read(&data);
                changes.map_err(Failed::Here)
            });
            let done = done.map_err(|error| match error {
                Failed::Here(error) | Failed::Away(error) => error,
            });
            let is_end = done.is_err();
            if send.send((session, done)).is_err() || is_end {
                return;
            }
        }
    });
    let mut worker = Worker {
        client,
        what,
        due: HashMap::new(),
        rest: HashMap::new(),
        files: vec![BTreeSet::new(); FOLDERS.len()],
        turn: String::new(),
    };
    let Err(error) = worker.run(session, changes);
    is_over.store(true, Ordering::Relaxed);
    error
}

/// What has to be done again, and when.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Task {
    All,
    Unit(Bytes),
    Folder(usize),
}

#[cfg(target_os = "linux")]
struct Worker {
    client: Client,
    what: What,
    due: HashMap<Task, std::time::Instant>,
    /// Not before this time again: a file that changes all the time must not take all the power.
    rest: HashMap<Task, std::time::Instant>,
    files: Vec<BTreeSet<Bytes>>,
    turn: String,
}

#[cfg(target_os = "linux")]
impl Worker {
    fn run(
        &mut self,
        session: u32,
        changes: &std::sync::mpsc::Receiver<Heard>,
    ) -> Result<std::convert::Infallible, Failed> {
        use std::time::Instant;

        self.due.insert(Task::All, Instant::now());
        loop {
            let now = Instant::now();
            let next = self.due.iter().min_by_key(|(_, time)| **time);
            let (task, time) = next
                .map(|(task, time)| (task.clone(), *time))
                .unwrap_or((Task::All, now + Duration::from_secs(60)));
            if time > now {
                match changes.recv_timeout(time - now) {
                    Ok((from, done)) if from == 0 || from == session => {
                        let changes = done.map_err(|error| {
                            if from == 0 {
                                Failed::Here(error)
                            } else {
                                Failed::Away(error)
                            }
                        })?;
                        if from != 0 {
                            reached(&self.client.place.state);
                        }
                        self.note(changes);
                    }
                    // A connection that ended before.
                    Ok(_) | Err(_) => {}
                }
                continue;
            }
            self.due.remove(&task);
            let state = self.client.place.state.clone();
            let _lock = apply::lock(&state, b"sync", true).map_err(Failed::Here)?;
            if fs::read_to_string(state.join("turn")).ok().as_ref() != Some(&self.turn) {
                // Another run knows more than what is in memory here and there.
                self.client.folders.clear();
            }
            self.turn = turn(&self.client.place).map_err(Failed::Here)?;
            self.work(&task)?;
            let problems = self.client.problems();
            tell(&state, &problems, true);

            let took = now.elapsed();
            let (shortest, longest) = match task {
                Task::All => (60, 600),
                Task::Folder(_) => (4, 30),
                Task::Unit(_) => (1, 8),
            };
            let [shortest, longest] = [shortest, longest].map(Duration::from_secs);
            let rest = (took * 8).clamp(shortest, longest);
            self.rest.insert(task.clone(), Instant::now() + rest);
            if task == Task::All {
                self.due
                    .insert(Task::All, Instant::now() + Duration::from_secs(30 * 60));
                forget(&state);
            }
            for (about, all) in &self.client.problems {
                // Of a folder the next run compares all.
                let folder = FOLDERS.iter().position(|each| folder_key(each) == *about);
                if folder.is_some() || all.iter().any(|each| each.contains(LATER)) {
                    let task = folder.map_or_else(|| Task::Unit(about.clone()), Task::Folder);
                    let time = Instant::now() + Duration::from_secs(10);
                    self.due.entry(task).or_insert(time);
                }
            }
        }
    }

    fn plan(&mut self, task: Task) {
        let now = std::time::Instant::now();
        let time = self.rest.get(&task).map_or(now, |time| now.max(*time));
        let due = self.due.entry(task).or_insert(time);
        *due = time.min(*due);
    }

    fn note(&mut self, changes: osmosis::watch::Changes) {
        if changes.all {
            self.plan(Task::All);
        }
        for name in changes.units {
            self.plan(Task::Unit(name));
        }
        for (number, name) in changes.files {
            self.files[number].insert(name);
            self.plan(Task::Folder(number));
        }
    }

    fn work(&mut self, task: &Task) -> Result<(), Failed> {
        match task {
            Task::All => {
                self.client.folders.clear();
                self.files.iter_mut().for_each(BTreeSet::clear);
                self.client.problems.clear();
                self.client.run(&self.what)
            }
            Task::Unit(name) => {
                let is_out = self.client.is_left_out(name);
                if is_out {
                    return Ok(());
                }
                self.client.problems.remove(name);
                self.client.one(name, None, true)
            }
            Task::Folder(number) => {
                let names = std::mem::take(&mut self.files[*number]);
                let folder = &FOLDERS[*number];
                self.client.problems.remove(&folder_key(folder));
                self.client.one_folder(folder, Some(&names))
            }
        }
    }
}

fn age(path: &Path) -> Option<u64> {
    let time = fs::metadata(path).and_then(|about| about.modified()).ok()?;
    Some(time.elapsed().unwrap_or_default().as_secs())
}

/// Each problem once, not at each run of the timer. One that can go away by itself only after an hour.
/// The file has a line for each: since when, whether it was told, and what.
fn tell(state: &Path, problems: &[String], is_timer: bool) {
    let path = state.join("problems");
    let old = fs::read_to_string(&path).unwrap_or_default();
    let old: HashMap<&str, (u64, bool)> = old
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let (since, told, what) = (fields.next()?, fields.next()?, fields.next()?);
            Some((what, (since.parse().ok()?, told == "told")))
        })
        .collect();
    let mut lines = String::new();
    let mut new = Vec::new();
    for problem in problems {
        let line = problem.replace(['\n', '\t'], " ");
        let (since, told) = old.get(&line[..]).copied().unwrap_or_default();
        let since = if since == 0 { now().as_secs() } else { since };
        let is_due = !line.contains(LATER) || now().as_secs().saturating_sub(since) >= HOUR;
        if is_timer && !told && !old.contains_key(&line[..]) {
            eprintln!("osmosis: {}", line.replace(LATER, ""));
        }
        if is_due && !told {
            new.push(line.replace(LATER, ""));
        }
        let is_told = told || is_due && is_timer;
        let told = if is_told { "told" } else { "new" };
        lines += &format!("{since}\t{told}\t{line}\n");
    }
    if fs::read_to_string(&path).unwrap_or_default() != lines {
        let _ = apply::replace(&path, lines.as_bytes());
    }
    if is_timer && !new.is_empty() {
        notify(&new);
    }
}

fn notify(lines: &[String]) {
    let mut shown = lines[..lines.len().min(5)].join("\n");
    if lines.len() > 5 {
        shown += &format!("\nand {} more: osmosis status", lines.len() - 5);
    }
    let _ = Command::new("notify-send")
        .args(["--app-name=osmosis", "--", "Sync needs you", &shown])
        .status();
}

pub fn status() -> Result<ExitCode, String> {
    let state = place()?.state;
    match age(&state.join("reached")) {
        Some(age) => println!("the last whole sync was {} minutes ago", age / 60),
        None => println!("there was no sync yet"),
    }
    let problems = fs::read_to_string(state.join("problems")).unwrap_or_default();
    for line in problems.lines() {
        let mut fields = line.splitn(3, '\t');
        let since = fields.next().and_then(|since| since.parse().ok());
        let minutes = now().as_secs().saturating_sub(since.unwrap_or_default()) / 60;
        let what = fields.nth(1).unwrap_or_default().replace(LATER, "");
        println!("since {minutes} minutes: {what}");
    }
    Ok(if problems.is_empty() {
        println!("nothing needs you");
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

pub fn undo(name: &[u8]) -> Result<ExitCode, String> {
    let place = place()?;
    let _all = apply::lock(&place.state, b"sync", true)?;
    let _lock = apply::lock(&place.state, name, true)?;
    apply::undo(&place, name)?;
    println!("{}: as before the last sync", text(name));
    Ok(ExitCode::SUCCESS)
}

impl Client {
    fn open(place: Place, other: &[String], what: &What) -> Result<Self, Failed> {
        let id = id(&place).map_err(Failed::Here)?;
        let mut link = Link::open(other)?;
        let left_out: Vec<_> = place.left_out.iter().map(Vec::as_slice).collect();
        let peer = link.ask(&[b"hello", VERSION, id.as_bytes(), &pack(&left_out)])?;
        let peer = String::from_utf8_lossy(&peer).into_owned();
        if peer == id {
            return Err(Failed::Here("the other computer is this one".into()));
        }
        Ok(Self {
            place,
            link,
            peer,
            is_timer: what.is_timer,
            is_dry: what.is_dry,
            folders: HashMap::new(),
            problems: BTreeMap::new(),
        })
    }

    fn run(&mut self, what: &What) -> Result<(), Failed> {
        // Small and urgent: agents go on with them on the other computer.
        if what.conversations {
            for folder in &FOLDERS {
                self.one_folder(folder, None)?;
            }
        }
        let mut names = Vec::new();
        for name in &what.names {
            let name = name.strip_suffix(b"/").unwrap_or(name).to_vec();
            if name != b"." && !is_safe(&name) {
                let error = format!("not a path below ~/dev: {}", text(&name));
                return Err(Failed::Here(error));
            }
            if let Ok(all) = self.place.snapshot(&name)
                && all.kind == Kind::Worktree
                && !names.contains(&all.of)
            {
                // Its branches.
                names.push(all.of);
            }
            names.push(name);
        }
        if what.names.is_empty() {
            names = self.different()?;
        }
        for name in names {
            let choice = what.choice.filter(|_| what.names.contains(&name));
            self.one(&name, choice, what.names.is_empty())?;
        }
        Ok(())
    }

    fn problems(&self) -> Vec<String> {
        self.problems.values().flatten().cloned().collect()
    }

    fn problem(&mut self, about: &[u8], what: &str) {
        let line = format!("{}: {what}", text(about));
        self.problems.entry(about.to_vec()).or_default().push(line);
    }

    /// `is_found`: nobody asked for this project, so it need not be there.
    fn one(&mut self, name: &[u8], choice: Option<Use>, is_found: bool) -> Result<(), Failed> {
        match self.project(name, choice) {
            Ok("the same") if self.is_timer || is_found => {}
            Err(Failed::Here(error)) if is_found && error == NO_PROJECT => {}
            Ok(done) => println!("{}: {done}", text(name)),
            Err(Failed::Here(error)) => self.problem(name, &error),
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn one_folder(
        &mut self,
        folder: &'static Folder,
        names: Option<&BTreeSet<Bytes>>,
    ) -> Result<(), Failed> {
        match self.folder(folder, names) {
            Err(Failed::Here(error)) => {
                // What is in memory may be wrong now.
                self.folders.remove(folder.name);
                self.problem(&folder_key(folder), &error);
                Ok(())
            }
            done => done,
        }
    }

    fn is_left_out(&self, name: &[u8]) -> bool {
        let mut ends = (0..=name.len()).filter(|end| name.get(*end).is_none_or(|b| *b == b'/'));
        ends.any(|end| self.place.left_out.contains(&name[..end]))
    }

    fn base_path(&self, name: &[u8]) -> PathBuf {
        let dir = self.place.state.join("base");
        dir.join(apply::name_of(self.peer.as_bytes()))
            .join(apply::name_of(name))
    }

    fn save_base(&self, name: &[u8], base: &Snapshot) -> Result<(), String> {
        let path = self.base_path(name);
        if base.kind == Kind::Absent {
            let _ = fs::remove_file(path);
            return Ok(());
        }
        let data = pack(&[name, &base.write()]);
        if fs::read(&path).is_ok_and(|old| old == data) {
            return Ok(());
        }
        apply::replace(&path, &data)
    }

    fn base(&self, name: &[u8]) -> Option<Snapshot> {
        let data = fs::read(self.base_path(name)).ok()?;
        Snapshot::read(unpack(&data).ok()?.get(1)?).ok()
    }

    /// The projects that are not the same on both, in the order in which they can be written.
    fn different(&mut self) -> Result<Vec<Bytes>, Failed> {
        self.link.start(&[b"units"])?;
        let here = self.place.units();
        let there = self.link.answer()?;
        let here = here.map_err(Failed::Here)?;
        let mut others = BTreeMap::new();
        for item in unpack(&there).map_err(Failed::Here)? {
            let (name, item) = Item::read(item).map_err(Failed::Here)?;
            others.insert(name, item);
        }
        let mut names: BTreeSet<_> = here.keys().chain(others.keys()).cloned().collect();
        let bases = self.base_path(b"").with_file_name("");
        for entry in fs::read_dir(bases).into_iter().flatten().flatten() {
            let data = fs::read(entry.path()).unwrap_or_default();
            if let Ok([name, _]) = unpack(&data).as_deref() {
                names.insert(name.to_vec());
            }
        }
        names.retain(|name| !self.is_left_out(name));

        let mut different = Vec::new();
        for name in names {
            let (a, b) = (here.get(&name), others.get(&name));
            let mut errors = Vec::new();
            if let Some(Err(error)) = a {
                errors.push(format!("here: {error}"));
            }
            if let Some(item) = b.filter(|item| !item.error.is_empty()) {
                errors.push(format!("there: {}", text(&item.error)));
            }
            if !errors.is_empty() {
                let error = errors.join(", ");
                self.problem(&name, &error);
                continue;
            }
            let a = a.and_then(|seen| seen.as_ref().ok());
            let none = Vec::new();
            let notes = [a.map_or(&none, |a| &a.notes), b.map_or(&none, |b| &b.notes)];
            if notes[0] != notes[1] {
                for file in notes.into_iter().flatten().collect::<BTreeSet<_>>() {
                    let file = text(file);
                    self.problem(&name, &format!("too large, not synced: {file}"));
                }
            }
            if let (Some(a), Some(b)) = (a, b)
                && a.snapshot.hash().as_bytes() == b.hash
            {
                if self.is_dry {
                    continue;
                }
                let saved = self.save_base(&name, &a.snapshot);
                saved.map_err(Failed::Here)?;
                continue;
            }
            let is_worktree = a.is_some_and(|a| a.snapshot.kind == Kind::Worktree)
                || b.is_some_and(|b| b.is_worktree);
            different.push((is_worktree, name));
        }
        // The branches of a worktree are in its project.
        different.sort();
        Ok(different.into_iter().map(|(_, name)| name).collect())
    }

    /// What was done, or why nothing was.
    fn project(&mut self, name: &[u8], choice: Option<Use>) -> Result<&'static str, Failed> {
        let mine = Failed::Here;
        let _lock = apply::lock(&self.place.state, name, false).map_err(mine)?;
        let there = self.link.ask(&[b"snapshot", name]);
        let there = there.map_err(|error| match error {
            Failed::Here(error) => mine(format!("there: {error}")),
            away => away,
        })?;
        let there = Snapshot::read(&there).map_err(mine)?;
        let here = self.place.snapshot(name);
        let here = here.map_err(|error| mine(format!("here: {error}")))?;
        let mains: Vec<_> = [&here, &there]
            .into_iter()
            .filter(|all| all.kind == Kind::Worktree && here != there)
            .map(|all| all.of.clone())
            .collect();
        for main in mains {
            // Its branches. What is wrong with them is said with that project.
            if let Err(Failed::Away(error)) = self.project(&main, None) {
                return Err(Failed::Away(error));
            }
        }
        let base = self.base(name);
        if [&here, &there].iter().all(|all| all.kind == Kind::Absent) && base.is_none() {
            return Err(mine(NO_PROJECT.into()));
        }
        let target = match plan(base.as_ref(), &here, &there, choice) {
            Plan::Same => {
                if !self.is_dry {
                    self.save_base(name, &here).map_err(mine)?;
                }
                return Ok("the same");
            }
            Plan::Make(target) => target,
            Plan::Stop(why) => {
                return Err(mine(
                    match why {
                        Why::Both => "changed on both computers",
                        Why::Never => "differs, and was never the same",
                        Why::Deletes => "more than half of the files would be deleted",
                        Why::Gone if here.kind == Kind::Absent => "is gone here",
                        Why::Gone if there.kind == Kind::Absent => "is gone there",
                        Why::Gone => "its repository is gone on one computer",
                    }
                    .to_owned()
                        + ". Nothing was written. `osmosis sync --use here` or `--use there` decides",
                ));
            }
        };
        if self.is_dry {
            return Ok(match (*target == here, *target == there) {
                (true, _) => "would be given",
                (_, true) => "would be taken from there",
                _ => "would be merged",
            });
        }
        let place = &self.place;
        let state = target.write();
        // What comes is read before anything is written there.
        let from_there = if here == *target {
            None
        } else {
            let hash = there.hash();
            Some(
                self.link
                    .ask(&[b"give", name, hash.as_bytes(), &state, &here.write()])?,
            )
        };
        if there != *target {
            let given = apply::give(place, name, &here.hash(), &target, &there);
            let given = given.map_err(|error| mine(format!("here: {error}")))?;
            let done = self
                .link
                .ask(&[b"take", name, there.hash().as_bytes(), &state, &given]);
            done.map_err(|error| match error {
                Failed::Here(error) => mine(format!("there: {error}")),
                away => away,
            })?;
        }
        if let Some(given) = &from_there {
            let done = apply::take(place, name, &here.hash(), &target, given);
            done.map_err(|error| mine(format!("here: {error}")))?;
        }
        self.save_base(name, &target).map_err(mine)?;
        Ok(match (from_there.is_some(), there != *target) {
            (true, true) => "merged",
            (true, false) => "taken from there",
            _ => "given",
        })
    }

    /// With `names` only these files, and those below them.
    fn folder(
        &mut self,
        folder: &'static Folder,
        names: Option<&BTreeSet<Bytes>>,
    ) -> Result<(), Failed> {
        let mine = Failed::Here;
        let id = folder.name.as_bytes();
        let _lock = apply::lock(&self.place.state, b"folders", true).map_err(mine)?;
        let known = self.folders.remove(folder.name);
        let (mut local, there, names) = match (known, names) {
            (Some(mut local), Some(names)) => {
                let mut question: Vec<&[u8]> = vec![b"files", id];
                question.extend(names.iter().map(Vec::as_slice));
                self.link.start(&question)?;
                let done = local.refresh(names);
                let there = self.link.answer()?;
                done.map_err(mine)?;
                let there = folder::read_table(&there).map_err(mine)?;
                let mut all: BTreeSet<Bytes> = there.keys().cloned().collect();
                for table in [&local.now, &local.base.table] {
                    all.extend(folder::below(table, names).map(|(name, _)| name.clone()));
                }
                (local, there, all)
            }
            _ => {
                let home = home().map_err(mine)?;
                let base = Local::base(folder, &self.place.state, &self.peer);
                // The scans of both sides at the same time.
                self.link.start(&[b"folder", id, &base.id()])?;
                let local = Local::open(folder, &home, &self.place.state, base);
                let answer = self.link.answer()?;
                let mut local = local.map_err(mine)?;
                let parts = unpack(&answer).map_err(mine)?;
                let [is_all, table] = parts[..] else {
                    return Err(mine("the list is cut off".into()));
                };
                let mut there = folder::read_table(table).map_err(mine)?;
                if is_all == b"all" {
                    local.base.clear();
                } else {
                    let changes = std::mem::replace(&mut there, local.base.table.clone());
                    for (name, entry) in changes {
                        set(
                            &mut there,
                            &name,
                            Some(&entry).filter(|each| **each != folder::gone()),
                        );
                    }
                }
                let base = &local.base.table;
                let mut names: BTreeSet<Bytes> = local.now.keys().cloned().collect();
                names.extend(base.keys().chain(there.keys()).cloned());
                (local, there, names)
            }
        };
        if self.is_dry {
            say_steps(folder, &local.base.table, &local.now, &there);
            return Ok(());
        }
        // What both have at the end.
        let mut new = Table::new();
        let (mut takes, mut gives) = (Vec::new(), Vec::new());
        let mut count = 0;
        for name in &names {
            let (a, b) = (local.now.get(name).cloned(), there.get(name));
            let was = local.base.table.get(name);
            match folder::step(was, a.as_ref(), b, folder.deletes) {
                Step::Same if was == a.as_ref() => {}
                Step::Same => done(&mut new, name, a.as_ref()),
                Step::Leave => {}
                Step::Take => takes.push((name, b)),
                Step::Give => gives.push((name, a)),
                Step::DeleteHere => {
                    if let Some(a) = a
                        && local.delete(name, &a).map_err(mine)?
                    {
                        done(&mut new, name, None);
                    }
                }
                Step::DeleteThere => {
                    let answer = self.link.ask(&[b"delete", id, name, &some(b)])?;
                    if answer == [1] {
                        done(&mut new, name, None);
                    }
                }
                Step::Both => {
                    if self.both(folder, &mut local, name, b)? {
                        // The next run sees what it is now.
                        count += 1;
                    }
                }
            }
        }
        if !takes.is_empty() {
            apply::free(&self.place.state).map_err(mine)?;
        }
        for part in batches(&takes) {
            let blocks: Vec<_> = part.iter().map(|(name, _)| local.blocks(name)).collect();
            let mut question: Vec<&[u8]> = vec![b"fetch", id];
            for ((name, _), blocks) in part.iter().zip(&blocks) {
                question.extend([&name[..], blocks]);
            }
            let answer = self.link.ask(&question)?;
            let given = unpack(&answer).map_err(mine)?;
            for ((name, entry), [given, _]) in part.iter().zip(given.as_chunks().0) {
                let before = local.now.get(*name).cloned();
                if !given.is_empty() && local.take(name, before.as_ref(), given).map_err(mine)? {
                    done(&mut new, name, *entry);
                    count += 1;
                }
            }
        }
        for part in batches(&gives) {
            let mut question: Vec<&[u8]> = vec![b"blocks", id];
            question.extend(part.iter().map(|(name, _)| &name[..]));
            let answer = self.link.ask(&question)?;
            let blocks = unpack(&answer).map_err(mine)?;
            let mut files = Vec::new();
            for ((name, entry), blocks) in part.iter().zip(blocks) {
                if let Ok((given, _)) = local.give(name, blocks) {
                    files.push((name, entry.as_ref(), some(there.get::<Bytes>(name)), given));
                }
            }
            let mut question: Vec<&[u8]> = vec![b"put", id];
            for (name, _, before, given) in &files {
                question.extend([&name[..], before, b"", given]);
            }
            let answer = self.link.ask(&question)?;
            let answers = unpack(&answer).map_err(mine)?;
            let written = files
                .iter()
                .zip(answers)
                .filter(|(_, answer)| *answer == [1]);
            for ((name, entry, ..), _) in written {
                done(&mut new, name, *entry);
                count += 1;
            }
        }
        if !new.is_empty() || local.base.table.is_empty() {
            let theirs = self.link.ask(&[b"done", id, &folder::write_table(&new)])?;
            local.base.change(new).map_err(mine)?;
            if theirs != local.base.id() {
                // The next run compares all.
                return Err(mine(format!("{LATER}the two lists are not the same")));
            }
        }
        self.folders.insert(folder.name, local);
        if count > 0 && !self.is_timer {
            println!("{}: {count} files", folder.name);
        }
        Ok(())
    }

    /// Both computers wrote to one file. When one went on where the other one stopped, nothing is lost.
    /// Else the newer one stays, and the other one is kept.
    fn both(
        &mut self,
        folder: &Folder,
        local: &mut Local,
        name: &[u8],
        there: Option<&Entry>,
    ) -> Result<bool, Failed> {
        let mine = Failed::Here;
        let id = folder.name.as_bytes();
        let here = local.now.get(name).cloned();
        let here = here.as_ref();
        let there_was = &some(there)[..];
        let first = |data: &[u8]| -> Result<Bytes, Failed> {
            let parts = unpack(data).map_err(mine)?;
            Ok(parts
                .first()
                .ok_or_else(|| mine("the data is cut off".into()))?
                .to_vec())
        };
        let blocks = first(&self.link.ask(&[b"blocks", id, name])?)?;
        let Ok((given, is_start)) = local.give(name, &blocks) else {
            return Ok(false);
        };
        let question = |keep| [&b"put"[..], id, name, there_was, keep, &given];
        if is_start {
            return Ok(first(&self.link.ask(&question(b""))?)? == [1]);
        }
        let answer = self.link.ask(&[b"fetch", id, name, &local.blocks(name)])?;
        let parts = unpack(&answer).map_err(mine)?;
        let [fetched, is_start] = parts[..] else {
            return Err(mine("the data is cut off".into()));
        };
        if fetched.is_empty() {
            return Ok(false);
        }
        if is_start == [1] {
            return local.take(name, here, fetched).map_err(mine);
        }
        let time = self.link.ask(&[b"modified", id, name])?;
        let time = <[u8; 16]>::try_from(&time[..]).map_err(|_| mine("a wrong time".into()))?;
        let is_newer_there = i128::from_be_bytes(time) > local.modified(name);
        let (done, kept) = if is_newer_there {
            let kept = local.keep(name).map_err(mine)?;
            let done = local.take(name, here, fetched).map_err(mine)?;
            (done, kept.display().to_string())
        } else {
            let put = self.link.ask(&question(b"keep"))?;
            let kept = "~/.local/state/osmosis/folders/replaced there";
            (first(&put)? == [1], kept.to_owned())
        };
        if done {
            let name = text(name);
            let line = format!("{name} changed on both. The newer one stays, the other is {kept}");
            eprintln!("osmosis: {line}");
            if self.is_timer {
                notify(&[line]);
            }
        }
        Ok(done)
    }
}

/// No project has this name.
fn folder_key(folder: &Folder) -> Bytes {
    format!("conversations:/{}", folder.name).into_bytes()
}

fn say_steps(folder: &Folder, base: &Table, here: &Table, there: &Table) {
    let mut counts = BTreeMap::new();
    let names: BTreeSet<_> = [base, here, there]
        .iter()
        .flat_map(|all| all.keys())
        .collect();
    for name in names {
        let (a, b) = (here.get(name), there.get(name));
        let step = folder::step(base.get(name), a, b, folder.deletes);
        let size = a.or(b).map_or(0, |entry| entry.size);
        let count = counts.entry(format!("{step:?}")).or_insert((0, 0));
        *count = (count.0 + 1, count.1 + size);
        if step == Step::Both {
            println!("{}: on both: {}", folder.name, text(name));
        }
    }
    for (step, (count, size)) in counts {
        println!(
            "{}: {step}: {count} files, {} MB",
            folder.name,
            size / 1_000_000
        );
    }
}

fn set(table: &mut Table, name: &[u8], entry: Option<&Entry>) {
    match entry {
        Some(entry) => table.insert(name.to_vec(), entry.clone()),
        None => table.remove(name),
    };
}

/// Notes that both have `entry` now.
fn done(new: &mut Table, name: &[u8], entry: Option<&Entry>) {
    new.insert(name.to_vec(), entry.cloned().unwrap_or_else(folder::gone));
}

/// Parts that fit in one message.
fn batches<'a, E: std::borrow::Borrow<Entry>>(
    files: &'a [(&'a Bytes, Option<E>)],
) -> impl Iterator<Item = &'a [(&'a Bytes, Option<E>)]> {
    let mut left = files;
    std::iter::from_fn(move || {
        let mut size = 0;
        let fits = left.iter().take(COUNT).take_while(|(_, entry)| {
            size += entry.as_ref().map_or(0, |entry| entry.borrow().size);
            size <= PART
        });
        let count = fits.count().max(1).min(left.len());
        let (part, rest) = left.split_at(count);
        left = rest;
        (!part.is_empty()).then_some(part)
    })
}
