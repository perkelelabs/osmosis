//! `osmosis sync`, the `osmosis serve` that answers it, `status` and `undo`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use osmosis::apply;
use osmosis::board::{Board, Event, Lane};
use osmosis::compare::Bytes;
use osmosis::folder::{self, Entry, FOLDERS, Folder, Local, Name, PART, Step, Table};
use osmosis::link::{self, Failed, Link, VERSION};
use osmosis::project::{LATER, Place, Unit};
use osmosis::stock::{self, Item as Content};
use osmosis::sync::{Kind, Plan, Sent, Snapshot, Use, Why, hash, is_safe, pack, plan, unpack};

use crate::text;

const NO_PROJECT: &str = "there is no such project";
const HOUR: u64 = 60 * 60;
/// Files in one message.
const COUNT: usize = 500;
/// More than this waits behind what is small: the next change of a conversation must not wait for it.
const MUCH: u64 = 20_000_000;
const TOO_MUCH: &str = "too much to do at once";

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
    /// What the other computer asks for in parts.
    given: HashMap<Bytes, Vec<Content>>,
    #[cfg(target_os = "linux")]
    watcher: Option<osmosis::watch::Watcher>,
}

pub fn serve() -> Result<ExitCode, String> {
    let mut server = Server {
        place: place()?,
        peer: String::new(),
        folders: HashMap::new(),
        given: HashMap::new(),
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
        let is_large = answer.len() > 100_000;
        drop((question, answer));
        if is_large {
            osmosis::trim();
        } else {
            osmosis::trim_sometimes();
        }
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
                apply::repair(place);
                self.peer = text(peer);
                let id = id(place)?;
                let names = unpack(left_out)?;
                self.place
                    .left_out
                    .extend(names.into_iter().map(<[u8]>::to_vec));
                Ok(id.into_bytes())
            }
            (b"flush", []) => {
                apply::flush(place);
                Ok(Bytes::new())
            }
            (b"boot", []) => Ok(boot()),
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
                let items = apply::give(place, name, &text(here), &target, &there)?;
                let out = stock::write(&items);
                self.given.insert(name.to_vec(), items);
                Ok(out)
            }
            (b"whole", [name]) => {
                let _lock = apply::lock(&place.state, name, false)?;
                let (now, items) = apply::whole(place, name)?;
                let out = pack(&[&now.write(), &stock::write(&items)]);
                self.given.insert(name.to_vec(), items);
                Ok(out)
            }
            (b"heal", [name, items, other]) => {
                let _lock = apply::lock(&place.state, name, false)?;
                apply::heal(place, name, &stock::read(items)?, &Snapshot::read(other)?)?;
                Ok(Bytes::new())
            }
            (b"pieces", [name, wanted @ ..]) => {
                let items = self.given.get(*name).ok_or("a wrong question")?;
                let mut out = Vec::new();
                for [item, start, size] in wanted.as_chunks().0 {
                    let item = usize::try_from(stock::number(item)?).ok();
                    let item = item.and_then(|item| items.get(item));
                    let item = item.ok_or("a wrong question")?;
                    let [start, size] = [stock::number(start)?, stock::number(size)?];
                    out.push(stock::piece(item, start, size)?);
                }
                Ok(pack(&out.iter().map(Vec::as_slice).collect::<Vec<_>>()))
            }
            (b"given", [name]) => {
                self.given.remove(*name);
                apply::forget(place, name);
                Ok(Bytes::new())
            }
            (b"have", [name, items]) => {
                let _lock = apply::lock(&place.state, name, false)?;
                let have = stock::have(&place.state, name, &stock::read(items)?)?;
                Ok(have.into_iter().flat_map(u64::to_be_bytes).collect())
            }
            (b"stock", [name, parts @ ..]) => {
                for [id, start, data] in parts.as_chunks().0 {
                    stock::put(&place.state, name, id, stock::number(start)?, data)?;
                }
                Ok(Bytes::new())
            }
            (b"got", [name]) => Ok(fs::read(apply::got(place, name)).unwrap_or_default()),
            (b"take", [name, before, target, items, mark]) => {
                let _lock = apply::lock(&place.state, name, false)?;
                let target = Snapshot::read(target)?;
                let items = stock::read(items)?;
                apply::take(place, name, &text(before), &target, &items, mark)?;
                Ok(Bytes::new())
            }
            (b"free", []) => Ok(apply::left(&place.state)?.to_be_bytes().to_vec()),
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
    let one = entry.map(|entry| (Name::from(&b"-"[..]), entry.clone()));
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
    fn of(seen: &Unit) -> Self {
        Self {
            hash: seen.hash.clone().into_bytes(),
            is_worktree: seen.kind == Kind::Worktree,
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
    /// One of the computers was started again since the last run.
    is_unsure: bool,
    /// Projects that were repaired: not again and again.
    healed: BTreeSet<Bytes>,
    /// By what they are about.
    problems: BTreeMap<Bytes, Vec<String>>,
    /// Others see there what is done, in this lane of it.
    board: Shared,
    lane: usize,
    /// No project with more bytes than this.
    limit: Option<u64>,
}

type Shared = Arc<Mutex<Board>>;

/// Only shown, so what a thread that ended left there is good enough.
fn look<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn sync(what: What, other: &[String]) -> Result<ExitCode, String> {
    let place = place()?;
    let lock = apply::lock(&place.state, b"sync", !what.is_timer);
    let Ok(_lock) = lock else {
        return Ok(ExitCode::SUCCESS);
    };
    turn(&place)?;
    let (state, is_timer) = (place.state.clone(), what.is_timer);
    let done = Client::open(place, other, &what, Shared::default(), 0).and_then(|mut client| {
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
    // Parts of projects that nobody asked for again.
    for name in ["stock", "given"] {
        for entry in fs::read_dir(state.join(name))
            .into_iter()
            .flatten()
            .flatten()
        {
            if age(&entry.path()).is_some_and(|age| age > 7 * 24 * HOUR) {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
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
    let there = other.iter().rev().find(|word| *word != "--");
    let board: Shared = Arc::new(Mutex::new(Board {
        process: std::process::id(),
        here: osmosis::host(),
        there: there.cloned().unwrap_or_default(),
        since: now().as_secs(),
        left_out: place.left_out.len() as u64,
        ..Board::default()
    }));
    let (path, shown) = (osmosis::board::path(&state), Arc::clone(&board));
    let disk = state.clone();
    std::thread::spawn(move || publish(&path, &disk, &shown));
    let mut watcher = Watcher::open(place, home()?)?;
    eprintln!("osmosis: watches {} directories here", watcher.count());
    look(&board).watched[0] = watcher.count() as u64;
    let (send, changes) = mpsc::channel();
    let mine = send.clone();
    std::thread::spawn(move || {
        loop {
            let done = watcher.wait(Duration::from_secs(3600));
            let is_end = done.is_err();
            if mine.send((0, Heard::Changes(done))).is_err() || is_end {
                return;
            }
        }
    });
    let mut wait = 5;
    for session in 1.. {
        let start = std::time::Instant::now();
        let ended = watch_once(other, session, &send, &changes, &board);
        {
            let mut board = look(&board);
            if board.is_connected {
                (board.is_connected, board.since) = (false, now().as_secs());
            }
            board.lanes = Default::default();
        }
        match ended {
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

/// Writes the board for `osmosis monitor`, when it is not the same as before.
#[cfg(target_os = "linux")]
fn publish(path: &Path, state: &Path, board: &Mutex<Board>) {
    use std::sync::atomic::Ordering;

    let count = || [&link::SENT, &link::RECEIVED].map(|count| count.load(Ordering::Relaxed));
    let (mut last, mut before) = (String::new(), count());
    for tick in 0..=u64::MAX {
        let free = (tick % 120 == 0).then(|| apply::left(state).unwrap_or_default());
        let text = {
            let mut board = look(board);
            if tick % 2 == 0 {
                let now = count();
                board.speed([now[0] - before[0], now[1] - before[1]]);
                before = now;
            }
            if let Some(free) = free {
                board.free[0] = free;
            }
            board.write()
        };
        if text != last {
            // Nothing depends on it.
            let _ = apply::replace(path, text.as_bytes());
            last = text;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// With the number of the connection that it comes from, or 0 for this computer.
#[cfg(target_os = "linux")]
enum Heard {
    Changes(Result<osmosis::watch::Changes, String>),
    /// The queue did a project: what is wrong with it, or why the connection ended.
    Done(Bytes, Result<Vec<String>, String>),
}

/// Large and new projects. They have a connection of their own, so that small changes go past them.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct Queue {
    names: std::collections::VecDeque<Bytes>,
    /// It works on this one, and it changed meanwhile.
    active: Option<Bytes>,
    is_again: bool,
    finished: u64,
    is_over: bool,
}

#[cfg(target_os = "linux")]
impl Queue {
    /// Is it already here? Then it need not be done anywhere else.
    fn has(&mut self, name: &Bytes) -> bool {
        let is_active = self.active.as_ref() == Some(name);
        self.is_again |= is_active;
        is_active || self.names.contains(name)
    }

    fn next(&mut self) -> Option<Bytes> {
        self.active = self.names.pop_front();
        self.active.clone()
    }

    fn finish(&mut self) {
        let name = self.active.take();
        if std::mem::take(&mut self.is_again) {
            self.names.extend(name);
        } else {
            self.finished += 1;
        }
    }

    fn show(&mut self, board: &mut Board) {
        if self.names.is_empty() && self.active.is_none() {
            self.finished = 0;
        }
        board.waiting = self.names.len() as u64;
        board.finished = self.finished;
        board.next = self.names.iter().take(10).map(|name| text(name)).collect();
    }
}

#[cfg(target_os = "linux")]
type Waiting = Arc<(Mutex<Queue>, std::sync::Condvar)>;

/// Does what is in the queue, one after the other, until the connection ends.
#[cfg(target_os = "linux")]
fn work_off(
    client: &mut Client,
    session: u32,
    waiting: &Waiting,
    send: &std::sync::mpsc::Sender<(u32, Heard)>,
) {
    let (queue, bell) = &**waiting;
    loop {
        if let Ok(free) = client.link.ask(&[b"free"]) {
            look(&client.board).free[1] = stock::number(&free).unwrap_or_default();
        }
        let name = {
            let mut queue = look(queue);
            loop {
                if queue.is_over {
                    return;
                }
                if let Some(name) = queue.next() {
                    queue.show(&mut look(&client.board));
                    break name;
                }
                queue = bell.wait(queue).unwrap_or_else(PoisonError::into_inner);
            }
        };
        client.problems.clear();
        let done = match client.one(&name, None, true) {
            Ok(()) => Ok(client.problems()),
            Err(Failed::Here(error) | Failed::Away(error)) => Err(error),
        };
        {
            let mut queue = look(queue);
            queue.finish();
            queue.show(&mut look(&client.board));
        }
        let is_end = done.is_err();
        if send.send((session, Heard::Done(name, done))).is_err() || is_end {
            return;
        }
    }
}

/// Until the connection ends.
#[cfg(target_os = "linux")]
fn watch_once(
    other: &[String],
    session: u32,
    send: &std::sync::mpsc::Sender<(u32, Heard)>,
    changes: &std::sync::mpsc::Receiver<(u32, Heard)>,
    board: &Shared,
) -> Failed {
    let what = What {
        names: Vec::new(),
        conversations: true,
        choice: None,
        is_timer: true,
        is_dry: false,
    };
    let open = |lane| {
        let place = place().map_err(Failed::Here)?;
        Client::open(place, other, &what, Arc::clone(board), lane)
    };
    let (ears, mut client, mut second) = match (open(0), open(0), open(1)) {
        (Ok(ears), Ok(client), Ok(second)) => (ears, client, second),
        (Err(error), ..) | (_, Err(error), _) | (.., Err(error)) => return error,
    };
    client.limit = Some(MUCH);
    // Until they are looked at again: what was told is not told again after each new connection.
    for line in problem_lines(&client.place.state) {
        if let Some((about, _)) = line.split_once(": ") {
            let about = about.as_bytes().to_vec();
            client.problems.entry(about).or_default().push(line);
        }
    }
    let mut link = ears.link;
    // From here on no change there is missed: then a run that looks at all.
    match link.ask(&[b"watch", b"0"]) {
        Ok(count) => {
            let count = text(&count);
            eprintln!("osmosis: and {count} there");
            let mut board = look(board);
            board.watched[1] = count.parse().unwrap_or_default();
            (board.is_connected, board.since) = (true, now().as_secs());
        }
        Err(error) => return error,
    }
    let waiting = Waiting::default();
    let (ear, queue) = (send.clone(), Arc::clone(&waiting));
    std::thread::spawn(move || {
        while !look(&queue.0).is_over {
            let done = link.ask(&[b"watch", b"60"]).and_then(|data| {
                let changes = osmosis::watch::Changes::read(&data);
                changes.map_err(Failed::Here)
            });
            let done = done.map_err(|error| match error {
                Failed::Here(error) | Failed::Away(error) => error,
            });
            let is_end = done.is_err();
            if ear.send((session, Heard::Changes(done))).is_err() || is_end {
                return;
            }
        }
    });
    let (send, queue) = (send.clone(), Arc::clone(&waiting));
    std::thread::spawn(move || work_off(&mut second, session, &queue, &send));
    let mut worker = Worker {
        client,
        due: HashMap::new(),
        rest: HashMap::new(),
        rest_of_files: HashMap::new(),
        files: vec![HashMap::new(); FOLDERS.len()],
        turn: String::new(),
        waiting: Arc::clone(&waiting),
    };
    let Err(error) = worker.run(session, changes);
    look(&waiting.0).is_over = true;
    waiting.1.notify_all();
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
    due: HashMap<Task, std::time::Instant>,
    /// Not before this time again: a file that changes all the time must not take all the power.
    rest: HashMap<Task, std::time::Instant>,
    /// Of each folder the files that changed, and when each of them is due: a large conversation that goes
    /// on all the time must not hold up the others.
    files: Vec<HashMap<Bytes, std::time::Instant>>,
    rest_of_files: HashMap<(usize, Bytes), std::time::Instant>,
    turn: String,
    waiting: Waiting,
}

#[cfg(target_os = "linux")]
impl Worker {
    fn run(
        &mut self,
        session: u32,
        changes: &std::sync::mpsc::Receiver<(u32, Heard)>,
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
                    Ok((from, heard)) if from == 0 || from == session => self.hear(from, heard)?,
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

            let took = now.elapsed();
            let (shortest, longest) = match task {
                Task::All => (60, 600),
                Task::Folder(_) => (1, 2),
                Task::Unit(_) => (1, 8),
            };
            let [shortest, longest] = [shortest, longest].map(Duration::from_secs);
            let rest = (took * 8).clamp(shortest, longest);
            self.rest.insert(task.clone(), Instant::now() + rest);
            if let Task::Folder(number) = task
                && let Some(time) = self.files[number].values().min()
            {
                self.due.insert(task.clone(), *time);
            }
            if task == Task::All {
                osmosis::trim();
                self.due
                    .insert(Task::All, Instant::now() + Duration::from_secs(30 * 60));
                forget(&state);
            }
            self.tell();
            osmosis::trim_sometimes();
        }
    }

    fn hear(&mut self, from: u32, heard: Heard) -> Result<(), Failed> {
        match heard {
            Heard::Changes(Ok(changes)) => {
                if from != 0 {
                    reached(&self.client.place.state);
                }
                self.note(changes);
            }
            Heard::Changes(Err(error)) if from == 0 => return Err(Failed::Here(error)),
            Heard::Changes(Err(error)) | Heard::Done(_, Err(error)) => {
                return Err(Failed::Away(error));
            }
            Heard::Done(name, Ok(problems)) => {
                self.client.problems.remove(&name);
                if !problems.is_empty() {
                    self.client.problems.insert(name, problems);
                }
                self.tell();
            }
        }
        Ok(())
    }

    /// Says what is wrong, and plans what can be better later.
    fn tell(&mut self) {
        let problems = self.client.problems();
        tell(&self.client.place.state, &problems, true);
        for (about, all) in &self.client.problems {
            // Of a folder the next run compares all.
            let folder = FOLDERS.iter().position(|each| folder_key(each) == *about);
            if folder.is_some() || all.iter().any(|each| each.contains(LATER)) {
                let task = folder.map_or_else(|| Task::Unit(about.clone()), Task::Folder);
                let time = std::time::Instant::now() + Duration::from_secs(10);
                self.due.entry(task).or_insert(time);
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
            let now = std::time::Instant::now();
            let of_file = self.rest_of_files.get(&(number, name.clone()));
            let time = of_file.map_or(now, |time| now.max(*time));
            self.files[number].entry(name).or_insert(time);
            let task = Task::Folder(number);
            let time = self.rest.get(&task).map_or(time, |rest| time.max(*rest));
            let due = self.due.entry(task).or_insert(time);
            *due = time.min(*due);
        }
    }

    fn work(&mut self, task: &Task) -> Result<(), Failed> {
        match task {
            Task::All => {
                self.client.folders.clear();
                self.files.iter_mut().for_each(HashMap::clear);
                let mut old = std::mem::take(&mut self.client.problems);
                self.client.all_folders()?;
                self.client.show("all projects".into());
                let names = self.client.different();
                self.client.shown(String::new(), None);
                let mut names = names?;
                // The small ones first, but the branches of a worktree are in its project.
                names.sort();
                let mut queue = look(&self.waiting.0);
                if let Some(name) = &queue.active {
                    // It was read in the middle of the work.
                    self.client.problems.remove(name);
                }
                for (.., name) in names {
                    // Until it is done again it is as it was.
                    if let Some(problems) = old.remove(&name) {
                        self.client.problems.insert(name.clone(), problems);
                    }
                    if !queue.has(&name) {
                        queue.names.push_back(name);
                    }
                }
                queue.show(&mut look(&self.client.board));
                self.waiting.1.notify_all();
                Ok(())
            }
            Task::Unit(name) => {
                if self.client.is_left_out(name) || look(&self.waiting.0).has(name) {
                    return Ok(());
                }
                self.client.problems.remove(name);
                self.client.one(name, None, true)?;
                let problems = self.client.problems.get(name);
                if problems.is_some_and(|all| all.iter().any(|each| each.contains(TOO_MUCH))) {
                    self.client.problems.remove(name);
                    let mut queue = look(&self.waiting.0);
                    // Somebody works on it now.
                    queue.names.push_front(name.clone());
                    queue.show(&mut look(&self.client.board));
                    self.waiting.1.notify_all();
                }
                Ok(())
            }
            Task::Folder(number) => {
                let start = std::time::Instant::now();
                let due = self.files[*number].extract_if(|_, time| *time <= start);
                let names: BTreeSet<Bytes> = due.map(|(name, _)| name).collect();
                let folder = &FOLDERS[*number];
                self.client.problems.remove(&folder_key(folder));
                self.client.one_folder(folder, Some(&names))?;
                let (now, long) = (std::time::Instant::now(), start.elapsed() * 8);
                self.rest_of_files.retain(|_, time| *time > now);
                for name in names {
                    let size = self.client.size_of(folder, &name);
                    let longest = if size < 2_000_000 { 4 } else { 30 };
                    let [shortest, longest] = [4, longest].map(Duration::from_secs);
                    let time = now + long.clamp(shortest, longest);
                    self.rest_of_files.insert((*number, name), time);
                }
                Ok(())
            }
        }
    }
}

/// Another one after each start of the computer.
fn boot() -> Bytes {
    fs::read("/proc/sys/kernel/random/boot_id").unwrap_or_default()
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
        // A person cannot do anything about a note.
        if is_due && !told && !crate::monitor::is_note(&line) {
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

/// Since when, in seconds since 1970, and what.
fn problems_since(state: &Path) -> Vec<(u64, String)> {
    let problems = fs::read_to_string(state.join("problems")).unwrap_or_default();
    let one = |line: &str| {
        let mut fields = line.splitn(3, '\t');
        let since = fields.next().and_then(|since| since.parse().ok());
        let what = fields.nth(1).unwrap_or_default().to_owned();
        (since.unwrap_or_default(), what)
    };
    problems.lines().map(one).collect()
}

#[cfg(target_os = "linux")]
fn problem_lines(state: &Path) -> impl Iterator<Item = String> {
    problems_since(state).into_iter().map(|(_, what)| what)
}

/// For a person.
fn open_problems(state: &Path) -> Vec<(u64, String)> {
    let mut all = problems_since(state);
    for (_, what) in &mut all {
        *what = what.replace(LATER, "");
    }
    all
}

pub fn status() -> Result<ExitCode, String> {
    let state = place()?.state;
    match age(&state.join("reached")) {
        Some(age) => println!("the other computer answered {} minutes ago", age / 60),
        None => println!("there was no sync yet"),
    }
    let (notes, problems): (Vec<_>, Vec<_>) = open_problems(&state)
        .into_iter()
        .partition(|(_, what)| crate::monitor::is_note(what));
    for (_, what) in &notes {
        println!("{what}");
    }
    for (since, what) in &problems {
        let minutes = now().as_secs().saturating_sub(*since) / 60;
        println!("needs you since {minutes} minutes: {what}");
    }
    Ok(if problems.is_empty() {
        println!("nothing needs you");
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

pub fn monitor() -> Result<ExitCode, String> {
    let state = place()?.state;
    let path = osmosis::board::path(&state);
    crate::monitor::run(|| {
        let board = Board::read(&fs::read_to_string(&path).ok()?)?;
        // After a crash the file is still there.
        let program = fs::read_to_string(format!("/proc/{}/comm", board.process)).ok()?;
        (program.trim_end() == "osmosis").then(|| (board, open_problems(&state)))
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
    fn open(
        place: Place,
        other: &[String],
        what: &What,
        board: Shared,
        lane: usize,
    ) -> Result<Self, Failed> {
        let id = id(&place).map_err(Failed::Here)?;
        if !what.is_dry {
            apply::repair(&place);
        }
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
            is_unsure: false,
            healed: BTreeSet::new(),
            problems: BTreeMap::new(),
            board,
            lane,
            limit: None,
        })
    }

    fn run(&mut self, what: &What) -> Result<(), Failed> {
        // Small and urgent: agents go on with them on the other computer.
        if what.conversations {
            self.all_folders()?;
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
            let mut different = self.different()?;
            // The branches of a worktree are in its project.
            different.sort_by(|a, b| (a.0, &a.2).cmp(&(b.0, &b.2)));
            names = different.into_iter().map(|(.., name)| name).collect();
        }
        for name in names {
            let choice = what.choice.filter(|_| what.names.contains(&name));
            self.one(&name, choice, what.names.is_empty())?;
        }
        Ok(())
    }

    fn lane(&self, change: impl FnOnce(&mut Lane)) {
        change(&mut look(&self.board).lanes[self.lane]);
    }

    /// Shows that it works on `name` now.
    fn show(&self, name: String) {
        self.lane(|lane| {
            *lane = Lane {
                name,
                since: now().as_secs(),
                ..Lane::default()
            }
        });
    }

    /// Shows what was done, if it was more than nothing.
    fn shown(&self, name: String, what: Option<&str>) {
        let mut board = look(&self.board);
        let lane = std::mem::take(&mut board.lanes[self.lane]);
        if let Some(what) = what {
            board.event(Event {
                time: now().as_secs(),
                what: what.to_owned(),
                name,
                size: lane.size,
            });
        }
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
        self.show(text(name));
        let mut done = self.project(name, choice);
        if let Err(Failed::Here(error)) = &done
            && !self.is_dry
            && apply::is_broken(error)
            && self.healed.insert(name.to_vec())
        {
            let is_here = error.starts_with("here: ");
            done = match self.heal(name, is_here) {
                Ok(()) => self.project(name, choice),
                Err(Failed::Here(more)) if more == TOO_MUCH => {
                    self.healed.remove(name);
                    Err(Failed::Here(more))
                }
                Err(Failed::Here(more)) => Err(Failed::Here(format!("{error}. No repair: {more}"))),
                Err(away) => Err(away),
            };
        }
        let what = done.as_ref().ok().filter(|done| **done != "the same");
        self.shown(text(name), what.copied());
        match done {
            Ok("the same") if self.is_timer || is_found => {}
            Err(Failed::Here(error)) if is_found && error == NO_PROJECT => {}
            Ok(done) => println!("{}: {done}", text(name)),
            Err(Failed::Here(error)) => self.problem(name, &error),
            Err(error) => return Err(error),
        }
        Ok(())
    }

    /// The other computer has what a power cut took from the repository.
    fn heal(&mut self, name: &[u8], is_here: bool) -> Result<(), Failed> {
        let mine = Failed::Here;
        let _lock = apply::lock(&self.place.state, name, false).map_err(mine)?;
        if is_here {
            let answer = self.link.ask(&[b"whole", name]).map_err(theirs)?;
            let parts = unpack(&answer).map_err(mine)?;
            let [other, items] = parts[..] else {
                return Err(mine("the data is cut off".into()));
            };
            let items = stock::read(items).map_err(mine)?;
            self.bring(name, &items)?;
            let other = Snapshot::read(other).map_err(mine)?;
            apply::heal(&self.place, name, &items, &other).map_err(mine)?;
            self.link.ask(&[b"given", name]).map_err(theirs)?;
        } else {
            let (now, items) = apply::whole(&self.place, name).map_err(mine)?;
            self.send(name, &items)?;
            let question = [&b"heal"[..], name, &stock::write(&items), &now.write()];
            self.link.ask(&question).map_err(theirs)?;
            apply::forget(&self.place, name);
        }
        println!("{}: repaired with the other computer", text(name));
        Ok(())
    }

    fn all_folders(&mut self) -> Result<(), Failed> {
        let path = self.place.state.join("boots");
        let there = self.link.ask(&[b"boot"])?;
        let boots = [boot(), there].concat();
        let last = fs::read(&path).unwrap_or_default();
        self.is_unsure = last != boots;
        for folder in &FOLDERS {
            self.one_folder(folder, None)?;
        }
        self.is_unsure = false;
        if last != boots && !self.is_dry {
            apply::replace(&path, &boots).map_err(Failed::Here)?;
        }
        Ok(())
    }

    fn one_folder(
        &mut self,
        folder: &'static Folder,
        names: Option<&BTreeSet<Bytes>>,
    ) -> Result<(), Failed> {
        let title = format!("{} of {}", folder.what, folder.name);
        self.show(title.clone());
        let done = self.folder(folder, names);
        let count = done.as_ref().copied().unwrap_or_default();
        let what = match count {
            0 => None,
            1 => Some("1 file".to_owned()),
            _ => Some(format!("{count} files")),
        };
        self.shown(title, what.as_deref());
        match done {
            Err(Failed::Here(error)) => {
                // What is in memory may be wrong now.
                self.folders.remove(folder.name);
                self.problem(&folder_key(folder), &error);
                Ok(())
            }
            done => done.map(|_| ()),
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

    /// Before a note that both have the same.
    fn flush(&mut self) -> Result<(), Failed> {
        self.link.start(&[b"flush"])?;
        apply::flush(&self.place);
        self.link.answer().map(|_| ())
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
        apply::replace_sure(&path, &data)
    }

    fn base(&self, name: &[u8]) -> Option<Snapshot> {
        let data = fs::read(self.base_path(name)).ok()?;
        Snapshot::read(unpack(&data).ok()?.get(1)?).ok()
    }

    /// The projects that are not the same on both, in the order in which they can be written.
    /// With whether it is a worktree, and the number of its files.
    fn different(&mut self) -> Result<Vec<(bool, usize, Bytes)>, Failed> {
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
        let mut known = HashMap::new();
        let bases = self.base_path(b"").with_file_name("");
        for entry in fs::read_dir(bases).into_iter().flatten().flatten() {
            let data = fs::read(entry.path()).unwrap_or_default();
            if let Ok([name, base]) = unpack(&data).as_deref() {
                names.insert(name.to_vec());
                known.insert(name.to_vec(), hash(base));
            }
        }
        names.retain(|name| !self.is_left_out(name));

        let (mut different, mut same) = (Vec::new(), Vec::new());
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
                && a.hash.as_bytes() == b.hash
            {
                if known.get(&name) != Some(&a.hash) {
                    same.push((name, a.hash.clone()));
                }
                continue;
            }
            let is_worktree =
                a.is_some_and(|a| a.kind == Kind::Worktree) || b.is_some_and(|b| b.is_worktree);
            let count = a.map_or(0, |a| a.count);
            different.push((is_worktree, count, name));
        }
        if !self.is_dry && !same.is_empty() {
            self.flush()?;
            for (name, hash) in same {
                // Else it changed meanwhile, and is looked at again.
                if let Ok(now) = self.place.snapshot(&name)
                    && now.hash() == hash
                {
                    self.save_base(&name, &now).map_err(Failed::Here)?;
                }
            }
        }
        Ok(different)
    }

    /// What was done, or why nothing was.
    fn project(&mut self, name: &[u8], choice: Option<Use>) -> Result<&'static str, Failed> {
        let mine = Failed::Here;
        let _lock = apply::lock(&self.place.state, name, false).map_err(mine)?;
        let there = self.link.ask(&[b"snapshot", name]).map_err(theirs)?;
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
            match self.project(&main, None) {
                Err(Failed::Away(error)) => return Err(Failed::Away(error)),
                Err(Failed::Here(error)) if error.contains(LATER) || error == TOO_MUCH => {
                    return Err(mine(error));
                }
                _ => {}
            }
        }
        let mut base = self.base(name);
        if [&here, &there].iter().all(|all| all.kind == Kind::Absent) && base.is_none() {
            return Err(mine(NO_PROJECT.into()));
        }
        let sent_path = self.base_path(name).with_added_extension("sent");
        if let Some(sent) = fs::read(&sent_path)
            .ok()
            .and_then(|data| Sent::read(&data).ok())
        {
            // The last run was cut off, and nobody said how far it came.
            let got_there = self.link.ask(&[b"got", name]).map_err(theirs)?;
            let got_here = fs::read(apply::got(&self.place, name)).unwrap_or_default();
            let is_whole = [(0, got_here), (1, got_there)]
                .map(|(side, got)| got == sent.mark || sent.before[side] == sent.target);
            base = Some(sent.base(base.as_ref(), [&here, &there], is_whole));
        }
        let target = match plan(base.as_ref(), &here, &there, choice) {
            Plan::Same => {
                if !self.is_dry {
                    if base.as_ref() != Some(&here) {
                        self.flush()?;
                        self.save_base(name, &here).map_err(mine)?;
                    }
                    let _ = fs::remove_file(&sent_path);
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
        let state = target.write();
        // What comes is read before anything is written there.
        let from_there = if here == *target {
            None
        } else {
            let hash = there.hash();
            let question = [b"give", name, hash.as_bytes(), &state, &here.write()];
            let items = self.link.ask(&question).map_err(theirs)?;
            let items = stock::read(&items).map_err(mine)?;
            self.bring(name, &items)?;
            Some(items)
        };
        // From here on a part of it can be there. What both had is kept until all is done.
        if let Some(base) = &base {
            self.save_base(name, base).map_err(mine)?;
        }
        let mark = format!("{} {}", self.peer, now().as_nanos()).into_bytes();
        let sent = Sent {
            mark: mark.clone(),
            target: (*target).clone(),
            before: [here.clone(), there.clone()],
        };
        if there != *target {
            let items = apply::give(&self.place, name, &here.hash(), &target, &there);
            let items = items.map_err(|error| mine(format!("here: {error}")))?;
            self.send(name, &items)?;
            let items = stock::write(&items);
            let hash = there.hash();
            apply::replace_sure(&sent_path, &sent.write()).map_err(mine)?;
            let question = [b"take", name, hash.as_bytes(), &state, &items, &mark];
            let done = self.link.ask(&question);
            if !matches!(done, Err(Failed::Away(_))) {
                // Also after an error: what was wrong must not be sent again.
                apply::forget(&self.place, name);
            }
            done.map_err(theirs)?;
        }
        if let Some(items) = &from_there {
            apply::replace_sure(&sent_path, &sent.write()).map_err(mine)?;
            let done = apply::take(&self.place, name, &here.hash(), &target, items, &mark);
            done.map_err(|error| mine(format!("here: {error}")))?;
            if items.iter().any(|item| item.kind == stock::OBJECTS) {
                self.link.ask(&[b"given", name]).map_err(theirs)?;
            }
        }
        self.flush()?;
        self.save_base(name, &target).map_err(mine)?;
        let _ = fs::remove_file(&sent_path);
        Ok(match (from_there.is_some(), there != *target) {
            (true, true) => "merged",
            (true, false) => "taken from there",
            _ => "given",
        })
    }

    /// Shows how much there is to do. An error when it is more than this connection is for.
    fn begin(&self, items: &[Content], have: &[u64], is_from_there: bool) -> Result<(), Failed> {
        let size = items.iter().map(|item| item.size).sum::<u64>();
        let before = have.iter().sum::<u64>();
        if self.limit.is_some_and(|limit| size - before > limit) {
            return Err(Failed::Here(TOO_MUCH.into()));
        }
        self.lane(|lane| {
            lane.is_from_there = is_from_there;
            lane.size += size;
            lane.done += before;
            lane.before += before;
            lane.since = now().as_secs();
        });
        Ok(())
    }

    /// Bytes of conversations. How many come is only known when they are there.
    fn moved(&self, size: usize, is_from_there: bool) {
        self.lane(|lane| {
            lane.is_from_there = is_from_there;
            lane.done += size as u64;
            lane.size += size as u64;
        });
    }

    /// Sends the content of a project there. Nothing of the project changes yet.
    fn send(&mut self, name: &[u8], items: &[Content]) -> Result<(), Failed> {
        if items.is_empty() {
            return Ok(());
        }
        let have = self.link.ask(&[b"have", name, &stock::write(items)]);
        let have = have.map_err(theirs)?;
        let have: Vec<_> = have
            .as_chunks()
            .0
            .iter()
            .copied()
            .map(u64::from_be_bytes)
            .collect();
        self.begin(items, &have, false)?;
        for message in stock::messages(items, &have) {
            let mut pieces = Vec::new();
            for part in &message {
                let piece = stock::piece(&items[part.item], part.start, part.size);
                let piece = piece.map_err(|error| Failed::Here(format!("here: {error}")))?;
                pieces.push((&items[part.item].id, part.start.to_be_bytes(), piece));
            }
            let mut question: Vec<&[u8]> = vec![b"stock", name];
            for (id, start, piece) in &pieces {
                question.extend([&id[..], start, piece]);
            }
            self.link.ask(&question).map_err(theirs)?;
            let size = message.iter().map(|part| part.size).sum::<u64>();
            self.lane(|lane| lane.done += size);
        }
        Ok(())
    }

    /// Brings the content of a project from there.
    fn bring(&mut self, name: &[u8], items: &[Content]) -> Result<(), Failed> {
        let mine = |error: String| Failed::Here(format!("here: {error}"));
        let state = self.place.state.clone();
        let have = stock::have(&state, name, items).map_err(mine)?;
        self.begin(items, &have, true)?;
        for message in stock::messages(items, &have) {
            let numbers: Vec<_> = message
                .iter()
                .flat_map(|part| [part.item as u64, part.start, part.size])
                .map(u64::to_be_bytes)
                .collect();
            let mut question: Vec<&[u8]> = vec![b"pieces", name];
            question.extend(numbers.iter().map(|number| &number[..]));
            let answer = self.link.ask(&question).map_err(theirs)?;
            let pieces = unpack(&answer).map_err(mine)?;
            if pieces.len() != message.len() {
                return Err(mine("the data is cut off".into()));
            }
            for (part, piece) in message.iter().zip(pieces) {
                let id = &items[part.item].id;
                stock::put(&state, name, id, part.start, piece).map_err(mine)?;
            }
            let size = message.iter().map(|part| part.size).sum::<u64>();
            self.lane(|lane| lane.done += size);
        }
        Ok(())
    }

    /// With `names` only these files, and those below them.
    #[cfg(target_os = "linux")]
    fn size_of(&self, folder: &Folder, name: &[u8]) -> u64 {
        let known = self.folders.get(folder.name);
        known
            .and_then(|local| local.now.get(name))
            .map_or(0, |entry| entry.size)
    }

    fn folder(
        &mut self,
        folder: &'static Folder,
        names: Option<&BTreeSet<Bytes>>,
    ) -> Result<usize, Failed> {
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
                let mut all: BTreeSet<Name> = there.keys().cloned().collect();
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
                let mut names: BTreeSet<Name> = local.now.keys().cloned().collect();
                names.extend(base.keys().chain(there.keys()).cloned());
                (local, there, names)
            }
        };
        if self.is_dry {
            say_steps(folder, &local.base.table, &local.now, &there);
            return Ok(0);
        }
        // What both have at the end.
        let mut new = Table::new();
        let (mut takes, mut gives) = (Vec::new(), Vec::new());
        let mut count = 0;
        for name in &names {
            let (a, b) = (local.now.get(name).cloned(), there.get(name));
            let was = local.base.table.get(name);
            let step = match folder::step(was, a.as_ref(), b, folder.deletes) {
                // The end of a file can be lost in a power cut: that is not new work.
                Step::Take | Step::Give
                    if self.is_unsure
                        && a.is_some()
                        && b.is_some()
                        && name.ends_with(b".jsonl") =>
                {
                    Step::Both
                }
                step => step,
            };
            match step {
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
                    if let Some(entry) = self.both(folder, &mut local, name, b)? {
                        done(&mut new, name, entry.as_ref());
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
            self.moved(answer.len(), true);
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
                    files.push((name, entry.as_ref(), some(there.get::<Name>(name)), given));
                }
            }
            let mut question: Vec<&[u8]> = vec![b"put", id];
            for (name, _, before, given) in &files {
                question.extend([&name[..], before, b"", given]);
            }
            let size = question.iter().map(|part| part.len()).sum();
            let answer = self.link.ask(&question)?;
            self.moved(size, false);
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
        Ok(count)
    }

    /// Both computers wrote to one file. When one went on where the other one stopped, nothing is lost.
    /// Else the newer one stays, and the other one is kept: nobody has to do anything. The answer is what
    /// both have now, or nothing when that was not possible.
    fn both(
        &mut self,
        folder: &Folder,
        local: &mut Local,
        name: &[u8],
        there: Option<&Entry>,
    ) -> Result<Option<Option<Entry>>, Failed> {
        let mine = Failed::Here;
        if folder.asks {
            return Err(mine(format!(
                "{}/{} is not the same on both computers. Nothing was written. Move the wrong one away",
                local.root.display(),
                text(name)
            )));
        }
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
            return Ok(None);
        };
        let ours = |is_done: bool| is_done.then(|| here.cloned());
        let theirs = |is_done: bool| is_done.then(|| there.cloned());
        let question = |keep| [&b"put"[..], id, name, there_was, keep, &given];
        if is_start {
            return Ok(ours(first(&self.link.ask(&question(b""))?)? == [1]));
        }
        let answer = self.link.ask(&[b"fetch", id, name, &local.blocks(name)])?;
        let parts = unpack(&answer).map_err(mine)?;
        let [fetched, is_start] = parts[..] else {
            return Err(mine("the data is cut off".into()));
        };
        if fetched.is_empty() {
            return Ok(None);
        }
        if is_start == [1] {
            let is_done = local.take(name, here, fetched).map_err(mine)?;
            return Ok(theirs(is_done));
        }
        let time = self.link.ask(&[b"modified", id, name])?;
        let time = <[u8; 16]>::try_from(&time[..]).map_err(|_| mine("a wrong time".into()))?;
        let is_newer_there = i128::from_be_bytes(time) > local.modified(name);
        let (done, kept) = if is_newer_there {
            let kept = local.keep(name).map_err(mine)?;
            let is_done = local.take(name, here, fetched).map_err(mine)?;
            (theirs(is_done), kept.display().to_string())
        } else {
            let put = self.link.ask(&question(b"keep"))?;
            let kept = "~/.local/state/osmosis/folders/replaced there";
            (ours(first(&put)? == [1]), kept.to_owned())
        };
        if done.is_some() {
            let name = text(name);
            eprintln!("osmosis: {name} changed on both. The newer one stays, the other is {kept}");
        }
        Ok(done)
    }
}

/// An error of the other computer.
fn theirs(error: Failed) -> Failed {
    match error {
        Failed::Here(error) => Failed::Here(format!("there: {error}")),
        away => away,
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
        Some(entry) => table.insert(name.into(), entry.clone()),
        None => table.remove(name),
    };
}

/// Notes that both have `entry` now.
fn done(new: &mut Table, name: &[u8], entry: Option<&Entry>) {
    new.insert(name.into(), entry.cloned().unwrap_or_else(folder::gone));
}

/// Parts that fit in one message.
fn batches<'a, E: std::borrow::Borrow<Entry>>(
    files: &'a [(&'a Name, Option<E>)],
) -> impl Iterator<Item = &'a [(&'a Name, Option<E>)]> {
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
