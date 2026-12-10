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
//     `replace` says so -- for all of them, or for those somebody was asked about, with the
//     content they had then, also while the new ones are on their way.  A name that was free
//     is taken in one step when its file is complete: where something came up there meanwhile,
//     that stays and the transfer ends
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
use plat::fs::{FileKind, Meta};
use plat::sync::Mutex;

use crate::place::{New, Place, Put, Swap};
use crate::scan::{hash_open, Content};
use crate::transfer::{bring, told, upload_with, Sink, UploadStats, STOPPED};
use crate::tree::{Entry, Tree};

/// the most files that travel at once
pub const FILES_MAX: usize = 50_000;

/// "a/b/c" -> the folder it is in ("": the root itself) and its name there
fn split(rel: &str) -> (&str, &str) {
    rel.rsplit_once('/').unwrap_or(("", rel))
}

/// the number of a file or folder on its machine (some network drives have none)
fn number(m: &Meta) -> Option<(u64, u64)> {
    (m.ino != 0).then_some((m.dev, m.ino))
}

/// the folders below an open one; the last one used stays open, as files come folder by folder
struct Below<'a> {
    root: &'a Place,
    last: Option<(String, Place)>,
    /// the folders of a tree so far, by their number
    known: BTreeMap<(u64, u64), String>,
}

