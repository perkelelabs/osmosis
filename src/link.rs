//! Questions and answers over the standard input and output of `osmosis serve` on another computer.

use std::io::{BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::compare::Bytes;
use crate::sync::{pack, unpack};

/// Both computers must have the same one.
pub const VERSION: &[u8] = b"4";
/// Bytes in a second for a long message: a laptop is often on a slow uplink, with other work on it.
const SPEED: f64 = 2_000_000.0;
const SHORT: usize = 1 << 19;
/// Bytes to the other computer and from there, of all connections of this process.
pub static SENT: AtomicU64 = AtomicU64::new(0);
pub static RECEIVED: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum Failed {
    /// The other computer did not answer at all.
    Away(String),
    /// Something about this one question, here or there.
    Here(String),
}

pub struct Link {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

/// `is_slow` leaves a part of the network to others.
pub fn send(to: &mut impl Write, data: &[u8], is_slow: bool) -> std::io::Result<()> {
    to.write_all(&(data.len() as u64).to_be_bytes())?;
    let start = Instant::now();
    let mut sent = 0;
    for part in data.chunks(1 << 16) {
        to.write_all(part)?;
        sent += part.len();
        SENT.fetch_add(part.len() as u64, Ordering::Relaxed);
        if is_slow && data.len() > SHORT {
            let due = Duration::from_secs_f64(sent as f64 / SPEED);
            std::thread::sleep(due.saturating_sub(start.elapsed()));
        }
    }
    to.flush()
}

/// Nothing at the end of the input.
pub fn receive(from: &mut impl Read) -> std::io::Result<Option<Bytes>> {
    let mut size = [0; 8];
    if from.read(&mut size[..1])? == 0 {
        return Ok(None);
    }
    from.read_exact(&mut size[1..])?;
    let size = u64::from_be_bytes(size);
    let mut data = Vec::new();
    // In parts, without a large buffer for a size that is wrong.
    while (data.len() as u64) < size {
        let part = (size - data.len() as u64).min(1 << 16);
        let count = from.by_ref().take(part).read_to_end(&mut data)? as u64;
        if count != part {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        RECEIVED.fetch_add(count, Ordering::Relaxed);
    }
    Ok(Some(data))
}

impl Link {
    pub fn open(command: &[String]) -> Result<Self, Failed> {
        let away = |error: std::io::Error| Failed::Away(format!("{}: {error}", command[0]));
        let mut child = Command::new(&command[0])
            .args(&command[1..])
            .args(["osmosis", "serve"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(away)?;
        let nothing = || Failed::Away("no input or output".into());
        Ok(Self {
            input: Some(child.stdin.take().ok_or_else(nothing)?),
            output: BufReader::new(child.stdout.take().ok_or_else(nothing)?),
            child,
        })
    }

    pub fn ask(&mut self, question: &[&[u8]]) -> Result<Bytes, Failed> {
        self.start(question)?;
        self.answer()
    }

    /// The answer is for `answer`, so that this computer can work meanwhile.
    pub fn start(&mut self, question: &[&[u8]]) -> Result<(), Failed> {
        let input = self.input.as_mut();
        let input = input.ok_or_else(|| Failed::Away("the connection is closed".into()))?;
        send(input, &pack(question), true).map_err(|error| Failed::Away(error.to_string()))
    }

    pub fn answer(&mut self) -> Result<Bytes, Failed> {
        let answer = receive(&mut self.output).map_err(|error| Failed::Away(error.to_string()))?;
        let answer = answer.ok_or_else(|| Failed::Away("the connection ended".into()))?;
        match unpack(&answer).as_deref() {
            Ok([b"ok", data]) => Ok(data.to_vec()),
            Ok([b"error", error]) => {
                let error = String::from_utf8_lossy(error);
                Err(Failed::Here(error.into_owned()))
            }
            _ => Err(Failed::Away("a wrong answer".into())),
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        // The other side ends at the end of its input.
        self.input.take();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_whole_or_an_error() {
        let mut data = Vec::new();
        send(&mut data, b"one", false).unwrap();
        send(&mut data, b"", true).unwrap();
        let mut from = &data[..];
        assert_eq!(receive(&mut from).unwrap().unwrap(), b"one");
        assert_eq!(receive(&mut from).unwrap().unwrap(), b"");
        assert!(receive(&mut from).unwrap().is_none());
        assert!(receive(&mut &data[..5]).is_err());
        assert!(receive(&mut &data[..10]).is_err());
        assert!(receive(&mut &[255; 20][..]).is_err());
    }
}
