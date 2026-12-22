// store -- the blobs that go straight between this machine and the main machine (direct.rs)
//
//   Store::new(dir)        <data>/direct: read at its first use
//   has(ids) / get(ids, on)      which are here; hand them over
//   put(pack) -> bool      keep the blobs of a pack (client::pack_add): false where they do not
//                          fit or cannot be written -- the relay takes them then
//   limit(bytes)           the most it may hold
//   release(ids)           nobody waits for these any more: they may make room
//   tidy(secs)             what nobody used for so long goes, and all beyond the limit
//   clear()                all of it goes
//
// The blobs are what the relay would hold of them: sealed with the fleet's data key, named by
// a keyed hash.  A pack lies in one file as it came -- a project has thousands of blobs of a few
// KiB, and a file for each costs the disk more time than the network takes for all of them --
// with a table at its end: id, offset and length of each blob, their number, MARK.  Memory
// holds the index.
//
// What is needed soon is never thrown out for something new: files in use within KEEP_SECS stay,
// and a pack that does not fit beside them is refused.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::proto::live_tiles;
use bb_core::util::now;
use plat::sync::{Mutex, MutexGuard};

/// the last bytes of a complete file
const MARK: &[u8; 8] = b"bbnear01";
/// one entry of the table
const ENTRY: usize = 40;
/// a file used within this time makes no room for another: a job may wait for its blobs
const KEEP_SECS: i64 = 86_400;
/// blobs it holds at most, whatever their size: each takes memory
const BLOBS_MAX: usize = 400_000;
/// the largest blob: a full chunk and its seal
const BLOB_MAX: usize = bb_core::CHUNK + (64 << 10);

/// where a blob lies
#[derive(Clone, Copy)]
struct At {
    file: u32,
    off: u32,
    len: u32,
}

struct File {
    bytes: u64,
    blobs: u32,
    /// the last use, and whether the file's time on the disk says so
    used: i64,
    told: bool,
}

#[derive(Default)]
struct State {
    read: bool,
    files: BTreeMap<u32, File>,
    index: BTreeMap<[u8; 32], At>,
    bytes: u64,
    next: u32,
    limit: u64,
}

pub struct Store {
    dir: String,
    st: Mutex<State>,
}

impl Store {
    pub fn new(dir: String) -> Store {
        Store { dir, st: Mutex::new(State::default()) }
    }

    fn path(&self, file: u32) -> String {
        plat::fs::join(&self.dir, &format!("{:08x}.pack", file))
    }

