// files -- the folder this machine shares with the main machine (proto::ORDER_FILES)
//
// The main machine lists it, brings files into it and takes files from it.  They travel as a
// project's files do: as a tree of blobs at the relay (or here, direct.rs), sealed with the
// fleet's data key.  Each order is served on a thread of its own and answered on a channel of
// its own (files_channel): how far it is while files travel, and at the end what came of it.
//
// Which folder that is, is up to whoever owns this machine (Config::files, `bb-worker config
// --files`, the switch in the app); the main machine cannot change it.  As a rule it is one
// made for it, "Build Balancer" in the downloads: nothing else of the machine can be seen or
// written then.  The folder is opened and everything below is reached from there
// (bb_sync::Place), never through a link -- also not through one that takes a folder's place
// while files travel (except where every drive is shared: a link leads nowhere there that is
// not shared as well).  What is there already stays, unless the main machine says that it is
// to be replaced (bb_sync::lay).  Whatever is brought or taken is noted in the worker's log.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use bb_core::client::Relay;
use bb_core::crypt;
use bb_core::j::{self, Json, Value};
use bb_core::proto::{self, FileItem, FilesReply, TreeRef};
use bb_core::util::{rel_ok, size_text, tick_ms};
use bb_sync::{Lay, Pick, Place, Replace};
use plat::sync::{Condvar, Mutex};

use crate::config::Config;
use crate::engine::Worker;

/// the most of a folder one answer lists: so many things, and so many bytes as they are sent
/// (the relay takes messages of 1 MiB)
const ITEMS_MAX: usize = 4000;
const ITEMS_BYTES: usize = 700_000;
/// how many of the files that are there already are named, and in how many bytes
const THERE_MAX: usize = 100;
const THERE_BYTES: usize = 200_000;
/// how often an order that takes long says how far it is (ms)
const TOLD_MS: u64 = 400;
/// ... and one whose step takes longer than this says that it is still at it
const ALIVE_MS: u64 = 15_000;
/// the disk keeps this much free, whatever is brought
const RESERVE: u64 = 1 << 30;
/// orders served at once
const AT_ONCE: u32 = 8;
static RUNNING: AtomicU32 = AtomicU32::new(0);
/// orders the main machine stopped, the newest last
static STOPPED: Mutex<Vec<String>> = Mutex::new(Vec::new());
const STOPPED_MAX: usize = 32;

/// what this machine shares
#[derive(Clone, PartialEq)]
pub enum Shared {
    None,
    /// every drive, as far as this machine's user may
    All,
    Folder(String),
}

/// what is shared with the main machine: the owner's choice, or the folder made for it
pub fn shared(c: &Config, data: &str) -> Shared {
    match c.files.as_str() {
        "no" => Shared::None,
        "all" => Shared::All,
        "" => Shared::Folder(own_folder(data)),
        path => Shared::Folder(String::from(path)),
    }
}

/// "Build Balancer" in the downloads; a worker without a person (a service) has it in its data
/// folder
fn own_folder(data: &str) -> String {
    let service = !cfg!(windows) && plat::process::elevated();
    match plat::user_dir(plat::DIR_DOWNLOADS).filter(|d| !service && plat::file_exists(d) == 2) {
        Some(d) => format!("{}/Build Balancer", d),
        None => plat::fs::join(data, "files"),
    }
}

/// what the status says of it (WorkerStatus::files)
pub fn told(s: &Shared) -> String {
    match s {
        Shared::None => String::new(),
        Shared::All => String::from("all"),
        Shared::Folder(p) => p.clone(),
    }
}

/// An order of the main machine for the shared folder.
pub fn order(w: &Arc<Worker>, v: &Value) {
    let id = j::str_of(v, "id");
    if !bb_core::util::id_ok(id) {
        return;
    }
    if j::str_of(v, "op") == "stop" {
        let mut st = STOPPED.lock();
        if st.len() >= STOPPED_MAX {
            st.remove(0);
        }
        st.push(String::from(id));
        return;
    }
    let a = Answers::new(w, id);
    // (the place is taken before its thread is there: one that is too much is told so at once)
    if RUNNING.fetch_add(1, Relaxed) >= AT_ONCE {
        RUNNING.fetch_sub(1, Relaxed);
        return a.end(refused("too much at once: try again in a moment"));
    }
    let (w2, v2, a2) = (w.clone(), v.clone(), a.clone());
    let task = Box::new(move || {
        a2.alive();
        let r = serve(&w2, &v2, &a2);
        RUNNING.fetch_sub(1, Relaxed);
        a2.end(r.unwrap_or_else(|e| refused(&e)));
    });
    if plat::thread_spawn(0, task).is_none() {
        RUNNING.fetch_sub(1, Relaxed);
        plat::log_warn("worker", "an order for files was dropped: no thread for it");
        a.end(refused("the system gives no thread for it: try again in a moment"));
    }
}

