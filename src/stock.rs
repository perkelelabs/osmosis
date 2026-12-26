//! The content of a project on its way to the other computer. It goes in parts: a large project needs no memory,
//! and after a lost connection it goes on where it stopped.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::apply::{self, name_of, private};
use crate::compare::Bytes;
use crate::project::{LATER, at};
use crate::sync::{pack, unpack};

/// Bytes in one message.
pub const PART: u64 = 1 << 20;
/// The kind of an item that is a pack of git, and no file.
pub const OBJECTS: u8 = b'o';

/// A file, or the new commits of a project.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: Bytes,
    pub kind: u8,
    pub size: u64,
    /// Only on the computer that has it.
    pub path: PathBuf,
}

/// A part of an item: which one, from where, and how much.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub item: usize,
    pub start: u64,
    pub size: u64,
}

pub fn write(items: &[Item]) -> Bytes {
    let sizes: Vec<_> = items.iter().map(|item| item.size.to_be_bytes()).collect();
    let mut parts: Vec<&[u8]> = Vec::new();
    for (item, size) in items.iter().zip(&sizes) {
        parts.extend([&item.id[..], std::slice::from_ref(&item.kind), size]);
    }
    pack(&parts)
}

pub fn read(data: &[u8]) -> Result<Vec<Item>, String> {
    let parts = unpack(data)?;
    let one = |[id, kind, size]: &[&[u8]; 3]| {
        let [kind] = kind else {
            return Err("a wrong kind".to_owned());
        };
        Ok(Item {
            id: id.to_vec(),
            kind: *kind,
            size: number(size)?,
            path: PathBuf::new(),
        })
    };
    parts.as_chunks().0.iter().map(one).collect()
}

pub fn number(data: &[u8]) -> Result<u64, String> {
    let data = data.try_into().map_err(|_| "a wrong number")?;
    Ok(u64::from_be_bytes(data))
}

/// What is still to send when the other computer has the first `have` bytes of each item. Each part of the
/// answer is one message.
pub fn messages(items: &[Item], have: &[u64]) -> Vec<Vec<Part>> {
    let mut all = Vec::new();
    let (mut message, mut left) = (Vec::new(), PART);
    for (number, (item, have)) in items.iter().zip(have).enumerate() {
        let mut start = *have;
        while start < item.size {
            let size = left.min(item.size - start);
            message.push(Part {
                item: number,
                start,
                size,
            });
            (start, left) = (start + size, left - size);
            if left == 0 || message.len() == 1000 {
                all.push(std::mem::take(&mut message));
                left = PART;
            }
        }
    }
    if !message.is_empty() {
        all.push(message);
    }
    all
}

/// A part of what this computer has.
pub fn piece(item: &Item, start: u64, size: u64) -> Result<Bytes, String> {
    let changed = || format!("{LATER}the files change now");
    let size = size.min(PART);
    if item.kind == b'l' {
        let to = fs::read_link(&item.path).map_err(|_| changed())?;
        let to = to.as_os_str().as_bytes();
        let end = usize::try_from(start + size).map_err(|_| changed())?;
        let start = usize::try_from(start).map_err(|_| changed())?;
        return Ok(to.get(start..end).ok_or_else(changed)?.to_vec());
    }
    let mut file = fs::File::open(&item.path).map_err(|_| changed())?;
    file.seek(SeekFrom::Start(start)).map_err(at(&item.path))?;
    let mut out = Bytes::new();
    let done = file.take(size).read_to_end(&mut out);
    done.map_err(at(&item.path))?;
    if out.len() as u64 == size {
        Ok(out)
    } else {
        Err(changed())
    }
}

/// Where the parts for the project `name` wait until all are there.
pub fn dir(state: &Path, name: &[u8]) -> PathBuf {
    state.join("stock").join(name_of(name))
}

fn path(state: &Path, name: &[u8], id: &[u8]) -> Result<PathBuf, String> {
    let is_plain = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'-';
    if id.is_empty() || !id.iter().all(is_plain) {
        return Err("a wrong name for a content".into());
    }
    Ok(dir(state, name).join(String::from_utf8_lossy(id).into_owned()))
}

