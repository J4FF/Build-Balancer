// client -- the relay's interface from a program's side
//
//   Relay::open(addr, fingerprint, device id, token)   a client for one relay; https pinned to the
//                                relay's certificate (its SHA-256), http only when the address says so
//   Relay::probe(addr)           the relay's info and the certificate it shows, before anything is
//                                trusted (a worker's first contact; the pairing then proves it)
//   info / claim / devices / device_add / device_remove
//   pair_open / pair_put / pair_get                    the two messages of a pairing
//   status_put                   a worker's sealed status
//   ch_open / ch_append / ch_read / ch_delete          channels: sealed messages in order, long polls
//   blobs_has / blobs_put / blobs_get                  content by id, in packs
//   with_near                    something nearer is asked first (near.rs): what goes over the
//                                last two lines then stays in the local network where it can
//   direct                       a client for a worker's own server there
//
// The way to the relay goes through the proxy the environment names (HTTPS_PROXY, NO_PROXY: see
// netio::proxy), as a tunnel: the certificate is the relay's and pinned there, too.  The way to a
// worker's own server never does.
//
// One Relay holds one kept-alive connection behind a lock; a thread that waits in a long poll
// takes its own with fork().  Every call is blocking with timeouts.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;

use netio::client::{Connector, Session};
use netio::tls::{self, ClientConfig, Identity, Trust};
use netio::{Client, Headers, HttpError, Proxy, Stream, Url};
use plat::net::{SocketAddr, TcpStream};
use plat::sync::Mutex;

use crate::j::{self, Json, Value};
use crate::near::Near;
use crate::proto::{Device, RelayInfo};

/// why a call failed: `status` is the relay's answer (0: it was not reached)
#[derive(Debug, Clone)]
pub struct RelayError {
    pub status: u16,
    pub text: String,
}

impl fmt::Display for RelayError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.status == 0 { write!(f, "relay not reachable: {}", self.text) } else { write!(f, "relay answers {}: {}", self.status, self.text) }
    }
}

impl From<RelayError> for String {
    fn from(e: RelayError) -> String {
        format!("{}", e)
    }
}

pub type RelayResult<T> = Result<T, RelayError>;

fn fail<T>(status: u16, text: impl Into<String>) -> RelayResult<T> {
    Err(RelayError { status, text: text.into() })
}

/// An address as people type it ("relay.example.org", "10.0.0.5:7700", "https://host:port",
/// "http://127.0.0.1:7700") -> "scheme://host:port".  https unless http is spelled out.
/// What to tell someone whose first contact with a relay failed: a relay that runs behind a
/// closed port looks healthy on the server and is not there for anyone else.
pub fn unreachable_text(addr: &str, detail: &str) -> String {
    let shown = addr.trim_start_matches("https://").trim_end_matches('/');
    let port = shown.rsplit_once(':').and_then(|(_, p)| p.parse::<u16>().ok()).unwrap_or(crate::DEFAULT_PORT);
    format!(
        "the relay at {shown} cannot be reached ({detail}).  Check, in this order:\n  1. Does it run?  On the server: bb-relay service status\n  2. Is TCP port {port} open in the server's firewall?  With ufw: sudo ufw allow {port}/tcp\n  3. At a hoster: is port {port} open in its firewall (security group) as well?\n  4. Is {shown} the address this machine reaches the server by?"
    )
}

pub fn normalize_addr(addr: &str) -> Option<String> {
    let a = addr.trim().trim_end_matches('/');
    let (scheme, rest) = match a.split_once("://") {
        Some((s, r)) => (s.to_ascii_lowercase(), r),
        None => (String::from("https"), a),
    };
    if scheme != "http" && scheme != "https" || rest.is_empty() || rest.contains(['/', '@', ' ', '?', '#']) {
        return None;
    }
    let (host, port) = if let Some(r) = rest.strip_prefix('[') {
        let (h, p) = r.split_once(']')?;
        (format!("[{}]", h), p.strip_prefix(':'))
    } else if rest.matches(':').count() == 1 {
        let (h, p) = rest.split_once(':')?;
        (String::from(h), Some(p))
    } else if rest.contains(':') {
        (format!("[{}]", rest), None) // a bare IPv6 address
    } else {
        (String::from(rest), None)
    };
    let port: u16 = match port {
        Some(p) => p.parse().ok()?,
        None => crate::DEFAULT_PORT,
    };
    Some(format!("{}://{}:{}", scheme, host, port))
}

