// named -- files and folders somebody picked, from one machine into a folder of another
//
//   gather(picks, key, on)               the files and folders somebody picked in one folder or
//                                        in several, everything below them, as one Tree whose
//                                        paths begin with their names
//   send(relay, key, picks, &tree, on)   their content to the relay -> the TreeRef to hand on
//   lay(relay, key, dir, &tree, how, on) a Tree into a folder of somebody's
//
// A project's workspace belongs to the program: transfer::apply makes room for what it writes
// there.  A folder of somebody's does not, and others write there too, also while this does:
//
//   - every folder is an open one that is held (place.rs), and what is below it is reached from
//     there, never through a link: one put in a folder's place meanwhile leads nowhere
//   - nothing is ever removed, and a file that is there with other content stays unless
//     `replace` says so -- for all of them, or for those somebody was asked about, as they
//     were then.  A name that was free is taken in one step when its file is complete: where
//     something came up there meanwhile, that stays and the transfer ends
//   - names that are one in the folder they go to ("a" and "A" on Windows) are refused before
//     anything is written
//   - a transfer begins only when each disk it goes to (a folder below may be on another one)
//     keeps `keep` bytes free after it and after the others of this process on their way there

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use bb_core::client::Relay;
use bb_core::crypt::DataKey;
use bb_core::proto::TreeRef;
use bb_core::util::{below, rel_ok, size_text};
use plat::fs::FileKind;
use plat::sync::Mutex;

use crate::place::{New, Place, Put};
use crate::scan::{hash_open, Content};
use crate::transfer::{bring, told, upload_with, Sink, UploadStats};
use crate::tree::{Entry, Tree};

/// the most files that travel at once
pub const FILES_MAX: usize = 50_000;

/// "a/b/c" -> the folder it is in ("": the root itself) and its name there
fn split(rel: &str) -> (&str, &str) {
    rel.rsplit_once('/').unwrap_or(("", rel))
}

/// the folders below an open one; the last one used stays open, as files come folder by folder
struct Below<'a> {
    root: &'a Place,
    last: Option<(String, Place)>,
}

