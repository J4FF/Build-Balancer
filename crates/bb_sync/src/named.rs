// named -- files and folders somebody picked, from one machine into a folder of another
//
//   gather(dir, names, key, on)          the named files and folders in `dir`, everything below
//                                        them, as a Tree whose paths begin with the names
//   send(relay, key, dir, &tree, on)     their content to the relay -> the TreeRef to hand on
//   lay(relay, key, dir, &tree, how, on) a Tree into a folder of somebody's
//
// A project's workspace belongs to the program: transfer::apply makes room for what it writes
// there.  A folder of somebody's does not, and others write there too, also while this does:
//
//   - every folder is an open one (plat::fs::Dir), and what is below it is reached from there,
//     never through a link: one put in a folder's place meanwhile leads nowhere
//   - nothing is ever removed, and a file that is there with other content stays unless
//     `replace` says so.  A name that was free is taken in one step when its file is complete:
//     where something came up there meanwhile, that stays and the transfer ends
//   - names that are one on this machine ("a" and "A" on Windows) are refused before anything
//     is written
//   - the disk keeps `keep` bytes free, whatever other transfers are on their way to it

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use bb_core::client::Relay;
use bb_core::crypt::DataKey;
use bb_core::proto::TreeRef;
use bb_core::util::{below, new_id, rel_ok, size_text};
use plat::fs::{Dir, FileKind};
use plat::sync::Mutex;

use crate::scan::hash_open;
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
    root: &'a Dir,
    last: Option<(String, Dir)>,
}