/// the TLS layer: exactly the pinned certificate, or any (to learn it); the certificate seen
/// lands in `seen`.  `who`: this side's own certificate, where the other one asks for it
fn connector(pin: Option<[u8; 32]>, who: Option<Identity>, seen: Arc<Mutex<Option<[u8; 32]>>>) -> Connector {
    Arc::new(move |_url: &Url, tcp: TcpStream| {
        let _ = tcp.set_nodelay(true);
        let trust = match pin {
            Some(p) => Trust::Pinned(alloc::vec![p]),
            None => Trust::Any,
        };
        // a pinned certificate needs no name: the relay is whoever holds its key
        let cfg = ClientConfig { identity: who.clone(), ..ClientConfig::new(trust, "") };
        let s = tls::connect(Box::new(tcp), cfg).map_err(|e| HttpError::Tls(format!("{}", e)))?;
        if let Some(c) = s.peer_certs().first() {
            *seen.lock() = Some(crypto::sha256(&c.der));
        }
        Ok(Box::new(s) as Box<dyn Stream>)
    })
}

pub struct Relay {
    base: Url,
    pin: Option<[u8; 32]>,
    auth: String,
    session: Mutex<Kept>,
    seen: Arc<Mutex<Option<[u8; 32]>>>,
    /// a worker's own server: how this side signs in there
    who: Option<Identity>,
    /// the proxy in between ("host:port", without its credentials), for what an error says
    via: Option<String>,
    near: Option<Box<dyn Near>>,
}

/// the kept-alive connection, and when it was last used (tick_ms)
struct Kept {
    client: Client,
    session: Session,
    used: u64,
}

/// A connection that rested this long (ms) is not used again.  The relay closes one after 20 s
/// without a request, and what was sent into it then is lost; a message is not sent twice, since
/// it may have arrived.  (One rests while the files of a job go directly to the worker, say.)
const REST_MS: u64 = 10_000;

/// how long a worker's server in the same network may take for the connection, and for any read
/// or write (ms): the relay is there as well, so nobody waits long
const NEAR_CONNECT_MS: u32 = 500;
const NEAR_TIMEOUT_MS: u32 = 15_000;

impl Relay {
    /// A client for the relay at `addr`.  `fingerprint`: hex of the SHA-256 of its certificate
    /// ("" only for http).  `device` and `token`: who is asking ("" for the calls anyone may make).
    pub fn open(addr: &str, fingerprint: &str, device: &str, token: &str) -> Result<Relay, String> {
        let norm = normalize_addr(addr).ok_or_else(|| format!("{} is not a relay address (host:port)", addr))?;
        let base = Url::parse(&format!("{}/", norm)).ok_or_else(|| format!("{} is not a relay address", addr))?;
        let pin = match (base.is_https(), fingerprint.is_empty()) {
            (true, true) => return Err(String::from("an https relay needs its certificate fingerprint")),
            (true, false) => Some(crate::crypt::key32(fingerprint).ok_or("the relay's fingerprint is damaged")?),
            (false, _) => None,
        };
        let auth = if device.is_empty() { String::new() } else { format!("{}.{}", device, token) };
        Ok(Relay::build(base, pin, auth, false, None))
    }

    /// A client for the server a worker runs in the same network (WorkerStatus::direct_port):
    /// its certificate is pinned, `who` signs this machine in (near::main_identity).
    pub fn direct(addr: &SocketAddr, fingerprint: &str, who: Identity) -> Option<Relay> {
        let base = Url::parse(&format!("https://{}/", addr))?;
        Some(Relay::build(base, Some(crate::crypt::key32(fingerprint)?), String::new(), false, Some(who)))
    }

    /// this client, with something nearer that is asked before the relay
    pub fn with_near(mut self, near: Box<dyn Near>) -> Relay {
        self.near = Some(near);
        self
    }

    /// another client for the relay itself, whatever is nearer
    pub fn far(&self) -> Relay {
        Relay::build(self.base.clone(), self.pin, self.auth.clone(), false, self.who.clone())
    }

    /// whether something nearer was there and is no more: the relay does everything since then
    pub fn near_broken(&self) -> bool {
        self.near.as_ref().is_some_and(|n| n.broken())
    }

