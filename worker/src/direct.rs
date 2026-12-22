// direct -- the way between this worker and its main machine when both are in one network
//
//   Direct::new(dir, relay)      what a worker has for it: the store, the channels, where it listens
//   Direct::near(&d, keep)       it, as a Relay asks it before the relay (bb_core::near::Near):
//                                `keep`: what is uploaded stays here for the main machine to fetch
//   run(w)                       the server and what has to be done now and then, on a thread of its
//                                own
//   way_back(w, asked)           the Relay outputs are uploaded with: here or to the relay
//   order(w, v)                  ORDER_BLOBS: bring something to the relay after all, or it arrived
//   d.leave(job)                 a job's outputs lie here only
//
// A worker opens no port unless its owner says so (Config::direct: bb-worker config --direct yes,
// the switch in the app; the main machine cannot change it).  Then it listens on its private
// addresses and on no other (near::lan_addrs), with a certificate made at every start and told to
// the main machine in the sealed status.  Whoever connects has to prove in the TLS handshake that
// he holds a key only the paired main machine has; anybody else gets the handshake's error and not
// one byte more, and an address that tries it again and again is not listened to for a while.
//
// The server answers in the relay's words (docs/ARCHITECTURE.md), so the relay's client speaks
// with it, and what it holds is sealed as it is at the relay:
//   GET  /v1/info                       who this is
//   POST /v1/blobs/has, put, get        the store (store.rs)
//   POST /v1/ch/<this worker's inbox>   an order, done at once
//   GET, DELETE /v1/ch/<channel>        messages of this worker
//
// The relay stays what everything rests on.  A project's files are looked for here first and
// there next, whichever way each of them came.  Outputs that lie here are brought to the relay by
// this worker when the main machine did not fetch them within a minute and is not connected any
// more, or when it asks for that: `bb fetch` works days later, as ever.
// A channel is one that goes this way as long as the main machine reads it here.  Reads it no more
// (it left the network, or this server stopped), all it did not take goes to the relay in its
// order, and from then on everything does.  The other side knows by the nonce of a sealed message
// whether it has seen it (cli's direct.rs).

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering::Relaxed;
use core::sync::atomic::{AtomicBool, AtomicU64};

use bb_core::client::{pack_add, Relay, RelayResult};
use bb_core::crypt;
use bb_core::j::{self, Json, Value};
use bb_core::near::{self, Messages, Near};
use bb_core::proto::{self, Done, TreeRef};
use bb_core::util::{size_text, tick_ms};
use netio::http::{Request, Response};
use netio::server::Wrap;
use netio::tls::{self, Identity, TlsError, Trust};
use netio::{Server, ServerConfig, Stream};
use plat::net::{IpAddr, NetError, NetErrorKind, NetResult, SocketAddr, TcpStream};
use plat::sync::{Condvar, Mutex};

use crate::config::{self, Config};
use crate::engine::Worker;
use crate::store::Store;

/// connections served at once at one address
const THREADS: usize = 12;
/// TLS's name for a message that does not belong there (RFC 8446 6.2)
const UNEXPECTED_MESSAGE: u8 = 10;
/// how long a stranger may take over the handshake, all of it -- and how many of them one
/// address may have open at a time: the other threads are there for the main machine
const LOGIN_MS: u64 = 5000;
const LOGINS_MAX: usize = THREADS - 4;
/// so many wrong logins from one address, and it is not listened to for BAD_MS
const BAD_MAX: u32 = 5;
const BAD_MS: u64 = 600_000;
/// the most one answer carries (bytes): blobs, and messages of a channel
const GET_MAX: usize = 48 << 20;
const READ_MAX: usize = 4 << 20;
/// the longest a read waits here for a message (seconds): what waits longer than the reader is
/// there keeps the messages from the relay
const WAIT_MAX: u32 = 4;
/// a channel is read here as long as its reader came back within this time (ms)
const READER_MS: u64 = 4000;
/// what waits for a reader at most (bytes): then the writer waits, up to FULL_MS -- a reader that
/// takes nothing for so long gets all of it from the relay
const CHANNEL_MAX: usize = 4 << 20;
const FULL_MS: u64 = 10_000;
const CHANNELS_MAX: usize = 64;
/// outputs nobody fetched for so long go to the relay, once the main machine has been quiet for
/// as long (ms)
const LEAVE_MS: u64 = 60_000;
/// ... and after an hour in any case: it may be connected and leave them (bb run --no-fetch)
const LEAVE_MAX_MS: u64 = 3_600_000;
/// the file in a job's folder that says its outputs lie here only
const LEFT: &str = "near";
/// what lies here unused goes after so many seconds, and sooner when nobody can connect any more
const UNUSED: i64 = 14 * 86_400;
const UNUSED_OFF: i64 = 86_400;