fn refused(error: &str) -> FilesReply {
    FilesReply { error: String::from(error), ..FilesReply::default() }
}

/// the way back of one order
#[derive(Clone)]
struct Answers {
    w: Arc<Worker>,
    line: Arc<Line>,
    id: String,
}

struct Line {
    key: [u8; 32],
    aad: Vec<u8>,
    channel: String,
    st: Mutex<Told>,
    wake: Condvar,
    /// held while alive()'s thread sends: the last word waits for it, so nothing follows it
    beat: Mutex<()>,
}

/// what was said last
#[derive(Default)]
struct Told {
    moved: u64,
    total: u64,
    /// when (tick_ms), and whether the last word is being said
    at: u64,
    over: bool,
}

impl Line {
    fn send(&self, relay: &Relay, r: &FilesReply) -> bool {
        let sealed = crypt::seal(&self.key, &self.aad, j::text(&r.to_json()).as_bytes());
        // (the last one is worth a second try: the main machine waits for it)
        relay.ch_append(&self.channel, &sealed).is_ok() || (r.done && relay.ch_append(&self.channel, &sealed).is_ok())
    }
}

impl Answers {
    fn new(w: &Arc<Worker>, id: &str) -> Answers {
        let (me, main) = {
            let c = w.cfg.lock();
            (c.id.clone(), c.main_id.clone())
        };
        let channel = proto::files_channel(&main, &me, id);
        let line = Line { key: w.pair, aad: crypt::aad(&me, &channel), channel, st: Mutex::new(Told::default()), wake: Condvar::new(), beat: Mutex::new(()) };
        Answers { w: w.clone(), line: Arc::new(line), id: String::from(id) }
    }

    /// the last word
    fn end(&self, r: FilesReply) {
        self.line.st.lock().over = true;
        self.line.wake.notify_all();
        let _quiet = self.line.beat.lock();
        self.line.send(&self.w.relay.fork(), &FilesReply { done: true, ..r });
    }

    /// From now on it says every ALIVE_MS that it is still at it, whatever the step is that
    /// takes so long (a few large pieces over a slow line, a folder on a disk that wakes up):
    /// the main machine gives up one that is silent.  The connection is this thread's own, so
    /// nothing that is on its way elsewhere holds it up.
    fn alive(&self) {
        let (l, relay) = (self.line.clone(), self.w.relay.fork());
        l.st.lock().at = tick_ms();
        // (no thread for it: the steps themselves still say how far they are)
        let _ = plat::thread_spawn(
            0,
            Box::new(move || {
                let mut st = l.st.lock();
                while !st.over {
                    let quiet = tick_ms().saturating_sub(st.at);
                    if quiet < ALIVE_MS {
                        st = l.wake.wait_timeout(st, Some((ALIVE_MS - quiet) as u32)).0;
                        continue;
                    }
                    st.at = tick_ms();
                    let far = FilesReply { moved: st.moved, total: st.total, ..FilesReply::default() };
                    let beat = l.beat.lock();
                    drop(st);
                    l.send(&relay, &far);
                    drop(beat);
                    st = l.st.lock();
                }
            }),
        );
    }

    /// how far it is, now and then -- and whether to go on
    fn meter(&self) -> impl FnMut(u64, u64) -> bool + '_ {
        let relay = self.w.relay.fork();
        move |moved, total| {
            let mut st = self.line.st.lock();
            // (another total is another step: said at once, as the next word may take long)
            let due = total != st.total || tick_ms().saturating_sub(st.at) >= TOLD_MS;
            (st.moved, st.total) = (moved, total);
            if due {
                st.at = tick_ms();
                drop(st);
                self.line.send(&relay, &FilesReply { moved, total, ..FilesReply::default() });
            }
            !STOPPED.lock().contains(&self.id)
        }
    }
}