    /// the state, read from the disk the first time
    fn state(&self) -> MutexGuard<'_, State> {
        let mut st = self.st.lock();
        if !st.read {
            st.read = true;
            for e in plat::fs::read_dir(&self.dir).unwrap_or_default() {
                let path = plat::fs::join(&self.dir, &e.name);
                let number = e.name.strip_suffix(".pack").and_then(|n| u32::from_str_radix(n, 16).ok());
                let (Some(n), Some(table), Some(m)) = (number, table(&path), plat::fs::stat(&path)) else {
                    // (cut short, or nothing of this program's)
                    plat::delete(&path);
                    continue;
                };
                st.next = st.next.max(n + 1);
                st.bytes += m.size;
                st.files.insert(n, File { bytes: m.size, blobs: table.len() as u32, used: m.mtime_ns.div_euclid(1_000_000_000), told: true });
                st.index.extend(table.into_iter().map(|(id, off, len)| (id, At { file: n, off, len })));
            }
        }
        st
    }

    /// read what the disk holds now, before somebody waits for it
    pub fn open(&self) {
        drop(self.state());
    }

    pub fn limit(&self, bytes: u64) {
        self.st.lock().limit = bytes;
    }

    /// what it holds and may hold
    pub fn size(&self) -> (u64, u64) {
        let st = self.state();
        (st.bytes, st.limit)
    }

    pub fn has(&self, ids: &[[u8; 32]]) -> Vec<bool> {
        let (mut st, t) = (self.state(), now());
        ids.iter()
            .map(|id| {
                let Some(at) = st.index.get(id).copied() else { return false };
                st.used(at.file, t);
                true
            })
            .collect()
    }

    /// Hand over the blobs that are here, file by file.
    pub fn get(&self, ids: &[[u8; 32]], on: &mut dyn FnMut(&[u8; 32], &[u8])) {
        let mut want: Vec<(At, [u8; 32])> = {
            let (mut st, t) = (self.state(), now());
            let want: Vec<(At, [u8; 32])> = ids.iter().filter_map(|id| st.index.get(id).map(|at| (*at, *id))).collect();
            for (at, _) in &want {
                st.used(at.file, t);
            }
            want
        };
        want.sort_by_key(|(at, _)| (at.file, at.off));
        let mut open: Option<(u32, Option<plat::File>)> = None;
        let mut buf = Vec::new();
        for (at, id) in want {
            if open.as_ref().is_none_or(|(n, _)| *n != at.file) {
                open = Some((at.file, plat::File::open(&self.path(at.file), plat::FO_READ)));
            }
            buf.resize(at.len as usize, 0);
            let whole = open.as_ref().and_then(|(_, f)| f.as_ref()).is_some_and(|f| read_full(f, at.off as u64, &mut buf));
            if whole {
                on(&id, &buf);
            } else {
                // (gone from the disk: nobody is told any more that it is here)
                self.state().forget(&[at.file]);
            }
        }
    }

    pub fn put(&self, pack: &[u8]) -> bool {
        let Some(blobs) = live_tiles(pack).filter(|b| b.iter().all(|(_, x)| x.len() <= BLOB_MAX)) else { return false };
        // what is new of it, as a pack of its own
        let mut st = self.state();
        let mut new: BTreeMap<[u8; 32], &[u8]> = BTreeMap::new();
        let t = now();
        for (id, b) in blobs {
            match st.index.get(&id).copied() {
                Some(at) => st.used(at.file, t),
                None => {
                    new.insert(id, b);
                }
            }
        }
        if new.is_empty() {
            return true;
        }
        let bytes = new.values().map(|b| 36 + b.len() + ENTRY).sum::<usize>() + 12;
        let mut out = Vec::with_capacity(bytes);
        let mut table: Vec<([u8; 32], u32, u32)> = Vec::with_capacity(new.len());
        for (id, b) in &new {
            bb_core::client::pack_add(&mut out, id, b);
            table.push((*id, (out.len() - b.len()) as u32, b.len() as u32));
        }
        for (id, off, len) in &table {
            out.extend_from_slice(id);
            out.extend_from_slice(&off.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
        }
        out.extend_from_slice(&(table.len() as u32).to_le_bytes());
        out.extend_from_slice(MARK);
        if !self.room(&mut st, out.len() as u64, table.len()) {
            return false;
        }
        // (its bytes are counted from here on; written without the lock, others go on)
        let n = st.next;
        st.next += 1;
        st.bytes += out.len() as u64;
        drop(st);
        plat::fs::mkdir_private(&self.dir);
        let written = plat::write_file(&self.path(n), &out);
        let mut st = self.state();
        if !written {
            st.bytes = st.bytes.saturating_sub(out.len() as u64);
            drop(st);
            plat::delete(&self.path(n));
            return false;
        }
        st.files.insert(n, File { bytes: out.len() as u64, blobs: table.len() as u32, used: t, told: true });
        st.index.extend(table.into_iter().map(|(id, off, len)| (id, At { file: n, off, len })));
        true
    }

    /// Make room for a new file: what was not used for KEEP_SECS goes, the longest unused first
    /// -> whether it fits, and leaves the volume what it keeps free.
    fn room(&self, st: &mut State, bytes: u64, blobs: usize) -> bool {
        // (the folder is made with the first file: until then what is above it tells the volume)
        let (free, total) = plat::fs::free_space(&self.dir).or_else(|| plat::fs::free_space(plat::fs::parent(&self.dir))).map_or((0, 0), |f| (f.0, f.1));
        if bytes > st.limit || free < crate::job::reserve(total) + bytes {
            return false;
        }
        self.shrink(st, st.limit - bytes, BLOBS_MAX.saturating_sub(blobs))
    }

    fn shrink(&self, st: &mut State, bytes: u64, blobs: usize) -> bool {
        if st.bytes <= bytes && st.index.len() <= blobs {
            return true;
        }
        let before = now() - KEEP_SECS;
        let mut old: Vec<(i64, u32)> = st.files.iter().filter(|(_, f)| f.used < before).map(|(n, f)| (f.used, *n)).collect();
        old.sort();
        let (mut left, mut count, mut go) = (st.bytes, st.index.len(), Vec::new());
        for (_, n) in old {
            if left <= bytes && count <= blobs {
                break;
            }
            let f = &st.files[&n];
            (left, count) = (left.saturating_sub(f.bytes), count.saturating_sub(f.blobs as usize));
            go.push(n);
        }
        if left > bytes || count > blobs {
            // (what is needed would not fit after all: nothing goes for it)
            return false;
        }
        self.drop_files(st, &go);
        true
    }

    fn drop_files(&self, st: &mut State, files: &[u32]) {
        for n in files {
            // (one that cannot be deleted right now is found at the next start)
            plat::delete(&self.path(*n));
        }
        st.forget(files);
    }

    /// Nobody waits for these any more: a file that holds nothing else may make room for another
    /// from now on (until then it stays: the outputs of a job can be fetched a second time).
    pub fn release(&self, ids: &[[u8; 32]]) {
        let (mut st, t) = (self.state(), now());
        let mut in_file: BTreeMap<u32, u32> = BTreeMap::new();
        for id in ids {
            if let Some(at) = st.index.get(id) {
                *in_file.entry(at.file).or_default() += 1;
            }
        }
        for (n, count) in in_file {
            if let Some(f) = st.files.get_mut(&n).filter(|f| f.blobs <= count) {
                (f.used, f.told) = (f.used.min(t - KEEP_SECS - 1), false);
            }
        }
    }

    pub fn tidy(&self, secs: i64) {
        let mut st = self.state();
        let before = now() - secs;
        let old: Vec<u32> = st.files.iter().filter(|(_, f)| f.used < before).map(|(n, _)| *n).collect();
        self.drop_files(&mut st, &old);
        let limit = st.limit;
        self.shrink(&mut st, limit, BLOBS_MAX);
        // when each was used last: the next start knows it by the files' times
        for (n, f) in st.files.iter_mut().filter(|(_, f)| !f.told) {
            let ns = f.used * 1_000_000_000;
            f.told = plat::fs::set_times(&self.path(*n), ns, ns);
        }
    }

    pub fn clear(&self) {
        let mut st = self.state();
        let all: Vec<u32> = st.files.keys().copied().collect();
        self.drop_files(&mut st, &all);
    }

    /// when something in it was used last (None: it holds nothing)
    pub fn used(&self) -> Option<i64> {
        self.state().files.values().map(|f| f.used).max()
    }
}

