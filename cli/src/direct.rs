// direct -- the way to a worker in the same network, without the relay (its side: the worker's
// direct.rs)
//
//   look(ctx, views, fresh)      which workers can be reached that way (WorkerView::way)
//   Soon::ask(ctx, view)         find the way to one while something else is done, and
//   soon.end() -> Option<Relay>  ... the client that uses it: blobs and channels go straight to
//                                the worker, and through the relay whatever does not
//   open(ctx, worker)            the same at once, for a worker of whom only the name is known
//   bring(ctx, worker, ..)       fetch something that lies at the worker: there, or -- when the way
//                                is gone -- have it brought to the relay and fetch it from there
//   hint(view)                   what would make it work (None: it does, or nothing would)
//
// A worker whose owner allows it says in its sealed status where it listens and what its
// certificate is.  All of its addresses are tried at once, for PROBE_MS at most (one that took the
// connection may be a busy machine: it gets a little longer), and only one that answers with that
// certificate counts: in another network another machine may have the same address.  One that does not answer is remembered for a while (direct.json), so that not every
// `bb run` waits for it.
//
// Nothing rests on that way.  When it breaks, what was on its way goes through the relay: a blob
// the worker may or may not have got is sent there as well (it is named by its content), an order
// goes there as the same sealed message (the worker does one it knows only once), and the messages
// of a channel are taken up there -- the worker puts there what was not fetched, and what was
// already seen here is known by its nonce.  Once broken, it stays so for that client; the next one
// tries anew.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use agent_core::record;
use bb_core::client::{Relay, RelayError, RelayResult};
use bb_core::crypt;
use bb_core::j::{self, Json};
use bb_core::near::{self, Messages, Near};
use bb_core::proto::{self, TreeRef, WorkerStatus};
use bb_core::util::{now, tick_ms};
use plat::net::{IpAddr, SocketAddr, TcpStream};
use plat::sync::{Condvar, Mutex};

use crate::conf::{Ctx, PairedWorker};
use crate::fleet::WorkerView;

/// the longest a worker's addresses are tried (ms), and how long a connection, once it is there,
/// may take over the rest: this machine or that one may be at work with all it has
const PROBE_MS: u64 = 600;
const ANSWER_MS: u64 = 3000;
/// one that did not answer is not asked again for so many seconds -- unless it says something
/// else of itself, or this machine is in another network by then
const MISSED_SECS: i64 = 180;
/// in a program that looks again and again: how long an answer counts (ms)
const SEEN_MS: u64 = 60_000;
/// how long what lies at a worker may make no step on its way to the relay
const PUSH_MS: u64 = 90_000;

record! {
    /// a worker that did not answer at its private addresses
    pub struct Missed {
        pub worker: String,
        /// what it said and where this machine was
        pub key: String,
        pub until: i64,
    }
}

record! {
    pub struct MissedFile {
        pub missed: Vec<Missed>,
    }
}

/// what this program found: worker -> (key as in Missed, when (tick_ms), the address or "")
static SEEN: Mutex<BTreeMap<String, (String, u64, String)>> = Mutex::new(BTreeMap::new());

/// everything the search needs, for a thread of its own
struct Ask {
    dir: String,
    worker: String,
    pair: [u8; 32],
    relay: Relay,
    addrs: Vec<SocketAddr>,
    fp: String,
    key: String,
}

impl Ask {
    /// None: this worker offers no way, or none this machine could go
    fn new(ctx: &Ctx, w: &PairedWorker, s: &WorkerStatus) -> Option<Ask> {
        let port = u16::try_from(s.direct_port).ok().filter(|p| *p != 0 && !s.direct_fp.is_empty())?;
        // (only private addresses: what a worker says makes this machine connect nowhere else)
        let addrs: Vec<SocketAddr> = s.lan.iter().filter_map(|a| IpAddr::parse(a)).filter(near::usable).take(8).map(|ip| SocketAddr::new(ip, port)).collect();
        if addrs.is_empty() {
            return None;
        }
        let me: Vec<String> = near::lan_addrs().iter().map(|a| format!("{}", a)).collect();
        let key = format!("{}|{}|{}|{}", s.lan.join(","), port, s.direct_fp, me.join(","));
        Some(Ask { dir: ctx.dir.clone(), worker: w.id.clone(), pair: ctx.pair_key(w)?, relay: ctx.relay.far(), addrs, fp: s.direct_fp.clone(), key: crypt::token_hash(&key) })
    }

