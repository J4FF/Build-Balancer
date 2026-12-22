// unix -- the system calls the desktop's protocols need (Linux, rt::os): sockets of the local
// kind with descriptors passed along, waiting on several of them, shared memory
//
//   Fd                       a descriptor, closed when dropped
//   connect(path)            a stream socket to a path ("@name": the abstract name space)
//   peer_uid(fd)             the user of the program at the other end of it
//   send(fd, bytes, fds)     all of it, the descriptors with the first part; SEND_MS at most
//                            for an other end that reads nothing (half a message sent: the
//                            socket is shut, as its stream is of no use any more)
//   send_or_stop(.., stop)   as send, given up at once when the eventfd `stop` is signalled
//   recv(fd, buf, fds)       what is there (0: the other end closed), descriptors appended
//   ready(fds, ms)           which of them can be read (bit n: fds[n]), after ms at most
//   read, pread              read(2) once; pread(2) from a place (a file others read, too)
//   put, take                all of some bytes into a pipe, all a pipe brings: both with an end
//   pipe(), eventfd_*        a pipe; an eventfd counted down and up
//   Map::new(fd, at, len)    a shared mapping; its words read and written, and copied out
//   readlink, uid, owner    a link's target, the user, the user a file belongs to
//   now_ns                   the monotonic clock
//
// The one file of desk/ with `unsafe`: every pointer handed to the kernel lives in this file's
// frames, and Map checks every place it reads or writes against its length.
#![allow(unsafe_code)]

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use rt::os::{syscall6, SYS_CLOCK_GETTIME, SYS_CLOSE, SYS_CONNECT, SYS_EVENTFD2, SYS_GETSOCKOPT, SYS_GETUID, SYS_MMAP, SYS_MUNMAP, SYS_NEWFSTATAT, SYS_PIPE2, SYS_PREAD64, SYS_READ, SYS_READLINKAT, SYS_RECVMSG, SYS_SENDMSG, SYS_SHUTDOWN, SYS_SOCKET, SYS_WRITE};

const AF_UNIX: usize = 1;
const SOCK_STREAM: usize = 1;
const SOCK_CLOEXEC: usize = 0x80000;
const O_CLOEXEC: usize = 0x80000;
const MSG_NOSIGNAL: usize = 0x4000;
const MSG_DONTWAIT: usize = 0x40;
const MSG_CTRUNC: usize = 0x8;
const MSG_CMSG_CLOEXEC: usize = 0x4000_0000;
const SOL_SOCKET: i32 = 1;
const SO_PEERCRED: usize = 17;
const SCM_RIGHTS: i32 = 1;
const SHUT_RDWR: usize = 2;
const POLLIN: i32 = 1;
const POLLOUT: i32 = 4;
const EINTR: isize = -4;
const EAGAIN: isize = -11;
/// descriptors one message carries at most here
const FDS_MAX: usize = 28;
/// how long a send waits for an other end that reads nothing
const SEND_MS: u64 = 5_000;

/// a descriptor of this process, closed when dropped
#[derive(Debug)]
pub struct Fd(i32);

impl Fd {
    pub fn from_raw(fd: i32) -> Fd {
        Fd(fd)
    }
    pub fn raw(&self) -> i32 {
        self.0
    }
}

impl Drop for Fd {
    fn drop(&mut self) {
        if self.0 >= 0 {
            // SAFETY: a descriptor this value owns.
            unsafe { syscall6(SYS_CLOSE, self.0 as usize, 0, 0, 0, 0, 0) };
        }
    }
}

fn err(what: &str, r: isize) -> String {
    format!("{} failed (error {})", what, -r)
}