impl<'a> Below<'a> {
    fn new(root: &'a Place) -> Below<'a> {
        Below { root, last: None, known: BTreeMap::new() }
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
        self.walk(rel, true)?;
        Ok(self.last.as_ref().filter(|_| !rel.is_empty()).map_or(self.root, |l| &l.1))
    }

    /// whether the folder `rel` is there
    fn look(&mut self, rel: &str) -> Result<bool, String> {
        self.walk(rel, false)
    }

    /// On to the folder `rel` -> whether it is there, or could be made (`make`).  An error where
    /// something else is on the way; and where a folder is the one that another path of the
    /// tree leads to: an "é" can be written in two ways, which are one name on a Mac.
    fn walk(&mut self, rel: &str, make: bool) -> Result<bool, String> {
        if rel.is_empty() || self.last.as_ref().is_some_and(|l| l.0 == rel) {
            return Ok(true);
        }
        let so = if make { "it was left as it is" } else { "nothing was written" };
        let mut at = self.root.clone();
        let mut end = 0;
        for part in rel.split('/') {
            let abs = below(at.path(), part);
            let mut next = at.open_dir(part);
            if next.is_none() {
                match at.lstat(part) {
                    None if !make => return Ok(false),
                    Some(m) if !m.is_dir() => return Err(format!("{} is no folder: {}", abs, so)),
                    Some(_) => {}
                    None => {
                        // (false also where another one made it just now)
                        at.mkdir(part);
                        next = at.open_dir(part);
                    }
                }
            }
            at = next.ok_or_else(|| format!("{} cannot be {}: {}", abs, if make { "made or opened" } else { "opened" }, so))?;
            end += part.len();
            if let Some(n) = at.lstat("").as_ref().and_then(number) {
                let name = &rel[..end];
                match self.known.get(&n) {
                    Some(other) if other != name => return Err(format!("\"{}\" and \"{}\" are one folder on this machine: rename one of them first", other, name)),
                    Some(_) => {}
                    None => {
                        self.known.insert(n, String::from(name));
                    }
                }
            }
            end += 1;
        }
        self.last = Some((String::from(rel), at));
        Ok(true)
    }

    /// the folder `rel`, or the nearest one on the way to it that is there
    fn near(&self, rel: &str) -> Place {
        let mut at = self.root.clone();
        for part in rel.split('/').filter(|p| !p.is_empty()) {
            match at.open_dir(part) {
                Some(d) => at = d,
                None => break,
            }
        }
        at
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
    /// the files somebody was asked about (Laid::what), as long as they have the content they
    /// had then; if one has another by now, lay() tells what is there, and one that gets
    /// another while the new one is on its way stays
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

/// why it ended before everything was there, and what was written by then (it stays)
#[derive(Default, Debug, Clone)]
pub struct Broken {
    pub why: String,
    pub written: u64,
    pub bytes: u64,
    /// the machine it went to did not say how much that is
    pub unsure: bool,
}

impl Broken {
    /// somebody wanted it to end
    pub fn stopped(&self) -> bool {
        self.why == STOPPED
    }
}

impl From<String> for Broken {
    fn from(why: String) -> Broken {
        Broken { why, ..Broken::default() }
    }
}

impl core::fmt::Display for Broken {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        f.write_str(&self.why)?;
        if self.written > 0 {
            write!(f, " -- {} files ({}) were written before that", self.written, size_text(self.bytes))?;
        } else if self.unsure {
            f.write_str(" -- how much was written before that is not known")?;
        }
        Ok(())
    }
}

impl From<Broken> for String {
    fn from(b: Broken) -> String {
        format!("{}", b)
    }
}

/// Write a tree into a folder of somebody's.  `progress(done, total)` says whether to go on; as
/// long as it only compares what is there already, `total` is 0 and `done` what it read.
pub fn lay(relay: &Relay, key: &DataKey, root: &Place, tree: &Tree, how: &Lay, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<Laid, Broken> {
    let all = matches!(how.replace, Replace::All);
    let mut way = Below::new(root);
    one_name_each(&way, tree)?;
    let mut out = Laid::default();
    // what is there with other content: the chunks it has (none where that does not matter)
    let mut over: BTreeMap<&str, Vec<[u8; 32]>> = BTreeMap::new();
    let mut what: Vec<u8> = Vec::new();
    // programs that are none here yet, as they were when they were read
    let mut programs: Vec<(&str, Meta)> = Vec::new();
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
        let Some(d) = way.dir(up) else { return Err(format!("{} changed just now: nothing was written", below(root.path(), up)).into()) };
        match d.lstat(name) {
            None => need.push(e),
            Some(m) if !m.is_file() => return Err(format!("{} is there and no file: nothing was written", below(d.path(), name)).into()),
            Some(m) => {
                // (where anything may be written over, one of another size need not be read)
                let mut on = true;
                let before = read;
                let is = (!all || m.size == e.size).then(|| {
                    hash_open(&d.open_file(name)?, key, &mut |n| {
                        read = before + n;
                        on = progress(read, 0);
                        on
                    })
                });
                told(on)?;
                let is = is.flatten().map(|(_, ids)| ids);
                if m.size == e.size && is.as_ref() == Some(&e.chunks) {
                    // (not the other way round: a Windows machine cannot tell whether it is one)
                    if all && e.exec && !cfg!(windows) && m.mode & 0o100 == 0 {
                        programs.push((&e.path, m));
                    }
                    out.kept += 1;
                    continue;
                }
                let Some(ids) = is.or_else(|| all.then(Vec::new)) else {
                    return Err(format!("{} is there and cannot be read: nothing was written", below(d.path(), name)).into());
                };
                what.extend_from_slice(e.path.as_bytes());
                what.push(0);
                what.extend_from_slice(&(ids.len() as u64).to_le_bytes());
                what.extend(ids.iter().flatten());
                over.insert(&e.path, ids);
                need.push(e);
            }
        }
    }
    for d in &tree.dirs {
        way.look(d)?;
    }
    if !over.is_empty() {
        out.what = crypto::hex(&key.id(&what));
        let may = match how.replace {
            Replace::Nothing => false,
            Replace::All => true,
            Replace::What(w) => w == out.what,
        };
        if !may {
            out.there = over.into_keys().map(String::from).collect();
            return Ok(out);
        }
    }
    let total: u64 = need.iter().map(|e| e.size).sum();
    let room = Room::take(&way, &need, how.keep)?;
    let mut sink = Folder { way, room, key, all, over, ours: BTreeSet::new(), at: None, out };
    let mut r = bring(relay, key, &need, total, &mut sink, &mut *progress);
    for d in &tree.dirs {
        r = r.and_then(|()| told(progress(total, total))).and_then(|()| sink.way.make(d).map(|_| ()));
    }
    let out = core::mem::take(&mut sink.out);
    if let Err(why) = r {
        return Err(Broken { why, written: out.written, bytes: out.bytes, unsure: false });
    }
    for (path, was) in programs {
        let (up, name) = split(path);
        if !sink.way.dir(up).is_some_and(|d| d.make_program(name, &was)) {
            let why = format!("everything is there, but {} cannot be made a program (its rights? -- or it changed meanwhile)", below(root.path(), path));
            return Err(Broken { why, written: out.written, bytes: out.bytes, unsure: false });
        }
    }
    Ok(out)
}

/// the files of a tree on their way into a folder of somebody's
struct Folder<'a> {
    way: Below<'a>,
    room: Room,
    key: &'a DataKey,
    /// any file may be written over, or those that were there, as long as they have these chunks
    all: bool,
    over: BTreeMap<&'a str, Vec<[u8; 32]>>,
    /// the files written so far (device and number): none of them is written over by another
    /// one whose name is the same here
    ours: BTreeSet<(u64, u64)>,
    /// the one that is being written, beside its place, and the volume it is on
    at: Option<(New, u64)>,
    out: Laid,
}

impl Sink for Folder<'_> {
    fn begin(&mut self, e: &Entry) -> Result<(), String> {
        // (one that was begun and not done goes)
        self.at = None;
        let (up, name) = split(&e.path);
        let d = self.way.make(up)?;
        let volume = volume(d);
        // (the space was looked at where the folder was to come)
        if self.room.at.get(up) != Some(&volume) {
            return Err(format!("{} is on another disk by now: begin again", d.path()));
        }
        let new = d.create().ok_or_else(|| format!("{} cannot be written", below(d.path(), name)))?;
        self.at = Some((new, volume));
        Ok(())
    }

