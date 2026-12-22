// console -- the terminal this program runs in, while it shows another machine's (bb shell)
//
//   is_terminal()       a person sits at it: standard input and output are both a terminal
//   Raw::new()          every key comes as it is typed, and what is written goes to the screen as
//                       it is; the terminal is as before once the Raw is dropped
//   raw.read(buf)       the next keys, as a terminal sends them (UTF-8, escape sequences)
//   size()              its columns and rows
//   write(bytes)        to standard output, as it is; false: nobody reads that any more
//   asked_to_end()      somebody wants this program to end (SIGTERM, SIGHUP, SIGINT, SIGQUIT): it
//                       should leave by the usual way, so that the terminal is put back
//
// Windows: the console's virtual terminal modes for both directions (Windows 10 on) and UTF-8;
// the keys are read as UTF-16, as reading them in a code page loses every umlaut.  Linux and
// macOS: termios.
//
// One of the files of bb_exec with `unsafe` (as sys.rs, pty.rs and desk/unix.rs).
#![allow(unsafe_code)]

use alloc::string::String;

/// both ends of this program are a terminal
pub fn is_terminal() -> bool {
    imp::is_terminal()
}

/// columns and rows (None: no terminal, or one that does not say)
pub fn size() -> Option<(u16, u16)> {
    imp::size().filter(|s| s.0 > 0 && s.1 > 0)
}

/// Standard output, all of it -> false: that did not work (what reads it has ended)
pub fn write(mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        match imp::write(bytes) {
            Some(n) => bytes = &bytes[n.min(bytes.len())..],
            None => return false,
        }
    }
    true
}

/// whether this program was asked to end since the Raw was made
pub fn asked_to_end() -> bool {
    imp::asked_to_end()
}

/// the terminal in raw mode, until this is dropped
pub struct Raw {
    imp: imp::Raw,
}

impl Raw {
    pub fn new() -> Result<Raw, String> {
        imp::Raw::new().map(|imp| Raw { imp })
    }

    /// wait for the next keys (None: there are no more)
    pub fn read(&self, buf: &mut [u8]) -> Option<usize> {
        self.imp.read(buf)
    }

    /// the terminal as it was before (also while another thread waits in read)
    pub fn restore(&self) {
        self.imp.restore();
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        self.imp.restore();
    }
}

#[cfg(windows)]
mod imp {
    use alloc::format;
    use alloc::string::String;
    use plat::sync::Mutex;