/// A stream socket of the local kind connected to `path`; "@name" names the abstract one.
pub fn connect(path: &str) -> Result<Fd, String> {
    let name = path.as_bytes();
    if name.is_empty() || name.len() > 107 {
        return Err(format!("no such socket: {}", path));
    }
    // SAFETY: values only.
    let fd = unsafe { syscall6(SYS_SOCKET, AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, 0, 0, 0) };
    if fd < 0 {
        return Err(err("socket", fd));
    }
    let fd = Fd(fd as i32);
    // struct sockaddr_un: the family, then the path (a leading 0 for the abstract name space)
    let mut addr = [0u8; 110];
    addr[..2].copy_from_slice(&(AF_UNIX as u16).to_ne_bytes());
    let len = if name[0] == b'@' {
        addr[3..2 + name.len()].copy_from_slice(&name[1..]);
        2 + name.len()
    } else {
        addr[2..2 + name.len()].copy_from_slice(name);
        3 + name.len()
    };
    loop {
        // SAFETY: addr lives during the call and is `len` bytes long at least.
        let r = unsafe { syscall6(SYS_CONNECT, fd.0 as usize, addr.as_ptr() as usize, len, 0, 0, 0) };
        if r == EINTR {
            continue;
        }
        if r < 0 {
            return Err(format!("{} cannot be reached (error {})", path, -r));
        }
        return Ok(fd);
    }
}

/// The user of the program at the other end of the socket `fd` (None: not known).
pub fn peer_uid(fd: &Fd) -> Option<u32> {
    // struct ucred: pid, uid, gid
    let mut cred = [0u32; 3];
    let mut len = 12u32;
    // SAFETY: cred and len live during the call; the kernel writes at most len bytes.
    let r = unsafe { syscall6(SYS_GETSOCKOPT, fd.0 as usize, SOL_SOCKET as usize, SO_PEERCRED, cred.as_mut_ptr() as usize, &mut len as *mut u32 as usize, 0) };
    (r == 0 && len >= 8).then_some(cred[1])
}

/// Send all of `data`, the descriptors `fds` with its first part.  An other end that reads
/// nothing is waited for SEND_MS at most; when half of `data` went out by then, the socket is
/// shut (what is sent on it after would not be understood).
pub fn send(fd: &Fd, data: &[u8], fds: &[i32]) -> Result<(), String> {
    send_or_stop(fd, data, fds, -1)
}

/// As send(), and given up as soon as the eventfd `stop` (-1: none) is signalled while the
/// other end reads nothing -- the socket is shut then as well when half of `data` went out.
pub fn send_or_stop(fd: &Fd, data: &[u8], fds: &[i32], stop: i32) -> Result<(), String> {
    if fds.len() > FDS_MAX {
        return Err(String::from("too many descriptors for one message"));
    }
    let mut at = 0usize;
    let mut fds = fds;
    let end = bb_core::util::tick_ms() + SEND_MS;
    while at < data.len() || !fds.is_empty() {
        let rest = &data[at..];
        let iov = [rest.as_ptr() as usize, rest.len()];
        // struct cmsghdr (length, level, type) and the descriptors
        let mut control = [0u8; 16 + FDS_MAX * 4];
        let clen = if fds.is_empty() { 0 } else { 16 + fds.len() * 4 };
        if clen > 0 {
            control[..8].copy_from_slice(&(clen as u64).to_ne_bytes());
            control[8..12].copy_from_slice(&SOL_SOCKET.to_ne_bytes());
            control[12..16].copy_from_slice(&SCM_RIGHTS.to_ne_bytes());
            for (i, f) in fds.iter().enumerate() {
                control[16 + i * 4..20 + i * 4].copy_from_slice(&f.to_ne_bytes());
            }
        }
        // struct msghdr: name, its length, iov, their count, control, its length (rounded up to
        // the cmsg alignment), flags
        let space = (clen + 7) & !7;
        let msg: [usize; 7] = [0, 0, iov.as_ptr() as usize, 1, if clen > 0 { control.as_ptr() as usize } else { 0 }, space, 0];
        // SAFETY: msg, iov, control and data live during the call.
        let r = unsafe { syscall6(SYS_SENDMSG, fd.0 as usize, msg.as_ptr() as usize, MSG_NOSIGNAL | MSG_DONTWAIT, 0, 0, 0) };
        if r == EINTR {
            continue;
        }
        if r == EAGAIN {
            // (the other end reads nothing just now: waited for until `end`, or `stop`)
            let left = end.saturating_sub(bb_core::util::tick_ms());
            let set = if left == 0 { 0 } else { poll(&[(fd.0, POLLOUT), (stop, POLLIN)], left.min(i32::MAX as u64) as i32)? };
            if set & 1 == 0 || set & 2 != 0 {
                if at > 0 {
                    // SAFETY: values only.
                    unsafe { syscall6(SYS_SHUTDOWN, fd.0 as usize, SHUT_RDWR, 0, 0, 0, 0) };
                }
                return Err(if set & 2 != 0 { String::from("given up: the view ended") } else { format!("the other end read nothing for {} seconds", SEND_MS / 1000) });
            }
            continue;
        }
        if r < 0 {
            return Err(err("sending", r));
        }
        at += r as usize;
        fds = &[];
    }
    Ok(())
}

