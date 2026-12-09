// files -- the folder this machine shares with the main machine (proto::ORDER_FILES)
//
// The main machine lists it, brings files into it and takes files from it.  They travel as a
// project's files do: as a tree of blobs at the relay, sealed with the fleet's data key.  Each
// order is served on a thread of its own and answered on a channel of its own
// (files_channel): how far it is while files travel, and at the end what came of it.
//
// Which folder that is, is up to whoever owns this machine (Config::files, `bb-worker config
// --files`, the switch in the app); the main machine cannot change it.  As a rule it is one
// made for it, "Build Balancer" in the downloads: nothing else of the machine can be seen or
// written then.  A path of the main machine is taken below the shared folder only, never
// through a link out of it (except where every drive is shared: a link leads nowhere there
// that is not shared as well).  What is there already stays, unless the main machine says
// that it is to be replaced.  Whatever is brought or taken is noted in the worker's log.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use bb_core::crypt;
use bb_core::j::{self, Json, Value};
use bb_core::proto::{self, FileItem, FilesReply, TreeRef};
use bb_core::util::{rel_ok, size_text, tick_ms};
use bb_sync::{Apply, Known};
use plat::sync::Mutex;

use crate::config::Config;
use crate::engine::Worker;

/// the most of a folder one answer lists
const ITEMS_MAX: usize = 4000;
/// how often an order that takes long says how far it is (ms)
const TOLD_MS: u64 = 400;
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
    let (w2, id, v2) = (w.clone(), String::from(id), v.clone());
    let task = Box::new(move || {
        let a = Answers::new(&w2, &id);
        let r = if RUNNING.fetch_add(1, Relaxed) < AT_ONCE { serve(&w2, &v2, &a) } else { Err(String::from("too much at once: try again in a moment")) };
        RUNNING.fetch_sub(1, Relaxed);
        let reply = r.unwrap_or_else(|error| FilesReply { error, ..FilesReply::default() });
        a.send(FilesReply { done: true, ..reply });
    });
    if plat::thread_spawn(0, task).is_none() {
        plat::log_warn("worker", "an order for files was dropped: no thread for it");
    }
}

/// the way back of one order
struct Answers {
    relay: bb_core::client::Relay,
    key: [u8; 32],
    aad: Vec<u8>,
    channel: String,
    id: String,
}

impl Answers {
    fn new(w: &Worker, id: &str) -> Answers {
        let (me, main) = {
            let c = w.cfg.lock();
            (c.id.clone(), c.main_id.clone())
        };
        let channel = proto::files_channel(&main, &me, id);
        Answers { relay: w.relay.fork(), key: w.pair, aad: crypt::aad(&me, &channel), channel, id: String::from(id) }
    }

    fn send(&self, r: FilesReply) -> bool {
        let sealed = crypt::seal(&self.key, &self.aad, j::text(&r.to_json()).as_bytes());
        // (the last one is worth a second try: the main machine waits for it)
        self.relay.ch_append(&self.channel, &sealed).is_ok() || (r.done && self.relay.ch_append(&self.channel, &sealed).is_ok())
    }