impl<'a> Below<'a> {
    fn new(root: &'a Dir) -> Below<'a> {
        Below { root, last: None }
    }

    /// the folder `rel` ("": the root); None: it is not there, or a link is on the way
    fn dir(&mut self, rel: &str) -> Option<&Dir> {
        if rel.is_empty() {
            return Some(self.root);
        }
        if self.last.as_ref().is_none_or(|l| l.0 != rel) {
            self.last = Some((String::from(rel), self.root.open_dir(rel)?));
        }
        self.last.as_ref().map(|l| &l.1)
    }

    /// the same, made where it is missing
    fn make(&mut self, rel: &str) -> Result<&Dir, String> {
        if !rel.is_empty() && self.last.as_ref().is_none_or(|l| l.0 != rel) {
            self.last = Some((String::from(rel), self.made(rel)?));
        }
        Ok(self.last.as_ref().filter(|_| !rel.is_empty()).map_or(self.root, |l| &l.1))
    }

    fn made(&self, rel: &str) -> Result<Dir, String> {
        if let Some(d) = self.root.open_dir(rel) {
            return Ok(d);
        }
        let mut at: Option<Dir> = None;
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

    /// whether the folder `rel` is there.  An error where something else is on the way.
    fn look(&mut self, rel: &str) -> Result<bool, String> {
        if self.dir(rel).is_some() {
            return Ok(true);
        }
        let mut at: Option<Dir> = None;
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
    /// one thing in the folder `d`: its path in the tree and its name there
    fn take(&mut self, d: &Dir, rel: String, name: &str, kind: FileKind, key: &DataKey, progress: &mut dyn FnMut(u64) -> bool) -> Result<(), String> {
        if !rel_ok(&rel) {
            self.skipped += 1;
            return Ok(());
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
            _ => self.skipped += 1,
        }
        Ok(())
    }
}

/// What of `names` there is in the folder `dir`, with everything below it -> the tree, and how
/// many things were left out of it: links, devices, names another system cannot have.
/// `progress(bytes)`: read so far; it says whether to go on.
pub fn gather(dir: &Dir, names: &[String], key: &DataKey, progress: &mut dyn FnMut(u64) -> bool) -> Result<(Tree, u64), String> {
    let mut g = Gathered::default();
    for n in names {
        let m = dir.lstat(n).ok_or_else(|| format!("\"{}\" is not there any more", n))?;
        if !rel_ok(n) || n.contains('/') {
            return Err(format!("\"{}\" is a name not every system can have: rename it first", n));
        }
        g.take(dir, n.clone(), n, m.kind.unwrap_or(FileKind::Other), key, progress)?;
    }
    while let Some(rel) = g.dirs.pop() {
        let d = dir.open_dir(&rel);
        let (d, list) = d.and_then(|d| d.read_dir().map(|l| (d, l))).ok_or_else(|| format!("{} cannot be listed", below(dir.path(), &rel)))?;
        if list.is_empty() {
            g.tree.dirs.push(rel);
            continue;
        }
        for e in list {
            g.take(&d, format!("{}/{}", rel, e.name), &e.name, e.kind, key, progress)?;
        }
    }
    g.tree.files.sort_by(|a, b| a.path.cmp(&b.path));
    g.tree.dirs.sort();
    Ok((g.tree, g.skipped))
}

/// Upload what the relay lacks of a gathered tree (transfer::upload, the files of an open folder).
pub fn send(relay: &Relay, key: &DataKey, dir: &Dir, tree: &Tree, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<(TreeRef, UploadStats), String> {
    let mut way = Below::new(dir);
    let mut open = |rel: &str| {
        let (up, name) = split(rel);
        way.dir(up).and_then(|d| d.open_file(name))
    };
    upload_with(relay, key, &mut open, tree, progress)
}

/// how lay() treats the folder
pub struct Lay {
    /// a file that is there with other content is written over
    pub replace: bool,
    /// the disk keeps this much free
    pub keep: u64,
}

/// what came of it
#[derive(Default, Debug, Clone)]
pub struct Laid {
    /// files that are there with other content.  Without `replace` nothing was written then
    pub there: Vec<String>,
    pub written: u64,
    pub bytes: u64,
    /// files that were there as they are in the tree
    pub kept: u64,
}

/// Write a tree into a folder of somebody's.  `progress(done, total)` says whether to go on; as
/// long as it only compares what is there already, `total` is 0 and `done` what it read.
pub fn lay(relay: &Relay, key: &DataKey, root: &Dir, tree: &Tree, how: &Lay, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<Laid, String> {
    one_name_each(root, tree)?;
    let mut out = Laid::default();
    let mut need: Vec<&Entry> = Vec::new();
    let mut read = 0u64;
    let mut way = Below::new(root);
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
                let mut on = true;
                let same = m.size == e.size
                    && d.open_file(name)
                        .and_then(|f| {
                            hash_open(&f, key, &mut |n| {
                                on = progress(read + n, 0);
                                on
                            })
                        })
                        .is_some_and(|(size, ids)| size == e.size && ids == e.chunks);
                told(on)?;
                if same {
                    read += e.size;
                    out.kept += 1;
                } else {
                    out.there.push(e.path.clone());
                    need.push(e);
                }
            }
        }
    }
    for d in &tree.dirs {
        way.look(d)?;
    }
    if !out.there.is_empty() && !how.replace {
        return Ok(out);
    }
    let total: u64 = need.iter().map(|e| e.size).sum();
    let room = Room::take(root, total, how.keep)?;
    let mut sink = Folder { way, replace: how.replace, ours: BTreeSet::new(), at: None, out };
    bring(relay, key, &need, total, &mut sink, &mut |done, total| {
        room.left(total - done.min(total));
        progress(done, total)
    })?;
    for d in &tree.dirs {
        sink.way.make(d)?;
    }
    Ok(core::mem::take(&mut sink.out))
}

/// a file that is being written: beside its place, under a name of its own
struct Part {
    up: String,
    tmp: String,
    /// until it is complete
    file: Option<plat::File>,
}

/// the files of a tree on their way into a folder of somebody's
struct Folder<'a> {
    way: Below<'a>,
    replace: bool,
    /// the files written so far (device and number): none of them is written over by another
    /// one whose name is the same here
    ours: BTreeSet<(u64, u64)>,
    at: Option<Part>,
    out: Laid,
}

impl Folder<'_> {
    /// what was begun and not done goes
    fn drop_part(&mut self) {
        if let Some(Part { up, tmp, file }) = self.at.take() {
            drop(file);
            if let Some(d) = self.way.dir(&up) {
                d.remove(&tmp);
            }
        }
    }

    /// the complete file into its place
    fn place(&mut self, e: &Entry) -> Result<(), String> {
        let (up, name) = split(&e.path);
        let d = self.way.make(up)?;
        let abs = below(d.path(), name);
        let number = |d: &Dir| d.lstat(name).map(|m| (m.dev, m.ino));
        let there = d.lstat(name);
        if there.is_some_and(|m| self.ours.contains(&(m.dev, m.ino))) {
            return Err(format!("{} came twice: two of the files have the same name on this machine", abs));
        }
        // a free name is taken by making the file, which fails where there is something: what
        // came up there meanwhile is never written over
        let mut mine = None;
        if !(self.replace && there.is_some_and(|m| m.is_file())) {
            if d.create_new(name).is_none() {
                return Err(if d.lstat(name).is_some() { format!("{} came up there meanwhile: it was left as it is", abs) } else { format!("{} cannot be written", abs) });
            }
            mine = number(d);
        }
        if !self.at.as_ref().is_some_and(|p| d.rename(&p.tmp, d, name)) {
            // (the empty file that held the name goes, if it is still that one)
            if mine.is_some() && number(d) == mine && d.lstat(name).is_some_and(|m| m.size == 0) {
                d.remove(name);
            }
            return Err(format!("{} cannot be put in place (is it in use?)", abs));
        }
        self.at = None;
        self.ours.extend(number(d));
        self.out.written += 1;
        self.out.bytes += e.size;
        Ok(())
    }
}

