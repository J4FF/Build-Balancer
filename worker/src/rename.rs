// rename -- the main machine calls this machine by another name (proto::ORDER_NAME)
//
//   order(w, v)   take the name as this machine's own: its window, its status and its jobs
//                 (BB_WORKER) say it from then on; the log says from what to what
//
// Where only this machine's owner sets what it lends (Config::offer_locked), the name stays,
// too: the main machine then uses its own name for it, and this machine keeps the one it has.

use alloc::format;
use alloc::string::String;

use bb_core::j::{self, Value};
use bb_core::names;

use crate::config::{self, Config};
use crate::Worker;

pub fn order(w: &Worker, v: &Value) {
    let id = j::str_of(v, "id");
    if !bb_core::util::id_ok(id) || !first_time(w, id) {
        return;
    }
    let result = names::check(j::str_of(v, "name")).and_then(|name| take(w, &name));
    match result {
        Ok(None) => {}
        Ok(Some((before, c))) => {
            plat::log_info("worker", &format!("the main machine calls this machine \"{}\" now (before: \"{}\")", c.name, before));
            // (reload_config finds the file as it is here, and has nothing to take over)
            let mut cur = w.cfg.lock();
            if cur.id == c.id {
                *cur = c;
            }
            drop(cur);
            w.touch();
        }
        Err(e) => plat::log_warn("worker", &format!("the main machine's new name for this machine was not taken: {}", e)),
    }
}

/// Whether the order comes for the first time: one read again after a restart must not undo a
/// name its owner set here since.
fn first_time(w: &Worker, id: &str) -> bool {
    let mut st = w.state.lock();
    if st.seen.iter().any(|s| s == id) {
        return false;
    }
    st.seen.push(String::from(id));
    let extra = st.seen.len().saturating_sub(2000);
    st.seen.drain(..extra);
    true
}

/// write the name into worker.json -> the name before and the settings now (None: it is
/// called that already)
fn take(w: &Worker, name: &str) -> Result<Option<(String, Config)>, String> {
    // (onto the settings as they are on disk, and none of the others who change them between)
    let _lock = config::lock(&w.dir)?;
    let mut c = config::load(&w.dir).ok_or("worker.json cannot be read")?;
    if c.name == name {
        return Ok(None);
    }
    if c.offer_locked {
        return Err(format!("only this machine sets its settings, so it stays \"{}\" here (its owner can allow it: in the app, or bb-worker config --main-may-set yes)", c.name));
    }
    let before = core::mem::replace(&mut c.name, String::from(name));
    config::save(&w.dir, &c)?;
    Ok(Some((before, c)))
}
