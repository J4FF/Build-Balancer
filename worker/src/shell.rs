// shell -- the main machine's terminal on this machine (proto::ORDER_SHELL, bb_core::shell)
//
// Where the owner here allowed it (Config::terminal, off by default: a job is held to its
// folders, a terminal may do all this machine's user may), an order starts the user's shell on
// a pseudo terminal (bb_exec::pty).  Each terminal is a Session with four threads:
//   serve   sends what the shell wrote, OUT_AHEAD at most beyond what the main machine has
//           taken
//   guard   ends the session when it has to end.  It sends nothing, so it waits for nobody: a
//           main machine or a relay that never lets serve finish a message keeps no shell
//   read    reads it from the shell and holds HELD at most: beyond that the shell waits, as it
//           does for a slow screen -- `cat` of a big file fills neither memory nor the relay
//   write   gives the shell what was typed, in the order it was typed (it may take none for a
//           while: neither the output nor the worker's inbox waits for that)
// Ctrl+C has to get through at once: after one the reader takes more than it is allowed to
// otherwise (HELD_BREAK), as a Windows console hears no key while its output is stuck.
// A session ends -- with everything started in it -- when the main machine closes it, when the
// shell ends, when nothing was heard of the main machine for QUIET_SECS, when the owner
// switches terminals off, and with the worker.  Each one is noted in the worker's log with its
// start and its end; what is typed and shown never is.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use bb_core::client::Relay;
use bb_core::crypt;
use bb_core::j::{Json, Value};
use bb_core::shell::{self, ShellOrder, ShellOut, KEEP_MS, KEYS_AHEAD, OUT_AHEAD, OUT_MAX, QUIET_SECS, SLOTS};
use bb_core::util::{dur_text, id_ok, tick_ms};
use bb_exec::pty::{Pty, Start};
use plat::sync::{Condvar, Mutex};

use crate::engine::Worker;

/// the most output that waits here for the main machine (bytes) -- and for BREAK_MS after a
/// Ctrl+C
const HELD: usize = 256 << 10;
const HELD_BREAK: usize = 8 << 20;
const BREAK_MS: u64 = 3000;
/// how often a session looks whether its shell ended, or it should (ms)
const LOOK_MS: u32 = 100;
/// how often it looks whether the owner switched terminals off (ms)
const SETTINGS_MS: u64 = 500;
/// how long the output gets to come to its end after the shell did (ms)
const LAST_MS: u64 = 3000;
/// an update of the worker waits for a terminal that was used within this time (ms)
const IN_USE_MS: u64 = 10 * 60_000;
/// ended sessions remembered: an order of theirs that comes late is no news
const ENDED_MAX: usize = 64;

/// the terminals the main machine has open here
#[derive(Default)]
pub struct Shells {
    st: Mutex<Open>,
}

#[derive(Default)]
struct Open {
    open: Vec<Arc<Session>>,
    ended: VecDeque<String>,
}

impl Open {
    fn over(&mut self, id: &str) {
        self.open.retain(|s| s.id != id);
        self.ended.push_back(String::from(id));
        if self.ended.len() > ENDED_MAX {
            self.ended.pop_front();
        }
    }
}

impl Shells {
    /// whether somebody works in a terminal here
    pub fn in_use(&self) -> bool {
        self.st.lock().open.iter().any(|s| tick_ms().saturating_sub(s.st.lock().used) < IN_USE_MS)
    }

    /// the worker ends: wait until every session has ended, some seconds at most
    pub fn wait_closed(&self) {
        let until = tick_ms() + 5000;
        while !self.st.lock().open.is_empty() && tick_ms() < until {
            plat::sleep_ms(50);
        }
    }
}

struct Session {
    id: String,
    slot: u32,
    run: u64,
    tty: bool,
    row: u16,
    st: Mutex<Flow>,
    wake: Condvar,
}

/// what the threads of a session share
struct Flow {
    /// without another order it ends then (tick_ms)
    until: u64,
    /// the main machine closed it
    stop: bool,
    /// an order is missing: something typed got lost
    lost: bool,
    /// it is over (what the shell still writes interests nobody), and why, unless the shell
    /// ended by itself
    over: bool,
    why: &'static str,
    /// something was typed or written last (tick_ms)
    used: u64,
    size: (u16, u16),
    /// typed and not given to the shell yet; how many bytes came, and how many it was given
    keys: VecDeque<u8>,
    came: u64,
    given: u64,
    eof: bool,
    /// written by the shell and not sent yet; the place of its first byte; how far the main
    /// machine is; whether that was all; until when more than HELD is taken (tick_ms)
    out: Vec<u8>,
    sent: u64,
    seen: u64,
    out_end: bool,
    break_until: u64,
}