/// whether a job's outputs lie here only (its folder is `jd`): what says so stays until they are
/// at the relay or arrived
pub fn lies_here(jd: &str) -> bool {
    plat::file_exists(&plat::fs::join(jd, LEFT)) == 1
}

/// where it listens right now
#[derive(Clone, Default, PartialEq)]
pub struct Told {
    /// this machine's private addresses -- those it listens at, where it does
    pub lan: Vec<IpAddr>,
    pub port: u16,
    pub fp: String,
}

/// messages on their way to the main machine
struct Channel {
    st: Mutex<Waiting>,
    wake: Condvar,
}

#[derive(Default)]
struct Waiting {
    messages: VecDeque<(u64, Vec<u8>)>,
    bytes: usize,
    last: u64,
    /// reads that wait right now, and when one was here last (tick_ms)
    readers: u32,
    read_at: u64,
    /// everything goes to the relay from now on
    far: bool,
}

impl Waiting {
    fn read_here(&self) -> bool {
        !self.far && (self.readers > 0 || tick_ms().saturating_sub(self.read_at) < READER_MS)
    }
}

pub struct Direct {
    pub store: Store,
    /// for what the main machine did not take here
    far: Relay,
    channels: Mutex<BTreeMap<String, Arc<Channel>>>,
    /// the nonces of the orders that came this way, the newest last: the same order may come
    /// through the relay as well (the main machine did not hear that it had arrived)
    orders: Mutex<VecDeque<[u8; 24]>>,
    told: Mutex<Told>,
    /// when the main machine was here last (tick_ms; 0: never)
    heard: AtomicU64,
    /// the server is about to stop: nobody waits any more
    closing: AtomicBool,
    /// jobs whose outputs lie here only: since when (tick_ms), and what they are
    left: Mutex<BTreeMap<String, (u64, TreeRef)>>,
    /// the log said that they do not get to the relay
    stuck: AtomicBool,
    /// wrong logins: address, how many, until when they count (tick_ms)
    bad: Mutex<Vec<(IpAddr, u32, u64)>>,
}

impl Direct {
    pub fn new(dir: &str, relay: &Relay) -> Arc<Direct> {
        Arc::new(Direct {
            store: Store::new(plat::fs::join(dir, "direct")),
            far: relay.far(),
            channels: Mutex::new(BTreeMap::new()),
            orders: Mutex::new(VecDeque::new()),
            told: Mutex::new(Told::default()),
            heard: AtomicU64::new(0),
            closing: AtomicBool::new(false),
            left: Mutex::new(BTreeMap::new()),
            stuck: AtomicBool::new(false),
            bad: Mutex::new(Vec::new()),
        })
    }

    pub fn near(d: &Arc<Direct>, keep: bool) -> Box<dyn Near> {
        Box::new(Here { d: d.clone(), keep })
    }

    pub fn told(&self) -> Told {
        self.told.lock().clone()
    }

    /// whether an order that comes from the relay was done already
    pub fn ordered(&self, sealed: &[u8]) -> bool {
        sealed.get(..24).is_some_and(|n| self.orders.lock().iter().any(|o| o[..] == *n))
    }

    /// The outputs of a job were put here, not to the relay.
    pub fn leave(&self, dir: &str, job: &str, outputs: &TreeRef) {
        bb_core::util::put_file(&plat::fs::join(&config::job_dir(dir, job), LEFT), b"1");
        self.left.lock().insert(String::from(job), (tick_ms(), outputs.clone()));
    }

    /// they are at the relay now, or arrived
    fn settled(&self, dir: &str, job: &str) {
        plat::delete(&plat::fs::join(&config::job_dir(dir, job), LEFT));
        self.left.lock().remove(job);
    }

    // ------------------------------------------------------------- channels