    fn piece(&mut self, e: &Entry, off: u64, data: &[u8]) -> Result<(), String> {
        match &self.at {
            Some((f, volume)) if f.write_at(off, data) => {
                self.room.filled(*volume, data.len() as u64);
                Ok(())
            }
            _ => Err(format!("{} cannot be written (disk full?)", below(self.way.root.path(), &e.path))),
        }
    }

    /// the complete file into its place
    fn end(&mut self, e: &Entry, on: &mut dyn FnMut() -> bool) -> Result<(), String> {
        let Some((mut new, _)) = self.at.take().filter(|(f, _)| f.sync(e.exec)) else {
            return Err(format!("{} cannot be written (disk full?)", below(self.way.root.path(), &e.path)));
        };
        let name = split(&e.path).1;
        let d = new.at().clone();
        let abs = below(d.path(), name);
        let there = d.lstat(name);
        if there.as_ref().and_then(number).is_some_and(|n| self.ours.contains(&n)) {
            return Err(format!("{} came twice: two of the files have the same name on this machine", abs));
        }
        let failed = || {
            let why = if cfg!(windows) { "is it in use?" } else { "its rights? -- or the file system cannot give a name without the risk to write over a file, as exFAT on a Mac: it takes files only from `bb files WORKER put FILE --replace`" };
            format!("{} cannot be put in place ({})", abs, why)
        };
        let file = there.is_some_and(|m| m.is_file());
        let mut left = None;
        match self.over.get(e.path.as_str()).filter(|_| file && !self.all) {
            // (somebody said yes to the file as it was: it is read once more, now that the new
            // one is here)
            Some(was) => {
                let changed = || format!("{} changed meanwhile: it was left as it is", abs);
                let old = d.old(name).ok_or_else(failed)?;
                let mut go = true;
                let is = hash_open(&old, self.key, &mut |_| {
                    go = on();
                    go
                });
                told(go && on())?;
                if is.is_none_or(|(_, ids)| ids != *was) {
                    return Err(changed());
                }
                match old.replace(new) {
                    Swap::Done => {}
                    Swap::Left(now) => left = Some(now),
                    Swap::Changed => return Err(changed()),
                    Swap::Failed => return Err(failed()),
                    Swap::Kept(now) => return Err(format!("another file took the name of {} in that moment: the one that was there is \"{}\" now", abs, now)),
                }
            }
            None => {
                let mut r = new.put(name, file && self.all);
                // (a file system without a step that never writes over a file: whoever lets any
                // file be written over takes that risk)
                if r == Put::Failed && self.all && !file && d.lstat(name).is_none() {
                    r = new.put(name, true);
                }
                match r {
                    Put::Done => {}
                    Put::Taken => return Err(format!("{} came up there meanwhile: it was left as it is", abs)),
                    Put::Failed => return Err(failed()),
                }
            }
        }
        self.ours.extend(d.lstat(name).as_ref().and_then(number));
        self.out.written += 1;
        self.out.bytes += e.size;
        match left {
            Some(now) => Err(format!("{} is the new one, but the one it took the place of cannot be removed: it is \"{}\" now", abs, now)),
            None => Ok(()),
        }
    }