/// Read what is there into `buf` -> how much (Some(0): the other end closed; None: nothing yet,
/// without `wait`); descriptors that came with it are appended to `fds`.  `wait`: block until
/// something comes.
pub fn recv(fd: &Fd, buf: &mut [u8], fds: &mut Vec<Fd>, wait: bool) -> Result<Option<usize>, String> {
    loop {
        let iov = [buf.as_mut_ptr() as usize, buf.len()];
        let mut control = [0u64; (16 + FDS_MAX * 4 + 7) / 8];
        let mut msg: [usize; 7] = [0, 0, iov.as_ptr() as usize, 1, control.as_mut_ptr() as usize, core::mem::size_of_val(&control), 0];
        let flags = MSG_CMSG_CLOEXEC | if wait { 0 } else { MSG_DONTWAIT };
        // SAFETY: msg, iov, control and buf live during the call; the kernel writes into buf and
        // control at most their lengths.
        let r = unsafe { syscall6(SYS_RECVMSG, fd.0 as usize, msg.as_mut_ptr() as usize, flags, 0, 0, 0) };
        if r == EINTR {
            continue;
        }
        if r == EAGAIN {
            return Ok(None);
        }
        if r < 0 {
            return Err(err("reading", r));
        }
        // the control messages the kernel wrote: msg[5] is their length now, msg[6] the flags
        let bytes: Vec<u8> = control.iter().flat_map(|w| w.to_ne_bytes()).collect();
        let mut at = 0usize;
        let end = msg[5].min(bytes.len());
        let cut = msg[6] & MSG_CTRUNC != 0;
        // (descriptors cut off: those that came are closed, and the connection is of no use)
        let mut lost = Vec::new();
        let fds = if cut { &mut lost } else { fds };
        while at + 16 <= end {
            let len = u64::from_ne_bytes(bytes[at..at + 8].try_into().unwrap_or([0; 8])) as usize;
            let level = i32::from_ne_bytes(bytes[at + 8..at + 12].try_into().unwrap_or([0; 4]));
            let kind = i32::from_ne_bytes(bytes[at + 12..at + 16].try_into().unwrap_or([0; 4]));
            if len < 16 || at + len > end {
                break;
            }
            if level == SOL_SOCKET && kind == SCM_RIGHTS {
                for i in 0..(len - 16) / 4 {
                    let p = at + 16 + i * 4;
                    fds.push(Fd(i32::from_ne_bytes(bytes[p..p + 4].try_into().unwrap_or([0xff; 4]))));
                }
            }
            at += (len + 7) & !7;
        }
        if cut {
            return Err(String::from("more descriptors came than this program takes at once"));
        }
        return Ok(Some(r as usize));
    }
}

/// Which of `fds` can be read (bit n: fds[n]; a closed or broken one counts as readable), after
/// `ms` at most (negative: no limit).
pub fn ready(fds: &[i32], ms: i32) -> Result<u32, String> {
    let each: Vec<(i32, i32)> = fds.iter().map(|&f| (f, POLLIN)).collect();
    poll(&each, ms)
}