    /// A message for the main machine -> None: it goes to the relay, as nobody reads it here.
    fn append(&self, name: &str, body: &[u8]) -> Option<RelayResult<u64>> {
        let c = self.channels.lock().get(name)?.clone();
        let mut st = c.st.lock();
        let end = tick_ms() + FULL_MS;
        while st.read_here() && st.bytes >= CHANNEL_MAX && tick_ms() < end && !self.closing.load(Relaxed) {
            st = c.wake.wait_timeout(st, Some(200)).0;
        }
        if !st.read_here() || st.bytes >= CHANNEL_MAX {
            return self.to_far(name, &mut st).err().map(Err);
        }
        st.last += 1;
        let seq = near::SEQ + st.last;
        st.bytes += body.len();
        st.messages.push_back((seq, body.to_vec()));
        drop(st);
        c.wake.notify_all();
        Some(Ok(seq))
    }

    /// The reader is gone: what it did not take goes to the relay, before anything that follows.
    fn to_far(&self, name: &str, st: &mut Waiting) -> RelayResult<()> {
        st.far = true;
        while let Some((_, m)) = st.messages.front() {
            self.far.ch_append(name, m)?;
            st.bytes -= m.len();
            st.messages.pop_front();
        }
        Ok(())
    }

    /// The main machine reads: what it has (up to `after`) goes, what came since is handed over.
    /// None: the channel goes through the relay now.
    fn read(&self, name: &str, after: u64, wait: u32) -> Option<Messages> {
        let c = {
            let mut all = self.channels.lock();
            if !all.contains_key(name) && all.len() >= CHANNELS_MAX {
                return None;
            }
            all.entry(String::from(name)).or_insert_with(|| Arc::new(Channel { st: Mutex::new(Waiting { read_at: tick_ms(), ..Waiting::default() }), wake: Condvar::new() })).clone()
        };
        let end = tick_ms() + wait.min(WAIT_MAX) as u64 * 1000;
        let mut st = c.st.lock();
        while !st.far && st.messages.front().is_some_and(|m| m.0 <= after) {
            let gone = st.messages.pop_front().map_or(0, |m| m.1.len());
            st.bytes -= gone;
        }
        // (a writer that waited for room goes on)
        c.wake.notify_all();
        st.readers += 1;
        while !st.far && st.messages.is_empty() && tick_ms() < end && !self.closing.load(Relaxed) {
            st = c.wake.wait_timeout(st, Some(end.saturating_sub(tick_ms()).min(250) as u32)).0;
        }
        st.readers -= 1;
        st.read_at = tick_ms();
        if st.far {
            return None;
        }
        let mut bytes = 0;
        let some = st.messages.iter().take_while(|m| {
            bytes += m.1.len();
            bytes == m.1.len() || bytes <= READ_MAX
        });
        Some(some.cloned().collect())
    }

    fn delete(&self, name: &str) {
        if let Some(c) = self.channels.lock().remove(name) {
            // (one that still writes to it, or waits for room, finds it given up)
            let mut st = c.st.lock();
            st.messages.clear();
            (st.bytes, st.far) = (0, true);
            c.wake.notify_all();
        }
    }

    /// what channels nobody reads here any more still hold goes to the relay; old ones go
    fn look_after(&self) {
        let all: Vec<(String, Arc<Channel>)> = self.channels.lock().iter().map(|(n, c)| (n.clone(), c.clone())).collect();
        for (name, c) in all {
            let mut st = c.st.lock();
            if st.read_here() {
                continue;
            }
            if !st.messages.is_empty() {
                // (the relay is away: tried again the next time)
                let _ = self.to_far(&name, &mut st);
            } else if tick_ms().saturating_sub(st.read_at) > BAD_MS {
                drop(st);
                self.channels.lock().remove(&name);
            }
        }
    }

    // ----------------------------------------------------------------- logins

    fn shut_out(&self, ip: &IpAddr) -> bool {
        let mut bad = self.bad.lock();
        bad.retain(|b| b.2 > tick_ms());
        bad.iter().any(|b| b.0 == *ip && b.1 >= BAD_MAX)
    }

    fn wrong(&self, ip: IpAddr) {
        let mut bad = self.bad.lock();
        match bad.iter_mut().find(|b| b.0 == ip) {
            Some(b) => {
                (b.1, b.2) = (b.1 + 1, tick_ms() + BAD_MS);
                if b.1 == BAD_MAX {
                    plat::log_warn("direct", &format!("{} tried to connect again and again and is not the main machine: it is not listened to for ten minutes", ip));
                }
            }
            None => {
                plat::log_warn("direct", &format!("{} tried to connect and is not the main machine: refused", ip));
                // (so many addresses at once are no accident: the oldest is forgotten)
                if bad.len() >= 256 {
                    bad.remove(0);
                }
                bad.push((ip, 1, tick_ms() + BAD_MS));
            }
        }
    }
}

