// shell -- a terminal of a worker on the main machine (proto::ORDER_SHELL, bb_core::shell)
//
//   Shell::open(ctx, worker, &Size, tty)   check the worker can and may, and start its user's
//                             shell there: on a terminal of that size, or on pipes for a list
//                             of commands
//   shell.keys(bytes)         type; waits while a lot is on its way already
//   shell.paste(bytes)        type without a wait, however much it is
//   shell.eof()               the list of commands is at its end
//   shell.resize(cols, rows)
//   shell.next(wait_ms)       what the shell wrote since, or its end
//   shell.arrived()           a future that is done when next(0) has something
//   shell.close()             end the session and everything started in it
//
// Two threads serve it: one sends what was typed -- at once; what is typed while an order is on
// its way goes with the next one --, how much of the output was taken, and a word every KEEP_MS;
// the other reads what comes back.  Both ways the bytes are counted, so an order or a message
// that comes twice changes nothing, and one that is missing ends the session with an error
// instead of a hole in it.  Up to SLOTS terminals can be open on a worker at once, also by
// several programs: each holds the lock of its number's file in the main machine's folder.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll, Waker};

use bb_core::client::Relay;
use bb_core::crypt;
use bb_core::j::{self, Json};
use bb_core::proto::{self, WorkerStatus};
use bb_core::shell::{self, ShellOrder, KEEP_MS, KEYS_AHEAD, KEYS_MAX, OUT_AHEAD, QUIET_SECS, SLOTS};
use bb_core::util::tick_ms;
use plat::sync::{Condvar, Mutex};

use crate::conf::{Ctx, PairedWorker};

/// how long one request waits for the next message (seconds)
const READ_SECS: u32 = 8;
/// how much one call of next() hands out: what is not shown yet counts as not taken
const TAKE_MAX: usize = 32 << 10;
const RETRY_MS: u32 = 300;

/// what a terminal gives
#[derive(Debug, PartialEq)]
pub enum Event {
    /// the shell wrote this
    Output(Vec<u8>),
    /// nothing for now
    Nothing,
    /// the shell ended with this exit code
    Ended(i32),
    /// the terminal cannot go on
    Failed(String),
}

/// the size of a terminal, and the row its first line goes to (1: the top; a Windows worker
/// clears the screen then)
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub row: u16,
}

#[derive(Default)]
struct State {
    /// typed and not sent; how many bytes were sent, and how many of them the shell was given
    keys: Vec<u8>,
    sent: u64,
    got: u64,
    eof: bool,
    size: (u16, u16),
    /// written by the shell and not taken; how many bytes came, and how many were taken
    out: Vec<u8>,
    came: u64,
    taken: u64,
    /// the run of the session at the worker (0: nothing came yet) and its shell
    run: u64,
    shell: String,
    end: Option<Event>,
    /// when something came from the worker last (tick_ms)
    heard: u64,
    /// close it; closed: the worker was told (or cannot be reached)
    close: bool,
    closed: bool,
    /// who waits in arrived()
    waker: Option<Waker>,
}

struct Shared {
    st: Mutex<State>,
    wake: Condvar,
}

pub struct Shell {
    pub worker: PairedWorker,
    shared: Arc<Shared>,
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.shared.st.lock().close = true;
        self.shared.wake.notify_all();
    }
}

/// why this worker gives no terminal, if it does not
pub fn takes(name: &str, s: &WorkerStatus) -> Result<(), String> {
    if !s.knows_terminal() {
        return Err(format!("\"{}\" runs version {}, which has no terminal for the main machine yet: `bb update -w {}` first", name, s.version, name));
    }
    if !s.terminal {
        return Err(format!("the owner of \"{}\" has not allowed a terminal there (there: bb-worker config --terminal yes, or the switch in the app)", name));
    }
    Ok(())
}