impl Drop for Folder<'_> {
    fn drop(&mut self) {
        self.drop_part();
    }
}

impl Sink for Folder<'_> {
    fn begin(&mut self, e: &Entry) -> Result<(), String> {
        self.drop_part();
        let up = split(&e.path).0;
        let d = self.way.make(up)?;
        let tmp = format!(".{}.part", new_id("f"));
        let file = d.create_new(&tmp).ok_or_else(|| format!("{} cannot be written", below(d.path(), split(&e.path).1)))?;
        self.at = Some(Part { up: String::from(up), tmp, file: Some(file) });
        Ok(())
    }

    fn piece(&mut self, e: &Entry, off: u64, data: &[u8]) -> Result<(), String> {
        match &self.at {
            Some(Part { file: Some(f), .. }) if f.write_at(off, data) == Some(data.len()) => Ok(()),
            _ => Err(format!("{} cannot be written (disk full?)", below(self.way.root.path(), &e.path))),
        }
    }

    fn end(&mut self, e: &Entry) -> Result<(), String> {
        // (closed before it moves: Windows moves no open file)
        let file = self.at.as_mut().and_then(|p| p.file.take());
        let safe = file.is_some_and(|f| {
            plat::fs::set_file_mode(&f, if e.exec { 0o755 } else { 0o644 });
            f.sync()
        });
        if !safe {
            return Err(format!("{} cannot be written (disk full?)", below(self.way.root.path(), &e.path)));
        }
        self.place(e)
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

/// Two names of the tree that are one on this machine: one of them would take the other's place.
fn one_name_each(root: &Dir, tree: &Tree) -> Result<(), String> {
    let mut seen: BTreeMap<String, &str> = BTreeMap::new();
    for path in tree.files.iter().map(|e| e.path.as_str()).chain(tree.dirs.iter().map(String::as_str)) {
        // (each folder on the way as well: "Docs/a" and "docs/b")
        for at in path.match_indices('/').map(|(i, _)| i).chain([path.len()]) {
            let name = &path[..at];
            match seen.get(folded(name).as_str()) {
                Some(&other) if other != name => {
                    if ignores_case(root) {
                        return Err(format!("\"{}\" and \"{}\" are one name on this machine: rename one of them first (nothing was written)", other, name));
                    }
                    return Ok(());
                }
                Some(_) => {}
                None => {
                    seen.insert(folded(name), name);
                }
            }
        }
    }
    Ok(())
}

/// whether "a" is "A" in this folder: tried with a file that goes at once
fn ignores_case(root: &Dir) -> bool {
    let name = format!(".{}.part", new_id("f"));
    if root.create_new(&name).is_none() {
        return !cfg!(target_os = "linux");
    }
    let same = root.lstat(&name.to_ascii_uppercase()).is_some();
    root.remove(&name);
    same
}

/// what transfers on their way still take of each disk: number, device, bytes
static ROOMS: Mutex<Vec<(u64, u64, u64)>> = Mutex::new(Vec::new());
static ROOM: AtomicU64 = AtomicU64::new(0);

/// the part of a disk one transfer may fill, until it is dropped
struct Room(u64);

impl Room {
    fn take(root: &Dir, need: u64, keep: u64) -> Result<Room, String> {
        let dev = root.lstat("").map_or(0, |m| m.dev);
        let mut all = ROOMS.lock();
        let others: u64 = all.iter().filter(|r| r.1 == dev).map(|r| r.2).sum();
        let free = plat::fs::free_space(root.path()).map_or(0, |f| f.0).saturating_sub(keep).saturating_sub(others);
        if need > free {
            return Err(format!("{} to write, but only {} of the disk may be used ({} stay free)", size_text(need), size_text(free), size_text(keep)));
        }
        let n = ROOM.fetch_add(1, Relaxed);
        all.push((n, dev, need));
        Ok(Room(n))
    }

    /// this much is still to be written (the rest counts in the disk's own free space by now)
    fn left(&self, bytes: u64) {
        if let Some(r) = ROOMS.lock().iter_mut().find(|r| r.0 == self.0) {
            r.2 = bytes;
        }
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        ROOMS.lock().retain(|r| r.0 != self.0);
    }
}
