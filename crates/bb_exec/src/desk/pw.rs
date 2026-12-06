// pw -- the pictures of a PipeWire video stream (GNOME's screen cast), taken by speaking
// PipeWire's own protocol: no library of it is needed
//
//   start(node) -> Capture      a node of our own with one video input port, linked to the
//                               stream's node `node`; a thread of its own serves it
//   Capture::latest(ms) -> Grab the newest picture (waiting for the first one `ms` at most)
//
// The way of a picture (PipeWire 0.3.x and 1.x, the native protocol, version 3 messages):
//   1. Core.Hello, Client.UpdateProperties, Core.CreateObject("client-node", ClientNode v4) with
//      the props of a video capture stream, ClientNode.Update / PortUpdate (an input port: its
//      EnumFormat -- raw video, 32-bit RGB in any order, no modifier, so the picture comes in
//      shared memory, never in graphics memory -- and its IO param), SetActive.
//   2. The server answers with Core.BoundId (our node's id), Core.AddMem (memfds), and
//      ClientNode.Transport (our eventfd, our activation record), SetActivation (the records
//      of the nodes we wake when done), PortSetParam(Format), PortUseBuffers (the stream's
//      buffers: metas, then a spa_chunk per data, in a block; the data in a memfd of its own),
//      PortSetIO(Buffers) (the spa_io_buffers both ends share), Command(Start).
//   3. Once our id is known, Core.CreateObject("link-factory", Link) links the stream's output
//      to our input (no session manager needed; the link goes with our connection).
//   4. Each cycle the stream's driver wakes our eventfd: if io.status is HAVE_DATA, buffer
//      io.buffer_id holds a picture (its chunk: offset, size, stride); it is copied, given back
//      at once (io.buffer_id = it, io.status = NEED_DATA), our record is marked finished, and
//      every node of SetActivation is counted down -- the one that reaches 0 is woken, if it
//      waits to be (NOT_TRIGGERED -> TRIGGERED, as PipeWire's own nodes do it).
// The records' first words (status, state[0].pending, the times) are the same in every
// version: the server treats a client that sets no version of its own as of the first kind.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use plat::sync::Mutex;

use super::unix::{self, Fd, Map};
use crate::screen::Grab;

// the pod types (spa/utils/type.h)
const T_NONE: u32 = 1;
const T_BOOL: u32 = 2;
const T_ID: u32 = 3;
const T_INT: u32 = 4;
const T_LONG: u32 = 5;
const T_STRING: u32 = 8;
const T_RECT: u32 = 10;
const T_FRACTION: u32 = 11;
const T_STRUCT: u32 = 14;
const T_OBJECT: u32 = 15;
const T_FD: u32 = 18;
const T_CHOICE: u32 = 19;
const OBJ_FORMAT: u32 = 0x40003;
const OBJ_PARAM_IO: u32 = 0x40006;
// params, format keys, video formats
const PARAM_ENUM_FORMAT: u32 = 3;
const PARAM_FORMAT: u32 = 4;
const PARAM_BUFFERS: u32 = 5;
const PARAM_META: u32 = 6;
const PARAM_IO: u32 = 7;
const KEY_MEDIA_TYPE: u32 = 1;
const KEY_MEDIA_SUBTYPE: u32 = 2;
const KEY_VIDEO_FORMAT: u32 = 0x20001;
const KEY_VIDEO_SIZE: u32 = 0x20003;
const KEY_VIDEO_FRAMERATE: u32 = 0x20004;
const MEDIA_VIDEO: u32 = 2;
const SUBTYPE_RAW: u32 = 1;
const FMT_RGBX: u32 = 7;
const FMT_BGRX: u32 = 8;
const FMT_XRGB: u32 = 9;
const FMT_XBGR: u32 = 10;
const FMT_RGBA: u32 = 11;
const FMT_BGRA: u32 = 12;
const FMT_ARGB: u32 = 13;
const FMT_ABGR: u32 = 14;
const IO_BUFFERS: u32 = 1;
const DATA_MEMPTR: u32 = 1;
const DATA_MEMFD: u32 = 2;
const DATA_MEMID: u32 = 4;
const STATUS_NEED_DATA: u32 = 1;
const STATUS_HAVE_DATA: u32 = 2;
const CHUNK_CORRUPTED: u32 = 1;
const INVALID: u32 = u32::MAX;
// the activation record (src/pipewire/private.h): status, then state[0] {status, required,
// pending}, then the times
const ACT_STATUS: usize = 0;
const ACT_STATE_STATUS: usize = 8;
const ACT_STATE_PENDING: usize = 16;
const ACT_SIGNAL_TIME: usize = 32;
const ACT_AWAKE_TIME: usize = 40;
const ACT_FINISH_TIME: usize = 48;
const NOT_TRIGGERED: u32 = 0;
const TRIGGERED: u32 = 1;
const AWAKE: u32 = 2;
const FINISHED: u32 = 3;
// our proxies
const CORE: u32 = 0;
const CLIENT: u32 = 1;
const NODE: u32 = 2;
const LINK: u32 = 3;