impl Shell {
    pub fn open(ctx: &Ctx, worker: &PairedWorker, size: &Size, tty: bool) -> Result<Shell, String> {
        let v = crate::fleet::fleet(ctx)?.into_iter().find(|v| v.paired.id == worker.id).ok_or_else(|| format!("\"{}\" is no longer paired", worker.name))?;
        let Some(s) = v.status.as_ref().filter(|_| v.online) else {
            return Err(match crate::fleet::hint(&v) {
                Some(h) => format!("\"{}\" is not there: {}", worker.name, h),
                None => format!("\"{}\" is offline", worker.name),
            });
        };
        takes(&worker.name, s)?;
        let key = ctx.pair_key(worker).ok_or("the worker's key is damaged")?;
        // a number no other terminal on that worker has: its channel is ours then
        let dir = plat::fs::join(&ctx.dir, "shells");
        if !plat::mkdir(&dir) && plat::file_exists(&dir) != 2 {
            return Err(format!("{} cannot be made", dir));
        }
        let (slot, lock) = (0..SLOTS)
            .find_map(|n| plat::FileLock::acquire(&plat::fs::join(&dir, &format!("{}-{}.lock", worker.id, n))).map(|l| (n, l)))
            .ok_or_else(|| format!("{} terminals are open on \"{}\" already: close one of them", SLOTS, worker.name))?;
        let channel = shell::channel(&ctx.main.id, &worker.id, slot);
        // (what an earlier one left there is not this one's)
        let _ = ctx.relay.ch_delete(&channel);
        let inbox = proto::inbox(&worker.id);
        let session = bb_core::util::new_id("t");
        let shared = Arc::new(Shared { st: Mutex::new(State { size: (size.cols, size.rows), heard: tick_ms(), ..State::default() }), wake: Condvar::new() });
        let sender = Sender { relay: ctx.relay.fork(), key, aad: crypt::aad(&ctx.main.id, &inbox), inbox, channel: channel.clone(), session: session.clone(), slot, name: worker.name.clone(), shared: shared.clone(), _lock: lock };
        let first = ShellOrder { open: true, tty, cols: size.cols as u32, rows: size.rows as u32, row: size.row as u32, ..sender.order() };
        sender.send(&first)?;
        let reader = Reader { relay: ctx.relay.fork(), key, aad: crypt::aad(&worker.id, &channel), channel, session, name: worker.name.clone(), shared: shared.clone() };
        // (made before its threads: dropped, it ends them)
        let shell = Shell { worker: worker.clone(), shared };
        let no_thread = || String::from("the system gives no thread for the terminal");
        plat::thread_spawn(0, Box::new(move || sender.run())).ok_or_else(no_thread)?;
        plat::thread_spawn(0, Box::new(move || reader.run())).ok_or_else(no_thread)?;
        Ok(shell)
    }

    /// Type these bytes.  Waits while as much as may be on its way is; what is typed once the
    /// session is over goes nowhere.
    pub fn keys(&self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let mut st = self.shared.st.lock();
            while st.keys.len() >= KEYS_AHEAD as usize && st.end.is_none() && !st.close {
                st = self.shared.wake.wait_timeout(st, Some(1000)).0;
            }
            if st.end.is_some() || st.close || st.eof {
                return;
            }
            let n = bytes.len().min(KEYS_AHEAD as usize - st.keys.len());
            st.keys.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            self.shared.wake.notify_all();
        }
    }

    /// (it waits here, not at the relay)
    pub fn paste(&self, bytes: &[u8]) {
        let mut st = self.shared.st.lock();
        if st.end.is_none() && !st.close && !st.eof {
            st.keys.extend_from_slice(bytes);
            self.shared.wake.notify_all();
        }
    }

    pub fn eof(&self) {
        self.shared.st.lock().eof = true;
        self.shared.wake.notify_all();
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        self.shared.st.lock().size = (cols, rows);
        self.shared.wake.notify_all();
    }

    /// the shell that runs there ("bash"; "" before the first word of the worker's)
    pub fn name(&self) -> String {
        self.shared.st.lock().shell.clone()
    }

    /// Wait up to `wait_ms` for output.  The end comes when all of it was handed out.
    pub fn next(&self, wait_ms: u32) -> Event {
        let until = tick_ms() + wait_ms as u64;
        let mut st = self.shared.st.lock();
        loop {
            if !st.out.is_empty() {
                let n = st.out.len().min(TAKE_MAX);
                let out: Vec<u8> = st.out.drain(..n).collect();
                st.taken += n as u64;
                self.shared.wake.notify_all();
                return Event::Output(out);
            }
            match &st.end {
                Some(Event::Ended(code)) => return Event::Ended(*code),
                Some(Event::Failed(e)) => return Event::Failed(e.clone()),
                _ => {}
            }
            let left = until.saturating_sub(tick_ms());
            if left == 0 {
                return Event::Nothing;
            }
            st = self.shared.wake.wait_timeout(st, Some(left as u32)).0;
        }
    }

    pub fn arrived(&self) -> Arrived {
        Arrived(self.shared.clone())
    }

    /// wake up whoever waits in next()
    pub fn poke(&self) {
        self.shared.wake.notify_all();
    }

    /// End the session; waits up to `ms` until the worker was told.  (One that hears nothing
    /// ends it by itself after QUIET_SECS.)
    pub fn close(&self, ms: u64) {
        let until = tick_ms() + ms;
        let mut st = self.shared.st.lock();
        st.close = true;
        self.shared.wake.notify_all();
        while !st.closed && tick_ms() < until {
            st = self.shared.wake.wait_timeout(st, Some(500)).0;
        }
    }
}

