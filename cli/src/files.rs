// files -- the folder a worker shares, from the main machine (proto::ORDER_FILES)
//
//   ready(ctx, worker)                    whether it shares one, and which (WorkerStatus::files)
//   list(ctx, worker, folder)             what is in it, or in a folder below it
//   put(ctx, worker, paths, folder, ..)   files and folders of this machine into it
//   get(ctx, worker, folder, names, ..)   files and folders from it, into a folder here
//   mkdir(ctx, worker, folder, name)
//
// Files travel through the relay as a project's do: sealed, only what the relay does not have
// yet, each piece checked when it arrives.  What is there already with other content is not
// written over unless `replace` says so: put() and get() then do nothing and name it.  All of
// them wait for the worker, so a window calls them on a thread of its own; `on` hears how far
// it is and says whether to go on.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::crypt;
use bb_core::j::{self, Json, Value};
use bb_core::proto::{self, FilesReply, TreeRef};
use bb_core::util::{size_text, tick_ms};
use bb_sync::Lay;
use plat::fs::Dir;

/// what put() and get() end with when `on` said to stop
pub use bb_sync::STOPPED;

use crate::conf::{Ctx, PairedWorker};

/// a worker that says nothing for this long (ms) is given up
const SILENT_MS: u64 = 90_000;
/// this machine's disk keeps this much free, whatever is fetched
const RESERVE: u64 = 512 << 20;

/// what is being done: the files are read where they are, go to the relay, are compared with
/// what is there already, come from the relay
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Stage {
    #[default]
    Reading,
    Up,
    Comparing,
    Down,
}

/// hears how far it is (bytes done, of how many; 0: not known) and says whether to go on
pub type On<'a> = &'a mut dyn FnMut(Stage, u64, u64) -> bool;

/// what came of it
#[derive(Clone, Debug, Default)]
pub struct Moved {
    pub files: u64,
    pub bytes: u64,
    /// the folder they are in now, as its machine names it
    pub to: String,
    /// what is there already with other content: nothing was written over, say "replace"
    pub there: Vec<String>,
    /// links and odd names that were left out
    pub skipped: u64,
}

/// the folder a worker shares: its path there, or "all"
pub fn ready(ctx: &Ctx, worker: &PairedWorker) -> Result<String, String> {
    let v = crate::fleet::fleet(ctx)?.into_iter().find(|v| v.paired.id == worker.id).ok_or_else(|| format!("\"{}\" is no longer paired", worker.name))?;
    let Some(s) = v.status.as_ref().filter(|_| v.online) else {
        return Err(match crate::fleet::hint(&v) {
            Some(h) => format!("\"{}\" is not there: {}", worker.name, h),
            None => format!("\"{}\" is offline", worker.name),
        });
    };
    if !s.knows_files() {
        return Err(format!("\"{}\" runs version {}, which shares no folder yet: `bb update -w {}` first", worker.name, s.version, worker.name));
    }
    if s.files.is_empty() {
        return Err(format!("the owner of \"{}\" shares no folder (there: bb-worker config --files yes)", worker.name));
    }
    Ok(s.files.clone())
}

/// One order, and the worker's answer to it.  `on`: how far it says it is.
fn ask(ctx: &Ctx, worker: &PairedWorker, op: &str, mut fields: Value, on: &mut dyn FnMut(u64, u64) -> bool) -> Result<FilesReply, String> {
    let key = ctx.pair_key(worker).ok_or("the worker's key is damaged")?;
    let relay = ctx.relay.fork();
    let inbox = proto::inbox(&worker.id);
    let id = bb_core::util::new_id("f");
    let channel = proto::files_channel(&ctx.main.id, &worker.id, &id);
    let aad = crypt::aad(&worker.id, &channel);
    let send = |fields: Value| relay.ch_append(&inbox, &crypt::seal(&key, &crypt::aad(&ctx.main.id, &inbox), j::text(&proto::order(proto::ORDER_FILES, fields)).as_bytes()));
    fields.insert("id", j::s(&id));
    fields.insert("op", j::s(op));
    send(fields)?;
    let (mut after, mut heard, mut far) = (0u64, tick_ms(), (0u64, 0u64));
    let r = loop {
        match relay.ch_read(&channel, after, 2) {
            Ok(msgs) => {
                let mut last = None;
                for (seq, sealed) in msgs {
                    after = seq;
                    let Some(r) = crypt::open(&key, &aad, &sealed).and_then(|b| j::parse(&b)).and_then(|v| FilesReply::from_json(&v)) else { continue };
                    heard = tick_ms();
                    if r.done {
                        last = Some(r);
                        break;
                    }
                    far = (r.moved, r.total);
                }
                if let Some(r) = last {
                    break if r.error.is_empty() { Ok(r) } else { Err(format!("\"{}\": {}", worker.name, r.error)) };
                }
            }
            // (the relay restarts, the line is gone for a moment)
            Err(_) => plat::sleep_ms(1000),
        }
        if !on(far.0, far.1) {
            let _ = send(j::obj([("id", j::s(&id)), ("op", j::s("stop"))]));
            break Err(String::from(bb_sync::STOPPED));
        }
        if tick_ms().saturating_sub(heard) > SILENT_MS {
            break Err(format!("\"{}\" does not answer", worker.name));
        }
    };
    let _ = relay.ch_delete(&channel);
    r
}