/// How much of each item is here already. Forgets what is not in `items`.
pub fn have(state: &Path, name: &[u8], items: &[Item]) -> Result<Vec<u64>, String> {
    let dir = dir(state, name);
    fs::create_dir_all(&dir).map_err(at(&dir))?;
    let mut wanted = BTreeSet::new();
    let mut have = Vec::new();
    let mut need = 0;
    for item in items {
        let path = path(state, name, &item.id)?;
        let mut size = fs::metadata(&path).map_or(0, |about| about.len());
        if size > item.size {
            fs::remove_file(&path).map_err(at(&path))?;
            size = 0;
        }
        need += item.size - size;
        if item.kind == OBJECTS {
            // git makes its own file of it.
            need += item.size;
        }
        have.push(size);
        wanted.insert(path);
    }
    for entry in fs::read_dir(&dir).map_err(at(&dir))?.flatten() {
        if !wanted.contains(&entry.path()) {
            let _ = fs::remove_file(entry.path());
        }
    }
    apply::free_for(state, need)?;
    Ok(have)
}

/// Adds a part to an item.
pub fn put(state: &Path, name: &[u8], id: &[u8], start: u64, data: &[u8]) -> Result<(), String> {
    let path = path(state, name, id)?;
    let mut options = fs::OpenOptions::new();
    let mut file = options
        .create(true)
        .append(true)
        .open(&path)
        .map_err(at(&path))?;
    if file.metadata().map_err(at(&path))?.len() != start {
        return Err(format!("{LATER}a part is missing"));
    }
    if start == 0 {
        private(&path)?;
    }
    file.write_all(data).map_err(at(&path))
}

/// The file of an item that is whole. One without content was never sent.
pub fn whole(state: &Path, name: &[u8], item: &Item) -> Result<PathBuf, String> {
    let path = path(state, name, &item.id)?;
    if item.size == 0 {
        fs::write(&path, "").map_err(at(&path))?;
    }
    let size = fs::metadata(&path).map_or(0, |about| about.len());
    if size == item.size {
        Ok(path)
    } else {
        Err(format!("{LATER}a content is not whole"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, size: u64) -> Item {
        Item {
            id: id.into(),
            kind: b'-',
            size,
            path: PathBuf::new(),
        }
    }

    #[test]
    fn a_message_has_small_items_together_and_large_ones_in_parts() {
        let items = [
            item("a", 10),
            item("b", PART),
            item("c", 0),
            item("d", 2 * PART),
        ];
        let part = |item, start, size| Part { item, start, size };
        assert_eq!(
            messages(&items, &[0, 0, 0, 2 * PART - 5]),
            [
                vec![part(0, 0, 10), part(1, 0, PART - 10)],
                vec![part(1, PART - 10, 10), part(3, 2 * PART - 5, 5)],
            ]
        );
        assert!(messages(&items, &[10, PART, 0, 2 * PART]).is_empty());
        assert_eq!(read(&write(&items)).unwrap(), items);
        let many: Vec<_> = (0..2500).map(|_| item("x", 1)).collect();
        assert_eq!(messages(&many, &[0; 2500]).len(), 3);
    }

    #[test]
    fn it_goes_on_where_it_stopped() {
        let state = std::env::temp_dir().join(format!("osmosis-stock-{}", std::process::id()));
        let items = [item("a", 6), item("b", 3)];
        assert_eq!(have(&state, b"p", &items).unwrap(), [0, 0]);
        put(&state, b"p", b"a", 0, b"abc").unwrap();
        assert!(put(&state, b"p", b"a", 0, b"abc").is_err());
        assert!(put(&state, b"p", b"../a", 0, b"abc").is_err());
        put(&state, b"p", b"old", 0, b"abc").unwrap();
        assert_eq!(have(&state, b"p", &items).unwrap(), [3, 0]);
        assert!(!dir(&state, b"p").join("old").exists());
        assert!(whole(&state, b"p", &items[0]).is_err());
        put(&state, b"p", b"a", 3, b"def").unwrap();
        let path = whole(&state, b"p", &items[0]).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"abcdef");
        fs::remove_dir_all(&state).unwrap();
    }
}
