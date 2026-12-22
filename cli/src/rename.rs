// rename -- another name for a worker, and who is meant by a name (bb_core::names: the rule)
//
//   rename(ctx, worker, new)   the name counts here at once, also while the worker is away or the
//                              relay does not answer; the worker is told, where it can be
//   PairedWorker::called       whether a name (or an id) means this worker
//   free(workers, id, name)    whether a worker can be called so: no other one is
//   unknown(workers, name)     what to say to a name nobody has -- a name of before is told the
//                              new one, so that a script that still uses it can be put right
//
// Everything that is kept or sent goes by the worker's id: a new name changes no job, no order
// that waits and no channel.  Only buildbalancer.ini ([task.NAME] worker = ...) and scripts name
// workers.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::proto;
use bb_core::{crypt, j, names};

use crate::conf::{Ctx, PairedWorker};

/// how many names of before are kept
pub const NAMES_KEPT: usize = 10;

impl PairedWorker {
    /// whether it is meant by `name`: its name (case does not count) or its id
    pub fn called(&self, name: &str) -> bool {
        self.id == name || names::same(&self.name, name)
    }
}

/// what the worker heard of its new name
#[derive(Clone, Debug, PartialEq)]
pub enum Told {
    /// it is online and takes the name over within seconds
    Now,
    /// it takes it over when it is back
    Later,
    /// its version (this one) does not know the order: the name counts here only
    TooOld(String),
    /// its owner keeps its settings to itself: the name counts here only
    Locked,
    /// it could not be told, and why
    Not(String),
}

pub struct Renamed {
    /// as it is called now
    pub worker: PairedWorker,
    pub before: String,
    pub told: Told,
}

/// Err where another worker is called `name` (or has it as its id)
pub fn free<'a>(mut workers: impl Iterator<Item = &'a PairedWorker>, id: &str, name: &str) -> Result<(), String> {
    match workers.find(|w| w.id != id && w.called(name)) {
        Some(w) => Err(format!("another worker is called \"{}\" already: names have to differ in more than capital letters", w.name)),
        None => Ok(()),
    }
}

pub fn unknown<'a>(workers: impl Iterator<Item = &'a PairedWorker> + Clone, name: &str) -> String {
    match workers.clone().find(|w| w.before.iter().any(|b| names::same(b, name))) {
        Some(w) => format!("no worker \"{}\"; it is called \"{}\" now", name, w.name),
        None => format!("no worker \"{}\"; paired: {}", name, workers.map(|w| w.name.as_str()).collect::<Vec<_>>().join(", ")),
    }
}

/// Call a worker (its name or id) `new` from now on.  The name it has already is no error:
/// the worker is told it once more.
pub fn rename(ctx: &mut Ctx, worker: &str, new: &str) -> Result<Renamed, String> {
    let new = names::check(new)?;
    let id = ctx.worker(worker)?.id.clone();
    // (on the list as the file holds it now: another bb or the app may have named one so)
    let mut result = Err(format!("\"{}\" is no longer paired", worker));
    ctx.update_workers(&mut |list| {
        let Some(i) = list.iter().position(|w| w.id == id) else { return };
        if let Err(e) = free(list.iter(), &id, &new) {
            result = Err(e);
            return;
        }
        let before = core::mem::replace(&mut list[i].name, new.clone());
        if before != new {
            // a name of before leads to the one that had it last, and never to itself
            for w in list.iter_mut() {
                w.before.retain(|b| !names::same(b, &before));
            }
            list[i].before.retain(|b| !names::same(b, &new));
            if !names::same(&before, &new) {
                list[i].before.insert(0, before.clone());
            }
            list[i].before.truncate(NAMES_KEPT);
        }
        result = Ok((list[i].clone(), before));
    })?;
    let (worker, before) = result?;
    let told = tell(ctx, &worker).unwrap_or_else(Told::Not);
    Ok(Renamed { worker, before, told })
}

/// tell a worker what it is called here
fn tell(ctx: &Ctx, worker: &PairedWorker) -> Result<Told, String> {
    let views = crate::fleet::fleet(ctx)?;
    let v = views.iter().find(|v| v.paired.id == worker.id && v.admitted).ok_or("it was removed at the relay")?;
    if let Some(s) = &v.status {
        if !s.knows_name() {
            return Ok(Told::TooOld(s.version.clone()));
        }
        if s.offer_locked {
            return Ok(Told::Locked);
        }
    }
    let key = ctx.pair_key(worker).ok_or("the worker's key is damaged")?;
    let inbox = proto::inbox(&worker.id);
    let order = proto::order(proto::ORDER_NAME, j::obj([("id", j::s(&bb_core::util::new_id("n"))), ("name", j::s(&worker.name))]));
    ctx.relay.ch_append(&inbox, &crypt::seal(&key, &crypt::aad(&ctx.main.id, &inbox), j::text(&order).as_bytes()))?;
    Ok(if v.online { Told::Now } else { Told::Later })
}