    fn missed_lately(&self) -> bool {
        missed(&self.dir).missed.iter().any(|m| m.worker == self.worker && m.key == self.key && (0..=MISSED_SECS).contains(&(m.until - now())))
    }

    /// Try all addresses at once -> the first where the worker itself answers.
    fn find(&self) -> Option<Relay> {
        /// addresses not heard of yet, those that took the connection, the one that is right
        #[derive(Default)]
        struct Found {
            open: usize,
            taken: usize,
            here: Option<Relay>,
        }
        let found = Arc::new((Mutex::new(Found { open: self.addrs.len(), ..Found::default() }), Condvar::new()));
        for a in &self.addrs {
            let (f, a, client, id) = (found.clone(), *a, Relay::direct(a, &self.fp, near::main_identity(&self.pair)), self.worker.clone());
            let task = Box::new(move || {
                let tell = |change: &mut dyn FnMut(&mut Found)| {
                    change(&mut f.0.lock());
                    f.1.notify_all();
                };
                let taken = TcpStream::connect(&a, PROBE_MS as u32).is_ok();
                tell(&mut |st| (st.open, st.taken) = (st.open - 1, st.taken + taken as usize));
                if taken {
                    let mut here = client.filter(|c| c.info().is_ok_and(|i| i.relay_id == id));
                    tell(&mut |st| {
                        st.taken -= 1;
                        if st.here.is_none() {
                            st.here = here.take();
                        }
                    });
                }
            });
            if plat::thread_spawn(0, task).is_none() {
                found.0.lock().open -= 1;
            }
        }
        let start = tick_ms();
        let mut st = found.0.lock();
        while st.here.is_none() && st.open + st.taken > 0 {
            let end = start + if st.taken > 0 { ANSWER_MS } else { PROBE_MS };
            if tick_ms() >= end {
                break;
            }
            st = found.1.wait_timeout(st, Some(end.saturating_sub(tick_ms()) as u32)).0;
        }
        let here = st.here.take();
        drop(st);
        let mut list = missed(&self.dir);
        let known = list.missed.iter().any(|m| m.worker == self.worker);
        if known || here.is_none() {
            list.missed.retain(|m| m.worker != self.worker && m.until > now());
            if here.is_none() {
                list.missed.push(Missed { worker: self.worker.clone(), key: self.key.clone(), until: now() + MISSED_SECS });
            }
            // (one that is not written is asked for again: no more than that)
            let _ = bb_core::j::save(&missed_file(&self.dir), &list);
        }
        SEEN.lock().insert(self.worker.clone(), (self.key.clone(), tick_ms(), here.as_ref().map_or(String::new(), at)));
        here
    }

    /// the relay's client with the way to the worker in front of it
    fn relay(self) -> Option<Relay> {
        if self.missed_lately() {
            return None;
        }
        let here = self.find()?;
        let link = Link { here, far: self.relay.far(), inbox: proto::inbox(&self.worker), sh: Arc::new(Shared::default()) };
        Some(self.relay.with_near(Box::new(link)))
    }
}

fn missed_file(dir: &str) -> String {
    plat::fs::join(dir, "direct.json")
}

fn missed(dir: &str) -> MissedFile {
    j::load(&missed_file(dir)).unwrap_or_default()
}

/// "192.168.1.5:7701"
fn at(r: &Relay) -> String {
    String::from(r.address().trim_start_matches("https://"))
}

/// which way files go to a worker, as look() found it
#[derive(Clone, Default, PartialEq)]
pub struct Way {
    /// where it is reached without the relay ("192.168.1.5:7701"; "": it is not)
    pub at: String,
    /// what its owner could do about that.  Only where it looks as if it would help: it is
    /// online, and in this machine's network
    pub help: Option<Help>,
}