fn serve(w: &Arc<Worker>, v: &Value, a: &Answers) -> Result<FilesReply, String> {
    let shared = shared(&w.cfg.lock(), &w.dir);
    let rel = j::str_of(v, "path");
    let op = j::str_of(v, "op");
    if shared == Shared::None {
        plat::log_info("worker", "the main machine asked for files here, and was refused: no folder is shared");
        return Err(String::from("this machine shares no folder (there: bb-worker config --files yes, or the switch in the app)"));
    }
    let names: Vec<String> = v.get("names").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default();
    let told = FilesReply { root: told(&shared), path: String::from(rel), ..FilesReply::default() };
    let gone = || format!("\"{}\" is no folder here (any more)", rel);
    let dir = match &shared {
        Shared::Folder(p) => {
            let root = shared_folder(p)?;
            // (open_dir() takes no way out of it; a folder that is there may have a name that
            // rel_ok refuses for what is to be written on another system)
            if rel.is_empty() { root } else { root.open_dir(rel).ok_or_else(gone)? }
        }
        // the drives, where all of them are shared
        _ if cfg!(windows) && rel.is_empty() => {
            if op != "list" {
                return Err(String::from("open a drive first"));
            }
            let items = bb_exec::sys::volumes().into_iter().map(|v| FileItem { name: String::from(v.path.trim_end_matches(['/', '\\'])), dir: true, ..FileItem::default() }).collect();
            return Ok(FilesReply { items, ..told });
        }
        _ => anywhere(rel).and_then(|p| Place::open(&p)).ok_or_else(gone)?,
    };
    match op {
        "list" => list(&dir, shared == Shared::All).map(|(items, more)| FilesReply { items, more, ..told }),
        "mkdir" => {
            for n in &names {
                if !rel_ok(n) {
                    return Err(format!("\"{}\" is no name for a folder here", n));
                }
                plat::log_info("worker", &format!("the main machine made the folder {}", mkdir(&dir, n, shared == Shared::All)?));
            }
            Ok(told)
        }
        "put" => {
            let tree: TreeRef = v.get("tree").and_then(TreeRef::from_json).ok_or("the order names no files")?;
            let all = v.get("replace").and_then(Value::as_bool) == Some(true);
            let replace = match j::str_of(v, "what") {
                "" if all => Replace::All,
                "" => Replace::Nothing,
                what => Replace::What(what),
            };
            let relay = w.relay.fork();
            let t = bb_sync::fetch_tree(&relay, &w.data, &tree)?;
            let r = bb_sync::lay(&relay, &w.data, &dir, &t, &Lay { replace, keep: RESERVE }, &mut a.meter());
            let r = match r {
                Ok(r) => r,
                Err(b) => {
                    plat::log_info("worker", &format!("the main machine's files for {} did not arrive, or not all of them: {}", dir.path(), b));
                    return Ok(FilesReply { error: b.why, written: b.written, bytes: b.bytes, ..told });
                }
            };
            if !r.there.is_empty() {
                let (count, mut bytes) = (r.there.len() as u64, 0);
                let some = r.there.into_iter().take(THERE_MAX).take_while(|n| {
                    bytes += j::text(&j::s(n)).len() + 1;
                    bytes <= THERE_BYTES
                });
                return Ok(FilesReply { there: some.collect(), count, what: r.what, ..told });
            }
            crate::direct::release(w, &tree);
            plat::log_info("worker", &format!("the main machine brought {} files ({}) to {}", r.written, size_text(r.bytes), dir.path()));
            Ok(told)
        }
        "get" => {
            let from = String::from(dir.path());
            let picks = [Pick { dir, names }];
            let mut meter = a.meter();
            let (tree, skipped) = bb_sync::gather(&picks, &w.data, &mut |read| meter(read, 0))?;
            let most = j::u64_of(v, "most");
            if most > 0 && tree.bytes() > most {
                return Err(format!("{} at once is more than the relay keeps ({} at most): take it in parts", size_text(tree.bytes()), size_text(most)));
            }
            // (it stays here where the main machine can fetch it here)
            let (relay, near) = crate::direct::way_back(w, v.get("near").and_then(Value::as_bool) == Some(true));
            let (tree, _) = bb_sync::send(&relay, &w.data, &picks, &tree, &mut meter)?;
            plat::log_info("worker", &format!("the main machine took {} files ({}) from {}{}", tree.files, size_text(tree.bytes), from, if skipped > 0 { format!("; {} links and odd names were left out", skipped) } else { String::new() }));
            Ok(FilesReply { tree, near, skipped, ..told })
        }
        _ => Err(String::from("this worker does not know how to do that: update it first")),
    }
}