/// Direct as a Relay's near side
struct Here {
    d: Arc<Direct>,
    keep: bool,
}

impl Near for Here {
    fn fork(&self) -> Box<dyn Near> {
        Direct::near(&self.d, self.keep)
    }
    fn has(&self, ids: &[[u8; 32]]) -> Option<Vec<bool>> {
        self.keep.then(|| self.d.store.has(ids))
    }
    fn put(&self, pack: &[u8]) -> Option<bool> {
        self.keep.then(|| self.d.store.put(pack))
    }
    fn get(&self, ids: &[[u8; 32]], on: &mut dyn FnMut(&[u8; 32], &[u8])) {
        self.d.store.get(ids, on);
    }
    fn append(&self, channel: &str, body: &[u8]) -> Option<RelayResult<u64>> {
        self.d.append(channel, body)
    }
    // (a worker reads its orders from the relay)
    fn read(&self, _: &str, _: u64, _: u32) -> Option<RelayResult<Messages>> {
        None
    }
    fn open(&self, _: &str) {}
    fn delete(&self, channel: &str) {
        self.d.delete(channel);
    }
    fn broken(&self) -> bool {
        false
    }
}

/// Where something for the main machine is uploaded to: here, when it said that it can connect
/// (`asked`) and this worker listens, else the relay -> and whether it is here.
pub fn way_back(w: &Worker, asked: bool) -> (Relay, bool) {
    if asked && w.direct.told.lock().port != 0 { (w.relay.far().with_near(Direct::near(&w.direct, true)), true) } else { (w.relay.fork(), false) }
}

// --------------------------------------------------------------------- the server

fn refuse(status: u16, why: &str) -> Response {
    Response::json(status, &j::obj([("message", j::s(why))]))
}

fn ids_of(body: &[u8]) -> Option<Vec<[u8; 32]>> {
    (body.len() % 32 == 0 && body.len() / 32 <= 8192).then(|| body.chunks_exact(32).filter_map(|c| c.try_into().ok()).collect())
}

/// an answer to the main machine: nobody else gets this far (login())
fn answer(w: &Arc<Worker>, inbox: &str, r: &Request) -> Response {
    let d = &w.direct;
    let last = d.heard.swap(tick_ms().max(1), Relaxed);
    if last == 0 || tick_ms().saturating_sub(last) > BAD_MS {
        plat::log_info("direct", &format!("the main machine is connected directly{}", r.peer.map_or(String::new(), |p| format!(" (from {})", p.ip))));
    }
    let bytes = |b: Vec<u8>| Response::bytes(200, "application/octet-stream", b);
    match (r.method.as_str(), r.path()) {
        ("GET", "/v1/info") => {
            let c = w.cfg.lock();
            Response::json(200, &j::obj([("relay_id", j::s(&c.id)), ("name", j::s(&c.name)), ("version", j::s(bb_core::VERSION)), ("protocol", j::n(bb_core::PROTOCOL as u64))]))
        }
        ("POST", "/v1/blobs/has") => match ids_of(&r.body) {
            Some(ids) => bytes(d.store.has(&ids).into_iter().map(u8::from).collect()),
            None => refuse(400, "no list of blobs"),
        },
        ("POST", "/v1/blobs/put") => {
            if d.store.put(&r.body) {
                Response::json(200, &j::obj([("ok", Value::Bool(true))]))
            } else {
                refuse(507, "no room for these here: the relay has to take them")
            }
        }
        ("POST", "/v1/blobs/get") => {
            let Some(ids) = ids_of(&r.body) else { return refuse(400, "no list of blobs") };
            let (mut out, mut here) = (Vec::new(), BTreeSet::new());
            d.store.get(&ids, &mut |id, blob| {
                if out.len() + blob.len() <= GET_MAX && here.insert(*id) {
                    pack_add(&mut out, id, blob);
                }
            });
            for id in ids.iter().filter(|id| !here.contains(*id)) {
                out.extend_from_slice(id);
                out.extend_from_slice(&u32::MAX.to_le_bytes());
            }
            bytes(out)
        }
        (method, path) => {
            let Some(name) = path.strip_prefix("/v1/ch/").filter(|n| n.len() <= 200) else { return refuse(404, "there is no such thing here") };
            match method {
                "POST" if name == inbox => take_order(w, inbox, &r.body),
                "GET" if name != inbox => {
                    let number = |key: &str| r.query(key).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
                    match d.read(name, number("after"), number("wait").min(WAIT_MAX as u64) as u32) {
                        Some(messages) => {
                            let mut out = Vec::new();
                            for (seq, m) in messages {
                                out.extend_from_slice(&seq.to_le_bytes());
                                out.extend_from_slice(&(m.len() as u32).to_le_bytes());
                                out.extend_from_slice(&m);
                            }
                            bytes(out)
                        }
                        None => refuse(409, "this channel goes through the relay"),
                    }
                }
                "DELETE" if name != inbox => {
                    d.delete(name);
                    Response::new(204)
                }
                _ => refuse(404, "there is no such thing here"),
            }
        }
    }
}