#[derive(Clone, PartialEq)]
pub enum Help {
    /// allow the main machine to connect there
    Allow,
    /// it listens at this address and does not answer: something in between does not let it in
    Blocked(String),
}

/// Find out which way files go to each worker (WorkerView::way).  `fresh`: ask now; else what
/// was found a moment ago counts.
pub fn look(ctx: &Ctx, views: &mut [WorkerView], fresh: bool) {
    let mut asked: Vec<(usize, Arc<Mutex<Option<Option<String>>>>)> = Vec::new();
    for (i, v) in views.iter_mut().enumerate() {
        v.way = Way::default();
        let Some(a) = v.status.as_ref().filter(|_| v.online && v.admitted).and_then(|s| Ask::new(ctx, &v.paired, s)) else { continue };
        if !fresh {
            let seen = SEEN.lock().get(&a.worker).filter(|s| s.0 == a.key && tick_ms().saturating_sub(s.1) < if s.2.is_empty() { MISSED_SECS as u64 * 1000 } else { SEEN_MS }).map(|s| s.2.clone());
            if let Some(there) = seen {
                v.way.at = there;
                continue;
            }
        }
        let out = Arc::new(Mutex::new(None));
        let o = out.clone();
        if plat::thread_spawn(0, Box::new(move || *o.lock() = Some(a.find().as_ref().map(at)))).is_some() {
            asked.push((i, out));
        }
    }
    let end = tick_ms() + ANSWER_MS + 200;
    for (i, out) in asked {
        while out.lock().is_none() && tick_ms() < end {
            plat::sleep_ms(5);
        }
        views[i].way.at = out.lock().take().flatten().unwrap_or_default();
    }
    let mine = near::lan_addrs();
    for v in views {
        v.way.help = help(v, &mine);
    }
}

fn help(v: &WorkerView, mine: &[IpAddr]) -> Option<Help> {
    let s = v.status.as_ref().filter(|s| v.online && v.way.at.is_empty() && s.knows_direct())?;
    let there = s.lan.iter().filter_map(|a| IpAddr::parse(a)).find(|a| mine.iter().any(|m| near::neighbours(a, m) && m != a))?;
    Some(if s.direct_port == 0 { Help::Allow } else { Help::Blocked(format!("{}:{}", there, s.direct_port)) })
}

/// a way that is being looked for
pub struct Soon {
    out: Arc<(Mutex<Option<Option<Relay>>>, Condvar)>,
}

impl Soon {
    pub fn ask(ctx: &Ctx, v: &WorkerView) -> Soon {
        let out = Arc::new((Mutex::new(None), Condvar::new()));
        // (one that is offline gets what is sent from the relay, when it is back)
        let ask = v.status.as_ref().filter(|_| v.online && v.admitted).and_then(|s| Ask::new(ctx, &v.paired, s));
        match ask {
            None => *out.0.lock() = Some(None),
            Some(a) => {
                let o = out.clone();
                let task = Box::new(move || {
                    let r = a.relay();
                    *o.0.lock() = Some(r);
                    o.1.notify_all();
                });
                if plat::thread_spawn(0, task).is_none() {
                    *out.0.lock() = Some(None);
                }
            }
        }
        Soon { out }
    }

    /// None: everything goes through the relay
    pub fn end(self) -> Option<Relay> {
        let mut st = self.out.0.lock();
        loop {
            match st.take() {
                Some(r) => return r,
                // (find() is over after ANSWER_MS)
                None => st = self.out.1.wait_timeout(st, Some(1000)).0,
            }
        }
    }
}

pub fn open(ctx: &Ctx, worker: &PairedWorker) -> Option<Relay> {
    let v = crate::fleet::fleet(ctx).ok()?.into_iter().find(|v| v.paired.id == worker.id)?;
    Soon::ask(ctx, &v).end()
}

// ------------------------------------------------------------------ what uses it

fn order(ctx: &Ctx, worker: &PairedWorker, op: &str, tree: &TreeRef, job: &str) -> Result<(), String> {
    let key = ctx.pair_key(worker).ok_or("the worker's key is damaged")?;
    let inbox = proto::inbox(&worker.id);
    let order = proto::order(proto::ORDER_BLOBS, j::obj([("op", j::s(op)), ("tree", tree.to_json()), ("job", j::s(job))]));
    ctx.relay.ch_append(&inbox, &crypt::seal(&key, &crypt::aad(&ctx.main.id, &inbox), j::text(&order).as_bytes()))?;
    Ok(())
}