/// The shared folder, opened (made when it is needed first).  It is no link: one that took its
/// place would lead to what nobody shared.  What was opened has to be what lies there.
fn shared_folder(p: &str) -> Result<Place, String> {
    if plat::fs::lstat(p).is_none() && !plat::mkdir(p) {
        return Err(format!("the shared folder {} is not there and cannot be made", p));
    }
    let there = plat::fs::lstat(p).ok_or_else(|| format!("the shared folder {} cannot be read", p))?;
    if !there.is_dir() {
        return Err(format!("the shared folder {} is a link or no folder: nothing is shared there (bb-worker config --files FOLDER names another)", p));
    }
    Place::open(p).filter(|d| d.lstat("").is_some_and(|m| (m.dev, m.ino) == (there.dev, there.ino))).ok_or_else(|| format!("the shared folder {} cannot be opened", p))
}

/// a path where every drive is shared: "D:/Games" on Windows, below "/" elsewhere
fn anywhere(rel: &str) -> Option<String> {
    if !cfg!(windows) {
        // (a folder here may have a name rel_ok refuses for what is to be written elsewhere)
        let ok = rel.len() <= 4096 && rel.split('/').all(|p| !p.is_empty() && p != "." && p != ".." && !p.contains('\0'));
        return (rel.is_empty() || ok).then(|| format!("/{}", rel));
    }
    let (drive, rest) = rel.split_once('/').unwrap_or((rel, ""));
    let b = drive.as_bytes();
    let ok = b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (rest.is_empty() || rel_ok(rest));
    ok.then(|| bb_core::util::below(&format!("{}/", drive), rest))
}

/// Make a folder below `dir`, with those on the way to it -> its path.  Each part of the way
/// by itself: one that is there has to be a folder, not a link out of what is shared (`links`:
/// nothing is out of it) -- nor a file.
fn mkdir(dir: &Place, name: &str, links: bool) -> Result<String, String> {
    let mut at: Option<Place> = None;
    for part in name.split('/') {
        let d = at.as_ref().unwrap_or(dir);
        let abs = plat::fs::join(d.path(), part);
        let there = d.lstat(part);
        if there.is_none() {
            d.mkdir(part);
        }
        let next = if links && there.is_some_and(|m| m.is_symlink()) { Place::open(&abs) } else { d.open_dir(part) };
        at = Some(next.ok_or_else(|| if there.is_some() { format!("{} is no folder: nothing was made there", abs) } else { format!("{} cannot be made", abs) })?);
    }
    Ok(at.map_or_else(String::new, |d| String::from(d.path())))
}

/// What is in a folder, folders first.  A link to a folder is one where `links` are followed;
/// other links are not shown, as they are not brought either.
fn list(dir: &Place, links: bool) -> Result<(Vec<FileItem>, bool), String> {
    let all = dir.read_dir().ok_or_else(|| format!("{} cannot be listed (its rights?)", dir.path()))?;
    let mut items: Vec<FileItem> = Vec::new();
    // (the folder's own path goes along, in the same message)
    let (mut bytes, mut more) = (j::text(&j::s(dir.path())).len(), false);
    if bytes > ITEMS_BYTES {
        return Err(String::from("the path of this folder is too long to be listed from afar"));
    }
    for e in all {
        let meta = match e.kind {
            plat::fs::FileKind::Symlink if links => plat::fs::stat(&plat::fs::join(dir.path(), &e.name)).filter(|m| m.is_dir()),
            _ => dir.lstat(&e.name),
        };
        let Some(m) = meta.filter(|m| m.is_dir() || m.is_file()) else { continue };
        let item = FileItem { name: e.name, dir: m.is_dir(), size: if m.is_dir() { 0 } else { m.size }, time: m.mtime_ns / 1_000_000_000 };
        bytes += j::text(&item.to_json()).len() + 1;
        if items.len() >= ITEMS_MAX || bytes > ITEMS_BYTES {
            more = true;
            break;
        }
        items.push(item);
    }
    items.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok((items, more))
}
