// files -- the folder a worker shares, from the main machine (proto::ORDER_FILES)
//
//   ready(ctx, worker)                    whether it shares one, and which (WorkerStatus::files)
//   list(ctx, worker, folder)             what is in it, or in a folder below it
//   put(ctx, worker, paths, folder, ..)   files and folders of this machine into it
//   get(ctx, worker, folder, names, ..)   files and folders from it, into a folder here
//   mkdir(ctx, worker, folder, name)
//
// Files travel through the relay (or straight, where the worker can be reached so: direct.rs)
// as a project's do: sealed, only what is not there yet, each piece checked when it arrives.  What is there already with other content is not
// written over unless `replace` says so: put() and get() then do nothing at all, name it and
// say what stands for it (Moved::what) -- Replace::What(that) writes over just that, if it is
// still as it was.  All of
// them wait for the worker, so a window calls them on a thread of its own; `on` hears how far
// it is and says whether to go on.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::client::Relay;
use bb_core::crypt;
use bb_core::j::{self, Json, Value};
use bb_core::proto::{self, FilesReply};
use bb_core::util::{size_text, tick_ms};
use bb_sync::{Lay, Pick, Place};

/// Why put() or get() ended early, and how much was written by then.  stopped(): `on` said so.
pub use bb_sync::Broken;

use crate::conf::{Ctx, PairedWorker};

/// a worker that says nothing for this long (ms) is given up
const SILENT_MS: u64 = 90_000;
/// ... and for this long when it was told to stop: it says then what it has written
const STOP_MS: u64 = 6_000;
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

/// what may be written over
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Replace {
    #[default]
    Nothing,
    /// everything that is there with other content
    All,
    /// what somebody was asked about: Moved::what
    What(String),
}

/// what came of it
#[derive(Clone, Debug, Default)]
pub struct Moved {
    pub files: u64,
    pub bytes: u64,
    /// the folder they are in now, as its machine names it
    pub to: String,
    /// what is there already with other content, so that nothing was written: some of the names,
    /// how many there are, and what stands for them as they are now
    pub there: Vec<String>,
    pub count: u64,
    pub what: String,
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
fn ask(ctx: &Ctx, worker: &PairedWorker, op: &str, mut fields: Value, on: &mut dyn FnMut(u64, u64) -> bool) -> Result<FilesReply, Broken> {
    let key = ctx.pair_key(worker).ok_or_else(|| String::from("the worker's key is damaged"))?;
    let relay = ctx.relay.fork();
    let inbox = proto::inbox(&worker.id);
    let id = bb_core::util::new_id("f");
    let channel = proto::files_channel(&ctx.main.id, &worker.id, &id);
    let aad = crypt::aad(&worker.id, &channel);
    let send = |fields: Value| relay.ch_append(&inbox, &crypt::seal(&key, &crypt::aad(&ctx.main.id, &inbox), j::text(&proto::order(proto::ORDER_FILES, fields)).as_bytes()));
    fields.insert("id", j::s(&id));
    fields.insert("op", j::s(op));
    // (stopped just before: the worker hears nothing of it)
    if !on(0, 0) {
        return Err(String::from(bb_sync::STOPPED).into());
    }
    send(fields).map_err(String::from)?;
    let (mut after, mut heard, mut far) = (0u64, tick_ms(), (0u64, 0u64));
    let mut stopping: Option<u64> = None;
    // (it may have written something by then, and does not say so any more)
    let silent = |why: String| Broken { why, unsure: op == "put", ..Broken::default() };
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
                    // (that it was stopped is for this program to know: it stays as it is)
                    let why = if r.error == bb_sync::STOPPED { r.error.clone() } else { format!("\"{}\": {}", worker.name, r.error) };
                    break if r.error.is_empty() { Ok(r) } else { Err(Broken { why, written: r.written, bytes: r.bytes, unsure: false }) };
                }
            }
            // (the relay restarts, the line is gone for a moment)
            Err(_) => plat::sleep_ms(1000),
        }
        if stopping.is_none() && !on(far.0, far.1) {
            let _ = send(j::obj([("id", j::s(&id)), ("op", j::s("stop"))]));
            stopping = Some(tick_ms());
        }
        if stopping.is_some_and(|t| tick_ms().saturating_sub(t) > STOP_MS) {
            break Err(silent(String::from(bb_sync::STOPPED)));
        }
        if tick_ms().saturating_sub(heard) > SILENT_MS {
            // (should it still be at it: nobody waits for that any more)
            let _ = send(j::obj([("id", j::s(&id)), ("op", j::s("stop"))]));
            break Err(silent(format!("\"{}\" does not answer", worker.name)));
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
    ask(ctx, worker, "list", j::obj([("path", j::s(folder))]), &mut |_, _| true).map_err(String::from)
}