/// An order that came directly: done at once, and once -- the same bytes may come again, here or
/// through the relay (engine's inbox asks Direct::ordered).
fn take_order(w: &Arc<Worker>, inbox: &str, sealed: &[u8]) -> Response {
    if w.stopping() {
        return refuse(503, "this worker is about to stop");
    }
    let main = w.cfg.lock().main_id.clone();
    let order = crypt::open(&w.pair, &crypt::aad(&main, inbox), sealed).and_then(|p| j::parse(&p));
    let (Some(v), Some(nonce)) = (order, sealed.get(..24).and_then(|n| <[u8; 24]>::try_from(n).ok())) else { return refuse(400, "an order that does not open") };
    let known = {
        let mut o = w.direct.orders.lock();
        let known = o.contains(&nonce);
        if !known {
            o.push_back(nonce);
            if o.len() > 1024 {
                o.pop_front();
            }
        }
        known
    };
    if !known {
        crate::engine::order(w, &v);
    }
    Response::json(200, &j::obj([("seq", j::n(near::SEQ))]))
}

/// A connection that has until `end` (tick_ms) for its login, however it spreads its bytes (0: it
/// is in, and the server sets its times)
struct Stranger {
    tcp: TcpStream,
    end: Arc<AtomicU64>,
}

impl Stream for Stranger {
    fn read(&self, buf: &mut [u8]) -> NetResult<usize> {
        let end = self.end.load(Relaxed);
        if end != 0 {
            let left = end.saturating_sub(tick_ms());
            if left == 0 {
                return Err(NetError::new(NetErrorKind::TimedOut, 0));
            }
            self.tcp.set_read_timeout(Some(left as u32));
        }
        self.tcp.read(buf)
    }
    fn write_all(&self, buf: &[u8]) -> NetResult<()> {
        self.tcp.write_all(buf)
    }
    fn set_timeouts(&self, read_ms: Option<u32>, write_ms: Option<u32>) {
        self.tcp.set_timeouts(read_ms, write_ms);
    }
    fn shutdown(&self) {
        self.tcp.shutdown();
    }
    fn wait_readable(&self, ms: u32) -> bool {
        Stream::wait_readable(&self.tcp, ms)
    }
}

/// one of the handshakes that go on at a listener, by the address it comes from
struct Going<'a>(&'a Mutex<Vec<IpAddr>>, IpAddr);

impl<'a> Going<'a> {
    fn take(all: &'a Mutex<Vec<IpAddr>>, ip: IpAddr) -> Option<Going<'a>> {
        let mut g = all.lock();
        (g.iter().filter(|a| **a == ip).count() < LOGINS_MAX).then(|| {
            g.push(ip);
            Going(all, ip)
        })
    }
}

impl Drop for Going<'_> {
    fn drop(&mut self) {
        let mut g = self.0.lock();
        if let Some(i) = g.iter().position(|a| *a == self.1) {
            g.swap_remove(i);
        }
    }
}

