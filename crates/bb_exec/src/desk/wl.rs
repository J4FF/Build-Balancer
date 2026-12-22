// wl -- a small Wayland client: the compositor's globals, binding one, sending its requests
// (kde.rs: KWin's org_kde_kwin_fake_input, and where the screens are)
//
//   Wl::connect()            $XDG_RUNTIME_DIR/$WAYLAND_DISPLAY (or the absolute path it names);
//                            wl_display.get_registry and a roundtrip: the globals are known
//   Wl::bind(iface, version) -> (object, version)   wl_registry.bind (at most `version`)
//   Wl::bind_all(iface, version)                    every global of it (wl_output: each screen)
//   Wl::new_id()             an object a request makes
//   Wl::request(object, opcode, args)               one request (request_fd: with a descriptor)
//   Wl::roundtrip()          wl_display.sync and its done -- an error the compositor sent
//                            meanwhile (wl_display.error) is Err; the events for the objects
//                            made here are kept until events(object) takes them, the
//                            descriptors that came with them until take_fd() does
//   Wl::pump()               the events that came by now, without waiting (fd(): to wait on)

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::unix::{self, Fd};

pub enum Arg<'a> {
    U(u32),
    I(i32),
    /// wl_fixed (24.8)
    F(f64),
    S(&'a str),
}

const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;

pub struct Wl {
    sock: Fd,
    next: u32,
    inbuf: Vec<u8>,
    globals: Vec<(u32, String, u32)>,
    /// the events for objects of this program's: object, opcode, arguments
    events: Vec<(u32, u16, Vec<u8>)>,
    /// the descriptors that came with them, in their order (wl_keyboard.keymap's)
    fds: Vec<Fd>,
}

/// the events kept at most (the oldest go)
const EVENTS_MAX: usize = 1024;