/// Shell::arrived
pub struct Arrived(Arc<Shared>);

impl Future for Arrived {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context) -> Poll<()> {
        let mut st = self.0.st.lock();
        if !st.out.is_empty() || st.end.is_some() {
            return Poll::Ready(());
        }
        st.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl Shared {
    /// something came: wake up whoever waits for it
    fn came(&self) {
        self.wake.notify_all();
        let waker = self.st.lock().waker.take();
        if let Some(w) = waker {
            w.wake();
        }
    }
}

struct Sender {
    relay: Relay,
    key: [u8; 32],
    aad: Vec<u8>,
    inbox: String,
    channel: String,
    session: String,
    slot: u32,
    name: String,
    shared: Arc<Shared>,
    /// this terminal's number is taken until its worker was told of the end
    _lock: plat::FileLock,
}

impl Sender {
    fn order(&self) -> ShellOrder {
        ShellOrder { session: self.session.clone(), slot: self.slot, ..ShellOrder::default() }
    }

    fn send(&self, o: &ShellOrder) -> Result<(), String> {
        let order = proto::order(proto::ORDER_SHELL, o.to_json());
        self.relay.ch_append(&self.inbox, &crypt::seal(&self.key, &self.aad, j::text(&order).as_bytes()))?;
        Ok(())
    }