/// The handshake: from a private address, and with the main machine's key.
fn login(d: &Arc<Direct>, id: &Identity, main: [u8; 32]) -> Wrap {
    let cfg = tls::ServerConfig { identity: id.clone(), client_auth: Some(Trust::Any), client_auth_optional: false };
    let (d, going) = (d.clone(), Mutex::new(Vec::new()));
    Arc::new(move |tcp: TcpStream| {
        let ip = tcp.peer_addr().ok()?.ip;
        if d.closing.load(Relaxed) || !near::usable(&ip) || d.shut_out(&ip) {
            return None;
        }
        let _going = Going::take(&going, ip)?;
        let end = Arc::new(AtomicU64::new(tick_ms() + LOGIN_MS));
        match tls::accept(Box::new(Stranger { tcp, end: end.clone() }), cfg.clone()) {
            // (that the other side holds the key of its certificate is what the handshake proved)
            Ok(s) if s.peer_certs().first().is_some_and(|c| crypto::ct_eq(&c.public_key, &main)) => {
                end.store(0, Relaxed);
                // (what somebody else at its address did wrong before is not held against it)
                d.bad.lock().retain(|b| b.0 != ip);
                Some((Box::new(s) as Box<dyn Stream>, None))
            }
            Ok(s) => {
                s.shutdown();
                d.wrong(ip);
                None
            }
            // (no certificate, or no TLS at all.  One that went away did nothing wrong, nor did one
            // that does not know this worker's certificate -- a main machine that looks for another
            // worker at this address, say: it ends the handshake with an alert in the clear, which
            // is an UNEXPECTED_MESSAGE here)
            Err(TlsError::Alert(a, _)) if a != UNEXPECTED_MESSAGE => {
                d.wrong(ip);
                None
            }
            Err(_) => None,
        }
    })
}

/// the server, one listener for each address
struct Listeners {
    id: Identity,
    port: u16,
    all: Vec<(IpAddr, Server)>,
}

impl Listeners {
    /// Listen at these addresses and no other: what is right already goes on.
    fn follow(&mut self, w: &Arc<Worker>, addrs: &[IpAddr], ports: &[u16]) {
        for (_, s) in self.all.extract_if(.., |(ip, _)| !addrs.contains(ip)) {
            s.stop();
        }
        let inbox = proto::inbox(&w.cfg.lock().id);
        let main = near::main_public(&w.pair);
        for ip in addrs {
            if self.all.iter().any(|(have, _)| have == ip) {
                continue;
            }
            // (all of them on one port: the first that is free at one of them)
            let one = [self.port];
            let ports = if self.port == 0 { ports } else { &one };
            for port in ports {
                let (w2, inbox) = (w.clone(), inbox.clone());
                let cfg = ServerConfig { threads: THREADS, max_body: bb_core::PACK_MAX + (1 << 20), idle_ms: 60_000, read_ms: 15_000, write_ms: 30_000, max_requests: 1_000_000 };
                if let Ok(s) = Server::start_with(&SocketAddr::new(*ip, *port), cfg, Arc::new(move |r| answer(&w2, &inbox, r)), Some(login(&w.direct, &self.id, main))) {
                    self.port = *port;
                    self.all.push((*ip, s));
                    break;
                }
            }
        }
    }

    fn stop(self) {
        for (_, s) in self.all {
            s.stop();
        }
    }
}

/// whether nothing here belongs to anything: no project, no job, no outputs to fetch
fn unused(w: &Worker) -> bool {
    let s = w.sched.lock();
    let jobs = !s.running.is_empty() || !s.queue.is_empty();
    drop(s);
    !jobs && w.direct.left.lock().is_empty() && config::workspaces(&w.dir).is_empty()
}

/// The owner removed projects while no worker runs here: what came for them goes with the last --
/// but not what a job still waits for, nor outputs nobody else has yet.
pub fn clear_idle(dir: &str) {
    let ended = |job: &str| plat::file_exists(&plat::fs::join(&config::job_dir(dir, job), "done.json")) == 1 && !lies_here(&config::job_dir(dir, job));
    if config::workspaces(dir).is_empty() && plat::fs::read_dir(&plat::fs::join(dir, "jobs")).unwrap_or_default().iter().all(|e| ended(&e.name)) {
        bb_core::util::remove_tree(&plat::fs::join(dir, "direct"));
    }
}

/// what its store may hold: half of the disk that is lent, within bounds
fn store_limit(c: &Config) -> u64 {
    let lent = c.disk + c.stores.iter().map(|s| s.disk).sum::<u64>();
    (lent / 2).clamp(256 << 20, 20 << 30)
}