    /// how far it is, now and then -- and whether to go on
    fn meter(&self) -> impl FnMut(u64, u64) -> bool + '_ {
        let mut last = (0u64, 0u64);
        move |moved, total| {
            // (another total is another step: said at once, as the next word may take long)
            if total != last.1 || tick_ms().saturating_sub(last.0) >= TOLD_MS {
                last = (tick_ms(), total);
                self.send(FilesReply { moved, total, ..FilesReply::default() });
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
    let root = match &shared {
        Shared::Folder(p) => {
            // (made when it is needed first)
            if plat::file_exists(p) != 2 && !plat::mkdir(p) {
                return Err(format!("the shared folder {} is not there and cannot be made", p));
            }
            p.clone()
        }
        _ => String::from(if cfg!(windows) { "" } else { "/" }),
    };
    let told = FilesReply { root: told(&shared), path: String::from(rel), ..FilesReply::default() };
    // the drives, where all of them are shared
    if rel.is_empty() && root.is_empty() {
        if op != "list" {
            return Err(String::from("open a drive first"));
        }
        let items = bb_exec::sys::volumes().into_iter().map(|v| FileItem { name: String::from(v.path.trim_end_matches(['/', '\\'])), dir: true, ..FileItem::default() }).collect();
        return Ok(FilesReply { items, ..told });
    }
    let dir = place(&shared, &root, rel)?;
    match op {
        "list" => list(&dir, &shared).map(|(items, more)| FilesReply { items, more, ..told }),
        "mkdir" => {
            for n in &names {
                if !rel_ok(n) {
                    return Err(format!("\"{}\" is no name for a folder here", n));
                }
                // (each part of the way by itself: one that is there has to be a folder, not a
                // link out of what is shared -- nor a file)
                let mut d = dir.clone();
                for part in n.split('/') {
                    d = plat::fs::join(&d, part);
                    let there = if shared == Shared::All { plat::fs::stat(&d) } else { plat::fs::lstat(&d) };
                    match there {
                        Some(m) if !m.is_dir() => return Err(format!("{} is no folder: nothing was made there", d)),
                        None if !plat::mkdir(&d) => return Err(format!("{} cannot be made", d)),
                        _ => {}
                    }
                }
                plat::log_info("worker", &format!("the main machine made the folder {}", d));
            }
            Ok(told)
        }
        "put" => {
            let tree: TreeRef = v.get("tree").and_then(TreeRef::from_json).ok_or("the order names no files")?;
            let replace = v.get("replace").and_then(Value::as_bool) == Some(true);
            put(w, a, &dir, &tree, replace).map(|there| FilesReply { there, ..told })
        }
        "get" => {
            let mut meter = a.meter();
            let (tree, skipped) = bb_sync::gather(&dir, &names, &w.data, &mut |read| meter(read, 0))?;
            let most = j::u64_of(v, "most");
            if most > 0 && tree.bytes() > most {
                return Err(format!("{} at once is more than the relay keeps ({} at most): take it in parts", size_text(tree.bytes()), size_text(most)));
            }
            let (tree, _) = bb_sync::upload(&a.relay, &w.data, &dir, &tree, &mut meter)?;
            plat::log_info("worker", &format!("the main machine took {} files ({}) from {}{}", tree.files, size_text(tree.bytes), dir, if skipped > 0 { format!("; {} links and odd names were left out", skipped) } else { String::new() }));
            Ok(FilesReply { tree, ..told })
        }
        _ => Err(String::from("this worker does not know how to do that: update it first")),
    }
}

/// The folder `rel` below what is shared.  Each part of the way is a folder of its own there:
/// a link could lead out of it.
fn place(shared: &Shared, root: &str, rel: &str) -> Result<String, String> {
    let gone = || format!("\"{}\" is no folder here (any more)", rel);
    let (mut dir, rest) = match rel.split_once('/').unwrap_or((rel, "")) {
        // (every drive of Windows: "D:/Games")
        (drive, rest) if root.is_empty() => {
            let b = drive.as_bytes();
            if b.len() != 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' {
                return Err(gone());
            }
            (format!("{}/", drive), rest)
        }
        _ => (String::from(root), rel),
    };
    if !rest.is_empty() && !named_here(rest, shared) {
        return Err(gone());
    }
    for part in rest.split('/').filter(|p| !p.is_empty()) {
        dir = plat::fs::join(&dir, part);
        if *shared != Shared::All && !plat::fs::lstat(&dir).is_some_and(|m| m.is_dir()) {
            return Err(gone());
        }
    }
    if plat::file_exists(&dir) != 2 {
        return Err(gone());
    }
    Ok(dir)
}

/// whether a path may be looked at: one that stays below -- and, on this system, names what it
/// says (a folder here may have a name rel_ok refuses for what is to be written elsewhere)
fn named_here(rel: &str, shared: &Shared) -> bool {
    rel_ok(rel) || (*shared == Shared::All && !cfg!(windows) && rel.len() <= 4096 && rel.split('/').all(|p| !p.is_empty() && p != "." && p != ".." && !p.contains('\0')))
}

/// what is in a folder, folders first
fn list(dir: &str, shared: &Shared) -> Result<(Vec<FileItem>, bool), String> {
    let all = plat::fs::read_dir(dir).ok_or_else(|| format!("{} cannot be listed (its rights?)", dir))?;
    let mut items: Vec<FileItem> = Vec::new();
    let mut more = false;
    for e in all {
        let abs = plat::fs::join(dir, &e.name);
        let link = e.kind == plat::fs::FileKind::Symlink;
        // (a link is followed where everything is shared, and not shown elsewhere)
        let meta = if link && *shared != Shared::All { None } else { plat::fs::stat(&abs) };
        let Some(m) = meta.filter(|m| m.is_dir() || m.is_file()) else { continue };
        if items.len() >= ITEMS_MAX {
            more = true;
            break;
        }
        items.push(FileItem { name: e.name, dir: m.is_dir(), size: if m.is_dir() { 0 } else { m.size }, time: m.mtime_ns / 1_000_000_000 });
    }
    items.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok((items, more))
}

/// Write the files of a tree into `dir` -> what is there already, when nothing was written for
/// that.
fn put(w: &Arc<Worker>, a: &Answers, dir: &str, tree: &TreeRef, replace: bool) -> Result<Vec<String>, String> {
    let t = bb_sync::fetch_tree(&a.relay, &w.data, tree)?;
    let there = bb_sync::in_the_way(dir, &t, &w.data)?;
    if !there.is_empty() && !replace {
        return Ok(there);
    }
    let free = plat::fs::free_space(dir).map_or(0, |f| f.0);
    let how = Apply { delete: false, compare: true, budget: free.saturating_sub(RESERVE) };
    let mut meter = a.meter();
    let s = bb_sync::apply(&a.relay, &w.data, dir, &t, &mut Known::default(), &how, &mut meter)?;
    plat::log_info("worker", &format!("the main machine brought {} files ({}) to {}", s.written, size_text(s.bytes), dir));
    Ok(Vec::new())
}