/// Which of `fds` are ready for their events (POLLIN, POLLOUT; a closed or broken one counts
/// as ready; a negative descriptor never is), after `ms` at most (negative: no limit; a signal
/// meanwhile does not make it longer).
fn poll(fds: &[(i32, i32)], ms: i32) -> Result<u32, String> {
    // struct pollfd: fd, events, revents
    let mut p: Vec<[i32; 2]> = fds.iter().map(|&(f, events)| [f, events]).collect();
    let end = bb_core::util::tick_ms() + ms.max(0) as u64;
    let mut wait = ms;
    loop {
        // SAFETY: p holds fds.len() pollfd records.
        let r = unsafe { rt::os::poll(p.as_mut_ptr() as usize, p.len(), wait) };
        if r == EINTR {
            if ms >= 0 {
                wait = end.saturating_sub(bb_core::util::tick_ms()) as i32;
            }
            continue;
        }
        if r < 0 {
            return Err(err("waiting", r));
        }
        let mut set = 0u32;
        for (i, e) in p.iter().enumerate().take(32) {
            // revents: the upper half of the second word
            if (e[1] as u32 >> 16) != 0 {
                set |= 1 << i;
            }
        }
        return Ok(set);
    }
}

/// read(2) once -> how much (0: the end); an error as Err
pub fn read(fd: &Fd, buf: &mut [u8]) -> Result<usize, String> {
    loop {
        // SAFETY: buf lives during the call; the kernel writes at most its length.
        let r = unsafe { syscall6(SYS_READ, fd.0 as usize, buf.as_mut_ptr() as usize, buf.len(), 0, 0, 0) };
        if r == EINTR {
            continue;
        }
        return if r < 0 { Err(err("reading", r)) } else { Ok(r as usize) };
    }
}

/// Write all of `data` into the pipe `fd`; an other end that does not read is waited for until
/// `ms` are over.
pub fn put(fd: &Fd, data: &[u8], ms: u64) -> Result<(), String> {
    let end = bb_core::util::tick_ms() + ms;
    let mut at = 0usize;
    while at < data.len() {
        let left = end.saturating_sub(bb_core::util::tick_ms());
        if left == 0 || poll(&[(fd.0, POLLOUT)], left as i32)? == 0 {
            return Err(String::from("the other end does not read"));
        }
        // (a pipe that is ready takes PIPE_BUF bytes without waiting)
        let part = &data[at..data.len().min(at + 4096)];
        // SAFETY: part lives during the call.
        let r = unsafe { syscall6(SYS_WRITE, fd.0 as usize, part.as_ptr() as usize, part.len(), 0, 0, 0) };
        if r == EINTR || r == EAGAIN {
            continue;
        }
        if r < 0 {
            return Err(err("writing", r));
        }
        at += r as usize;
    }
    Ok(())
}

/// All the pipe `fd` brings until its other end is closed, within `ms` -> None when it is more
/// than `max` bytes.
pub fn take(fd: &Fd, max: usize, ms: u64) -> Result<Option<Vec<u8>>, String> {
    let end = bb_core::util::tick_ms() + ms;
    let mut out = Vec::new();
    let mut buf = alloc::vec![0u8; 64 << 10];
    loop {
        let left = end.saturating_sub(bb_core::util::tick_ms());
        if left == 0 || ready(&[fd.0], left as i32)? == 0 {
            return Err(String::from("the other end did not send all of it in time"));
        }
        let n = read(fd, &mut buf)?;
        if n == 0 {
            return Ok(Some(out));
        }
        if out.len() + n > max {
            return Ok(None);
        }
        out.extend_from_slice(&buf[..n]);
    }
}

/// All of `buf` from the place `at` of the file `fd` -> how much there was (pread(2): the
/// file's own place, which others reading it share, stays).
pub fn pread(fd: &Fd, buf: &mut [u8], at: u64) -> Result<usize, String> {
    let mut have = 0usize;
    while have < buf.len() {
        let rest = &mut buf[have..];
        // SAFETY: rest lives during the call; the kernel writes at most its length.
        let r = unsafe { syscall6(SYS_PREAD64, fd.0 as usize, rest.as_mut_ptr() as usize, rest.len(), (at + have as u64) as usize, 0, 0) };
        if r == EINTR {
            continue;
        }
        if r < 0 {
            return Err(err("reading", r));
        }
        if r == 0 {
            break;
        }
        have += r as usize;
    }
    Ok(have)
}