/// The server, as long as the owner wants it, and what is done now and then -- until the engine
/// stops.
pub fn run(w: &Arc<Worker>) {
    let d = &w.direct;
    d.store.limit(store_limit(&w.cfg.lock()));
    d.store.open();
    for e in plat::fs::read_dir(&plat::fs::join(&w.dir, "jobs")).unwrap_or_default() {
        let jd = config::job_dir(&w.dir, &e.name);
        if lies_here(&jd)
            && let Some(done) = j::load::<Done>(&plat::fs::join(&jd, "done.json"))
        {
            d.left.lock().insert(e.name, (tick_ms(), done.artifacts));
        }
    }
    let mut server: Option<(Listeners, u32)> = None;
    let (mut next_look, mut next_tidy, mut next_left) = (0u64, tick_ms() + 60_000, tick_ms() + 10_000);
    let mut last = (false, 0u32);
    let mut said = false;
    while !w.stopping() {
        let t = tick_ms();
        let c = w.cfg.lock().clone();
        // (addresses come and go: a cable, a wireless network, a VPN)
        if t >= next_look || last != (c.direct, c.direct_port) {
            next_look = t + 15_000;
            last = (c.direct, c.direct_port);
            d.store.limit(store_limit(&c));
            let lan = near::lan_addrs();
            if let Some((s, _)) = server.take_if(|(_, port)| !c.direct || *port != c.direct_port) {
                *d.told.lock() = Told::default();
                d.closing.store(true, Relaxed);
                s.stop();
                d.closing.store(false, Relaxed);
                said = false;
                if !c.direct {
                    plat::log_info("direct", "the main machine cannot connect to this worker directly any more: everything goes through the relay");
                }
            }
            let mut now = Told { lan: lan.clone(), ..Told::default() };
            if c.direct {
                let ports: Vec<u16> = if c.direct_port != 0 { alloc::vec![c.direct_port as u16] } else { (near::PORT..near::PORT + near::PORTS).collect() };
                let (s, _) = server.get_or_insert_with(|| {
                    let key = crypto::ed25519::Keypair::from_seed(&plat::random_bytes());
                    (Listeners { id: near::certificate(key, "Build Balancer worker"), port: 0, all: Vec::new() }, c.direct_port)
                });
                s.follow(w, &lan, &ports);
                if !s.all.is_empty() {
                    now = Told { lan: s.all.iter().map(|a| a.0).collect(), port: s.port, fp: crypto::hex(&crypto::sha256(&s.id.chain[0])) };
                } else if !said {
                    said = true;
                    plat::log_warn("direct", &if lan.is_empty() { String::from("this machine has no address in a private network: the main machine reaches it through the relay only") } else { format!("no port to listen on ({}{} is taken): the main machine reaches this worker through the relay; tried again every 15 seconds", ports[0], if ports.len() > 1 { " and the next ones" } else { "" }) });
                }
            }
            let before = core::mem::replace(&mut *d.told.lock(), now.clone());
            if before != now {
                if now.port != 0 {
                    let at: Vec<String> = now.lan.iter().map(|a| format!("{}", a)).collect();
                    plat::log_info("direct", &format!("the main machine may connect to this worker directly: port {}/tcp at {} (this system's firewall has to let it in; bb-worker config --direct no stops it)", now.port, at.join(", ")));
                }
                w.touch();
            }
        }
        d.look_after();
        if t >= next_left {
            next_left = t + 10_000;
            bring_left(w);
            // (the owner removed every project here: nothing of them stays in the store either)
            if d.store.used().is_some_and(|u| bb_core::util::now() - u > 600) && unused(w) {
                d.store.clear();
            }
        }
        if t >= next_tidy {
            next_tidy = t + 3_600_000;
            d.store.tidy(if c.direct { UNUSED } else { UNUSED_OFF });
        }
        plat::sleep_ms(500);
    }
    *d.told.lock() = Told::default();
    d.closing.store(true, Relaxed);
    if let Some((s, _)) = server {
        s.stop();
    }
    d.look_after();
    d.store.tidy(UNUSED);
}

// ----------------------------------------------------- what the relay needs after all

const GONE: &str = "not all of it is here any more";

/// one tree at a time goes to the relay
static BRINGS: Mutex<()> = Mutex::new(());
static BUSY: AtomicBool = AtomicBool::new(false);