    fn build(base: Url, pin: Option<[u8; 32]>, auth: String, learn: bool, who: Option<Identity>) -> Relay {
        let seen = Arc::new(Mutex::new(None));
        let mut client = Client::new();
        if base.is_https() {
            client = client.with_connector(connector(if learn { None } else { pin }, who.clone(), seen.clone()));
        }
        (client.connect_ms, client.timeout_ms) = if who.is_some() { (NEAR_CONNECT_MS, NEAR_TIMEOUT_MS) } else { (8000, 90_000) };
        client.max_body = 96 << 20;
        client.user_agent = format!("build-balancer/{}", crate::VERSION);
        // (a worker's own server is in this network: a proxy would not find it)
        let proxy = if who.is_none() { Proxy::from_env() } else { None };
        let via = proxy.as_ref().and_then(|p| p.for_url(&base)).map(|e| e.key());
        if let Some(p) = proxy {
            client = client.with_proxy(p);
        }
        let kept = Kept { session: Session::new(client.clone(), base.clone()), client, used: 0 };
        Relay { session: Mutex::new(kept), base, pin, auth, seen, who, via, near: None }
    }

    /// The relay's info for a first contact (setup, pairing).  A relay that does not answer
    /// there is mostly a closed port, and the error says what to look at.
    pub fn first_info(&self) -> Result<RelayInfo, String> {
        self.info().map_err(|e| if e.status == 0 { unreachable_text(&self.address(), &e.text) } else { format!("{}", e) })
    }

    /// The relay's info and the certificate it shows (hex; "" over http), without trusting it:
    /// what comes back is a claim until a pairing or a setup key confirms the fingerprint.
    pub fn probe(addr: &str) -> Result<(RelayInfo, String), String> {
        let norm = normalize_addr(addr).ok_or_else(|| format!("{} is not a relay address (host:port)", addr))?;
        let base = Url::parse(&format!("{}/", norm)).ok_or_else(|| format!("{} is not a relay address", addr))?;
        let r = Relay::build(base, None, String::new(), true, None);
        let info = r.first_info()?;
        let fp = r.seen.lock().map(|d| crypto::hex(&d)).unwrap_or_default();
        Ok((info, fp))
    }

    /// another client for the same relay and device, with a connection of its own
    pub fn fork(&self) -> Relay {
        Relay { near: self.near.as_ref().map(|n| n.fork()), ..self.far() }
    }

    /// "https://host:port".  The port is always there: a scheme's own one (443, 80) is left out
    /// by origin(), and normalize_addr() takes an address without a port for one with 7700.
    pub fn address(&self) -> String {
        format!("{}://{}", self.base.scheme, self.base.authority())
    }

    fn call(&self, method: &str, target: &str, json: bool, body: &[u8]) -> RelayResult<Vec<u8>> {
        let mut h = Headers::new();
        if !self.auth.is_empty() {
            h.set("Authorization", &format!("Bearer {}", self.auth));
        }
        if !body.is_empty() {
            h.set("Content-Type", if json { "application/json" } else { "application/octet-stream" });
        }
        let mut kept = self.session.lock();
        if crate::util::tick_ms().saturating_sub(kept.used) > REST_MS {
            kept.session = Session::new(kept.client.clone(), self.base.clone());
        }
        let r = kept.session.request(method, target, &h, body, 96 << 20);
        kept.used = crate::util::tick_ms();
        drop(kept);
        let r = match r {
            Ok(r) => r,
            Err(e) => {
                return fail(0, match &self.via {
                    Some(p) => format!("through the proxy {}: {}", p, e),
                    None => format!("{}", e),
                })
            }
        };
        if (200..300).contains(&r.status) {
            return Ok(r.body_bytes().to_vec());
        }
        let text = j::parse(r.body_bytes()).map(|v| String::from(j::str_of(&v, "message"))).filter(|m| !m.is_empty()).unwrap_or_else(|| String::from(netio::http::reason(r.status)));
        fail(r.status, text)
    }

    /// `call` for a blob transfer, which may be sent twice: blobs are addressed by their content.  The relay closes
    /// a kept connection after 30 s without a request or after 1000 requests; the HTTP client then finds the
    /// connection closed and does not resend a POST (it reports "malformed HTTP answer").  So a transfer that
    /// failed before any answer (status 0) is sent once more, on a fresh connection.
    fn call_blobs(&self, target: &str, body: &[u8]) -> RelayResult<Vec<u8>> {
        match self.call("POST", target, false, body) {
            Err(e) if e.status == 0 => self.call("POST", target, false, body),
            r => r,
        }
    }

    fn call_json(&self, method: &str, target: &str, body: Option<&Value>) -> RelayResult<Value> {
        let text = body.map(j::text).unwrap_or_default();
        let b = self.call(method, target, true, text.as_bytes())?;
        if b.is_empty() {
            return Ok(Value::Null);
        }
        j::parse(&b).ok_or(RelayError { status: 0, text: String::from("the answer is not JSON") })
    }