/// the most that may go through the relay at once: half of what it keeps, so that nothing of
/// it is tidied away before it arrived (0: not known)
fn most(ctx: &Ctx) -> u64 {
    ctx.relay.stats().map_or(0, |v| j::u64_of(&v, "blob_limit") / 2)
}

fn words(list: &[String]) -> Value {
    Value::Array(list.iter().map(|n| j::s(n)).collect())
}

pub fn list(ctx: &Ctx, worker: &PairedWorker, folder: &str) -> Result<FilesReply, String> {
    ask(ctx, worker, "list", j::obj([("path", j::s(folder))]), &mut |_, _| true)
}

pub fn mkdir(ctx: &Ctx, worker: &PairedWorker, folder: &str, name: &str) -> Result<(), String> {
    if !bb_core::util::rel_ok(name) {
        return Err(format!("\"{}\" is no name every system can have for a folder", name));
    }
    ask(ctx, worker, "mkdir", j::obj([("path", j::s(folder)), ("names", words(&[String::from(name)]))]), &mut |_, _| true).map(|_| ())
}

/// Bring files and folders of this machine into a worker's folder.
pub fn put(ctx: &Ctx, worker: &PairedWorker, paths: &[String], folder: &str, replace: bool, on: On) -> Result<Moved, String> {
    // (what lies in one folder here goes as one)
    let mut from: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for p in paths {
        let p = bb_core::util::abs_path(p);
        // (Windows: both slashes; elsewhere a backslash is part of a name)
        let p = if cfg!(windows) { p.replace('\\', "/") } else { p };
        let p = p.trim_end_matches('/');
        match p.rsplit_once('/').filter(|(_, name)| !name.is_empty() && !name.ends_with(':')) {
            Some((dir, name)) => from.entry(if dir.is_empty() || dir.ends_with(':') { format!("{}/", dir) } else { String::from(dir) }).or_default().push(String::from(name)),
            None => return Err(format!("{} is a whole drive: pick what is on it", p)),
        }
    }
    let mut all = Moved::default();
    let most = most(ctx);
    for (dir, names) in &from {
        let dir = Dir::open(dir).ok_or_else(|| format!("{} cannot be opened", dir))?;
        let (tree, skipped) = bb_sync::gather(&dir, names, &ctx.data, &mut |read| on(Stage::Reading, read, 0))?;
        if most > 0 && tree.bytes() > most {
            return Err(format!("{} at once is more than the relay keeps ({} at most): send it in parts", size_text(tree.bytes()), size_text(most)));
        }
        let (files, bytes) = (tree.files.len() as u64, tree.bytes());
        let (tref, _) = bb_sync::send(&ctx.relay, &ctx.data, &dir, &tree, &mut |done, total| on(Stage::Up, done, total))?;
        let fields = j::obj([("path", j::s(folder)), ("tree", tref.to_json()), ("replace", Value::Bool(replace))]);
        let r = ask(ctx, worker, "put", fields, &mut |done, total| on(down(total), done, total))?;
        all.to = shown(&r);
        all.skipped += skipped;
        if r.there.is_empty() {
            all.files += files;
            all.bytes += bytes;
        }
        all.there.extend(r.there);
    }
    Ok(all)
}

/// Bring files and folders (`names`) of a worker's folder into the folder `to` here.
pub fn get(ctx: &Ctx, worker: &PairedWorker, folder: &str, names: &[String], to: &str, replace: bool, on: On) -> Result<Moved, String> {
    let fields = j::obj([("path", j::s(folder)), ("names", words(names)), ("most", j::n(most(ctx)))]);
    // (first it reads them, then it sends them: it knows how much only then)
    let r = ask(ctx, worker, "get", fields, &mut |done, total| on(if total == 0 { Stage::Reading } else { Stage::Up }, done, total))?;
    let tree: &TreeRef = &r.tree;
    let t = bb_sync::fetch_tree(&ctx.relay, &ctx.data, tree)?;
    if !plat::mkdir(to) && plat::file_exists(to) != 2 {
        return Err(format!("{} cannot be made", to));
    }
    let dir = Dir::open(to).ok_or_else(|| format!("{} cannot be opened", to))?;
    let r = bb_sync::lay(&ctx.relay, &ctx.data, &dir, &t, &Lay { replace, keep: RESERVE }, &mut |done, total| on(down(total), done, total))?;
    if !r.there.is_empty() && !replace {
        return Ok(Moved { to: String::from(to), there: r.there, ..Moved::default() });
    }
    Ok(Moved { files: tree.files, bytes: tree.bytes, to: String::from(to), ..Moved::default() })
}

/// what lay() does: how much there is to write is known once it compared
fn down(total: u64) -> Stage {
    if total == 0 { Stage::Comparing } else { Stage::Down }
}

/// the folder an answer is about, as its machine names it
pub fn shown(r: &FilesReply) -> String {
    match (r.root.as_str(), r.path.as_str()) {
        ("all", "") => String::from("/"),
        ("all", p) if p.as_bytes().get(1) == Some(&b':') => String::from(p),
        ("all", p) => format!("/{}", p),
        (root, "") => String::from(root),
        (root, p) => format!("{}/{}", root.trim_end_matches('/'), p),
    }
}