/// outputs the main machine did not fetch: to the relay, on a thread of its own
fn bring_left(w: &Arc<Worker>) {
    let d = &w.direct;
    let quiet = tick_ms().saturating_sub(d.heard.load(Relaxed)) > LEAVE_MS || d.heard.load(Relaxed) == 0;
    let due: Vec<(String, TreeRef)> = d.left.lock().iter().filter(|(_, l)| tick_ms().saturating_sub(l.0) > if quiet { LEAVE_MS } else { LEAVE_MAX_MS }).map(|(j, l)| (j.clone(), l.1.clone())).collect();
    if due.is_empty() || BUSY.swap(true, Relaxed) {
        return;
    }
    let w = w.clone();
    let task = Box::new(move || {
        for (job, outputs) in due {
            match bring(&w, &outputs) {
                Ok(bytes) => {
                    w.direct.settled(&w.dir, &job);
                    w.direct.stuck.store(false, Relaxed);
                    plat::log_info("direct", &format!("{}: its outputs were not fetched directly, so they are at the relay now ({} sent)", job, size_text(bytes)));
                }
                Err(e) if e == GONE => {
                    w.direct.settled(&w.dir, &job);
                    plat::log_warn("direct", &format!("{}: its outputs never got to the relay, and {}", job, e));
                }
                Err(e) => {
                    // (said once, tried again after a minute)
                    if !w.direct.stuck.swap(true, Relaxed) {
                        plat::log_warn("direct", &format!("{}: its outputs are not at the relay yet: {}", job, e));
                    }
                    w.direct.left.lock().insert(job, (tick_ms(), outputs));
                }
            }
        }
        BUSY.store(false, Relaxed);
    });
    if plat::thread_spawn(0, task).is_none() {
        BUSY.store(false, Relaxed);
    }
}

/// the ids of a tree's blobs: those of its own text, and those of its files
fn ids(w: &Worker, r: &TreeRef) -> Result<(Vec<[u8; 32]>, BTreeSet<[u8; 32]>), String> {
    let text = r.chunks.iter().filter_map(|c| crypt::key32(c)).collect();
    let tree = bb_sync::fetch_tree(&w.relay.fork(), &w.data, r)?;
    Ok((text, tree.files.iter().flat_map(|f| f.chunks.iter().copied()).collect()))
}

/// Bring a tree from the store to the relay -> the bytes sent.  Its text goes first: the main
/// machine reads there what else has to come.
fn bring(w: &Worker, r: &TreeRef) -> Result<u64, String> {
    let _one = BRINGS.lock();
    let far = w.relay.far();
    let (text, files) = ids(w, r)?;
    let mut sent = 0;
    for part in core::iter::once(text).chain(files.into_iter().collect::<Vec<_>>().chunks(4096).map(Vec::from)) {
        let has = far.blobs_has(&part)?;
        let want: Vec<[u8; 32]> = part.into_iter().zip(has).filter(|(_, h)| !h).map(|(id, _)| id).collect();
        let (mut pack, mut found, mut failed) = (Vec::new(), 0, None);
        w.direct.store.get(&want, &mut |id, blob| {
            found += 1;
            if failed.is_some() || w.stopping() {
                return;
            }
            if !pack.is_empty() && pack.len() + blob.len() > bb_core::CHUNK {
                sent += pack.len() as u64;
                failed = far.blobs_put(&pack).err();
                pack.clear();
            }
            pack_add(&mut pack, id, blob);
        });
        if w.stopping() {
            return Err(String::from("this worker stops"));
        }
        if failed.is_none() && !pack.is_empty() {
            sent += pack.len() as u64;
            failed = far.blobs_put(&pack).err();
        }
        if let Some(e) = failed {
            return Err(e.into());
        }
        if found < want.len() {
            return Err(String::from(GONE));
        }
    }
    Ok(sent)
}

/// ORDER_BLOBS: the main machine cannot fetch something here and wants it at the relay, or it has
/// it now.
pub fn order(w: &Arc<Worker>, v: &Value) {
    let Some(tree) = v.get("tree").and_then(TreeRef::from_json) else { return };
    let (push, job) = (j::str_of(v, "op") == "push", String::from(j::str_of(v, "job")));
    let w = w.clone();
    let task = Box::new(move || {
        if !push {
            release(&w, &tree);
        } else if let Err(e) = bring(&w, &tree) {
            return plat::log_warn("direct", &format!("the main machine wants {} at the relay, and they did not get there: {}", if job.is_empty() { "files" } else { "a job's outputs" }, e));
        }
        if bb_core::util::id_ok(&job) {
            w.direct.settled(&w.dir, &job);
        }
    });
    if plat::thread_spawn(0, task).is_none() {
        plat::log_warn("direct", "an order for what lies here was dropped: no thread for it");
    }
}

/// a tree arrived where it was to go: its blobs may make room for others
pub fn release(w: &Worker, tree: &TreeRef) {
    if let Ok((text, files)) = ids(w, tree) {
        w.direct.store.release(&text.into_iter().chain(files).collect::<Vec<_>>());
    }
}