    pub fn info(&self) -> RelayResult<RelayInfo> {
        let v = self.call_json("GET", "/v1/info", None)?;
        let info = RelayInfo::from_json(&v).filter(|i| !i.relay_id.is_empty()).ok_or(RelayError { status: 0, text: String::from("this is not a Build Balancer relay") })?;
        if info.protocol != crate::PROTOCOL {
            return fail(0, format!("the relay speaks protocol {}, this program {}: update the older one", info.protocol, crate::PROTOCOL));
        }
        Ok(info)
    }

    /// take a fresh relay with its setup token: this device becomes its main machine -> its access token
    pub fn claim(&self, setup_token: &str, id: &str, name: &str) -> RelayResult<String> {
        let v = self.call_json("POST", "/v1/claim", Some(&j::obj([("setup", j::s(setup_token)), ("id", j::s(id)), ("name", j::s(name))])))?;
        Ok(String::from(j::str_of(&v, "token")))
    }

    /// the admitted devices, and the relay's clock (their last_seen compares against it, not
    /// against this machine's)
    pub fn devices(&self) -> RelayResult<(Vec<Device>, i64)> {
        let v = self.call_json("GET", "/v1/devices", None)?;
        Ok((j::from_list(v.get("devices").unwrap_or(&Value::Null)), v.get("time").and_then(Value::as_i64).unwrap_or(0)))
    }

    pub fn device_add(&self, d: &Device) -> RelayResult<()> {
        self.call_json("POST", "/v1/devices", Some(&d.to_json())).map(|_| ())
    }

    pub fn device_remove(&self, id: &str) -> RelayResult<()> {
        self.call("DELETE", &format!("/v1/devices/{}", id), false, &[]).map(|_| ())
    }

    /// (main machine) open a pairing slot for `ttl` seconds
    pub fn pair_open(&self, slot: &str, ttl: u32) -> RelayResult<()> {
        self.call_json("POST", &format!("/v1/pair/{}/open", slot), Some(&j::obj([("ttl", j::n(ttl as u64))]))).map(|_| ())
    }

    /// leave a pairing message: `from` is "worker" or "main"
    pub fn pair_put(&self, slot: &str, from: &str, body: &[u8]) -> RelayResult<()> {
        self.call("POST", &format!("/v1/pair/{}/{}", slot, from), false, body).map(|_| ())
    }

    /// the pairing message `from` left, waiting up to `wait` seconds (None: not there yet)
    pub fn pair_get(&self, slot: &str, from: &str, wait: u32) -> RelayResult<Option<Vec<u8>>> {
        let b = self.call("GET", &format!("/v1/pair/{}/{}?wait={}", slot, from, wait), false, &[])?;
        Ok((!b.is_empty()).then_some(b))
    }

    pub fn status_put(&self, sealed: &[u8]) -> RelayResult<()> {
        self.call("PUT", "/v1/status", false, sealed).map(|_| ())
    }

    /// add a message to a channel -> its number
    pub fn ch_append(&self, channel: &str, body: &[u8]) -> RelayResult<u64> {
        if let Some(r) = self.near.as_ref().and_then(|n| n.append(channel, body)) {
            return r;
        }
        let b = self.call("POST", &format!("/v1/ch/{}", channel), false, body)?;
        Ok(j::parse(&b).map(|v| j::u64_of(&v, "seq")).unwrap_or(0))
    }

    /// the messages of a channel after number `after` (in order), waiting up to `wait` seconds
    /// for the first
    pub fn ch_read(&self, channel: &str, after: u64, wait: u32) -> RelayResult<Vec<(u64, Vec<u8>)>> {
        if let Some(r) = self.near.as_ref().and_then(|n| n.read(channel, after, wait)) {
            return r;
        }
        let b = self.call("GET", &format!("/v1/ch/{}?after={}&wait={}", channel, after, wait), false, &[])?;
        let mut out = Vec::new();
        let mut p = 0;
        while p + 12 <= b.len() {
            let seq = u64::from_le_bytes(b[p..p + 8].try_into().unwrap_or([0; 8]));
            let len = u32::from_le_bytes(b[p + 8..p + 12].try_into().unwrap_or([0; 4])) as usize;
            p += 12;
            if p + len > b.len() {
                return fail(0, "a channel answer is cut short");
            }
            out.push((seq, b[p..p + len].to_vec()));
            p += len;
        }
        Ok(out)
    }

    /// Empty a channel this side is about to read: what an earlier reader left there is not this
    /// one's.  (Before the other side is asked to write to it: near.rs keeps what comes then.)
    pub fn ch_open(&self, channel: &str) -> RelayResult<()> {
        let r = self.ch_delete(channel);
        if let Some(n) = &self.near {
            n.open(channel);
        }
        r
    }