impl Wl {
    pub fn connect() -> Result<Wl, String> {
        let display = plat::env("WAYLAND_DISPLAY").filter(|d| !d.is_empty()).unwrap_or_else(|| String::from("wayland-0"));
        let path = if display.starts_with('/') {
            display
        } else {
            let runtime = plat::env("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).ok_or("XDG_RUNTIME_DIR is not set: the Wayland display cannot be found")?;
            format!("{}/{}", runtime, display)
        };
        let sock = unix::connect(&path).map_err(|e| format!("the Wayland display is not there: {}", e))?;
        let mut wl = Wl { sock, next: 3, inbuf: Vec::new(), globals: Vec::new(), events: Vec::new(), fds: Vec::new() };
        wl.request(DISPLAY, 1, &[Arg::U(REGISTRY)])?;
        wl.roundtrip()?;
        Ok(wl)
    }

    pub fn request(&mut self, obj: u32, op: u16, args: &[Arg<'_>]) -> Result<(), String> {
        self.send(obj, op, args, &[])
    }

    /// a request with a descriptor among its arguments (which are `args` without it)
    pub fn request_fd(&mut self, obj: u32, op: u16, args: &[Arg<'_>], fd: &Fd) -> Result<(), String> {
        self.send(obj, op, args, &[fd.raw()])
    }

    fn send(&mut self, obj: u32, op: u16, args: &[Arg<'_>], fds: &[i32]) -> Result<(), String> {
        let mut m = Vec::new();
        m.extend_from_slice(&obj.to_le_bytes());
        m.extend_from_slice(&0u32.to_le_bytes());
        for a in args {
            match a {
                Arg::U(v) => m.extend_from_slice(&v.to_le_bytes()),
                Arg::I(v) => m.extend_from_slice(&v.to_le_bytes()),
                Arg::F(v) => m.extend_from_slice(&((*v * 256.0) as i32).to_le_bytes()),
                Arg::S(s) => {
                    m.extend_from_slice(&(s.len() as u32 + 1).to_le_bytes());
                    m.extend_from_slice(s.as_bytes());
                    m.push(0);
                    while m.len() % 4 != 0 {
                        m.push(0);
                    }
                }
            }
        }
        let head = ((m.len() as u32) << 16) | op as u32;
        m[4..8].copy_from_slice(&head.to_le_bytes());
        unix::send(&self.sock, &m, fds)
    }

    /// its socket, to wait on beside others (pump() reads what came)
    pub fn fd(&self) -> i32 {
        self.sock.raw()
    }

    /// a new object's id (for a request that makes one)
    pub fn new_id(&mut self) -> u32 {
        self.next += 1;
        self.next - 1
    }

    /// Bind the global `iface` at `version` at most -> its object and the version bound.
    pub fn bind(&mut self, iface: &str, version: u32) -> Option<(u32, u32)> {
        let (name, have) = self.globals.iter().find(|g| g.1 == iface).map(|g| (g.0, g.2))?;
        self.bind_name(name, iface, have.min(version)).ok()
    }

    /// Bind every global `iface` there is (each screen's wl_output).
    pub fn bind_all(&mut self, iface: &str, version: u32) -> Result<Vec<(u32, u32)>, String> {
        let found: Vec<(u32, u32)> = self.globals.iter().filter(|g| g.1 == iface).map(|g| (g.0, g.2.min(version))).collect();
        found.into_iter().map(|(name, v)| self.bind_name(name, iface, v)).collect()
    }

    fn bind_name(&mut self, name: u32, iface: &str, v: u32) -> Result<(u32, u32), String> {
        let id = self.new_id();
        self.request(REGISTRY, 0, &[Arg::U(name), Arg::S(iface), Arg::U(v), Arg::U(id)])?;
        Ok((id, v))
    }

    /// The events object `obj` got (up to the last roundtrip): opcode, arguments.
    pub fn events(&mut self, obj: u32) -> Vec<(u16, Vec<u8>)> {
        let mut out = Vec::new();
        self.events.retain_mut(|e| {
            if e.0 != obj {
                return true;
            }
            out.push((e.1, core::mem::take(&mut e.2)));
            false
        });
        out
    }

    /// The first descriptor an event brought that was not taken yet.
    pub fn take_fd(&mut self) -> Option<Fd> {
        (!self.fds.is_empty()).then(|| self.fds.remove(0))
    }

    /// Wait until the compositor did everything sent so far.
    pub fn roundtrip(&mut self) -> Result<(), String> {
        let cb = self.next;
        self.next += 1;
        self.request(DISPLAY, 0, &[Arg::U(cb)])?;
        let end = bb_core::util::tick_ms() + 5_000;
        while !self.sort(cb)? {
            let left = end.saturating_sub(bb_core::util::tick_ms());
            if left == 0 || unix::ready(&[self.sock.raw()], left as i32)? == 0 {
                return Err(String::from("the Wayland display did not answer in time"));
            }
            self.more()?;
        }
        Ok(())
    }

    /// The events that came by now are there for events() then (nothing is waited for).
    pub fn pump(&mut self) -> Result<(), String> {
        while self.more()? {}
        self.sort(0).map(|_| ())
    }

    /// Read once what the compositor sent -> whether there was anything.
    fn more(&mut self) -> Result<bool, String> {
        let mut buf = alloc::vec![0u8; 16 << 10];
        let came = match unix::recv(&self.sock, &mut buf, &mut self.fds, false)? {
            Some(0) => return Err(String::from("the Wayland display closed the connection")),
            Some(n) => {
                self.inbuf.extend_from_slice(&buf[..n]);
                true
            }
            None => false,
        };
        // (a few at most: the oldest go)
        while self.fds.len() > 16 {
            self.fds.remove(0);
        }
        Ok(came)
    }

    /// Take the messages read so far apart, up to the done of the callback `cb` -> whether that
    /// came (0: none waited for).
    fn sort(&mut self, cb: u32) -> Result<bool, String> {
        while self.inbuf.len() >= 8 {
            let obj = u32::from_le_bytes(self.inbuf[0..4].try_into().unwrap_or([0; 4]));
            let head = u32::from_le_bytes(self.inbuf[4..8].try_into().unwrap_or([0; 4]));
            let (size, op) = ((head >> 16) as usize, head & 0xffff);
            if size < 8 {
                return Err(String::from("the Wayland display sent a damaged message"));
            }
            if self.inbuf.len() < size {
                break;
            }
            let ev: Vec<u8> = self.inbuf.drain(..size).collect();
            let args = &ev[8..];
            let word = |i: usize| args.get(i * 4..i * 4 + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap_or([0; 4])));
            // a string argument at word i: its length, then the bytes -> the text and the
            // words it took
            let text = |i: usize| -> (String, usize) {
                let n = word(i) as usize;
                let s = args.get(i * 4 + 4..i * 4 + 4 + n.saturating_sub(1)).map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
                (s, 1 + n.div_ceil(4))
            };
            match (obj, op) {
                (DISPLAY, 0) => return Err(format!("the Wayland display refused: {} (object {}, code {})", text(2).0, word(0), word(1))),
                (REGISTRY, 0) => {
                    let (iface, n) = text(1);
                    self.globals.push((word(0), iface, word(1 + n)));
                }
                (REGISTRY, 1) => {
                    let name = word(0);
                    self.globals.retain(|g| g.0 != name);
                }
                (o, 0) if o == cb => return Ok(true),
                (o, _) if o > REGISTRY => {
                    if self.events.len() >= EVENTS_MAX {
                        self.events.remove(0);
                    }
                    self.events.push((o, op as u16, args.to_vec()));
                }
                _ => {}
            }
        }
        Ok(false)
    }
}