/// Fetch a tree that lies at a worker (Done::near, FilesReply::near) with `f`: over the way there
/// (`link`), or from the relay once the worker brought it there.  `job`: whose outputs they are
/// ("": none's).  `f` may run twice, so it leaves alone what is there already; `on` says whether
/// to go on while the worker brings it.
pub fn bring<T, E: From<String>>(ctx: &Ctx, worker: &PairedWorker, link: Option<&Relay>, tree: &TreeRef, job: &str, on: &mut dyn FnMut() -> bool, f: &mut dyn FnMut(&Relay) -> Result<T, E>) -> Result<T, E> {
    if let Some(r) = link {
        let got = f(r);
        if got.is_err() && !r.near_broken() {
            return got;
        }
        if got.is_ok() {
            let _ = order(ctx, worker, "taken", tree, job);
            return got;
        }
    }
    to_relay(ctx, worker, tree, job, on)?;
    let got = f(&ctx.relay)?;
    let _ = order(ctx, worker, "taken", tree, job);
    Ok(got)
}

/// Wait until the relay has all of a tree, and ask the worker to bring it there if it has not.
fn to_relay(ctx: &Ctx, worker: &PairedWorker, tree: &TreeRef, job: &str, on: &mut dyn FnMut() -> bool) -> Result<(), String> {
    let text: Vec<[u8; 32]> = tree.chunks.iter().filter_map(|c| crypt::key32(c)).collect();
    let (mut want, mut files) = (text, false);
    let (mut asked, mut step) = (false, tick_ms());
    loop {
        let has = ctx.relay.blobs_has(&want)?;
        let before = want.len();
        want = want.into_iter().zip(has).filter(|(_, h)| !h).map(|(id, _)| id).collect();
        if want.len() < before {
            step = tick_ms();
        }
        if want.is_empty() {
            if files {
                return Ok(());
            }
            // (its text names the blobs of the files)
            files = true;
            let ids: alloc::collections::BTreeSet<[u8; 32]> = bb_sync::fetch_tree(&ctx.relay, &ctx.data, tree)?.files.iter().flat_map(|f| f.chunks.iter().copied()).collect();
            want = ids.into_iter().collect();
            continue;
        }
        if !asked {
            asked = true;
            order(ctx, worker, "push", tree, job)?;
            bb_core::util::err(&format!("note: no direct way to {} right now: {} come through the relay\n", worker.name, bb_core::util::size_text(tree.bytes)));
        }
        if tick_ms().saturating_sub(step) > PUSH_MS {
            return Err(format!("they lie on \"{}\", which does not bring them to the relay: fetch them once more when it is online", worker.name));
        }
        if !on() {
            return Err(String::from(bb_sync::STOPPED));
        }
        plat::sleep_ms(1000);
    }
}

/// what to do so that files go straight to a worker, in words (Way::help)
pub fn hint(v: &WorkerView) -> Option<String> {
    Some(match v.way.help.as_ref()? {
        Help::Allow => String::from("in the same network as this machine: files would not go through the relay with `bb-worker config --direct yes` there (or the switch in the app)"),
        Help::Blocked(at) => format!("listens at {}, but does not answer there: does its firewall let TCP connections to that port in?  Everything goes through the relay meanwhile", at),
    })
}

// --------------------------------------------------------------------- the way itself

#[derive(Default)]
struct Shared {
    /// the way is gone
    gone: AtomicBool,
    /// the worker takes no more blobs (its store is full)
    full: AtomicBool,
    channels: Mutex<BTreeMap<String, Channel>>,
}

#[derive(Default)]
struct Channel {
    /// the nonces of the messages the last read here brought: only of them the worker does not
    /// know whether they arrived
    last: Vec<Vec<u8>>,
    /// it goes through the relay now, and was read there up to this number
    far: bool,
    after: u64,
}

/// Near for the main machine: a worker's own server
struct Link {
    here: Relay,
    far: Relay,
    inbox: String,
    sh: Arc<Shared>,
}

