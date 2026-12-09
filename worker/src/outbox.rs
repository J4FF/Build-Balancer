// outbox -- the messages of a fluid live view on their way to the relay (live.rs)
//
//   Outbox::open(w, channel, aad)    a thread of its own sends them, in their order
//   out.ready()                      it takes the next frame (the one before is on its way)
//   out.put(n, messages) -> bool     the messages of frame n, sealed there (false: the one
//                                    before did not arrive, and this one builds on it)
//   out.failed() -> Option<String>   one did not arrive: what follows builds on nothing
//   out.ahead(seen) -> u64           frames on their way, or at the relay and not seen yet
//   out.lost() -> bool               one of those has been there for so long that it is lost
//   out.budget() -> usize            what a frame may take (bytes), so that FRAME_MS is enough
//                                    for it on this line
//
// The worker takes and packs the next picture while the last one is sent: a line of some
// Mbit/s is as busy as the processor, and a frame takes the longer of the two, not both.  How
// much the line carries is measured on the messages themselves: their bytes over the time
// they took beyond the time an answer takes at the least -- which is asked for first, and is
// part of FRAME_MS, as the next message goes when the one before was answered.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use bb_core::crypt;
use bb_core::util::tick_ms;
use plat::sync::{Condvar, Mutex};

use crate::engine::Worker;

/// how long sending a frame should take, the relay's answer included -- and the least of it
/// that is for the bytes, where the answer takes long
const FRAME_MS: f64 = 80.0;
const BYTES_MS: f64 = 35.0;
/// what a frame may take at least and at most, whatever was measured (bytes)
const BUDGET: (f64, f64) = (12_000.0, 600_000.0);
/// what the line is taken for before anything was measured (bytes a ms: 4 Mbit/s)
const LINE: f64 = 500.0;
/// messages smaller than this tell how long an answer takes, larger ones what the line carries
const SMALL: usize = 8_000;
/// a frame at the relay that the main machine does not name for this long (ms) is lost: it
/// answers a frame at once
const LOST_MS: u64 = 10_000;

#[derive(Default)]
struct State {
    /// a frame's number and messages
    next: Option<(u64, Vec<Vec<u8>>)>,
    /// one is being sent
    going: bool,
    /// the frames that reached the relay and that the main machine has not named yet, and when
    /// they did (tick_ms)
    there: Vec<(u64, u64)>,
    failed: Option<String>,
    /// bytes a ms
    line: f64,
    /// the least time an answer took (ms)
    answer: f64,
    stop: bool,
}

struct Shared {
    st: Mutex<State>,
    wake: Condvar,
}

/// the way out; dropped, what still waits is not sent
pub struct Outbox {
    shared: Arc<Shared>,
}

impl Drop for Outbox {
    fn drop(&mut self) {
        let mut st = self.shared.st.lock();
        st.stop = true;
        st.next = None;
        self.shared.wake.notify_all();
    }
}

impl Outbox {
    /// None: there is no thread for it
    pub fn open(w: &Arc<Worker>, channel: &str, aad: &[u8]) -> Option<Outbox> {
        let shared = Arc::new(Shared { st: Mutex::new(State { line: LINE, answer: 40.0, ..State::default() }), wake: Condvar::new() });
        let (w, channel, aad, s) = (w.clone(), String::from(channel), aad.to_vec(), shared.clone());
        plat::thread_spawn(0, Box::new(move || send(&w, &channel, &aad, &s)))?;
        Some(Outbox { shared })
    }

    pub fn ready(&self) -> bool {
        self.shared.st.lock().next.is_none()
    }

    pub fn put(&self, n: u64, messages: Vec<Vec<u8>>) -> bool {
        let mut st = self.shared.st.lock();
        // (one failed while this frame was made: failed() has not told it yet)
        if st.failed.is_some() {
            return false;
        }
        st.next = Some((n, messages));
        drop(st);
        self.shared.wake.notify_all();
        true
    }

    /// The frames the main machine has not seen, up to `seen` it has.  Those that never reached
    /// the relay do not count: nobody will ever name them.
    pub fn ahead(&self, seen: u64) -> u64 {
        let mut st = self.shared.st.lock();
        st.there.retain(|f| f.0 > seen);
        st.there.len() as u64 + st.going as u64 + st.next.is_some() as u64
    }

    /// Whether a frame is lost between the relay and the main machine; asked once for each.
    /// (The next frame would tell it there, but nothing may move any more.)
    pub fn lost(&self) -> bool {
        let mut st = self.shared.st.lock();
        let lost = st.there.first().is_some_and(|f| tick_ms().saturating_sub(f.1) > LOST_MS);
        if lost {
            st.there.clear();
        }
        lost
    }

    pub fn failed(&self) -> Option<String> {
        self.shared.st.lock().failed.take()
    }

    pub fn budget(&self) -> usize {
        let st = self.shared.st.lock();
        (st.line * (FRAME_MS - st.answer).max(BYTES_MS)).clamp(BUDGET.0, BUDGET.1) as usize
    }
}

fn send(w: &Arc<Worker>, channel: &str, aad: &[u8], s: &Shared) {
    bb_exec::sys::urgent();
    let relay = w.relay.fork();
    // (the first request also makes the connection)
    let asked = [0; 3].map(|_| {
        let start = tick_ms();
        relay.info().map_or(f64::MAX, |_| (tick_ms() - start).max(1) as f64)
    });
    let least = asked.into_iter().fold(f64::MAX, f64::min);
    if least < 2000.0 {
        s.st.lock().answer = least;
    }
    loop {
        let (n, messages) = {
            let mut st = s.st.lock();
            loop {
                if st.stop {
                    return;
                }
                if let Some(m) = st.next.take() {
                    st.going = true;
                    break m;
                }
                st = s.wake.wait(st);
            }
        };
        // (the next picture can be taken now)
        w.live_wake.notify_all();
        let (start, mut bytes, mut failed) = (tick_ms(), 0, None);
        let parts = messages.len();
        for m in &messages {
            bytes += m.len();
            if let Err(e) = relay.ch_append(channel, &crypt::seal(&w.pair, aad, m)) {
                failed = Some(format!("{}", e));
                break;
            }
        }
        let took = (tick_ms() - start).max(1) as f64;
        let mut st = s.st.lock();
        st.going = false;
        if failed.is_some() {
            st.failed = failed;
            // (what waits builds on what did not arrive)
            st.next = None;
        } else {
            st.there.push((n, tick_ms()));
            if bytes < SMALL {
                // (slowly up again: a line may have become a longer one)
                st.answer = if took < st.answer { took } else { st.answer * 0.98 + took * 0.02 };
            } else {
                let line = bytes as f64 / (took - st.answer * parts as f64).max(took * 0.2).max(1.0);
                st.line = st.line * 0.6 + line.min(20_000.0) * 0.4;
            }
        }
        drop(st);
        w.live_wake.notify_all();
    }
}