    fn whole(&mut self, e: &Entry, data: &[u8], on: &mut dyn FnMut() -> bool) -> Result<(), String> {
        self.begin(e)?;
        if !data.is_empty() {
            self.piece(e, 0, data)?;
        }
        self.end(e, on)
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
fn one_name_each(way: &Below, tree: &Tree) -> Result<(), String> {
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
    /// what is free there is free for all that have this number (place::Disk)
    pool: u64,
    bytes: u64,
}

/// ... of all that are on their way
static SHARES: Mutex<Vec<Share>> = Mutex::new(Vec::new());
static ROOM: AtomicU64 = AtomicU64::new(0);

/// the part of the disks one transfer may fill, until it is dropped
struct Room {
    id: u64,
    /// the pool of each volume it writes to
    pools: BTreeMap<u64, u64>,
    /// the volume each folder of the tree is on
    at: BTreeMap<String, u64>,
}

impl Room {
    fn take(way: &Below, need: &[&Entry], keep: u64) -> Result<Room, String> {
        let free = |d: &Place| d.disk().ok_or_else(|| format!("how much is free for {} cannot be told", d.path()));
        let mut room = Room { id: ROOM.fetch_add(1, Relaxed), pools: BTreeMap::new(), at: BTreeMap::new() };
        // what each pool gets, with a folder on it
        let mut gets: BTreeMap<u64, (Place, u64)> = BTreeMap::new();
        let mut last: Option<(&str, u64)> = None;
        for e in need {
            let up = split(&e.path).0;
            let pool = match last {
                Some((l, pool)) if l == up => pool,
                _ => {
                    let d = way.near(up);
                    let volume = volume(&d);
                    let pool = match room.pools.get(&volume) {
                        Some(p) => *p,
                        None => free(&d)?.pool,
                    };
                    room.pools.insert(volume, pool);
                    room.at.insert(String::from(up), volume);
                    gets.entry(pool).or_insert((d, 0));
                    pool
                }
            };
            last = Some((up, pool));
            if let Some(g) = gets.get_mut(&pool) {
                g.1 += e.size;
            }
        }
        let mut all = SHARES.lock();
        for (pool, (d, bytes)) in gets {
            let others: u64 = all.iter().filter(|s| s.pool == pool).map(|s| s.bytes).sum();
            let free = free(&d)?.free.saturating_sub(keep).saturating_sub(others);
            if bytes > free {
                drop(all);
                return Err(format!("{} to write, but only {} of the disk may be used ({} stay free)", size_text(bytes), size_text(free), size_text(keep)));
            }
            all.push(Share { room: room.id, pool, bytes });
        }
        drop(all);
        Ok(room)
    }

    /// this much is written (it counts in the disk's own free space by now)
    fn filled(&self, volume: u64, bytes: u64) {
        let Some(pool) = self.pools.get(&volume) else { return };
        if let Some(s) = SHARES.lock().iter_mut().find(|s| s.room == self.id && s.pool == *pool) {
            s.bytes = s.bytes.saturating_sub(bytes);
        }
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        SHARES.lock().retain(|s| s.room != self.id);
    }
}

/// the number of the volume a folder is on
fn volume(d: &Place) -> u64 {
    d.lstat("").map_or(0, |m| m.dev)
}