    fn run(self) {
        bb_exec::sys::urgent();
        // what the worker knows: the size, how much was taken, that there is no more to type;
        // and when it was told something last
        let (mut size, mut seen, mut eof, mut at) = (self.shared.st.lock().size, 0u64, false, tick_ms());
        loop {
            let order = {
                let mut st = self.shared.st.lock();
                loop {
                    let ready = st.run != 0 && !st.keys.is_empty() && st.sent.saturating_sub(st.got) < KEYS_AHEAD;
                    if st.close || st.end.is_some() {
                        break;
                    }
                    let last = st.eof && !eof && st.run != 0 && st.keys.is_empty();
                    if ready || last || st.size != size || st.taken - seen >= OUT_AHEAD / 4 || tick_ms().saturating_sub(at) >= KEEP_MS {
                        break;
                    }
                    if tick_ms().saturating_sub(st.heard) > QUIET_SECS * 1000 {
                        st.end = Some(Event::Failed(format!("nothing was heard of \"{}\" for {} seconds: the machine or the relay is away", self.name, QUIET_SECS)));
                        break;
                    }
                    st = self.shared.wake.wait_timeout(st, Some(500)).0;
                }
                if st.close || st.end.is_some() {
                    break;
                }
                let n = if st.run == 0 { 0 } else { st.keys.len().min(KEYS_MAX).min(KEYS_AHEAD.saturating_sub(st.sent - st.got) as usize) };
                let keys: Vec<u8> = st.keys.drain(..n).collect();
                let o = ShellOrder {
                    cols: st.size.0 as u32,
                    rows: st.size.1 as u32,
                    run: st.run,
                    keys: shell::keys_text(&keys),
                    at: st.sent,
                    eof: st.eof && st.run != 0 && st.keys.is_empty(),
                    seen: st.taken,
                    ..self.order()
                };
                st.sent += keys.len() as u64;
                self.shared.wake.notify_all();
                o
            };
            // (an order that did not get there, or whose answer got lost, is sent again as it
            // was: the worker counts the bytes)
            loop {
                match self.send(&order) {
                    Ok(()) => {
                        (size, seen, eof, at) = ((order.cols as u16, order.rows as u16), order.seen, eof || order.eof, tick_ms());
                        break;
                    }
                    Err(e) => {
                        let mut st = self.shared.st.lock();
                        if st.end.is_none() && tick_ms().saturating_sub(st.heard) > QUIET_SECS * 1000 {
                            st.end = Some(Event::Failed(e));
                        }
                        if st.close || st.end.is_some() {
                            break;
                        }
                    }
                }
                plat::sleep_ms(RETRY_MS);
            }
        }
        self.shared.came();
        // the end: say so, unless the worker did, and take the channel along
        let over = self.shared.st.lock().end.as_ref().is_some_and(|e| matches!(e, Event::Ended(_)));
        if !over {
            for _ in 0..3 {
                if self.send(&ShellOrder { stop: true, ..self.order() }).is_ok() {
                    break;
                }
                plat::sleep_ms(RETRY_MS);
            }
        }
        let _ = self.relay.ch_delete(&self.channel);
        self.shared.st.lock().closed = true;
        self.shared.wake.notify_all();
    }
}

struct Reader {
    relay: Relay,
    key: [u8; 32],
    aad: Vec<u8>,
    channel: String,
    session: String,
    name: String,
    shared: Arc<Shared>,
}

impl Reader {
    fn run(self) {
        bb_exec::sys::urgent();
        let mut after = 0;
        loop {
            {
                let st = self.shared.st.lock();
                if st.close || st.end.is_some() {
                    return;
                }
            }
            match self.relay.ch_read(&self.channel, after, READ_SECS) {
                Ok(msgs) => {
                    for (seq, sealed) in msgs {
                        after = seq;
                        if let Some(b) = crypt::open(&self.key, &self.aad, &sealed) {
                            self.take(&b);
                        }
                    }
                }
                Err(e) => {
                    let mut st = self.shared.st.lock();
                    // (the sender gives up when nothing is heard for long)
                    if matches!(e.status, 401 | 403) && st.end.is_none() {
                        st.end = Some(Event::Failed(format!("{}", e)));
                    }
                    drop(st);
                    self.shared.came();
                    plat::sleep_ms(RETRY_MS);
                }
            }
        }
    }

    fn take(&self, message: &[u8]) {
        let Some((head, bytes)) = shell::message_read(message).filter(|m| m.0.session == self.session) else { return };
        let mut st = self.shared.st.lock();
        if st.end.is_some() {
            return;
        }
        st.heard = tick_ms();
        let mut fail = None;
        if !head.error.is_empty() {
            fail = Some(format!("\"{}\": {}", self.name, head.error));
        } else if st.run != 0 && head.run != st.run {
            fail = Some(format!("the worker on \"{}\" started again: what ran in this terminal is gone", self.name));
        } else if head.at > st.came {
            fail = Some(String::from("a part of the output got lost on the way: the terminal cannot go on"));
        }
        if let Some(e) = fail {
            st.end = Some(Event::Failed(e));
        } else {
            st.run = head.run;
            if !head.shell.is_empty() {
                st.shell = head.shell;
            }
            st.got = st.got.max(head.got.min(st.sent));
            // (a message that came twice brings nothing new)
            let new = bytes.get((st.came - head.at) as usize..).unwrap_or(&[]);
            st.came += new.len() as u64;
            st.out.extend_from_slice(new);
            if head.end {
                st.end = Some(Event::Ended(head.code));
            }
        }
        drop(st);
        self.shared.came();
    }
}