/// a pipe: the end to read from, the end to write to
pub fn pipe() -> Result<(Fd, Fd), String> {
    let mut fds = [-1i32; 2];
    // SAFETY: fds holds the two descriptors the kernel writes.
    let r = unsafe { syscall6(SYS_PIPE2, fds.as_mut_ptr() as usize, O_CLOEXEC, 0, 0, 0, 0) };
    if r < 0 {
        return Err(err("pipe", r));
    }
    Ok((Fd(fds[0]), Fd(fds[1])))
}

/// an eventfd of our own (to wake a waiting thread)
pub fn eventfd() -> Result<Fd, String> {
    // SAFETY: values only (EFD_CLOEXEC | EFD_NONBLOCK).
    let r = unsafe { syscall6(SYS_EVENTFD2, 0, O_CLOEXEC | 0x800, 0, 0, 0, 0) };
    if r < 0 {
        return Err(err("eventfd", r));
    }
    Ok(Fd(r as i32))
}

/// Take what an eventfd counted (nothing there: 0).
pub fn eventfd_take(fd: i32) -> u64 {
    let mut v = 0u64;
    // SAFETY: v is the 8 bytes an eventfd reads into.
    let r = unsafe { syscall6(SYS_READ, fd as usize, &mut v as *mut u64 as usize, 8, 0, 0, 0) };
    if r == 8 { v } else { 0 }
}

/// Count an eventfd up by one (wakes whoever waits on it).
pub fn eventfd_signal(fd: i32) -> bool {
    let v = 1u64;
    // SAFETY: v is the 8 bytes an eventfd takes.
    unsafe { syscall6(SYS_WRITE, fd as usize, &v as *const u64 as usize, 8, 0, 0, 0) == 8 }
}

/// the user this process runs as
pub fn uid() -> u32 {
    // SAFETY: no arguments.
    unsafe { syscall6(SYS_GETUID, 0, 0, 0, 0, 0, 0) as u32 }
}

/// the user the file `path` belongs to (None: it is not there)
pub fn owner(path: &str) -> Option<u32> {
    let mut p = Vec::from(path.as_bytes());
    p.push(0);
    // struct stat: st_uid at 28 on x86-64, at 24 in the generic layout (ARM64)
    let mut st = [0u8; 256];
    // SAFETY: p is a terminated path; st is larger than either struct stat.
    let r = unsafe { syscall6(SYS_NEWFSTATAT, rt::os::AT_FDCWD, p.as_ptr() as usize, st.as_mut_ptr() as usize, 0, 0, 0) };
    if r != 0 {
        return None;
    }
    let at = if cfg!(target_arch = "x86_64") { 28 } else { 24 };
    Some(u32::from_ne_bytes([st[at], st[at + 1], st[at + 2], st[at + 3]]))
}

/// the monotonic clock in nanoseconds (PipeWire's times)
pub fn now_ns() -> u64 {
    let mut ts = [0i64; 2];
    // SAFETY: ts is a struct timespec (CLOCK_MONOTONIC = 1).
    unsafe { syscall6(SYS_CLOCK_GETTIME, 1, ts.as_mut_ptr() as usize, 0, 0, 0, 0) };
    ts[0] as u64 * 1_000_000_000 + ts[1] as u64
}

/// where a symbolic link points ("/proc/self/exe": this program)
pub fn readlink(path: &str) -> Option<String> {
    let mut p = Vec::from(path.as_bytes());
    p.push(0);
    let mut buf = [0u8; 4096];
    // SAFETY: p is a terminated path, buf as long as said.
    let r = unsafe { syscall6(SYS_READLINKAT, rt::os::AT_FDCWD, p.as_ptr() as usize, buf.as_mut_ptr() as usize, buf.len(), 0, 0) };
    if r <= 0 || r as usize >= buf.len() {
        return None;
    }
    String::from_utf8(buf[..r as usize].to_vec()).ok()
}