impl<'a> Below<'a> {
    fn new(root: &'a Place) -> Below<'a> {
        Below { root, last: None }
    }

    /// the folder `rel` ("": the root); None: it is not there, or a link is on the way
    fn dir(&mut self, rel: &str) -> Option<&Place> {
        if rel.is_empty() {
            return Some(self.root);
        }
        if self.last.as_ref().is_none_or(|l| l.0 != rel) {
            self.last = Some((String::from(rel), self.root.open_dir(rel)?));
        }
        self.last.as_ref().map(|l| &l.1)
    }

    /// the same, made where it is missing
    fn make(&mut self, rel: &str) -> Result<&Place, String> {
        if !rel.is_empty() && self.last.as_ref().is_none_or(|l| l.0 != rel) {
            self.last = Some((String::from(rel), self.made(rel)?));
        }
        Ok(self.last.as_ref().filter(|_| !rel.is_empty()).map_or(self.root, |l| &l.1))
    }

    fn made(&self, rel: &str) -> Result<Place, String> {
        if let Some(d) = self.root.open_dir(rel) {
            return Ok(d);
        }
        let mut at: Option<Place> = None;
        for part in rel.split('/') {
            let d = at.as_ref().unwrap_or(self.root);
            if d.lstat(part).is_none() {
                // (false also where another one made it just now)
                d.mkdir(part);
            }
            let next = d.open_dir(part).ok_or_else(|| {
                let abs = below(d.path(), part);
                if d.lstat(part).is_some_and(|m| !m.is_dir()) { format!("{} is no folder: it was left as it is", abs) } else { format!("{} cannot be made or opened", abs) }
            })?;
            at = Some(next);
        }
        at.ok_or_else(|| String::from("a folder without a name"))
    }

    /// the folder `rel`, or the nearest one on the way to it that is there
    fn near(&mut self, rel: &str) -> Place {
        let mut at = rel;
        while !at.is_empty() {
            if let Some(d) = self.dir(at) {
                return d.clone();
            }
            at = split(at).0;
        }
        self.root.clone()
    }

    /// whether the folder `rel` is there.  An error where something else is on the way.
    fn look(&mut self, rel: &str) -> Result<bool, String> {
        if self.dir(rel).is_some() {
            return Ok(true);
        }
        let mut at: Option<Place> = None;
        for part in rel.split('/') {
            let d = at.as_ref().unwrap_or(self.root);
            let abs = below(d.path(), part);
            let next = match d.lstat(part) {
                None => return Ok(false),
                Some(m) if !m.is_dir() => return Err(format!("{} is no folder: nothing was written", abs)),
                Some(_) => d.open_dir(part).ok_or_else(|| format!("{} cannot be opened: nothing was written", abs))?,
            };
            at = Some(next);
        }
        Ok(true)
    }
}

/// files and folders (`names`) somebody picked in a folder
pub struct Pick {
    pub dir: Place,
    pub names: Vec<String>,
}

/// what gather() has so far
#[derive(Default)]
struct Gathered {
    tree: Tree,
    skipped: u64,
    bytes: u64,
    /// folders still to be looked into
    dirs: Vec<String>,
}

impl Gathered {
    /// one thing in the folder `d`: its path in the tree and its name there -> whether it goes
    /// along
    fn take(&mut self, d: &Place, rel: String, name: &str, kind: FileKind, key: &DataKey, progress: &mut dyn FnMut(u64) -> bool) -> Result<bool, String> {
        if !rel_ok(&rel) {
            self.skipped += 1;
            return Ok(false);
        }
        match kind {
            FileKind::Dir => self.dirs.push(rel),
            FileKind::File => {
                if self.tree.files.len() >= FILES_MAX {
                    return Err(format!("more than {} files: pack them into an archive first", FILES_MAX));
                }
                let exec = !cfg!(windows) && d.lstat(name).is_some_and(|m| m.mode & 0o100 != 0);
                let (mut on, before) = (true, self.bytes);
                let read = d.open_file(name).and_then(|f| {
                    hash_open(&f, key, &mut |n| {
                        on = progress(before + n);
                        on
                    })
                });
                let (size, chunks) = read.ok_or_else(|| if on { format!("{} cannot be read", below(d.path(), name)) } else { String::from(crate::STOPPED) })?;
                self.bytes += size;
                self.tree.files.push(Entry { path: rel, exec, size, chunks });
            }
            _ => {
                self.skipped += 1;
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// What was picked, with everything below it -> the tree, and how many things were left out of
/// it: links, devices, names another system cannot have.  `progress(bytes)`: read so far; it
/// says whether to go on.
pub fn gather(picks: &[Pick], key: &DataKey, progress: &mut dyn FnMut(u64) -> bool) -> Result<(Tree, u64), String> {
    let mut g = Gathered::default();
    let mut all: BTreeSet<&str> = BTreeSet::new();
    for p in picks {
        // (one that was named twice goes once)
        for n in p.names.iter().collect::<BTreeSet<_>>() {
            let m = p.dir.lstat(n).ok_or_else(|| format!("\"{}\" is not there any more", n))?;
            if !rel_ok(n) || n.contains('/') {
                return Err(format!("\"{}\" is a name not every system can have: rename it first", n));
            }
            if !all.insert(n) {
                return Err(format!("two of them are called \"{}\", and both would go to the same place: send them one after the other", n));
            }
            g.take(&p.dir, n.clone(), n, m.kind.unwrap_or(FileKind::Other), key, progress)?;
        }
        while let Some(rel) = g.dirs.pop() {
            let d = p.dir.open_dir(&rel);
            let (d, list) = d.and_then(|d| d.read_dir().map(|l| (d, l))).ok_or_else(|| format!("{} cannot be listed", below(p.dir.path(), &rel)))?;
            let mut some = false;
            for e in list {
                some |= g.take(&d, format!("{}/{}", rel, e.name), &e.name, e.kind, key, progress)?;
            }
            // (a folder goes as such where nothing of what is in it goes)
            if !some {
                g.tree.dirs.push(rel);
            }
        }
    }
    g.tree.files.sort_by(|a, b| a.path.cmp(&b.path));
    g.tree.dirs.sort();
    Ok((g.tree, g.skipped))
}

/// Upload what the relay lacks of a gathered tree (transfer::upload, from the open folders).
pub fn send(relay: &Relay, key: &DataKey, picks: &[Pick], tree: &Tree, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<(TreeRef, UploadStats), String> {
    let from: BTreeMap<&str, usize> = picks.iter().enumerate().flat_map(|(i, p)| p.names.iter().map(move |n| (n.as_str(), i))).collect();
    let mut ways: Vec<Below> = picks.iter().map(|p| Below::new(&p.dir)).collect();
    let mut open = |rel: &str| {
        let way = ways.get_mut(*from.get(rel.split('/').next()?)?)?;
        let (up, name) = split(rel);
        way.dir(up).and_then(|d| d.open_file(name)).map(|f| Box::new(f) as Box<dyn Content>)
    };
    upload_with(relay, key, &mut open, tree, progress)
}

/// what lay() may write over
pub enum Replace<'a> {
    Nothing,
    /// every file that is there with other content
    All,
    /// the files somebody was asked about (Laid::what), if they are still as they were then;
    /// else lay() tells what is there now
    What(&'a str),
}

/// how lay() treats the folder
pub struct Lay<'a> {
    pub replace: Replace<'a>,
    /// each disk keeps this much free
    pub keep: u64,
}

/// what came of it
#[derive(Default, Debug, Clone)]
pub struct Laid {
    /// Files that are there with other content and may not be written over: nothing was written
    /// then.  `what` stands for them as they are now (Replace::What).
    pub there: Vec<String>,
    pub what: String,
    pub written: u64,
    pub bytes: u64,
    /// files that were there as they are in the tree
    pub kept: u64,
}

/// Write a tree into a folder of somebody's.  `progress(done, total)` says whether to go on; as
/// long as it only compares what is there already, `total` is 0 and `done` what it read.
pub fn lay(relay: &Relay, key: &DataKey, root: &Place, tree: &Tree, how: &Lay, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<Laid, String> {
    let mut way = Below::new(root);
    one_name_each(&mut way, tree)?;
    let mut out = Laid::default();
    let (mut over, mut what) = (BTreeSet::new(), String::new());
    let mut need: Vec<&Entry> = Vec::new();
    let mut read = 0u64;
    // (files come folder by folder: one that is not there is asked for once)
    let mut gone: Option<&str> = None;
    for e in &tree.files {
        let (up, name) = split(&e.path);
        if gone == Some(up) || !way.look(up)? {
            gone = Some(up);
            need.push(e);
            continue;
        }
        let Some(d) = way.dir(up) else { return Err(format!("{} changed just now: nothing was written", below(root.path(), up))) };
        match d.lstat(name) {
            None => need.push(e),
            Some(m) if !m.is_file() => return Err(format!("{} is there and no file: nothing was written", below(d.path(), name))),
            Some(m) => {
                let (mut on, before) = (true, read);
                let same = m.size == e.size
                    && d.open_file(name)
                        .and_then(|f| {
                            hash_open(&f, key, &mut |n| {
                                read = before + n;
                                on = progress(read, 0);
                                on
                            })
                        })
                        .is_some_and(|(size, ids)| size == e.size && ids == e.chunks);
                told(on)?;
                if same {
                    // (a program that is none here becomes one where files may be replaced.  Not
                    // the other way round: a Windows machine cannot tell whether it is one)
                    if e.exec && !cfg!(windows) && m.mode & 0o100 == 0 && matches!(how.replace, Replace::All) {
                        d.set_mode(name, (m.mode & 0o777) | ((m.mode & 0o444) >> 2));
                    }
                    out.kept += 1;
                } else {
                    what += &format!("{}\n{} {}\n", e.path, m.size, m.mtime_ns);
                    over.insert(e.path.as_str());
                    need.push(e);
                }
            }
        }
    }
    for d in &tree.dirs {
        way.look(d)?;
    }
    if !over.is_empty() {
        out.what = crypto::hex(&key.id(what.as_bytes()));
        let may = match how.replace {
            Replace::Nothing => false,
            Replace::All => true,
            Replace::What(w) => w == out.what,
        };
        if !may {
            out.there = over.into_iter().map(String::from).collect();
            return Ok(out);
        }
    }
    let total: u64 = need.iter().map(|e| e.size).sum();
    let room = Room::take(&mut way, &need, how.keep)?;
    let mut sink = Folder { way, room, any: matches!(how.replace, Replace::All), over, ours: BTreeSet::new(), at: None, out };
    let mut r = bring(relay, key, &need, total, &mut sink, progress);
    for d in &tree.dirs {
        r = r.and_then(|()| sink.way.make(d).map(|_| ()));
    }
    let out = core::mem::take(&mut sink.out);
    // (what is written by then stays, and is said)
    r.map_err(|e| if out.written > 0 { format!("{} -- {} files ({}) were written before that", e, out.written, size_text(out.bytes)) } else { e })?;
    Ok(out)
}

/// the files of a tree on their way into a folder of somebody's
struct Folder<'a> {
    way: Below<'a>,
    room: Room,
    /// any file may be written over, or those that were there with other content
    any: bool,
    over: BTreeSet<&'a str>,
    /// the files written so far (device and number): none of them is written over by another
    /// one whose name is the same here
    ours: BTreeSet<(u64, u64)>,
    /// the one that is being written, beside its place, and the disk it is on
    at: Option<(New, u64)>,
    out: Laid,
}

impl Sink for Folder<'_> {
    fn begin(&mut self, e: &Entry) -> Result<(), String> {
        // (one that was begun and not done goes)
        self.at = None;
        let (up, name) = split(&e.path);
        let d = self.way.make(up)?;
        let new = d.create().ok_or_else(|| format!("{} cannot be written", below(d.path(), name)))?;
        let disk = d.lstat("").map_or(0, |m| m.dev);
        self.at = Some((new, disk));
        Ok(())
    }

    fn piece(&mut self, e: &Entry, off: u64, data: &[u8]) -> Result<(), String> {
        match &self.at {
            Some((f, disk)) if f.write_at(off, data) => {
                self.room.filled(*disk, data.len() as u64);
                Ok(())
            }
            _ => Err(format!("{} cannot be written (disk full?)", below(self.way.root.path(), &e.path))),
        }
    }

    /// the complete file into its place
    fn end(&mut self, e: &Entry) -> Result<(), String> {
        let Some((new, _)) = self.at.take().filter(|(f, _)| f.sync(e.exec)) else {
            return Err(format!("{} cannot be written (disk full?)", below(self.way.root.path(), &e.path)));
        };
        let name = split(&e.path).1;
        let d = new.at().clone();
        let abs = below(d.path(), name);
        let there = d.lstat(name);
        if there.is_some_and(|m| self.ours.contains(&(m.dev, m.ino))) {
            return Err(format!("{} came twice: two of the files have the same name on this machine", abs));
        }
        let over = (self.any || self.over.contains(e.path.as_str())) && there.is_some_and(|m| m.is_file());
        match new.put(name, over) {
            Put::Done => {}
            Put::Taken => return Err(format!("{} came up there meanwhile: it was left as it is", abs)),
            Put::Failed => return Err(format!("{} cannot be put in place (is it in use?)", abs)),
        }
        self.ours.extend(d.lstat(name).map(|m| (m.dev, m.ino)));
        self.out.written += 1;
        self.out.bytes += e.size;
        Ok(())
    }

    fn whole(&mut self, e: &Entry, data: &[u8]) -> Result<(), String> {
        self.begin(e)?;
        if !data.is_empty() {
            self.piece(e, 0, data)?;
        }
        self.end(e)
    }
}

/// a name as a file system that ignores case takes it (letter by letter: "ß" stays itself)
fn folded(s: &str) -> String {
    s.chars()
        .map(|c| {
            let mut up = c.to_uppercase();
            match (up.next(), up.next()) {
                (Some(u), None) => u,
                _ => c,
            }
        })
        .collect()
}

/// Two names of the tree that are one in the folder they go to: one of them would take the
/// other's place.  So would a file that is in it twice, or is a folder as well.
fn one_name_each(way: &mut Below, tree: &Tree) -> Result<(), String> {
    // a name as it was first written, whether it is a file's
    let mut seen: BTreeMap<&str, bool> = BTreeMap::new();
    // a folder and a name in it, as one that ignores case takes it -> the path it came with
    let mut taken: BTreeMap<(&str, String), &str> = BTreeMap::new();
    // (each folder by itself: a disk put in there may have rules of its own, and on Windows
    // and Linux a folder may)
    let mut ignores: BTreeMap<&str, bool> = BTreeMap::new();
    for (path, file) in tree.files.iter().map(|e| (e.path.as_str(), true)).chain(tree.dirs.iter().map(|d| (d.as_str(), false))) {
        // (each folder on the way as well: "Docs/a" and "docs/b")
        for at in path.match_indices('/').map(|(i, _)| i).chain([path.len()]) {
            let (name, file) = (&path[..at], file && at == path.len());
            if let Some(&other) = seen.get(name) {
                if file || other {
                    return Err(format!("\"{}\" comes twice: nothing was written", name));
                }
                continue;
            }
            seen.insert(name, file);
            let (up, last) = split(name);
            let Some(other) = taken.insert((up, folded(last)), name) else { continue };
            // (one that is made for it takes after the folder it is made in)
            if *ignores.entry(up).or_insert_with(|| ignores_case(&way.near(up))) {
                return Err(format!("\"{}\" and \"{}\" are one name on this machine: rename one of them first (nothing was written)", other, name));
            }
        }
    }
    Ok(())
}

/// whether "a" is "A" in this folder: tried with a file that goes at once
fn ignores_case(d: &Place) -> bool {
    match d.create() {
        Some(f) => d.lstat(&f.name().to_ascii_uppercase()).is_some(),
        None => !cfg!(target_os = "linux"),
    }
}

/// what a transfer still takes of a disk
struct Share {
    room: u64,
    disk: u64,
    /// how large that is: parts of one pool (btrfs, APFS) are disks with a number each, but tell
    /// the size of all of it, and take from each other
    size: u64,
    bytes: u64,
}

/// ... of all that are on their way
static SHARES: Mutex<Vec<Share>> = Mutex::new(Vec::new());
static ROOM: AtomicU64 = AtomicU64::new(0);

/// the part of the disks one transfer may fill, until it is dropped
struct Room(u64);

impl Room {
    fn take(way: &mut Below, need: &[&Entry], keep: u64) -> Result<Room, String> {
        // each disk by a folder on it
        let mut disks: BTreeMap<u64, (Place, u64)> = BTreeMap::new();
        let mut last: Option<(&str, u64)> = None;
        for e in need {
            let up = split(&e.path).0;
            let disk = match last {
                Some((l, disk)) if l == up => disk,
                _ => {
                    let d = way.near(up);
                    let disk = d.lstat("").map_or(0, |m| m.dev);
                    disks.entry(disk).or_insert((d, 0));
                    disk
                }
            };
            last = Some((up, disk));
            if let Some(d) = disks.get_mut(&disk) {
                d.1 += e.size;
            }
        }
        let room = Room(ROOM.fetch_add(1, Relaxed));
        let mut all = SHARES.lock();
        for (disk, (d, bytes)) in disks {
            let (free, size) = plat::fs::free_space(d.path()).unwrap_or((0, 0));
            let others: u64 = all.iter().filter(|s| s.disk == disk || s.size == size).map(|s| s.bytes).sum();
            let free = free.saturating_sub(keep).saturating_sub(others);
            if bytes > free {
                return Err(format!("{} to write, but only {} of the disk may be used ({} stay free)", size_text(bytes), size_text(free), size_text(keep)));
            }
            all.push(Share { room: room.0, disk, size, bytes });
        }
        Ok(room)
    }

    /// this much is written (it counts in the disk's own free space by now)
    fn filled(&self, disk: u64, bytes: u64) {
        if let Some(s) = SHARES.lock().iter_mut().find(|s| s.room == self.0 && s.disk == disk) {
            s.bytes = s.bytes.saturating_sub(bytes);
        }
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        SHARES.lock().retain(|s| s.room != self.0);
    }
}