impl State {
    fn used(&mut self, file: u32, t: i64) {
        if let Some(f) = self.files.get_mut(&file).filter(|f| f.used < t) {
            (f.used, f.told) = (t, false);
        }
    }

    fn forget(&mut self, files: &[u32]) {
        for n in files {
            if let Some(f) = self.files.remove(n) {
                self.bytes = self.bytes.saturating_sub(f.bytes);
            }
        }
        if !files.is_empty() {
            let there = &self.files;
            self.index.retain(|_, at| there.contains_key(&at.file));
        }
    }
}

fn read_full(f: &plat::File, off: u64, buf: &mut [u8]) -> bool {
    let mut have = 0;
    while have < buf.len() {
        match f.read_at(off + have as u64, &mut buf[have..]) {
            Some(n) if n > 0 => have += n,
            _ => return false,
        }
    }
    true
}

/// the table at a file's end (None: it is not one of these, or not all of it is there)
fn table(path: &str) -> Option<Vec<([u8; 32], u32, u32)>> {
    let f = plat::File::open(path, plat::FO_READ)?;
    let size = f.size()?;
    let mut end = [0u8; 12];
    if size < 12 || !read_full(&f, size - 12, &mut end) || end[4..] != MARK[..] {
        return None;
    }
    let count = u32::from_le_bytes(end[..4].try_into().ok()?) as usize;
    let len = count.checked_mul(ENTRY)?;
    let start = (size - 12).checked_sub(len as u64)?;
    let mut t = alloc::vec![0u8; len];
    if !read_full(&f, start, &mut t) {
        return None;
    }
    t.chunks_exact(ENTRY)
        .map(|e| {
            let (off, len) = (u32::from_le_bytes(e[32..36].try_into().ok()?), u32::from_le_bytes(e[36..].try_into().ok()?));
            (off as u64 + len as u64 <= start && len as usize <= BLOB_MAX).then_some((e[..32].try_into().ok()?, off, len))
        })
        .collect()
}