/// A shared mapping of a descriptor (memory another process writes, too): its bytes are read
/// and written by place, each place checked against its length.
pub struct Map {
    base: usize,
    size: usize,
    /// where the asked-for part starts in the mapping (the offset rounded down to a page)
    skew: usize,
    len: usize,
}

// SAFETY: the mapping is plain shared memory; whoever holds the Map reads and writes it.
unsafe impl Send for Map {}

impl Map {
    /// Map `len` bytes of `fd` from `offset` (PROT_READ | PROT_WRITE when `write`).
    pub fn new(fd: i32, offset: u64, len: usize, write: bool) -> Result<Map, String> {
        if len == 0 {
            return Err(String::from("nothing to map"));
        }
        let mut last = 0isize;
        // (pages are 4 KiB on x86-64; ARM64 systems may have 16 or 64 KiB ones)
        for page in [4096u64, 16384, 65536] {
            let start = offset & !(page - 1);
            let skew = (offset - start) as usize;
            let size = skew + len;
            // SAFETY: a new shared mapping of the descriptor; the kernel picks the place.
            let r = unsafe { syscall6(SYS_MMAP, 0, size, if write { 3 } else { 1 }, 1, fd as usize, start as usize) };
            if r >= 0 || r < -4095 {
                return Ok(Map { base: r as usize, size, skew, len });
            }
            last = r;
            if r != -22 {
                break;
            }
        }
        Err(err("mapping shared memory", last))
    }

    pub fn len(&self) -> usize {
        self.len
    }

    fn at(&self, off: usize, n: usize) -> Option<usize> {
        (off.checked_add(n)? <= self.len).then_some(self.base + self.skew + off)
    }

    pub fn u32(&self, off: usize) -> u32 {
        // SAFETY: inside the mapping (at checks it); a volatile read of what another process
        // writes.
        self.at(off, 4).filter(|p| p % 4 == 0).map_or(0, |p| unsafe { core::ptr::read_volatile(p as *const u32) })
    }

    pub fn set_u32(&self, off: usize, v: u32) {
        if let Some(p) = self.at(off, 4).filter(|p| p % 4 == 0) {
            // SAFETY: inside the mapping, aligned.
            unsafe { core::ptr::write_volatile(p as *mut u32, v) };
        }
    }

    pub fn set_u64(&self, off: usize, v: u64) {
        if let Some(p) = self.at(off, 8).filter(|p| p % 8 == 0) {
            // SAFETY: inside the mapping, aligned.
            unsafe { core::ptr::write_volatile(p as *mut u64, v) };
        }
    }

    /// Count the 32-bit word at `off` down by one, atomically -> its new value.
    pub fn dec_i32(&self, off: usize) -> Option<i32> {
        let p = self.at(off, 4).filter(|p| p % 4 == 0)?;
        // SAFETY: inside the mapping, aligned; other processes change it atomically as well.
        let a = unsafe { &*(p as *const core::sync::atomic::AtomicI32) };
        Some(a.fetch_sub(1, core::sync::atomic::Ordering::SeqCst) - 1)
    }

    /// Set the u32 at `off` to `new` if it is `old` (atomically) -> whether it was.
    pub fn swap_u32(&self, off: usize, old: u32, new: u32) -> bool {
        let Some(p) = self.at(off, 4).filter(|p| p % 4 == 0) else { return false };
        // SAFETY: inside the mapping, aligned; other processes change it atomically as well.
        let a = unsafe { &*(p as *const core::sync::atomic::AtomicU32) };
        a.compare_exchange(old, new, core::sync::atomic::Ordering::SeqCst, core::sync::atomic::Ordering::SeqCst).is_ok()
    }

    /// the bytes from `off`, `n` of them (None: outside the mapping)
    pub fn bytes(&self, off: usize, n: usize) -> Option<&[u8]> {
        let p = self.at(off, n)?;
        // SAFETY: inside the mapping, which lives as long as self; another process may write
        // it meanwhile (the frame it hands over it leaves alone until it is given back).
        Some(unsafe { core::slice::from_raw_parts(p as *const u8, n) })
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: the mapping new() made.
        unsafe { syscall6(SYS_MUNMAP, self.base, self.size, 0, 0, 0, 0) };
    }
}