/// A pod being built: each value with its size and type, padded to 8 bytes.
struct B(Vec<u8>);

impl B {
    fn raw(&mut self, ty: u32, body: &[u8]) {
        self.0.extend_from_slice(&(body.len() as u32).to_le_bytes());
        self.0.extend_from_slice(&ty.to_le_bytes());
        self.0.extend_from_slice(body);
        while self.0.len() % 8 != 0 {
            self.0.push(0);
        }
    }
    fn int(&mut self, v: i32) {
        self.raw(T_INT, &v.to_le_bytes());
    }
    fn id(&mut self, v: u32) {
        self.raw(T_ID, &v.to_le_bytes());
    }
    fn long(&mut self, v: i64) {
        self.raw(T_LONG, &v.to_le_bytes());
    }
    fn boolean(&mut self, v: bool) {
        self.raw(T_BOOL, &(v as u32).to_le_bytes());
    }
    fn string(&mut self, s: &str) {
        let mut b = Vec::from(s.as_bytes());
        b.push(0);
        self.raw(T_STRING, &b);
    }
    /// a container's header (its size is set by end)
    fn begin(&mut self, ty: u32) -> usize {
        let at = self.0.len();
        self.0.extend_from_slice(&0u32.to_le_bytes());
        self.0.extend_from_slice(&ty.to_le_bytes());
        at
    }
    fn end(&mut self, at: usize) {
        let size = (self.0.len() - at - 8) as u32;
        self.0[at..at + 4].copy_from_slice(&size.to_le_bytes());
        while self.0.len() % 8 != 0 {
            self.0.push(0);
        }
    }
    fn object(&mut self, kind: u32, id: u32) -> usize {
        let at = self.begin(T_OBJECT);
        self.0.extend_from_slice(&kind.to_le_bytes());
        self.0.extend_from_slice(&id.to_le_bytes());
        at
    }
    fn prop(&mut self, key: u32) {
        self.0.extend_from_slice(&key.to_le_bytes());
        self.0.extend_from_slice(&0u32.to_le_bytes());
    }
    /// a choice of `kind` (1 range, 3 enum) of values of one type, each `child` bytes
    fn choice(&mut self, kind: u32, ty: u32, child: usize, values: &[u8]) {
        let mut body = Vec::new();
        body.extend_from_slice(&kind.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&(child as u32).to_le_bytes());
        body.extend_from_slice(&ty.to_le_bytes());
        body.extend_from_slice(values);
        self.raw(T_CHOICE, &body);
    }
    /// a dict as PipeWire sends one: a struct of the count and the strings
    fn dict(&mut self, items: &[(&str, &str)]) {
        let at = self.begin(T_STRUCT);
        self.int(items.len() as i32);
        for (k, v) in items {
            self.string(k);
            self.string(v);
        }
        self.end(at);
    }
}

/// a pod read: its type and body
#[derive(Clone, Copy)]
struct P<'a> {
    ty: u32,
    body: &'a [u8],
}