impl Flow {
    fn held_max(&self) -> usize {
        if tick_ms() < self.break_until { HELD_BREAK } else { HELD }
    }
}

/// why a terminal is not there
const REFUSED: &str = "a terminal is not allowed on this machine (its owner allows it there: bb-worker config --terminal yes, or the switch in the app)";

/// An order of the main machine's terminal: start one, type in it, take note of what the main
/// machine has, end it.
pub fn order(w: &Arc<Worker>, v: &Value) {
    let Some(o) = ShellOrder::from_json(v).filter(|o| id_ok(&o.session)) else { return };
    let mut all = w.shells.st.lock();
    if let Some(s) = all.open.iter().find(|s| s.id == o.session).cloned() {
        drop(all);
        return s.take(&o);
    }
    if o.stop || all.ended.contains(&o.session) {
        return;
    }
    // (kept on disk: an order the relay brings once more after a restart starts no shell)
    if o.open && !w.state.lock().first_time(&o.session) {
        return;
    }
    let size = (o.cols.clamp(1, 1000) as u16, o.rows.clamp(1, 1000) as u16);
    // (a terminal that is there no more: the worker started anew, or nothing was heard for long)
    let refused = if !o.open {
        Some("the terminal is over: the worker there started again, or heard nothing from this machine for too long")
    } else if !w.cfg.lock().terminal {
        plat::log_info("worker", "the main machine asked for a terminal here and got none: that is not allowed on this machine");
        Some(REFUSED)
    } else if all.open.len() >= SLOTS as usize {
        Some("too many terminals are open there already: close one of them")
    } else {
        None
    };
    let s = Arc::new(Session {
        id: o.session.clone(),
        slot: o.slot,
        run: crate::live::new_run(),
        tty: o.tty,
        row: o.row.clamp(1, 1000) as u16,
        st: Mutex::new(Flow { until: 0, stop: false, lost: false, over: false, why: "", used: tick_ms(), size, keys: VecDeque::new(), came: 0, given: 0, eof: false, out: Vec::new(), sent: 0, seen: 0, out_end: false, break_until: 0 }),
        wake: Condvar::new(),
    });
    // (a main machine that listens to the same channel anew has given up the one before)
    for old in all.open.iter().filter(|old| old.slot == o.slot && o.open) {
        old.st.lock().stop = true;
        old.wake.notify_all();
    }
    match refused {
        Some(_) => all.over(&o.session),
        None => {
            s.take(&o);
            all.open.push(s.clone());
        }
    }
    drop(all);
    let (w2, id) = (w.clone(), o.session.clone());
    let task = Box::new(move || match refused {
        Some(why) => Line::new(&w2, &s).last(None, why),
        None => {
            serve(&w2, &s);
            w2.shells.st.lock().over(&s.id);
        }
    });
    if plat::thread_spawn(0, task).is_none() {
        plat::log_warn("worker", "no terminal for the main machine: no thread for it");
        w.shells.st.lock().over(&id);
    }
}

impl Session {
    fn take(&self, o: &ShellOrder) {
        let mut st = self.st.lock();
        st.until = tick_ms() + QUIET_SECS * 1000;
        st.stop |= o.stop;
        st.seen = st.seen.max(o.seen.min(st.sent));
        if o.cols > 0 && o.rows > 0 {
            st.size = (o.cols.min(1000) as u16, o.rows.min(1000) as u16);
        }
        // (typed for this very shell, and each byte once: an order may come twice)
        st.lost |= o.run == self.run && o.at > st.came;
        if o.run == self.run && !st.lost {
            let keys = shell::keys_read(&o.keys).unwrap_or_default();
            let new = keys.get((st.came - o.at) as usize..).unwrap_or(&[]);
            // (more than a main machine sends ahead is none of ours)
            if !new.is_empty() && st.keys.len() + new.len() <= 2 * KEYS_AHEAD as usize {
                st.used = tick_ms();
                if self.tty && new.contains(&3) {
                    st.break_until = tick_ms() + BREAK_MS;
                }
                st.came += new.len() as u64;
                st.keys.extend(new);
            }
            st.eof |= o.eof && o.at + keys.len() as u64 == st.came;
        }
        self.wake.notify_all();
    }
}

/// the way to the main machine
struct Line<'a> {
    relay: Relay,
    key: [u8; 32],
    channel: String,
    aad: Vec<u8>,
    s: &'a Session,
    shell: String,
    /// what the main machine knows of the keys, and when it heard something last (tick_ms)
    got: u64,
    at: u64,
}

