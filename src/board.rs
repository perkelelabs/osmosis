//! What the sync that runs on does right now. It writes this to a file, and `osmosis monitor` shows it.

use std::collections::VecDeque;
use std::fmt::Write;
use std::path::{Path, PathBuf};

/// Latest first.
const EVENTS: usize = 100;
/// Seconds.
const SPEEDS: usize = 60;

/// Work on one project or on conversations.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lane {
    /// Empty: it waits for work.
    pub name: String,
    pub is_from_there: bool,
    /// Bytes. Both are 0 while it looks at what there is to do.
    pub done: u64,
    pub size: u64,
    /// Seconds since 1970.
    pub since: u64,
    /// `done` at the start: what came in an earlier try.
    pub before: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    pub time: u64,
    /// `given`, `taken from there` or `merged`.
    pub what: String,
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Board {
    pub process: u32,
    pub here: String,
    pub there: String,
    /// Since when there is a connection, or none.
    pub is_connected: bool,
    pub since: u64,
    /// Changes at once, and large or new projects.
    pub lanes: [Lane; 2],
    /// The first projects that wait, and how many there are.
    pub next: Vec<String>,
    pub waiting: u64,
    /// Since nothing waited last.
    pub finished: u64,
    /// Directories.
    pub watched: [u64; 2],
    pub left_out: u64,
    /// KB on the disk, here and there.
    pub free: [u64; 2],
    /// Bytes to there and from there in each second, latest last.
    pub speeds: VecDeque<[u64; 2]>,
    pub events: VecDeque<Event>,
}

impl Board {
    pub fn event(&mut self, event: Event) {
        self.events.push_front(event);
        self.events.truncate(EVENTS);
    }

    pub fn speed(&mut self, bytes: [u64; 2]) {
        self.speeds.push_back(bytes);
        while self.speeds.len() > SPEEDS {
            self.speeds.pop_front();
        }
    }

    /// A line for each thing, with tabs in it.
    pub fn write(&self) -> String {
        let plain = |text: &str| text.replace(['\t', '\n'], " ");
        let mut out = String::new();
        let mut line = |fields: &[String]| {
            let _ = writeln!(out, "{}", fields.join("\t"));
        };
        let texts = |name: &str, numbers: &[u64]| {
            let mut all = vec![name.to_owned()];
            all.extend(numbers.iter().map(u64::to_string));
            all
        };
        line(&["computers".into(), plain(&self.here), plain(&self.there)]);
        line(&texts(
            "state",
            &[
                self.process.into(),
                self.is_connected.into(),
                self.since,
                self.waiting,
                self.finished,
                self.left_out,
                self.watched[0],
                self.watched[1],
                self.free[0],
                self.free[1],
            ],
        ));
        for lane in &self.lanes {
            let numbers = [
                lane.is_from_there.into(),
                lane.done,
                lane.size,
                lane.since,
                lane.before,
            ];
            let mut all = texts("lane", &numbers);
            all.push(plain(&lane.name));
            line(&all);
        }
        for name in &self.next {
            line(&["next".into(), plain(name)]);
        }
        for speed in &self.speeds {
            line(&texts("speed", speed));
        }
        for event in &self.events {
            let mut all = texts("event", &[event.time, event.size]);
            all.extend([plain(&event.what), plain(&event.name)]);
            line(&all);
        }
        out
    }

    pub fn read(text: &str) -> Option<Self> {
        let mut board = Self::default();
        let mut lanes = 0;
        for line in text.lines() {
            let fields: Vec<_> = line.split('\t').collect();
            let number = |place: usize| fields.get(place)?.parse::<u64>().ok();
            let words = |place: usize| Some((*fields.get(place)?).to_owned());
            match fields[0] {
                "computers" => (board.here, board.there) = (words(1)?, words(2)?),
                "state" => {
                    board.process = number(1)?.try_into().ok()?;
                    board.is_connected = number(2)? == 1;
                    board.since = number(3)?;
                    board.waiting = number(4)?;
                    board.finished = number(5)?;
                    board.left_out = number(6)?;
                    board.watched = [number(7)?, number(8)?];
                    board.free = [number(9)?, number(10)?];
                }
                "lane" => {
                    *board.lanes.get_mut(lanes)? = Lane {
                        is_from_there: number(1)? == 1,
                        done: number(2)?,
                        size: number(3)?,
                        since: number(4)?,
                        before: number(5)?,
                        name: words(6)?,
                    };
                    lanes += 1;
                }
                "next" => board.next.push(words(1)?),
                "speed" => board.speeds.push_back([number(1)?, number(2)?]),
                "event" => board.events.push_back(Event {
                    time: number(1)?,
                    size: number(2)?,
                    what: words(3)?,
                    name: words(4)?,
                }),
                _ => {}
            }
        }
        (lanes == 2).then_some(board)
    }
}

/// In memory if there is such a place: it changes each second while something is sent.
pub fn path(state: &Path) -> PathBuf {
    let memory = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    match memory.filter(|dir| dir.is_dir()) {
        Some(dir) => dir.join("osmosis-now"),
        None => state.join("now"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_has_all() {
        let mut board = Board {
            process: 7,
            here: "x".into(),
            there: "main".into(),
            is_connected: true,
            since: 100,
            next: vec!["a".into(), "b".into()],
            waiting: 9,
            finished: 3,
            watched: [1, 2],
            left_out: 4,
            free: [5, 6],
            ..Board::default()
        };
        board.lanes[1] = Lane {
            name: "ä b".into(),
            is_from_there: true,
            done: 1,
            size: 2,
            since: 3,
            before: 1,
        };
        for time in 0..200 {
            board.speed([time, 0]);
            board.event(Event {
                time,
                what: "given".into(),
                name: "x".into(),
                size: 1,
            });
        }
        assert_eq!((board.speeds.len(), board.events.len()), (SPEEDS, EVENTS));
        assert_eq!(board.events[0].time, 199);
        assert_eq!(Board::read(&board.write()), Some(board));
        assert_eq!(Board::read("lane\t1"), None);
        assert_eq!(Board::read(""), None);
    }
}