/// the pod at `at` of `b` and where the next one starts
fn pod_at(b: &[u8], at: usize) -> Option<(P<'_>, usize)> {
    let size = u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize;
    let ty = u32::from_le_bytes(b.get(at + 4..at + 8)?.try_into().ok()?);
    let body = b.get(at + 8..at + 8 + size)?;
    Some((P { ty, body }, at + 8 + ((size + 7) & !7)))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

impl<'a> P<'a> {
    /// the value of a choice (its first: the default), or the pod itself
    fn value(self) -> P<'a> {
        if self.ty != T_CHOICE || self.body.len() < 16 {
            return self;
        }
        let size = le32(self.body, 8).unwrap_or(0) as usize;
        let ty = le32(self.body, 12).unwrap_or(0);
        P { ty, body: self.body.get(16..16 + size).unwrap_or(&[]) }
    }
    fn u32(self) -> Option<u32> {
        let v = self.value();
        matches!(v.ty, T_INT | T_ID | T_BOOL).then(|| le32(v.body, 0)).flatten()
    }
    fn long(self) -> Option<i64> {
        let v = self.value();
        (v.ty == T_LONG || v.ty == T_FD).then(|| v.body.get(..8).and_then(|b| b.try_into().ok()).map(i64::from_le_bytes)).flatten()
    }
    fn string(self) -> Option<&'a str> {
        (self.ty == T_STRING).then(|| core::str::from_utf8(self.body.split(|&c| c == 0).next().unwrap_or(&[])).ok()).flatten()
    }
    fn rect(self) -> Option<(u32, u32)> {
        let v = self.value();
        (v.ty == T_RECT).then(|| Some((le32(v.body, 0)?, le32(v.body, 4)?))).flatten()
    }
    /// a struct's members, in order
    fn fields(self) -> Vec<P<'a>> {
        let mut out = Vec::new();
        if self.ty != T_STRUCT {
            return out;
        }
        let mut at = 0;
        while let Some((p, next)) = pod_at(self.body, at) {
            out.push(p);
            at = next;
        }
        out
    }
    /// an object's kind, id and properties (key, value)
    fn object(self) -> Option<(u32, u32, Vec<(u32, P<'a>)>)> {
        if self.ty != T_OBJECT {
            return None;
        }
        let (kind, id) = (le32(self.body, 0)?, le32(self.body, 4)?);
        let mut props = Vec::new();
        let mut at = 8;
        while at + 8 <= self.body.len() {
            let key = le32(self.body, at)?;
            let Some((p, next)) = pod_at(self.body, at + 8) else { break };
            props.push((key, p));
            at = next;
        }
        Some((kind, id, props))
    }
}

/// a buffer of the stream, as PortUseBuffers described it
struct Buffer {
    /// the block of its metas and chunks
    block: Map,
    /// where its first spa_chunk lies in the block
    chunk: usize,
    /// where its pixels lie: a mapping of their memfd, or a place in `block`
    data: Option<Map>,
    data_at: usize,
    max: usize,
}

struct Peer {
    node: u32,
    fd: Fd,
    rec: Map,
}

struct Shared {
    frame: Mutex<Option<Grab>>,
    error: Mutex<String>,
    stop: AtomicBool,
}

/// the client's side of the connection, owned by its thread
struct Client {
    sock: Fd,
    inbuf: Vec<u8>,
    infds: Vec<Fd>,
    seq: u32,
    target: u32,
    node_id: Option<u32>,
    mems: Vec<(u32, Fd, u32)>,
    activation: Option<Map>,
    wake: Option<Fd>,
    peers: Vec<Peer>,
    io: Option<Map>,
    buffers: Vec<Buffer>,
    format: Option<(u32, u32, u32)>,
    /// whether a format was agreed on once (a new one may follow: another size of the screen)
    had_format: bool,
    /// the eventfd Capture's drop signals: a send waiting for PipeWire gives up on it
    stop: i32,
}

/// A stream's pictures, taken by a thread of its own; dropped, the node and its link go.
pub struct Capture {
    shared: Arc<Shared>,
    stop: Fd,
    thread: Option<plat::Thread>,
}

/// how long PipeWire may take to answer the start
const START_MS: u64 = 5_000;