impl<'a> Line<'a> {
    fn new(w: &Worker, s: &'a Session) -> Line<'a> {
        let (me, main) = {
            let c = w.cfg.lock();
            (c.id.clone(), c.main_id.clone())
        };
        let channel = shell::channel(&main, &me, s.slot);
        Line { relay: w.relay.fork(), key: w.pair, aad: crypt::aad(&me, &channel), channel, s, shell: String::new(), got: 0, at: 0 }
    }

    fn head(&self) -> ShellOut {
        ShellOut { session: self.s.id.clone(), run: self.s.run, shell: self.shell.clone(), ..ShellOut::default() }
    }

    /// (one that did not go out, or whose answer got lost, is sent again as it was: the main
    /// machine takes each byte once)
    fn send(&mut self, head: ShellOut, bytes: &[u8]) -> bool {
        let sealed = crypt::seal(&self.key, &self.aad, &shell::message(&head, bytes));
        let ok = self.relay.ch_append(&self.channel, &sealed).is_ok();
        if ok {
            (self.got, self.at) = (head.got, tick_ms());
        }
        ok
    }

    /// that it is over, and why (three tries: a main machine that hears nothing any more gives
    /// up by itself)
    fn last(&mut self, code: Option<i32>, error: &str) {
        let (at, got) = {
            let st = self.s.st.lock();
            (st.sent, st.given)
        };
        for _ in 0..3 {
            let head = ShellOut { at, got, end: true, code: code.unwrap_or(-1), error: String::from(error), ..self.head() };
            if self.send(head, &[]) {
                return;
            }
            plat::sleep_ms(500);
        }
    }
}

/// a session from its first order to its end
fn serve(w: &Arc<Worker>, s: &Arc<Session>) {
    bb_exec::sys::urgent();
    let mut line = Line::new(w, s);
    let mut size = s.st.lock().size;
    let pty = match Pty::open(&Start { tty: s.tty, cols: size.0, rows: size.1, row: s.row, mark: &s.id }) {
        Ok(p) => Arc::new(p),
        Err(e) => {
            plat::log_warn("worker", &format!("no terminal for the main machine: {}", e));
            return line.last(None, &e);
        }
    };
    line.shell = String::from(pty.shell().rsplit('/').next().unwrap_or(""));
    let started = tick_ms();
    let rights = match (plat::process::elevated(), cfg!(windows)) {
        (true, true) => ", with administrator rights",
        (true, false) => ", as root",
        _ => "",
    };
    plat::log_info("worker", &format!("the main machine opened a terminal here ({}{}); bb-worker config --terminal no stops that", line.shell, rights));
    let (w1, s1, p1) = (w.clone(), s.clone(), pty.clone());
    let watched = plat::thread_spawn(0, Box::new(move || guard(&w1, &s1, &p1, started)));
    let threads = {
        let (s1, p1, s2, p2) = (s.clone(), pty.clone(), s.clone(), pty.clone());
        plat::thread_spawn(0, Box::new(move || read(&s1, &p1))).is_some() && plat::thread_spawn(0, Box::new(move || write(&s2, &p2))).is_some()
    };
    if watched.is_none() || !threads {
        over(s, &pty, started, "the system gives no thread for it", "the system gives no thread for it");
    }
    // the first message: which shell, and the run what is typed has to name
    let hello = line.head();
    let mut told = line.send(hello, &[]);
    let mut looked = 0u64;
    // the shell's end: its exit code, and until when its output is waited for (tick_ms)
    let mut exit: Option<(i32, u64)> = None;
    loop {
        // what is to be sent now, if anything
        let (out, at, got, ended, done) = {
            let mut done;
            let mut st = s.st.lock();
            loop {
                let t = tick_ms();
                let room = OUT_AHEAD.saturating_sub(st.sent - st.seen) as usize;
                let keep = t.saturating_sub(line.at) >= KEEP_MS || st.given - line.got >= KEYS_AHEAD / 4;
                done = exit.is_some_and(|(_, until)| st.out.is_empty() && (st.out_end || t > until.max(st.used + 1000)));
                if st.over || done || !told || keep || room > 0 && !st.out.is_empty() || st.size != size || exit.is_none() && t.saturating_sub(looked) >= LOOK_MS as u64 || exit.is_none() && st.out_end {
                    break;
                }
                st = s.wake.wait_timeout(st, Some(LOOK_MS)).0;
            }
            if st.over {
                break;
            }
            if st.size != size {
                size = st.size;
                pty.resize(size.0, size.1);
            }
            let n = st.out.len().min(OUT_MAX).min(OUT_AHEAD.saturating_sub(st.sent - st.seen) as usize);
            (st.out[..n].to_vec(), st.sent, st.given, st.out_end, done)
        };
        if tick_ms().saturating_sub(looked) >= LOOK_MS as u64 {
            looked = tick_ms();
        }
        if exit.is_none() && let Some(code) = pty.exited() {
            // (its output comes to its end now: the reader does not wait for the main machine)
            if s.tty && cfg!(windows) {
                // (a pseudo console draws what was written last some milliseconds later)
                plat::sleep_ms(50);
            }
            exit = Some((code, tick_ms() + LAST_MS));
            s.st.lock().break_until = tick_ms() + LAST_MS;
            s.wake.notify_all();
            pty.end();
            continue;
        }
        if let Some((code, _)) = exit.filter(|_| done) {
            over(s, &pty, started, "", &format!("the shell ended with exit code {}", code));
            line.last(Some(code), "");
            break;
        }
        let keep = tick_ms().saturating_sub(line.at) >= KEEP_MS || got - line.got >= KEYS_AHEAD / 4;
        if out.is_empty() && !keep && told {
            if ended {
                // (its output ended before it did: a moment, and it is looked at again)
                plat::sleep_ms(20);
            }
            continue;
        }
        let head = ShellOut { at, got, ..line.head() };
        if line.send(head, &out) {
            told = true;
            let mut st = s.st.lock();
            st.out.drain(..out.len());
            st.sent += out.len() as u64;
            s.wake.notify_all();
        } else {
            // (the relay is away: the shell waits, and the session ends when that takes long)
            plat::sleep_ms(300);
        }
    }
    // (one that closed it listens no more, and has removed the channel)
    let (why, closed) = {
        let st = s.st.lock();
        (st.why, st.stop)
    };
    if !why.is_empty() && !closed {
        line.last(None, why);
    }
    // (the worker may end once this one is through: what ran in the terminal is gone by then)
    if let Some(t) = watched {
        t.join();
    }
}

/// End a session with everything started in it, and note that in the log: whoever finds first
/// that it is over does.
fn over(s: &Session, pty: &Pty, started: u64, why: &'static str, end: &str) {
    {
        let mut st = s.st.lock();
        if st.over {
            return;
        }
        (st.over, st.why) = (true, why);
        s.wake.notify_all();
    }
    pty.end();
    plat::log_info("worker", &format!("the main machine's terminal here ended after {}: {}", dur_text(tick_ms() - started), end));
}

/// the thread that ends a session when it has to end, whatever the others are at
fn guard(w: &Worker, s: &Session, pty: &Pty, started: u64) {
    let mut look = tick_ms() + SETTINGS_MS;
    let why = loop {
        // (by itself: whoever else looks at the settings may wait for the relay right now)
        if tick_ms() >= look {
            crate::engine::reload_config(w);
            look = tick_ms() + SETTINGS_MS;
        }
        let allowed = w.cfg.lock().terminal;
        let st = s.st.lock();
        if st.over {
            return;
        } else if st.stop {
            break "it was closed there";
        } else if st.lost {
            break "something that was typed got lost on the way";
        } else if tick_ms() > st.until {
            break "nothing was heard of the main machine any more";
        } else if w.stopping() {
            break "the worker ends";
        } else if !allowed {
            break "terminals were switched off here";
        }
        drop(s.wake.wait_timeout(st, Some(LOOK_MS)));
    };
    over(s, pty, started, why, why);
}

/// the thread that reads from the shell
fn read(s: &Session, pty: &Pty) {
    bb_exec::sys::urgent();
    let mut buf = alloc::vec![0u8; 64 << 10];
    while let Some(n) = pty.read(&mut buf) {
        if n == 0 {
            continue;
        }
        let mut st = s.st.lock();
        while !st.over && st.out.len() >= st.held_max() {
            st = s.wake.wait_timeout(st, Some(200)).0;
        }
        if !st.over {
            st.out.extend_from_slice(&buf[..n]);
            st.used = tick_ms();
            s.wake.notify_all();
        }
    }
    s.st.lock().out_end = true;
    s.wake.notify_all();
}

/// the thread that gives the shell what was typed
fn write(s: &Session, pty: &Pty) {
    bb_exec::sys::urgent();
    loop {
        let keys: Vec<u8> = {
            let mut st = s.st.lock();
            loop {
                if st.over || st.out_end && s.tty {
                    return;
                }
                if !st.keys.is_empty() {
                    break;
                }
                if st.eof {
                    drop(st);
                    return pty.close_input();
                }
                st = s.wake.wait_timeout(st, Some(1000)).0;
            }
            let n = st.keys.len().min(4096);
            st.keys.drain(..n).collect()
        };
        if !pty.write(&keys) {
            return;
        }
        s.st.lock().given += keys.len() as u64;
        s.wake.notify_all();
    }
}