impl Link {
    fn is_gone(&self) -> bool {
        self.sh.gone.load(Relaxed)
    }

    /// what an answer means: nothing was heard (0) -- the way is gone
    fn heard<T>(&self, r: RelayResult<T>) -> Result<T, RelayError> {
        if r.as_ref().is_err_and(|e| e.status == 0) {
            self.sh.gone.store(true, Relaxed);
        }
        r
    }
}

impl Near for Link {
    fn fork(&self) -> Box<dyn Near> {
        Box::new(Link { here: self.here.fork(), far: self.far.fork(), inbox: self.inbox.clone(), sh: self.sh.clone() })
    }

    fn has(&self, ids: &[[u8; 32]]) -> Option<Vec<bool>> {
        if self.is_gone() {
            return None;
        }
        self.heard(self.here.blobs_has(ids)).ok()
    }

    fn put(&self, pack: &[u8]) -> Option<bool> {
        if self.is_gone() || self.sh.full.load(Relaxed) {
            return Some(false);
        }
        let r = self.heard(self.here.blobs_put(pack));
        if r.as_ref().is_err_and(|e| e.status != 0) {
            self.sh.full.store(true, Relaxed);
        }
        Some(r.is_ok())
    }

    fn get(&self, ids: &[[u8; 32]], on: &mut dyn FnMut(&[u8; 32], &[u8])) {
        if !self.is_gone() {
            let _ = self.heard(self.here.blobs_get(ids, &mut |id, blob| {
                if let Some(b) = blob {
                    on(id, b);
                }
            }));
        }
    }

    fn append(&self, channel: &str, body: &[u8]) -> Option<RelayResult<u64>> {
        if self.is_gone() || channel != self.inbox {
            return None;
        }
        // (twice: a connection that was idle may be closed.  The worker does an order once, however
        // often it comes, so the relay may have it as well when no answer was heard)
        let r = self.here.ch_append(channel, body).or_else(|e| if e.status == 0 { self.here.ch_append(channel, body) } else { Err(e) });
        self.heard(r).ok().map(Ok)
    }

    fn read(&self, channel: &str, after: u64, wait: u32) -> Option<RelayResult<Messages>> {
        let far = self.sh.channels.lock().get(channel).is_some_and(|c| c.far);
        if !self.is_gone() && !far {
            match self.heard(self.here.ch_read(channel, after, wait)) {
                Ok(messages) => {
                    if !messages.is_empty() {
                        self.sh.channels.lock().entry(String::from(channel)).or_default().last = messages.iter().map(|m| nonce(&m.1)).collect();
                    }
                    return Some(Ok(messages));
                }
                // (the worker sends its messages to the relay by now)
                Err(e) if e.status != 0 => self.sh.channels.lock().entry(String::from(channel)).or_default().far = true,
                Err(_) => {}
            }
        }
        // The relay has what this machine did not take here, and all that follows.
        let from = if after >= near::SEQ { self.sh.channels.lock().get(channel).map_or(0, |c| c.after) } else { after };
        let mut messages = match self.far.ch_read(channel, from, wait) {
            Ok(m) => m,
            Err(e) => return Some(Err(e)),
        };
        if let Some(c) = self.sh.channels.lock().get_mut(channel) {
            c.after = messages.last().map_or(c.after, |m| m.0);
            messages.retain(|m| !c.last.contains(&nonce(&m.1)));
        }
        Some(Ok(messages))
    }

    fn open(&self, channel: &str) {
        self.sh.channels.lock().remove(channel);
        if !self.is_gone() {
            // (from this read on the worker keeps the channel's messages for the next one)
            let _ = self.heard(self.here.ch_read(channel, 0, 0));
        }
    }

    fn delete(&self, channel: &str) {
        if !self.is_gone() {
            let _ = self.heard(self.here.ch_delete(channel));
        }
    }

    fn broken(&self) -> bool {
        self.is_gone()
    }
}

/// what tells a sealed message from any other
fn nonce(sealed: &[u8]) -> Vec<u8> {
    sealed[..sealed.len().min(24)].to_vec()
}