/// Take the pictures of the PipeWire node `target` (a video source: GNOME's screen cast).
pub fn start(target: u32) -> Result<Capture, String> {
    let runtime = plat::env("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).ok_or("XDG_RUNTIME_DIR is not set: PipeWire cannot be found")?;
    let remote = plat::env("PIPEWIRE_REMOTE").filter(|r| !r.is_empty()).unwrap_or_else(|| String::from("pipewire-0"));
    let path = if remote.starts_with('/') { remote } else { format!("{}/{}", runtime, remote) };
    let sock = unix::connect(&path).map_err(|e| format!("PipeWire is not there: {}", e))?;
    // (the eventfd lives in Capture, which joins the thread before it goes)
    let stop = unix::eventfd()?;
    let stop_raw = stop.raw();
    let mut c = Client { sock, inbuf: Vec::new(), infds: Vec::new(), seq: 0, target, node_id: None, mems: Vec::new(), activation: None, wake: None, peers: Vec::new(), io: None, buffers: Vec::new(), format: None, had_format: false, stop: stop_raw };
    c.hello()?;
    let shared = Arc::new(Shared { frame: Mutex::new(None), error: Mutex::new(String::new()), stop: AtomicBool::new(false) });
    let s2 = shared.clone();
    let thread = plat::thread_spawn(0, Box::new(move || {
        if let Err(e) = c.run(&s2, stop_raw) {
            *s2.error.lock() = e;
        }
    }))
    .ok_or("no thread for the picture of the screen")?;
    Ok(Capture { shared, stop, thread: Some(thread) })
}

impl Capture {
    /// The newest picture; the first one is waited for `ms` at most.
    pub fn latest(&self, ms: u64) -> Result<Grab, String> {
        let end = bb_core::util::tick_ms() + ms;
        loop {
            // (a stream that ended says so, even with a picture of it still here)
            let e = self.shared.error.lock().clone();
            if !e.is_empty() {
                return Err(e);
            }
            if let Some(g) = self.shared.frame.lock().as_ref() {
                return Ok(g.clone());
            }
            if bb_core::util::tick_ms() > end {
                return Err(String::from("GNOME sent no picture of the screen in time"));
            }
            plat::sleep_ms(20);
        }
    }

    /// what went wrong, once the stream is gone ("" while it lives)
    pub fn failed(&self) -> String {
        self.shared.error.lock().clone()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        unix::eventfd_signal(self.stop.raw());
        if let Some(t) = self.thread.take() {
            t.join();
        }
    }
}

impl Client {
    /// Send one message: `id` the object, `op` its method, `body` a pod.
    fn send(&mut self, id: u32, op: u8, body: &[u8], fds: &[i32]) -> Result<(), String> {
        let mut m = Vec::with_capacity(16 + body.len());
        m.extend_from_slice(&id.to_le_bytes());
        m.extend_from_slice(&(((op as u32) << 24) | (body.len() as u32 & 0xff_ffff)).to_le_bytes());
        m.extend_from_slice(&self.seq.to_le_bytes());
        m.extend_from_slice(&(fds.len() as u32).to_le_bytes());
        m.extend_from_slice(body);
        self.seq = self.seq.wrapping_add(1) & 0x7fff_ffff;
        unix::send_or_stop(&self.sock, &m, fds, self.stop)
    }

    /// the first messages: who we are, our node and its port
    fn hello(&mut self) -> Result<(), String> {
        // Core.Hello(version)
        let mut b = B(Vec::new());
        let s = b.begin(T_STRUCT);
        b.int(3);
        b.end(s);
        self.send(CORE, 1, &b.0, &[])?;
        // Client.UpdateProperties(props)
        let mut b = B(Vec::new());
        let s = b.begin(T_STRUCT);
        b.dict(&[("application.name", "Build Balancer"), ("application.id", "buildbalancer")]);
        b.end(s);
        self.send(CLIENT, 2, &b.0, &[])?;
        // Core.CreateObject(factory, type, version, props, new id)
        let mut b = B(Vec::new());
        let s = b.begin(T_STRUCT);
        b.string("client-node");
        b.string("PipeWire:Interface:ClientNode");
        b.int(4);
        b.dict(&[
            ("node.name", "buildbalancer-live-view"),
            ("node.description", "Build Balancer: the main machine's view of this screen"),
            ("media.type", "Video"),
            ("media.category", "Capture"),
            ("media.role", "Screen"),
            ("media.class", "Stream/Input/Video"),
            ("node.autoconnect", "false"),
            ("node.dont-reconnect", "true"),
        ]);
        b.int(NODE as i32);
        b.end(s);
        self.send(CORE, 6, &b.0, &[])?;
        // ClientNode.Update(change mask: params | info, no params, info: 1 input, flags RT)
        let mut b = B(Vec::new());
        let s = b.begin(T_STRUCT);
        b.int(3);
        b.int(0);
        let i = b.begin(T_STRUCT);
        b.int(1);
        b.int(0);
        // (info's change mask: flags | params; its flags: SPA_NODE_FLAG_RT)
        b.long(1 | 4);
        b.long(1);
        b.int(0);
        b.int(0);
        b.end(i);
        b.end(s);
        self.send(NODE, 2, &b.0, &[])?;
        self.port_update(None)?;
        // ClientNode.SetActive(true)
        let mut b = B(Vec::new());
        let s = b.begin(T_STRUCT);
        b.boolean(true);
        b.end(s);
        self.send(NODE, 4, &b.0, &[])
    }

    /// ClientNode.PortUpdate of our input port 0: its params -- EnumFormat, IO and, once one is
    /// agreed on, the Format (to be read then, as a stream's is) -- and its info.
    fn port_update(&mut self, format: Option<&[u8]>) -> Result<(), String> {
        let mut b = B(Vec::new());
        let s = b.begin(T_STRUCT);
        b.int(0);
        b.int(0);
        // (params | info)
        b.int(3);
        b.int(if format.is_some() { 3 } else { 2 });
        enum_format(&mut b);
        let o = b.object(OBJ_PARAM_IO, PARAM_IO);
        b.prop(1);
        b.id(IO_BUFFERS);
        b.prop(2);
        b.int(8);
        b.end(o);
        if let Some(f) = format {
            b.0.extend_from_slice(f);
        }
        let i = b.begin(T_STRUCT);
        // (change mask: flags | rate | props | params; no flags; rate 0/1)
        b.long(0xf);
        b.long(0);
        b.int(0);
        b.int(1);
        b.int(1);
        b.string("port.name");
        b.string("input");
        // EnumFormat and IO to read, Format to set (and to read once set); Meta and Buffers
        // none of its own (the stream's are taken)
        let params = [(PARAM_ENUM_FORMAT, 2), (PARAM_META, 0), (PARAM_IO, 2), (PARAM_FORMAT, if format.is_some() { 6 } else { 4 }), (PARAM_BUFFERS, 0)];
        b.int(params.len() as i32);
        for (id, flags) in params {
            b.id(id);
            b.int(flags);
        }
        b.end(i);
        b.end(s);
        self.send(NODE, 3, &b.0, &[])
    }

    /// Link the stream's node to ours (once our id is known).
    fn link(&mut self, ours: u32) -> Result<(), String> {
        let (out, inp) = (format!("{}", self.target), format!("{}", ours));
        let mut b = B(Vec::new());
        let s = b.begin(T_STRUCT);
        b.string("link-factory");
        b.string("PipeWire:Interface:Link");
        b.int(3);
        b.dict(&[("link.output.node", &out), ("link.input.node", &inp), ("object.linger", "false")]);
        b.int(LINK as i32);
        b.end(s);
        self.send(CORE, 6, &b.0, &[])
    }

    fn run(&mut self, shared: &Shared, stop: i32) -> Result<(), String> {
        let started = bb_core::util::tick_ms();
        loop {
            if shared.stop.load(Ordering::SeqCst) {
                return Ok(());
            }
            if !self.had_format && bb_core::util::tick_ms() - started > START_MS + 10_000 {
                return Err(String::from("PipeWire set up no picture of the screen"));
            }
            let wake = self.wake.as_ref().map_or(-1, |f| f.raw());
            let set = unix::ready(&[self.sock.raw(), wake, stop], 500)?;
            if set & 1 != 0 {
                let mut buf = alloc::vec![0u8; 64 << 10];
                match unix::recv(&self.sock, &mut buf, &mut self.infds, false)? {
                    Some(0) => return Err(String::from("PipeWire closed the connection")),
                    Some(n) => self.inbuf.extend_from_slice(&buf[..n]),
                    None => {}
                }
                while let Some((id, op, body, fds)) = self.message() {
                    // (the view ended: not one more message is answered)
                    if shared.stop.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    let before = self.format;
                    self.handle(id, op, &body, fds)?;
                    if self.format != before {
                        // (another format, or none: the picture of the one before is no more --
                        // latest() waits for one of the new)
                        *shared.frame.lock() = None;
                    }
                }
            }
            if set & 2 != 0 && wake >= 0 {
                unix::eventfd_take(wake);
                if let Some(g) = self.process() {
                    *shared.frame.lock() = Some(g);
                }
            }
            if set & 4 != 0 {
                unix::eventfd_take(stop);
            }
        }
    }

    /// the next whole message that came: object, opcode, body, its descriptors
    fn message(&mut self) -> Option<(u32, u8, Vec<u8>, Vec<Fd>)> {
        if self.inbuf.len() < 16 {
            return None;
        }
        let id = le32(&self.inbuf, 0)?;
        let opsize = le32(&self.inbuf, 4)?;
        let nfds = le32(&self.inbuf, 12)? as usize;
        let size = (opsize & 0xff_ffff) as usize;
        if self.inbuf.len() < 16 + size {
            return None;
        }
        let body = self.inbuf[16..16 + size].to_vec();
        self.inbuf.drain(..16 + size);
        let n = nfds.min(self.infds.len());
        Some((id, (opsize >> 24) as u8, body, self.infds.drain(..n).collect()))
    }

    fn mem_fd(&self, id: u32) -> Option<i32> {
        self.mems.iter().find(|m| m.0 == id).map(|m| m.1.raw())
    }

    fn handle(&mut self, id: u32, op: u8, body: &[u8], mut fds: Vec<Fd>) -> Result<(), String> {
        let Some((msg, _)) = pod_at(body, 0) else { return Ok(()) };
        let f = msg.fields();
        let int = |i: usize| f.get(i).and_then(|p| p.u32()).unwrap_or(INVALID);
        // a descriptor named by its index among this message's (taken out, so it stays open)
        let mut fd = |i: usize| -> Option<Fd> {
            let idx = f.get(i)?.long()?;
            let slot = fds.get_mut(usize::try_from(idx).ok()?)?;
            Some(core::mem::replace(slot, Fd::from_raw(-1)))
        };
        match (id, op) {
            // Core.Ping(id, seq) -> Pong
            (CORE, 2) => {
                let mut b = B(Vec::new());
                let s = b.begin(T_STRUCT);
                b.int(int(0) as i32);
                b.int(int(1) as i32);
                b.end(s);
                self.send(CORE, 3, &b.0, &[])?;
            }
            // Core.Error(id, seq, res, message)
            (CORE, 3) => {
                let on = int(0);
                if on == CORE || on == NODE || on == LINK {
                    let text = f.get(3).and_then(|p| p.string()).unwrap_or("");
                    return Err(format!("PipeWire refused the view of the screen: {} ({})", text, int(2) as i32));
                }
            }
            // Core.RemoveId(id): our node or its link is gone (the stream ended)
            (CORE, 4) if int(0) == NODE || int(0) == LINK => return Err(String::from("PipeWire ended the view of the screen")),
            // Core.BoundId(id, global) / BoundProps(id, global, props): our node's id
            (CORE, 5) | (CORE, 8) => {
                if int(0) == NODE && self.node_id.is_none() {
                    self.node_id = Some(int(1));
                    self.link(int(1))?;
                }
            }
            // Core.AddMem(id, type, fd, flags)
            (CORE, 6) => {
                if let Some(d) = fd(2) {
                    self.mems.retain(|m| m.0 != int(0));
                    self.mems.push((int(0), d, int(1)));
                }
            }
            // Core.RemoveMem(id)
            (CORE, 7) => self.mems.retain(|m| m.0 != int(0)),
            // ClientNode.Transport(readfd, writefd, mem, offset, size)
            (NODE, 0) => {
                let read = fd(0);
                let mem = self.mem_fd(int(2)).ok_or("PipeWire named memory it did not send")?;
                self.activation = Some(Map::new(mem, int(3) as u64, int(4) as usize, true)?);
                self.wake = read;
            }
            // ClientNode.PortSetParam(direction, port, id, flags, param)
            (NODE, 7) if int(2) == PARAM_FORMAT => {
                self.format = f.get(4).and_then(|p| format_of(*p));
                if self.format.is_none() && f.get(4).is_some_and(|p| p.ty != T_NONE) {
                    return Err(String::from("PipeWire agreed on a picture format this program does not read"));
                }
                if self.format.is_some() {
                    self.had_format = true;
                } else {
                    // (no format: no buffers either, until the next one)
                    self.buffers.clear();
                }
                let agreed = if self.format.is_some() { f.get(4).map(|p| pod_bytes(*p)) } else { None };
                self.port_update(agreed.as_deref())?;
            }
            // ClientNode.PortUseBuffers(direction, port, mix, flags, n, buffers ...)
            (NODE, 8) => self.use_buffers(&f)?,
            // ClientNode.PortSetIO(direction, port, mix, id, mem, offset, size)
            (NODE, 9) if int(3) == IO_BUFFERS => {
                self.io = if int(4) == INVALID {
                    None
                } else {
                    let mem = self.mem_fd(int(4)).ok_or("PipeWire named memory it did not send")?;
                    Some(Map::new(mem, int(5) as u64, int(6) as usize, true)?)
                };
            }
            // ClientNode.SetActivation(node, signalfd, mem, offset, size)
            (NODE, 10) => {
                let node = int(0);
                self.peers.retain(|p| p.node != node);
                if int(2) != INVALID {
                    let mem = self.mem_fd(int(2)).ok_or("PipeWire named memory it did not send")?;
                    let rec = Map::new(mem, int(3) as u64, int(4) as usize, true)?;
                    if let Some(sig) = fd(1) {
                        self.peers.push(Peer { node, fd: sig, rec });
                    }
                }
            }
            // everything else (SetParam, SetIO of the node, Command, AddPort, mix info, the
            // link's info) needs nothing of us
            _ => {}
        }
        Ok(())
    }

    fn use_buffers(&mut self, f: &[P<'_>]) -> Result<(), String> {
        self.buffers.clear();
        let mut it = f.iter().map(|p| p.u32().unwrap_or(INVALID));
        let mut next = || it.next().ok_or_else(|| String::from("PipeWire described its buffers incompletely"));
        let (_dir, _port, _mix, _flags) = (next()?, next()?, next()?, next()?);
        let n = next()?;
        if n > 64 {
            return Err(String::from("PipeWire offered too many buffers"));
        }
        let mut out = Vec::new();
        for _ in 0..n {
            let (mem, offset, size, n_metas) = (next()?, next()?, next()?, next()?);
            if n_metas > 64 {
                return Err(String::from("PipeWire described its buffers in a way this program does not read"));
            }
            let mut chunk = 0usize;
            for _ in 0..n_metas {
                let (_kind, msize) = (next()?, next()?);
                chunk += (msize as usize + 7) & !7;
            }
            let n_datas = next()?;
            if n_datas > 64 {
                return Err(String::from("PipeWire described its buffers in a way this program does not read"));
            }
            let block = Map::new(self.mem_fd(mem).ok_or("PipeWire named memory it did not send")?, offset as u64, size as usize, false)?;
            let mut b = Buffer { block, chunk, data: None, data_at: 0, max: 0 };
            for j in 0..n_datas {
                let (kind, data, _flags, mapoffset, maxsize) = (next()?, next()?, next()?, next()?, next()?);
                if j > 0 {
                    continue;
                }
                b.max = maxsize as usize;
                match kind {
                    DATA_MEMID => {
                        let m = self.mems.iter().find(|m| m.0 == data).ok_or("PipeWire named memory it did not send")?;
                        if m.2 != DATA_MEMFD {
                            return Err(String::from("GNOME hands the picture over in graphics memory only, which this program does not read"));
                        }
                        b.data = Some(Map::new(m.1.raw(), mapoffset as u64, maxsize as usize, false)?);
                    }
                    DATA_MEMPTR => b.data_at = data as usize,
                    _ => return Err(String::from("PipeWire hands the picture over in a way this program does not read")),
                }
            }
            out.push(b);
        }
        self.buffers = out;
        Ok(())
    }

    /// One cycle: the picture of the buffer the stream handed over (if it did), the buffer
    /// given back, our record finished, the next nodes woken.
    fn process(&mut self) -> Option<Grab> {
        let now = unix::now_ns();
        if let Some(a) = &self.activation {
            // (a wake that finds our record not triggered does nothing: a cycle is counted once,
            // as PipeWire's own nodes do it)
            if !a.swap_u32(ACT_STATUS, TRIGGERED, AWAKE) {
                return None;
            }
            a.set_u64(ACT_AWAKE_TIME, now);
        }
        let mut grab = None;
        if let Some(io) = &self.io {
            let (status, id) = (io.u32(0), io.u32(4));
            if status == STATUS_HAVE_DATA {
                if let (Some(b), Some(fmt)) = (self.buffers.get(id as usize), self.format) {
                    grab = picture(b, fmt);
                }
            }
            if status != STATUS_NEED_DATA || id == INVALID {
                io.set_u32(4, if status == STATUS_HAVE_DATA { id } else { INVALID });
                io.set_u32(0, STATUS_NEED_DATA);
            }
        }
        let now = unix::now_ns();
        if let Some(a) = &self.activation {
            // (what a node that takes pictures in says when it is done: it needs the next one)
            a.set_u32(ACT_STATE_STATUS, STATUS_NEED_DATA);
            a.set_u32(ACT_STATUS, FINISHED);
            a.set_u64(ACT_FINISH_TIME, now);
        }
        for p in &self.peers {
            if p.rec.dec_i32(ACT_STATE_PENDING) == Some(0) && p.rec.swap_u32(ACT_STATUS, NOT_TRIGGERED, TRIGGERED) {
                p.rec.set_u64(ACT_SIGNAL_TIME, now);
                unix::eventfd_signal(p.fd.raw());
            }
        }
        grab
    }
}

/// a pod as it is sent: size, type, body, padded to 8 bytes
fn pod_bytes(p: P<'_>) -> Vec<u8> {
    let mut b = B(Vec::new());
    b.raw(p.ty, p.body);
    b.0
}

/// our port's EnumFormat: raw video, 32-bit RGB in any order (BGRx first), any size, any rate
fn enum_format(b: &mut B) {
    let o = b.object(OBJ_FORMAT, PARAM_ENUM_FORMAT);
    b.prop(KEY_MEDIA_TYPE);
    b.id(MEDIA_VIDEO);
    b.prop(KEY_MEDIA_SUBTYPE);
    b.id(SUBTYPE_RAW);
    b.prop(KEY_VIDEO_FORMAT);
    let formats = [FMT_BGRX, FMT_BGRX, FMT_BGRA, FMT_RGBX, FMT_RGBA, FMT_XRGB, FMT_ARGB, FMT_XBGR, FMT_ABGR];
    let v: Vec<u8> = formats.iter().flat_map(|f| f.to_le_bytes()).collect();
    b.choice(3, T_ID, 4, &v);
    b.prop(KEY_VIDEO_SIZE);
    let v: Vec<u8> = [(1920u32, 1080u32), (1, 1), (16384, 16384)].iter().flat_map(|(w, h)| w.to_le_bytes().into_iter().chain(h.to_le_bytes())).collect();
    b.choice(1, T_RECT, 8, &v);
    b.prop(KEY_VIDEO_FRAMERATE);
    let v: Vec<u8> = [(30u32, 1u32), (0, 1), (1000, 1)].iter().flat_map(|(n, d)| n.to_le_bytes().into_iter().chain(d.to_le_bytes())).collect();
    b.choice(1, T_FRACTION, 8, &v);
    b.end(o);
}

/// a Format param -> its video format, width and height (None: none this reads)
fn format_of(p: P<'_>) -> Option<(u32, u32, u32)> {
    let (kind, _, props) = p.object()?;
    if kind != OBJ_FORMAT {
        return None;
    }
    let get = |key: u32| props.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    if get(KEY_MEDIA_TYPE)?.u32()? != MEDIA_VIDEO || get(KEY_MEDIA_SUBTYPE)?.u32()? != SUBTYPE_RAW {
        return None;
    }
    let fmt = get(KEY_VIDEO_FORMAT)?.u32()?;
    let (w, h) = get(KEY_VIDEO_SIZE)?.rect()?;
    ((FMT_RGBX..=FMT_ABGR).contains(&fmt) && w > 0 && h > 0 && w <= 16384 && h <= 16384).then_some((fmt, w, h))
}

/// the picture in a buffer, as B, G, R, x (None: the buffer holds none, or a damaged one)
fn picture(b: &Buffer, (fmt, w, h): (u32, u32, u32)) -> Option<Grab> {
    let c = b.block.bytes(b.chunk, 16)?;
    let (offset, size, stride, flags) = (le32(c, 0)? as usize, le32(c, 4)? as usize, le32(c, 8)? as i32, le32(c, 12)?);
    if size == 0 || flags & CHUNK_CORRUPTED != 0 || b.max == 0 {
        return None;
    }
    let (w, h) = (w as usize, h as usize);
    let stride = if stride > 0 { stride as usize } else { w * 4 };
    if stride < w * 4 {
        return None;
    }
    let start = offset % b.max;
    let need = stride * (h - 1) + w * 4;
    // (no more than the chunk says it holds, nor than its plane has)
    if need > size || start + need > b.max {
        return None;
    }
    let bytes = match &b.data {
        Some(m) => m.bytes(start, need)?,
        None => b.block.bytes(b.data_at + start, need)?,
    };
    let mut px = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let row = &bytes[y * stride..y * stride + w * 4];
        match fmt {
            FMT_BGRX | FMT_BGRA => px.extend_from_slice(row),
            FMT_RGBX | FMT_RGBA => row.chunks_exact(4).for_each(|p| px.extend_from_slice(&[p[2], p[1], p[0], 255])),
            FMT_XRGB | FMT_ARGB => row.chunks_exact(4).for_each(|p| px.extend_from_slice(&[p[3], p[2], p[1], 255])),
            _ => row.chunks_exact(4).for_each(|p| px.extend_from_slice(&[p[1], p[2], p[3], 255])),
        }
    }
    Some(Grab { width: w as u32, height: h as u32, px, ..Grab::default() })
}