pub fn mkdir(ctx: &Ctx, worker: &PairedWorker, folder: &str, name: &str) -> Result<(), String> {
    // (where every drive is shared: "D:/new" is "new" on that drive)
    let (folder, name) = match name.split_once('/') {
        Some((drive, rest)) if folder.is_empty() && drive.len() == 2 && drive.ends_with(':') => (drive, rest),
        _ => (folder, name),
    };
    if !bb_core::util::rel_ok(name) {
        return Err(format!("\"{}\" is no name every system can have for a folder", name));
    }
    ask(ctx, worker, "mkdir", j::obj([("path", j::s(folder)), ("names", words(&[String::from(name)]))]), &mut |_, _| true).map(|_| ()).map_err(String::from)
}

/// Bring files and folders of this machine into a worker's folder: all of them, or none where
/// something of them is there with other content.
pub fn put(ctx: &Ctx, worker: &PairedWorker, paths: &[String], folder: &str, replace: &Replace, on: On) -> Result<Moved, Broken> {
    // (what lies in one folder here is picked there at once)
    let mut from: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for p in paths {
        let p = bb_core::util::abs_path(p);
        // (Windows: both slashes; elsewhere a backslash is part of a name)
        let p = if cfg!(windows) { p.replace('\\', "/") } else { p };
        let p = p.trim_end_matches('/');
        match p.rsplit_once('/').filter(|(_, name)| !name.is_empty() && !name.ends_with(':')) {
            Some((dir, name)) => from.entry(if dir.is_empty() || dir.ends_with(':') { format!("{}/", dir) } else { String::from(dir) }).or_default().push(String::from(name)),
            None => return Err(format!("{} is a whole drive: pick what is on it", p).into()),
        }
    }
    let mut picks = Vec::new();
    for (dir, names) in from {
        picks.push(Pick { dir: Place::open(&dir).ok_or_else(|| format!("{} cannot be opened", dir))?, names });
    }
    let (tree, skipped) = bb_sync::gather(&picks, &ctx.data, &mut |read| on(Stage::Reading, read, 0))?;
    let most = most(ctx);
    if most > 0 && tree.bytes() > most {
        return Err(format!("{} at once is more than the relay keeps ({} at most): send it in parts", size_text(tree.bytes()), size_text(most)).into());
    }
    // (straight to the worker where it can be reached so)
    let link = crate::direct::open(ctx, worker);
    let (tref, _) = bb_sync::send(link.as_ref().unwrap_or(&ctx.relay), &ctx.data, &picks, &tree, &mut |done, total| on(Stage::Up, done, total))?;
    let mut fields = j::obj([("path", j::s(folder)), ("tree", tref.to_json()), ("replace", Value::Bool(*replace == Replace::All))]);
    if let Replace::What(w) = replace {
        fields.insert("what", j::s(w));
    }
    let r = ask(ctx, worker, "put", fields, &mut |done, total| on(down(total), done, total))?;
    let to = shown(&r);
    if !r.there.is_empty() {
        return Ok(Moved { to, skipped, there: r.there, count: r.count, what: r.what, ..Moved::default() });
    }
    Ok(Moved { files: tref.files, bytes: tref.bytes, to, skipped, ..Moved::default() })
}

/// Bring files and folders (`names`) of a worker's folder into the folder `to` here.
pub fn get(ctx: &Ctx, worker: &PairedWorker, folder: &str, names: &[String], to: &str, replace: &Replace, on: On) -> Result<Moved, Broken> {
    let link = crate::direct::open(ctx, worker);
    let fields = j::obj([("path", j::s(folder)), ("names", words(names)), ("most", j::n(most(ctx))), ("near", Value::Bool(link.is_some()))]);
    // (first it reads them, then it sends them: it knows how much only then)
    let r = ask(ctx, worker, "get", fields, &mut |done, total| on(if total == 0 { Stage::Reading } else { Stage::Up }, done, total))?;
    if !plat::mkdir(to) && plat::file_exists(to) != 2 {
        return Err(format!("{} cannot be made", to).into());
    }
    let dir = Place::open(to).ok_or_else(|| format!("{} cannot be opened", to))?;
    let replace = match replace {
        Replace::Nothing => bb_sync::Replace::Nothing,
        Replace::All => bb_sync::Replace::All,
        Replace::What(w) => bb_sync::Replace::What(w),
    };
    let on = core::cell::RefCell::new(on);
    let lay = Lay { replace, keep: RESERVE };
    let mut write = |relay: &Relay| -> Result<bb_sync::Laid, Broken> {
        let t = bb_sync::fetch_tree(relay, &ctx.data, &r.tree)?;
        bb_sync::lay(relay, &ctx.data, &dir, &t, &lay, &mut |done, total| (on.borrow_mut())(down(total), done, total))
    };
    let l = if r.near { crate::direct::bring(ctx, worker, link.as_ref(), &r.tree, "", &mut || (on.borrow_mut())(Stage::Up, 0, r.tree.bytes), &mut write)? } else { write(&ctx.relay)? };
    let to = String::from(to);
    if !l.there.is_empty() {
        return Ok(Moved { to, skipped: r.skipped, count: l.there.len() as u64, there: l.there, what: l.what, ..Moved::default() });
    }
    Ok(Moved { files: r.tree.files, bytes: r.tree.bytes, to, skipped: r.skipped, ..Moved::default() })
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