    /// CONSOLE_SCREEN_BUFFER_INFO: the size, the cursor, attributes, the window (left, top,
    /// right, bottom), the largest window
    #[repr(C)]
    #[derive(Default)]
    struct BufferInfo {
        size: [i16; 2],
        cursor: [i16; 2],
        attributes: u16,
        window: [i16; 4],
        max: [i16; 2],
    }

    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn GetStdHandle(kind: u32) -> isize;
        fn GetConsoleMode(h: isize, mode: *mut u32) -> i32;
        fn SetConsoleMode(h: isize, mode: u32) -> i32;
        fn GetConsoleOutputCP() -> u32;
        fn SetConsoleOutputCP(cp: u32) -> i32;
        fn GetConsoleScreenBufferInfo(h: isize, info: *mut BufferInfo) -> i32;
        fn ReadConsoleW(h: isize, buf: *mut u16, n: u32, read: *mut u32, control: usize) -> i32;
        fn SetConsoleCtrlHandler(handler: usize, add: i32) -> i32;
        fn WriteFile(h: isize, buf: *const u8, n: u32, done: *mut u32, ov: usize) -> i32;
        fn GetLastError() -> u32;
    }

    const STDIN: u32 = -10i32 as u32;
    const STDOUT: u32 = -11i32 as u32;
    /// what the modes have on: input as VT sequences (marking text with the mouse stays as it
    /// was: quick edit); output processed, as VT sequences, and a line feed that only goes down
    const QUICK_EDIT: u32 = 0x40 | 0x80;
    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x200;
    const OUTPUT: u32 = 0x1 | 0x4 | 0x8;
    const UTF8: u32 = 65001;

    fn std(kind: u32) -> isize {
        // SAFETY: a value only; the handle belongs to the process.
        unsafe { GetStdHandle(kind) }
    }

    fn mode(kind: u32) -> Option<u32> {
        let mut m = 0;
        // SAFETY: one word for the mode; a handle that is no console's gives an error.
        (unsafe { GetConsoleMode(std(kind), &mut m) } != 0).then_some(m)
    }

    pub fn is_terminal() -> bool {
        mode(STDIN).is_some() && mode(STDOUT).is_some()
    }

    pub fn size() -> Option<(u16, u16)> {
        let mut i = BufferInfo::default();
        // SAFETY: the record has the system's layout.
        let ok = unsafe { GetConsoleScreenBufferInfo(std(STDOUT), &mut i) } != 0;
        // (the window, not the buffer behind it with its thousands of rows)
        ok.then_some(((i.window[2] - i.window[0] + 1).max(0) as u16, (i.window[3] - i.window[1] + 1).max(0) as u16))
    }

    pub fn write(bytes: &[u8]) -> Option<usize> {
        let mut n = 0;
        // SAFETY: the bytes live during the call.
        (unsafe { WriteFile(std(STDOUT), bytes.as_ptr(), bytes.len().min(32 << 10) as u32, &mut n, 0) } != 0).then_some(n as usize)
    }

    pub fn asked_to_end() -> bool {
        false
    }

    /// Ctrl+C and Ctrl+Break end nothing here while the terminal is another machine's
    unsafe extern "system" fn hear_nothing(event: u32) -> i32 {
        (event <= 1) as i32
    }

    pub struct Raw {
        input: u32,
        output: u32,
        cp: u32,
        /// the first half of a character of two units that came alone
        half: Mutex<Option<u16>>,
    }

    impl Raw {
        pub fn new() -> Result<Raw, String> {
            let (Some(input), Some(output)) = (mode(STDIN), mode(STDOUT)) else { return Err(String::from("this is no console")) };
            // SAFETY: a value only.
            let raw = Raw { input, output, cp: unsafe { GetConsoleOutputCP() }, half: Mutex::new(None) };
            // SAFETY: modes of this process's own console; dropping `raw` puts them back.
            unsafe {
                if SetConsoleMode(std(STDOUT), OUTPUT) == 0 || SetConsoleMode(std(STDIN), input & QUICK_EDIT | ENABLE_VIRTUAL_TERMINAL_INPUT) == 0 {
                    return Err(format!("this console cannot show another machine's terminal: that needs Windows 10 (system error {})", GetLastError()));
                }
                SetConsoleOutputCP(UTF8);
                SetConsoleCtrlHandler(hear_nothing as *const () as usize, 1);
            }
            Ok(raw)
        }

        pub fn read(&self, buf: &mut [u8]) -> Option<usize> {
            let mut units = [0u16; 1024];
            let mut half = self.half.lock();
            let have = half.is_some() as usize;
            if let Some(h) = half.take() {
                units[0] = h;
            }
            // (a unit takes three bytes at most)
            let room = (buf.len() / 3).min(units.len()).saturating_sub(have);
            let mut n = 0u32;
            // SAFETY: the buffer has room for as many units as the call is told.
            if unsafe { ReadConsoleW(std(STDIN), units[have..].as_mut_ptr(), room as u32, &mut n, 0) } == 0 {
                return None;
            }
            let mut got = &units[..have + (n as usize).min(room)];
            if let Some(last) = got.last().copied().filter(|u| (0xD800..0xDC00).contains(u)) {
                *half = Some(last);
                got = &got[..got.len() - 1];
            }
            let mut at = 0;
            for c in char::decode_utf16(got.iter().copied()) {
                let c = c.unwrap_or('\u{FFFD}');
                at += c.encode_utf8(&mut buf[at..]).len();
            }
            Some(at)
        }

        pub fn restore(&self) {
            // SAFETY: as they were when `new` read them.
            unsafe {
                SetConsoleMode(std(STDIN), self.input);
                SetConsoleMode(std(STDOUT), self.output);
                SetConsoleOutputCP(self.cp);
                SetConsoleCtrlHandler(hear_nothing as *const () as usize, 0);
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use alloc::format;
    use alloc::string::String;
    use core::sync::atomic::AtomicBool;
    use core::sync::atomic::AtomicI32;
    use core::sync::atomic::Ordering::SeqCst;
    use rt::os::{syscall3, syscall6, SYS_IOCTL, SYS_READ, SYS_RT_SIGPROCMASK, SYS_WRITE};

    const TCGETS: usize = 0x5401;
    /// (what was typed and not read yet stays: TCSETSW)
    const TCSETSW: usize = 0x5403;
    const TIOCGWINSZ: usize = 0x5413;
    #[cfg(target_arch = "x86_64")]
    const SYS_SIGNALFD4: usize = 289;
    #[cfg(target_arch = "aarch64")]
    const SYS_SIGNALFD4: usize = 74;
    /// SIGHUP, SIGINT, SIGQUIT, SIGTERM, bit n - 1 for signal n
    const ENDING: u64 = 1 << 0 | 1 << 1 | 1 << 2 | 1 << 14;

    /// struct termios of the kernel: the four flag words (input, output, control, local), then
    /// the line discipline and the control characters as bytes
    type Termios = [u32; 12];

    static SIGNALS: AtomicI32 = AtomicI32::new(-1);
    static ENDED: AtomicBool = AtomicBool::new(false);

    fn get(fd: usize) -> Option<Termios> {
        let mut t = [0u32; 12];
        // SAFETY: the record is larger than the 36 bytes the kernel writes.
        (unsafe { syscall3(SYS_IOCTL, fd, TCGETS, t.as_mut_ptr() as usize) } == 0).then_some(t)
    }

    pub fn is_terminal() -> bool {
        get(0).is_some() && get(1).is_some()
    }

    pub fn size() -> Option<(u16, u16)> {
        let mut w = [0u16; 4];
        // SAFETY: struct winsize: rows, columns, two that nobody uses.
        (unsafe { syscall3(SYS_IOCTL, 1, TIOCGWINSZ, w.as_mut_ptr() as usize) } == 0).then_some((w[1], w[0]))
    }

    pub fn write(bytes: &[u8]) -> Option<usize> {
        // SAFETY: the bytes live during the call.
        match unsafe { syscall3(SYS_WRITE, 1, bytes.as_ptr() as usize, bytes.len()) } {
            // (EINTR, EAGAIN: a terminal somebody made non-blocking is full for the moment)
            -4 => Some(0),
            -11 => {
                plat::sleep_ms(5);
                Some(0)
            }
            n if n > 0 => Some(n as usize),
            _ => None,
        }
    }

    pub fn asked_to_end() -> bool {
        let fd = SIGNALS.load(SeqCst);
        // struct signalfd_siginfo
        let mut info = [0u8; 128];
        // SAFETY: a descriptor that never waits, and a record of the size it writes.
        if fd >= 0 && unsafe { syscall3(SYS_READ, fd as usize, info.as_mut_ptr() as usize, info.len()) } > 0 {
            ENDED.store(true, SeqCst);
        }
        ENDED.load(SeqCst)
    }

    pub struct Raw {
        before: Termios,
    }

    impl Raw {
        /// (before the program starts its threads: they take over which signals wait)
        pub fn new() -> Result<Raw, String> {
            let before = get(0).ok_or("this is no terminal")?;
            let mut t = before;
            // as cfmakeraw(3): no key means anything here, no character is changed on the way out
            t[0] &= !(0x1 | 0x2 | 0x8 | 0x20 | 0x40 | 0x80 | 0x100 | 0x400);
            t[1] &= !0x1;
            t[2] = t[2] & !(0x30 | 0x100) | 0x30;
            t[3] &= !(0x1 | 0x2 | 0x8 | 0x40 | 0x8000);
            // c_cc follows c_line, a byte: VTIME (5) is byte 22 and VMIN (6) byte 23
            let mut five = t[5].to_ne_bytes();
            (five[2], five[3]) = (0, 1);
            t[5] = u32::from_ne_bytes(five);
            let set = [ENDING];
            // SAFETY: a signal set of 8 bytes; the signals wait at the descriptor instead of
            // ending the program with the terminal left as it is.
            unsafe {
                if SIGNALS.load(SeqCst) < 0 {
                    syscall6(SYS_RT_SIGPROCMASK, 0, set.as_ptr() as usize, 0, 8, 0, 0);
                    let fd = syscall6(SYS_SIGNALFD4, usize::MAX, set.as_ptr() as usize, 8, 0x80800, 0, 0);
                    SIGNALS.store(fd as i32, SeqCst);
                }
            }
            // SAFETY: the record get() filled, with some bits changed.
            let r = unsafe { syscall3(SYS_IOCTL, 0, TCSETSW, t.as_ptr() as usize) };
            if r < 0 {
                return Err(format!("the terminal cannot be used for another machine's (system error {})", -r));
            }
            Ok(Raw { before })
        }

        pub fn read(&self, buf: &mut [u8]) -> Option<usize> {
            plat::read_stdin(buf).ok().filter(|n| *n > 0)
        }

        pub fn restore(&self) {
            // SAFETY: the record as get() read it.
            unsafe { syscall3(SYS_IOCTL, 0, TCSETSW, self.before.as_ptr() as usize) };
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use alloc::format;
    use alloc::string::String;
    use core::ffi::{c_int, c_ulong};
    use core::sync::atomic::AtomicBool;
    use core::sync::atomic::Ordering::SeqCst;

    /// struct termios: four flag words, 20 control characters, two speeds (72 bytes)
    type Termios = [u64; 9];

    unsafe extern "C" {
        fn tcgetattr(fd: c_int, t: *mut Termios) -> c_int;
        fn tcsetattr(fd: c_int, when: c_int, t: *const Termios) -> c_int;
        fn cfmakeraw(t: *mut Termios);
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
        fn signal(sig: c_int, handler: usize) -> usize;
        #[link_name = "write"]
        fn c_write(fd: c_int, buf: *const u8, n: usize) -> isize;
        fn __error() -> *mut c_int;
    }

    const TIOCGWINSZ: c_ulong = 0x4008_7468;
    const TCSADRAIN: c_int = 1;
    /// SIGHUP, SIGINT, SIGQUIT, SIGTERM
    const ENDING: [c_int; 4] = [1, 2, 3, 15];

    static ENDED: AtomicBool = AtomicBool::new(false);

    extern "C" fn note(_sig: c_int) {
        ENDED.store(true, SeqCst);
    }

    fn get(fd: c_int) -> Option<Termios> {
        let mut t = [0u64; 9];
        // SAFETY: the record has the system's size.
        (unsafe { tcgetattr(fd, &mut t) } == 0).then_some(t)
    }

    pub fn is_terminal() -> bool {
        get(0).is_some() && get(1).is_some()
    }

    pub fn size() -> Option<(u16, u16)> {
        let mut w = [0u16; 4];
        // SAFETY: struct winsize: rows, columns, two that nobody uses.
        (unsafe { ioctl(1, TIOCGWINSZ, w.as_mut_ptr()) } == 0).then_some((w[1], w[0]))
    }

    pub fn write(bytes: &[u8]) -> Option<usize> {
        // SAFETY: the bytes live during the call; the thread's own error number.
        match unsafe { (c_write(1, bytes.as_ptr(), bytes.len()), *__error()) } {
            (n, _) if n > 0 => Some(n as usize),
            // (EINTR, EAGAIN: a terminal somebody made non-blocking is full for the moment)
            (n, 4 | 35) if n < 0 => {
                plat::sleep_ms(5);
                Some(0)
            }
            _ => None,
        }
    }

    pub fn asked_to_end() -> bool {
        ENDED.load(SeqCst)
    }

    pub struct Raw {
        before: Termios,
    }

    impl Raw {
        pub fn new() -> Result<Raw, String> {
            let before = get(0).ok_or("this is no terminal")?;
            let mut t = before;
            // SAFETY: the record get() filled; the handler stores one flag and nothing else.
            let r = unsafe {
                cfmakeraw(&mut t);
                for s in ENDING {
                    signal(s, note as *const () as usize);
                }
                tcsetattr(0, TCSADRAIN, &t)
            };
            if r != 0 {
                return Err(format!("the terminal cannot be used for another machine's (tcsetattr gives {})", r));
            }
            Ok(Raw { before })
        }

        pub fn read(&self, buf: &mut [u8]) -> Option<usize> {
            plat::read_stdin(buf).ok().filter(|n| *n > 0)
        }

        pub fn restore(&self) {
            // SAFETY: the record as get() read it.
            unsafe { tcsetattr(0, TCSADRAIN, &self.before) };
        }
    }
}
