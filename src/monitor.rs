//! `osmosis monitor`: what the sync does, live. `frame` makes the picture and knows nothing of the terminal.

use std::io::{IsTerminal, Read, Write};
use std::process::{Command, ExitCode, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use osmosis::board::{Board, Lane};

/// The colors are those of the terminal, so that it fits a light and a dark one.
const PLAIN: &str = "";
const BOLD: &str = "1";
const DIM: &str = "2";
const GREEN: &str = "32";
const YELLOW: &str = "33";
const RED: &str = "1;31";
const UP: &str = "36";
const DOWN: &str = "35";

const WIDEST: usize = 110;

/// Text in one color. The number is that of the terminal.
type Span = (&'static str, String);

/// The left end and the right end of a line.
#[derive(Default)]
struct Row {
    left: Vec<Span>,
    right: Vec<Span>,
}

fn row(left: Vec<Span>, right: Vec<Span>) -> Row {
    Row { left, right }
}

/// Marks that sit on the letter before them have no place of their own.
fn is_mark(letter: char) -> bool {
    matches!(letter, '\u{300}'..='\u{36f}' | '\u{200b}'..='\u{200f}' | '\u{fe00}'..='\u{fe0f}')
}

fn width(text: &str) -> usize {
    text.chars().filter(|letter| !is_mark(*letter)).count()
}

/// Not longer than `size`, with a sign that something is missing.
fn cut(text: &str, size: usize) -> String {
    // A name of a file can have anything in it, also what a terminal takes for an order.
    let text: String = text.chars().filter(|letter| !letter.is_control()).collect();
    if width(&text) <= size {
        return text;
    }
    if size == 0 {
        return String::new();
    }
    let mut out = String::new();
    for letter in text.chars() {
        if width(&out) + 1 >= size {
            break;
        }
        out.push(letter);
    }
    out.push('…');
    out
}

impl Row {
    fn write(&self, size: usize) -> String {
        let length = |spans: &[Span]| spans.iter().map(|(_, text)| width(text)).sum::<usize>();
        let right = length(&self.right);
        let right_side = if right < size { &self.right[..] } else { &[] };
        let mut space = size - length(right_side);
        let mut out = String::new();
        let paint = |out: &mut String, color: &str, text: &str| {
            if color.is_empty() || text.is_empty() {
                *out += text;
            } else {
                *out += &format!("\x1b[{color}m{text}\x1b[0m");
            }
        };
        for (color, text) in &self.left {
            let text = cut(text, space);
            space -= width(&text).min(space);
            paint(&mut out, color, &text);
        }
        if !right_side.is_empty() {
            out += &" ".repeat(space);
        }
        for (color, text) in right_side {
            paint(&mut out, color, text);
        }
        out
    }
}

fn bytes(count: u64) -> String {
    match count {
        0..1_000 => format!("{count} B"),
        1_000..1_000_000 => format!("{} kB", count / 1_000),
        1_000_000..10_000_000 => {
            format!("{}.{} MB", count / 1_000_000, count % 1_000_000 / 100_000)
        }
        10_000_000..1_000_000_000 => format!("{} MB", count / 1_000_000),
        1_000_000_000_000.. => format!(
            "{}.{} TB",
            count / 1_000_000_000_000,
            count % 1_000_000_000_000 / 100_000_000_000
        ),
        _ => format!(
            "{}.{} GB",
            count / 1_000_000_000,
            count % 1_000_000_000 / 100_000_000
        ),
    }
}

fn time(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min", seconds / 60),
        3600..86400 => format!("{} h {} min", seconds / 3600, seconds % 3600 / 60),
        _ => format!("{} days", seconds / 86400),
    }
}

fn bar(done: u64, size: u64, length: usize) -> (String, String) {
    let part = done.min(size) as f64 / size.max(1) as f64;
    let full = (part * length as f64) as usize;
    ("━".repeat(full), "─".repeat(length - full))
}

/// The latest speeds, the highest one with a full block.
fn curve(speeds: &[u64], length: usize) -> String {
    const STEPS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let speeds = &speeds[speeds.len().saturating_sub(length)..];
    // A few bytes to ask whether something is new are no mountain.
    let most = speeds.iter().copied().max().unwrap_or(0).max(100_000);
    let step = |speed: &u64| STEPS[(speed * 7).div_ceil(most) as usize];
    let empty = STEPS[0].to_string().repeat(length - speeds.len());
    empty + &speeds.iter().map(step).collect::<String>()
}

/// Of the last seconds: it goes up and down with each message.
fn speed(speeds: &[u64]) -> u64 {
    let last = &speeds[speeds.len().saturating_sub(5)..];
    last.iter().sum::<u64>() / (last.len() as u64).max(1)
}

fn arrow(is_from_there: bool) -> Span {
    if is_from_there {
        (DOWN, "↓ ".into())
    } else {
        (UP, "↑ ".into())
    }
}

fn lane(lane: &Lane, now: u64, size: usize) -> Vec<Row> {
    let passed = now.saturating_sub(lane.since);
    if lane.size == 0 {
        let looks = vec![
            (DIM, "· ".into()),
            (BOLD, lane.name.clone()),
            (DIM, "  looks what is new".into()),
        ];
        return vec![row(looks, vec![(DIM, time(passed))])];
    }
    let percent = lane.done.min(lane.size) * 100 / lane.size;
    let (full, rest) = bar(lane.done, lane.size, (size / 3).clamp(10, 36));
    let color = arrow(lane.is_from_there).0;
    let first = row(
        vec![arrow(lane.is_from_there), (BOLD, lane.name.clone())],
        vec![
            (PLAIN, "  ".into()),
            (color, full),
            (DIM, rest),
            (BOLD, format!(" {percent:>3} %")),
        ],
    );
    let now_done = lane.done.saturating_sub(lane.before);
    let left = lane.size.saturating_sub(lane.done);
    let is_known = passed >= 3 && now_done > 0;
    let end = if left == 0 {
        "is written there now".to_owned()
    } else if is_known {
        let seconds = u128::from(left) * u128::from(passed) / u128::from(now_done);
        format!("{} left", time(seconds as u64))
    } else {
        String::new()
    };
    let end = if left == 0 && lane.is_from_there {
        "is written here now".into()
    } else {
        end
    };
    let sizes = format!("  {} of {}", bytes(lane.done), bytes(lane.size));
    vec![first, row(vec![(DIM, sizes)], vec![(DIM, end)])]
}

pub fn is_note(problem: &str) -> bool {
    problem.contains("not synced")
}

/// `clock` makes a time of the day of seconds since 1970.
pub fn frame(
    board: &Board,
    problems: &[(u64, String)],
    now: u64,
    clock: impl Fn(u64) -> String,
    [columns, lines]: [usize; 2],
) -> Vec<String> {
    let size = columns.saturating_sub(4).clamp(20, WIDEST);
    // What osmosis cannot do is good to know, but nobody has to do anything.
    let (notes, problems): (Vec<_>, Vec<_>) = problems.iter().partition(|(_, what)| is_note(what));
    let title = |text: &str| row(vec![(DIM, text.to_owned())], Vec::new());
    let mut rows = Vec::new();

    let since = time(now.saturating_sub(board.since));
    let state = if board.is_connected {
        vec![(GREEN, "● ".into()), (PLAIN, format!("connected {since}"))]
    } else {
        vec![(RED, "● ".into()), (RED, format!("not connected {since}"))]
    };
    let computers = format!("   {} ⇄ {}", board.here, board.there);
    rows.push(row(
        vec![(BOLD, "osmosis".into()), (PLAIN, computers)],
        state,
    ));
    rows.push(Row::default());

    let speeds = |way: usize| {
        board
            .speeds
            .iter()
            .map(|each| each[way])
            .collect::<Vec<_>>()
    };
    let length = (size.saturating_sub(34) / 2).clamp(4, 30);
    let mut left = Vec::new();
    for (way, color) in [UP, DOWN].into_iter().enumerate() {
        let speeds = speeds(way);
        left.push(arrow(way == 1));
        left.push((PLAIN, format!("{:>7}/s  ", bytes(speed(&speeds)))));
        left.push((color, curve(&speeds, length)));
        left.push((PLAIN, "     ".into()));
    }
    left.pop();
    rows.push(row(left, Vec::new()));
    rows.push(Row::default());

    // What needs a person comes before all that goes by itself.
    if !problems.is_empty() {
        let count = problems.len();
        rows.push(row(vec![(RED, format!("NEEDS YOU  {count}"))], Vec::new()));
        let most = (lines / 4).max(3);
        for (since, what) in problems.iter().take(most) {
            let ago = time(now.saturating_sub(*since));
            rows.push(row(
                vec![(YELLOW, "! ".into()), (PLAIN, what.clone())],
                vec![(DIM, format!("  {ago}"))],
            ));
        }
        if count > most {
            rows.push(title(&format!(
                "  and {} more: osmosis status",
                count - most
            )));
        }
        rows.push(Row::default());
    }

    let busy: Vec<_> = board
        .lanes
        .iter()
        .filter(|lane| !lane.name.is_empty())
        .collect();
    if busy.is_empty() && board.waiting == 0 {
        let text = match (board.is_connected, problems.is_empty()) {
            (false, _) => (YELLOW, "Waits for the other computer".to_owned()),
            (_, true) => (GREEN, "✓ The same on both computers".to_owned()),
            _ => (PLAIN, "All else is the same on both computers".to_owned()),
        };
        rows.push(row(vec![text], Vec::new()));
    } else {
        rows.push(title("NOW"));
        for each in &busy {
            rows.extend(lane(each, now, size));
        }
    }
    rows.push(Row::default());

    if board.waiting > 0 {
        let active = u64::from(!board.lanes[1].name.is_empty());
        let all = board.finished + board.waiting + active;
        let (full, rest) = bar(board.finished, all, (size / 3).clamp(10, 36));
        rows.push(row(
            vec![(DIM, "WAITING  ".into()), (BOLD, board.waiting.to_string())],
            vec![
                (PLAIN, "  ".into()),
                (GREEN, full),
                (DIM, rest),
                (PLAIN, format!(" {} of {all} done", board.finished)),
            ],
        ));
        rows.push(title(&format!("  {}", board.next.join(", "))));
        rows.push(Row::default());
    }

    if !notes.is_empty() {
        let names = notes.iter().map(|(_, what)| what.split(": ").next());
        let names: Vec<_> = names.flatten().collect();
        rows.push(row(
            vec![
                (DIM, "NOT SYNCED  ".into()),
                (PLAIN, notes.len().to_string()),
                (DIM, format!("  {}", names.join(", "))),
            ],
            vec![(DIM, "  why: osmosis status".into())],
        ));
        rows.push(Row::default());
    }

    let mut end = Vec::new();
    let [here, there] = board.free.map(|free| match free {
        0 => "?".to_owned(),
        free => bytes(free * 1024),
    });
    end.push(format!(
        "free: {} {here}, {} {there}",
        board.here, board.there
    ));
    end.push(format!(
        "{} directories watched",
        board.watched[0] + board.watched[1]
    ));
    if board.left_out > 0 {
        end.push(format!("{} left out", board.left_out));
    }
    let quit = vec![(DIM, "q quits".to_owned())];
    let end = [Row::default(), row(vec![(DIM, end.join("  ·  "))], quit)];

    rows.push(title("LATEST"));
    // An empty line at the top, and none after the last one.
    let place = lines.saturating_sub(rows.len() + end.len() + 1);
    if board.events.is_empty() {
        rows.push(title("  nothing yet"));
    }
    for event in board.events.iter().take(place) {
        let is_from_there = event.what.starts_with("taken");
        let is_plain = !matches!(&event.what[..], "given" | "taken from there");
        let size = match event.size {
            0 => String::new(),
            size => bytes(size),
        };
        let what = if is_plain { &event.what[..] } else { "" };
        let mark = match (&event.what[..], is_from_there) {
            ("merged", _) => (GREEN, "⇄ ".into()),
            _ if is_plain => (DIM, "· ".into()),
            _ => arrow(is_from_there),
        };
        rows.push(row(
            vec![
                (DIM, format!("{}  ", clock(event.time))),
                mark,
                (PLAIN, event.name.clone()),
            ],
            vec![(DIM, format!("  {what}")), (PLAIN, format!("{size:>9}"))],
        ));
    }
    rows.truncate(lines.saturating_sub(end.len() + 1));
    rows.resize_with(lines.saturating_sub(end.len() + 1), Row::default);
    rows.extend(end);

    let mut out = vec![String::new()];
    out.extend(rows.iter().map(|row| format!("  {}", row.write(size))));
    out.truncate(lines);
    out
}

fn stty(args: &[&str]) -> Option<String> {
    let out = Command::new("stty")
        .args(args)
        .stdin(Stdio::inherit())
        .output();
    let out = out.ok().filter(|out| out.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn size() -> Option<[usize; 2]> {
    let text = stty(&["size"])?;
    let (lines, columns) = text.split_once(' ')?;
    let size = [columns.parse().ok()?, lines.parse().ok()?];
    (size != [0, 0]).then_some(size)
}

/// Gives the terminal back as it was, also after an error.
struct Screen(String);

impl Screen {
    fn open() -> Option<Self> {
        let old = stty(&["-g"])?;
        // A key comes at once, and a read ends after half a second: that is the clock of the picture.
        stty(&["-icanon", "-echo", "-isig", "min", "0", "time", "5"])?;
        print!("\x1b[?1049h\x1b[?25l");
        Some(Self(old))
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        print!("\x1b[?25h\x1b[?1049l");
        let _ = std::io::stdout().flush();
        stty(&[&self.0]);
    }
}

/// Seconds that the clock on the wall is ahead of UTC.
fn zone() -> i64 {
    let out = Command::new("date").arg("+%z").output();
    let text = out.map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
    let number = text.ok().and_then(|text| text.parse::<i64>().ok());
    number.map_or(0, |zone| (zone / 100 * 60 + zone % 100) * 60)
}

/// `read` gives nothing when no sync runs here.
pub fn run(read: impl Fn() -> Option<(Board, Vec<(u64, String)>)>) -> Result<ExitCode, String> {
    const NOTHING: &str = "no sync runs on this computer";
    let now = || {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        now.unwrap_or_default().as_secs()
    };
    let zone = zone();
    let clock = |time: u64| {
        let day = (time as i64 + zone).rem_euclid(86400);
        format!("{:02}:{:02}:{:02}", day / 3600, day / 60 % 60, day % 60)
    };
    let is_screen = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let screen = if is_screen { Screen::open() } else { None };
    if screen.is_none() {
        // For a pipe: one picture.
        let (board, problems) = read().ok_or(NOTHING)?;
        for line in frame(&board, &problems, now(), clock, [100, 40]) {
            println!("{line}");
        }
        return Ok(ExitCode::SUCCESS);
    }
    let mut last = Vec::new();
    loop {
        let size = size().unwrap_or([80, 24]);
        let lines = match read() {
            Some((board, problems)) => frame(&board, &problems, now(), clock, size),
            None => vec![String::new(), format!("  {NOTHING}"), "  q quits".into()],
        };
        if lines != last {
            // All in one write, over the old picture: it does not flicker.
            let text = lines.join("\x1b[K\r\n");
            print!("\x1b[?2026h\x1b[H{text}\x1b[K\x1b[J\x1b[?2026l");
            if std::io::stdout().flush().is_err() {
                return Ok(ExitCode::SUCCESS);
            }
            last = lines;
        }
        let mut key = [0; 16];
        let count = std::io::stdin().read(&mut key).unwrap_or(0);
        // Also Ctrl-C and Ctrl-D, but not the start of an arrow key.
        if key[..count]
            .iter()
            .any(|key| matches!(key, b'q' | b'Q' | 3 | 4))
            || key[..count] == [27]
        {
            return Ok(ExitCode::SUCCESS);
        }
    }
}

#[cfg(test)]
mod tests {
    use osmosis::board::Event;

    use super::*;

    fn plain(line: &str) -> String {
        let mut parts = line.split('\x1b');
        let first = parts.next().unwrap_or_default().to_owned();
        parts.fold(first, |out, part| {
            out + part.split_once('m').map_or("", |(_, text)| text)
        })
    }

    fn board() -> Board {
        let mut board = Board {
            here: "x".into(),
            there: "main".into(),
            is_connected: true,
            since: 940,
            waiting: 3,
            finished: 6,
            next: vec!["a".into(), "härmälä-sara".into()],
            free: [1_000_000, 0],
            ..Board::default()
        };
        board.lanes[1] = Lane {
            name: "large".into(),
            done: 60_000_000,
            size: 100_000_000,
            since: 990,
            before: 40_000_000,
            ..Lane::default()
        };
        for time in 0..30 {
            board.speed([time * 100_000, 0]);
            board.event(Event {
                time,
                what: ["given", "taken from there", "merged", "2 files"][time as usize % 4].into(),
                name: format!("p{time}\x1b[2J"),
                size: time * 1000,
            });
        }
        board
    }

    fn picture(board: &Board, problems: &[(u64, String)], size: [usize; 2]) -> Vec<String> {
        let lines = frame(board, problems, 1000, |time| time.to_string(), size);
        lines.iter().map(|line| plain(line)).collect()
    }

    #[test]
    fn it_fits_each_terminal() {
        let problems: Vec<_> = (0..20)
            .map(|n| (n, format!("p{n}: {}", "ä".repeat(200))))
            .collect();
        for columns in [24, 40, 80, 200] {
            for lines in [5, 10, 24, 60] {
                for problems in [&problems[..], &[]] {
                    let all = picture(&board(), problems, [columns, lines]);
                    assert_eq!(all.len(), lines);
                    for line in all {
                        assert!(width(&line) <= columns, "{columns}: {line}");
                    }
                }
            }
        }
    }

    #[test]
    fn it_says_what_goes_on() {
        let text = picture(&board(), &[], [100, 40]).join("\n");
        for part in [
            "x ⇄ main",
            "connected 1 min",
            "large",
            " 60 %",
            "60 MB of 100 MB",
            "20 s left",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(text.contains("6 of 10 done") && text.contains("härmälä-sara"));
        assert!(!text.contains("NEEDS YOU") && !text.contains('\x1b'));
        let text = picture(&board(), &[(400, "p: changed on both".into())], [100, 40]).join("\n");
        assert!(text.contains("NEEDS YOU  1") && text.contains("10 min"));
        let note = [(400, "part: here: has only a part, not synced".to_owned())];
        let text = picture(&board(), &note, [100, 40]).join("\n");
        assert!(text.contains("NOT SYNCED  1  part") && !text.contains("NEEDS YOU"));
        let idle = Board {
            is_connected: true,
            ..Board::default()
        };
        assert!(
            picture(&idle, &[], [100, 40])
                .join("\n")
                .contains("✓ The same")
        );
        let text = picture(&Board::default(), &[], [100, 40]).join("\n");
        assert!(text.contains("not connected") && !text.contains("✓"));
    }

    #[test]
    fn numbers_are_short() {
        let all = [
            0,
            999,
            1_500,
            2_340_000,
            45_000_000,
            3_210_000_000,
            2_850_000_000_000,
        ]
        .map(bytes);
        assert_eq!(
            all,
            [
                "0 B", "999 B", "1 kB", "2.3 MB", "45 MB", "3.2 GB", "2.8 TB"
            ]
        );
        assert_eq!(
            [59, 60, 3700, 90000].map(time),
            ["59 s", "1 min", "1 h 1 min", "1 days"]
        );
        assert_eq!(curve(&[0, 1_000_000, 500_000], 5), "▁▁▁█▅");
        assert_eq!(cut("a\u{308}bcd", 3), "a\u{308}b…");
    }
}