    pub fn ch_delete(&self, channel: &str) -> RelayResult<()> {
        if let Some(n) = &self.near {
            n.delete(channel);
        }
        self.call("DELETE", &format!("/v1/ch/{}", channel), false, &[]).map(|_| ())
    }

    /// which of these blobs the relay has (asking marks them as in use)
    pub fn blobs_has(&self, ids: &[[u8; 32]]) -> RelayResult<Vec<bool>> {
        match self.near.as_ref().and_then(|n| n.has(ids)) {
            Some(has) => Ok(has),
            None => self.far_has(ids),
        }
    }

    fn far_has(&self, ids: &[[u8; 32]]) -> RelayResult<Vec<bool>> {
        let mut out = Vec::with_capacity(ids.len());
        for part in ids.chunks(8192) {
            let b = self.call_blobs("/v1/blobs/has", part.as_flattened())?;
            if b.len() != part.len() {
                return fail(0, "a blob answer has the wrong length");
            }
            out.extend(b.iter().map(|x| *x != 0));
        }
        Ok(out)
    }

    /// upload a pack made with pack_add
    pub fn blobs_put(&self, pack: &[u8]) -> RelayResult<()> {
        match self.near.as_ref().and_then(|n| n.put(pack)) {
            None => return self.far_put(pack),
            Some(true) => return Ok(()),
            Some(false) => {}
        }
        // (what is in the pack was missing where it was to go, not at the relay)
        let blobs = crate::proto::live_tiles(pack).ok_or(RelayError { status: 0, text: String::from("a pack of blobs is damaged") })?;
        let ids: Vec<[u8; 32]> = blobs.iter().map(|b| b.0).collect();
        let mut rest = Vec::new();
        for ((id, blob), has) in blobs.iter().zip(self.far_has(&ids)?) {
            if !has {
                pack_add(&mut rest, id, blob);
            }
        }
        if rest.is_empty() { Ok(()) } else { self.far_put(&rest) }
    }

    fn far_put(&self, pack: &[u8]) -> RelayResult<()> {
        self.call_blobs("/v1/blobs/put", pack).map(|_| ())
    }

    /// fetch blobs; `on` gets each id with its bytes, None for one the relay does not have.
    /// The caller keeps a request below PACK_MAX of content.
    pub fn blobs_get(&self, ids: &[[u8; 32]], on: &mut dyn FnMut(&[u8; 32], Option<&[u8]>)) -> RelayResult<()> {
        let Some(n) = &self.near else { return self.far_get(ids, on) };
        let mut here: alloc::collections::BTreeSet<[u8; 32]> = alloc::collections::BTreeSet::new();
        n.get(ids, &mut |id, blob| {
            if here.insert(*id) {
                on(id, Some(blob));
            }
        });
        let rest: Vec<[u8; 32]> = ids.iter().filter(|id| !here.contains(*id)).copied().collect();
        self.far_get(&rest, on)
    }

    fn far_get(&self, ids: &[[u8; 32]], on: &mut dyn FnMut(&[u8; 32], Option<&[u8]>)) -> RelayResult<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let b = self.call_blobs("/v1/blobs/get", ids.as_flattened())?;
        let mut answered: alloc::collections::BTreeSet<[u8; 32]> = alloc::collections::BTreeSet::new();
        let mut p = 0;
        while p + 36 <= b.len() {
            let id: [u8; 32] = b[p..p + 32].try_into().unwrap_or([0; 32]);
            let len = u32::from_le_bytes(b[p + 32..p + 36].try_into().unwrap_or([0; 4]));
            p += 36;
            answered.insert(id);
            if len == u32::MAX {
                on(&id, None);
                continue;
            }
            let len = len as usize;
            if p + len > b.len() {
                return fail(0, "a blob answer is cut short");
            }
            on(&id, Some(&b[p..p + len]));
            p += len;
        }
        // an answer that leaves an id out, or ends in half a record, is no answer
        if p != b.len() || ids.iter().any(|id| !answered.contains(id)) {
            return fail(0, "a blob answer does not hold every blob that was asked for");
        }
        Ok(())
    }

    pub fn stats(&self) -> RelayResult<Value> {
        self.call_json("GET", "/v1/stats", None)
    }
}

/// add a blob to a pack: id, length, bytes
pub fn pack_add(pack: &mut Vec<u8>, id: &[u8; 32], blob: &[u8]) {
    pack.extend_from_slice(id);
    pack.extend_from_slice(&(blob.len() as u32).to_le_bytes());
    pack.extend_from_slice(blob);
}
