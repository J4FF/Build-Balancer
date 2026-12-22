// pty -- a shell on a terminal of its own: what a main machine's terminal on this machine is
// (bb-worker's shell.rs)
//
//   Pty::open(&Start)      the login shell of the user this program runs as (Windows: PowerShell,
//                          else cmd), on a pseudo terminal of so many columns and rows -- or,
//                          with `tty` off, on pipes: a list of commands is read from there, and
//                          the answer has no prompts and no colours in it
//   pty.read(buf)          what it wrote: waits a moment (Windows: until something comes);
//                          Some(0): nothing yet, None: its end
//   pty.write(bytes)       what is typed; waits while the shell takes none
//   pty.close_input()      the end of the list of commands (pipes)
//   pty.resize(cols, rows)
//   pty.exited()           the shell's exit code once it ended
//   pty.end()              the shell and everything started in it are ended, also what went to
//                          the background; read() comes to its end then
//
// Every call may come from another thread than the others.
//
// Windows: ConPTY (Windows 10 1809 on; its functions are looked up when they are needed, so the
// programs start on older ones, too).  All processes are in a job object that ends them, also
// when this program is ended.
// Linux: /dev/ptmx through the system calls of rt::os (the programs are static and have no C
// library), macOS: posix_openpt and posix_spawn of libSystem.  The shell leads a session of its
// own with the terminal as the controlling one, so Ctrl+C, Ctrl+Z and the size reach whoever
// runs in front.  An interactive shell puts every command into a process group of its own: at the
// end the session's processes are looked for one by one (Linux: also those that left the
// session, by a variable in their environment that all of them inherit).
//
// One of the files of bb_exec with `unsafe` (as sys.rs, console.rs and desk/unix.rs).
#![allow(unsafe_code)]

use alloc::string::String;

/// how a session starts
pub struct Start<'a> {
    /// a terminal (false: pipes, for a list of commands)
    pub tty: bool,
    pub cols: u16,
    pub rows: u16,
    /// the row the first line goes to (Windows: from 2 on what is above it stays, else the
    /// screen is cleared; elsewhere a shell starts where the cursor is)
    pub row: u16,
    /// an id of ours that no other session has: what is started in it is known by it
    pub mark: &'a str,
}

pub struct Pty {
    imp: imp::Pty,
}

impl Pty {
    pub fn open(s: &Start) -> Result<Pty, String> {
        if s.mark.is_empty() || !s.mark.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(String::from("a session needs a name of letters and digits"));
        }
        // (a job that starts at the same moment is told apart by being new: run.rs)
        let _one = crate::run::SPAWN.lock();
        imp::open(s).map(|imp| Pty { imp })
    }

    /// the shell's program, for the log and the person at the other end
    pub fn shell(&self) -> &str {
        &self.imp.shell
    }

    pub fn read(&self, buf: &mut [u8]) -> Option<usize> {
        self.imp.read(buf)
    }

    /// all of it (false: nobody reads there any more)
    pub fn write(&self, bytes: &[u8]) -> bool {
        self.imp.write(bytes)
    }

    pub fn close_input(&self) {
        self.imp.close_input();
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        self.imp.resize(cols.clamp(1, 1000), rows.clamp(1, 1000));
    }

    pub fn exited(&self) -> Option<i32> {
        self.imp.exited()
    }

    pub fn end(&self) {
        self.imp.end();
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.imp.end();
    }
}

#[cfg(windows)]
mod imp {
    use super::Start;
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::sync::atomic::AtomicBool;
    use core::sync::atomic::Ordering::SeqCst;
    use plat::sync::Mutex;

    #[repr(C)]
    struct StartupInfo {
        cb: u32,
        rest: [u32; 25],
    }
    #[repr(C)]
    struct StartupEx {
        info: StartupInfo,
        attrs: usize,
    }
    #[repr(C)]
    struct Security {
        size: u32,
        descriptor: usize,
        inherit: i32,
    }

    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn CreatePipe(read: *mut isize, write: *mut isize, sa: *const Security, size: u32) -> i32;
        fn SetHandleInformation(h: isize, mask: u32, flags: u32) -> i32;
        fn CloseHandle(h: isize) -> i32;
        fn GetLastError() -> u32;
        fn CreateProcessW(app: *const u16, cmd: *mut u16, pa: usize, ta: usize, inherit: i32, flags: u32, env: usize, dir: *const u16, si: *const StartupInfo, pi: *mut [isize; 3]) -> i32;
        fn InitializeProcThreadAttributeList(list: usize, count: u32, flags: u32, size: *mut usize) -> i32;
        fn UpdateProcThreadAttribute(list: usize, flags: u32, attr: usize, value: usize, size: usize, old: usize, returned: usize) -> i32;
        fn DeleteProcThreadAttributeList(list: usize);
        fn CreateJobObjectW(sa: usize, name: *const u16) -> isize;
        fn SetInformationJobObject(job: isize, class: u32, info: *const u8, size: u32) -> i32;
        fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
        fn TerminateJobObject(job: isize, code: u32) -> i32;
        fn TerminateProcess(process: isize, code: u32) -> i32;
        fn ResumeThread(thread: isize) -> u32;
        fn GetExitCodeProcess(process: isize, code: *mut u32) -> i32;
        fn WaitForSingleObject(h: isize, ms: u32) -> u32;
        fn ReadFile(h: isize, buf: *mut u8, n: u32, done: *mut u32, ov: usize) -> i32;
        fn WriteFile(h: isize, buf: *const u8, n: u32, done: *mut u32, ov: usize) -> i32;
        fn LoadLibraryExW(name: *const u16, file: isize, flags: u32) -> isize;
        fn GetProcAddress(module: isize, name: *const u8) -> usize;
        fn SetConsoleCtrlHandler(handler: usize, add: i32) -> i32;
    }
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn RtlGetCurrentPeb() -> *const u8;
    }

    type Create = unsafe extern "system" fn(u32, isize, isize, u32, *mut isize) -> i32;
    type Resize = unsafe extern "system" fn(isize, u32) -> i32;
    type Close = unsafe extern "system" fn(isize);

    const PSEUDOCONSOLE: usize = 0x20016;
    const HANDLE_LIST: usize = 0x20002;
    const CREATE_SUSPENDED: u32 = 0x4;
    const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x80000;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    struct Handle(isize);
    impl Drop for Handle {
        fn drop(&mut self) {
            if self.0 != 0 && self.0 != -1 {
                // SAFETY: a handle this value owns.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    pub struct Pty {
        pub shell: String,
        output: Handle,
        input: Mutex<Option<Handle>>,
        /// the pseudo console (0: none, or closed already)
        console: Mutex<isize>,
        /// it asks for the cursor's place, and was given it: the question is not for the
        /// person's terminal (whose answer would be a key to the shell: F3)
        asks: AtomicBool,
        job: Handle,
        process: Handle,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(core::iter::once(0)).collect()
    }

    fn error() -> u32 {
        // SAFETY: reads the thread's last error.
        unsafe { GetLastError() }
    }

    /// a function of kernel32 that this Windows may not have (0)
    fn late(name: &core::ffi::CStr) -> usize {
        let dll = wide("kernel32.dll");
        // SAFETY: both names end with NUL; 0x800: from the system's folder only.  The module
        // stays loaded for the process.
        unsafe {
            let m = LoadLibraryExW(dll.as_ptr(), 0, 0x800);
            if m == 0 { 0 } else { GetProcAddress(m, name.as_ptr().cast()) }
        }
    }

    fn pipe() -> Result<(Handle, Handle), String> {
        let (mut r, mut w) = (0, 0);
        // SAFETY: two places for the handles; none is inherited.
        if unsafe { CreatePipe(&mut r, &mut w, core::ptr::null(), 64 << 10) } == 0 {
            return Err(format!("no pipe for the terminal (system error {})", error()));
        }
        Ok((Handle(r), Handle(w)))
    }

    /// Whether this process ignores Ctrl+C -- a program started in a process group of its own
    /// does, and hands that on to all it starts: Ctrl+C would end nothing in the terminal.
    fn ignores_ctrl_c() -> bool {
        // SAFETY: the process's own environment block lives as long as it does; on 64 bit its
        // ProcessParameters pointer is at 0x20, and their ConsoleFlags (bit 0: ignored) at 0x18.
        unsafe {
            let peb = RtlGetCurrentPeb();
            let params = *(peb.add(0x20) as *const *const u8);
            !params.is_null() && *(params.add(0x18) as *const u32) & 1 != 0
        }
    }

    /// the program and its command line: PowerShell, else cmd
    fn shell(tty: bool) -> (String, String) {
        let root = plat::env("SystemRoot").unwrap_or_else(|| String::from("C:\\Windows"));
        let powershell = format!("{}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe", root);
        let cmd = format!("{}\\System32\\cmd.exe", root);
        let have = plat::file_exists(&powershell) == 1;
        match (have, tty) {
            (true, true) => (powershell.clone(), format!("\"{}\" -NoLogo", powershell)),
            (false, true) => (cmd.clone(), format!("\"{}\"", cmd)),
            // (UTF-8 both ways: with the console's old code page every umlaut would be lost)
            (true, false) => (cmd, format!("cmd.exe /d /c \"chcp 65001 >nul & \"{}\" -NoLogo -InputFormat Text -OutputFormat Text -Command -\"", powershell)),
            (false, false) => (cmd, String::from("cmd.exe /d /q /k \"chcp 65001 >nul & prompt $S\"")),
        }
    }

    pub fn open(s: &Start) -> Result<Pty, String> {
        let (in_r, in_w) = pipe()?;
        let (out_r, out_w) = pipe()?;
        let mut console = 0isize;
        let below = s.tty && s.row > 1 && s.row <= s.rows;
        if s.tty {
            let create = late(c"CreatePseudoConsole");
            if create == 0 {
                return Err(String::from("this Windows has no pseudo terminals: a terminal needs Windows 10 version 1809 or later"));
            }
            // SAFETY: CreatePseudoConsole(COORD, HANDLE, HANDLE, DWORD, HPCON *).
            let create: Create = unsafe { core::mem::transmute(create) };
            let size = s.cols.clamp(1, 1000) as u32 | (s.rows.clamp(1, 1000) as u32) << 16;
            if below {
                // PSEUDOCONSOLE_INHERIT_CURSOR: it asks where the cursor is before anything
                // else, and this is the answer
                let place = format!("\x1b[{};1R", s.row);
                let mut n = 0;
                // SAFETY: some bytes into an empty pipe.
                unsafe { WriteFile(in_w.0, place.as_ptr(), place.len() as u32, &mut n, 0) };
            }
            // SAFETY: the console takes copies of the two pipe ends.
            let r = unsafe { create(size, in_r.0, out_w.0, below as u32, &mut console) };
            if r < 0 || console == 0 {
                return Err(format!("Windows gives no pseudo terminal (error {:#x})", r));
            }
        } else {
            for h in [in_r.0, out_w.0] {
                // SAFETY: the two ends the shell gets are inherited, by it alone (the list below).
                if unsafe { SetHandleInformation(h, 1, 1) } == 0 {
                    return Err(format!("no pipe for the shell (system error {})", error()));
                }
            }
        }
        // (from here on dropped with everything it holds, whatever goes wrong)
        // SAFETY: a job object without a name.
        let job = Handle(unsafe { CreateJobObjectW(0, core::ptr::null()) });
        let mut pty = Pty { shell: String::new(), output: out_r, input: Mutex::new(Some(in_w)), console: Mutex::new(console), asks: AtomicBool::new(below), job, process: Handle(0) };
        // JOBOBJECT_EXTENDED_LIMIT_INFORMATION with KILL_ON_JOB_CLOSE: its processes end with it
        let mut limits = [0u64; 18];
        limits[2] = 0x2000;
        // SAFETY: the record is as long as the call is told.
        if pty.job.0 == 0 || unsafe { SetInformationJobObject(pty.job.0, 9, limits.as_ptr().cast(), 144) } == 0 {
            return Err(format!("no job object for the shell (system error {})", error()));
        }
        let (program, line) = shell(s.tty);
        let (app, mut line) = (wide(&program), wide(&line));
        let home = plat::env("USERPROFILE").filter(|d| plat::file_exists(d) == 2).map(|d| wide(&d));
        let mut size = 0usize;
        // SAFETY: asks for the size of a list with one attribute.
        unsafe { InitializeProcThreadAttributeList(0, 1, 0, &mut size) };
        let mut attrs = alloc::vec![0usize; size.div_ceil(core::mem::size_of::<usize>())];
        let list = attrs.as_mut_ptr() as usize;
        // SAFETY: the buffer has the size asked for.
        if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) } == 0 {
            return Err(format!("the shell cannot be started (system error {})", error()));
        }
        let mut si = StartupEx { info: StartupInfo { cb: 112, rest: [0; 25] }, attrs: list };
        // STARTF_USESTDHANDLES: with a console the three are none, or the shell would write to
        // where this program's own output goes
        si.info.rest[14] = 0x100;
        let ends = [in_r.0, out_w.0];
        if !s.tty {
            for (at, h) in [(19, in_r.0), (21, out_w.0), (23, out_w.0)] {
                si.info.rest[at] = h as u32;
                si.info.rest[at + 1] = (h as u64 >> 32) as u32;
            }
        }
        let (attr, value, len) = if s.tty { (PSEUDOCONSOLE, console as usize, 8) } else { (HANDLE_LIST, ends.as_ptr() as usize, 16) };
        let flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | if s.tty { 0 } else { CREATE_NO_WINDOW };
        let ignored = ignores_ctrl_c();
        let mut pi = [0isize; 3];
        // SAFETY: live, NUL-terminated strings and a live attribute list; the child is started
        // suspended and joins the job before it runs.  Ctrl+C is heard by default for the
        // moment the child takes that over.
        let (ok, e) = unsafe {
            if ignored {
                SetConsoleCtrlHandler(0, 0);
            }
            let ok = UpdateProcThreadAttribute(list, 0, attr, value, len, 0, 0) != 0
                && CreateProcessW(app.as_ptr(), line.as_mut_ptr(), 0, 0, !s.tty as i32, flags, 0, home.as_ref().map_or(core::ptr::null(), |h| h.as_ptr()), &si.info, &mut pi) != 0;
            let e = GetLastError();
            if ignored {
                SetConsoleCtrlHandler(0, 1);
            }
            DeleteProcThreadAttributeList(list);
            (ok, e)
        };
        if !ok {
            return Err(format!("{} cannot be started (system error {})", program, e));
        }
        pty.process = Handle(pi[0]);
        let thread = Handle(pi[1]);
        // SAFETY: the process and its thread were just made, and the process is still suspended.
        unsafe {
            if AssignProcessToJobObject(pty.job.0, pty.process.0) == 0 {
                let e = error();
                TerminateProcess(pty.process.0, 1);
                return Err(format!("the shell cannot be held in a job object (system error {})", e));
            }
            ResumeThread(thread.0);
        }
        pty.shell = String::from(if program.ends_with("powershell.exe") || !s.tty && plat::file_exists(&program.replace("cmd.exe", "WindowsPowerShell\\v1.0\\powershell.exe")) == 1 { "PowerShell" } else { "cmd" });
        Ok(pty)
    }

    impl Pty {
        pub fn read(&self, buf: &mut [u8]) -> Option<usize> {
            let mut n = 0u32;
            // SAFETY: the buffer is as long as the call is told; the handle lives with self.
            let ok = unsafe { ReadFile(self.output.0, buf.as_mut_ptr(), buf.len().min(1 << 20) as u32, &mut n, 0) };
            if ok == 0 {
                return None;
            }
            const QUESTION: &[u8] = b"\x1b[6n";
            let n = (n as usize).min(buf.len());
            if self.asks.load(SeqCst)
                && let Some(at) = buf[..n].windows(QUESTION.len()).position(|w| w == QUESTION)
            {
                self.asks.store(false, SeqCst);
                buf.copy_within(at + QUESTION.len()..n, at);
                return Some(n - QUESTION.len());
            }
            Some(n)
        }

        pub fn write(&self, mut bytes: &[u8]) -> bool {
            let input = self.input.lock();
            let Some(h) = input.as_ref() else { return false };
            while !bytes.is_empty() {
                let mut n = 0u32;
                // SAFETY: the bytes live during the call.
                if unsafe { WriteFile(h.0, bytes.as_ptr(), bytes.len().min(4096) as u32, &mut n, 0) } == 0 {
                    return false;
                }
                bytes = &bytes[(n as usize).min(bytes.len())..];
            }
            true
        }

        pub fn close_input(&self) {
            self.input.lock().take();
        }

        pub fn resize(&self, cols: u16, rows: u16) {
            let (f, console) = (late(c"ResizePseudoConsole"), self.console.lock());
            if f != 0 && *console != 0 {
                // SAFETY: ResizePseudoConsole(HPCON, COORD) on a console that stays open while
                // its lock is held.
                let f: Resize = unsafe { core::mem::transmute(f) };
                unsafe { f(*console, cols as u32 | (rows as u32) << 16) };
            }
        }

        pub fn exited(&self) -> Option<i32> {
            let mut code = 0u32;
            // SAFETY: the process handle lives with self.
            unsafe { (WaitForSingleObject(self.process.0, 0) == 0 && GetExitCodeProcess(self.process.0, &mut code) != 0).then_some(code as i32) }
        }

        /// (what the console still holds of the output comes through read() meanwhile: before
        /// Windows 11 24H2 closing it waits for that)
        pub fn end(&self) {
            // SAFETY: the job holds the shell and what it started, nothing else.
            unsafe { TerminateJobObject(self.job.0, 1) };
            let console = core::mem::take(&mut *self.console.lock());
            let f = late(c"ClosePseudoConsole");
            if console != 0 && f != 0 {
                // SAFETY: ClosePseudoConsole(HPCON), once: it is taken out above.
                let f: Close = unsafe { core::mem::transmute(f) };
                unsafe { f(console) };
            }
            self.close_input();
        }
    }
}

/// what Linux and macOS have in common: the user's shell, its environment, and the session's end
#[cfg(unix)]
mod unix {
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;

    /// Variables of the program that runs here, not of a person's session: how systemd talks to
    /// a service, and where bb and the worker keep their files in a test.
    const OURS: &[&str] = &["NOTIFY_SOCKET", "INVOCATION_ID", "JOURNAL_STREAM", "WATCHDOG_PID", "WATCHDOG_USEC", "LISTEN_FDS", "LISTEN_PID", "LISTEN_FDNAMES", "BB_CONFIG"];
    /// the variable what a session starts is known by
    pub const MARK: &str = "BUILD_BALANCER_TERMINAL";

    /// a user: the name, the home folder, the login shell ("" where it is not known)
    #[derive(Default)]
    pub struct User {
        pub name: String,
        pub home: String,
        pub shell: String,
    }

    /// The shell to run: the user's, unless there is none for a login (a service's user has
    /// "nologin" there -- whoever allowed a terminal here wants one).
    pub fn shell(user: &User) -> String {
        let env = plat::env("SHELL").unwrap_or_default();
        let no_login = |s: &str| s.ends_with("/nologin") || s.ends_with("/false");
        [user.shell.as_str(), env.as_str(), "/bin/bash", "/bin/sh"].into_iter().find(|s| s.starts_with('/') && !no_login(s) && plat::file_exists(s) == 1).map_or_else(|| String::from("/bin/sh"), String::from)
    }

    /// "NAME=value" entries with NUL behind each, from this program's own
    pub fn environment(own: Vec<Vec<u8>>, user: &User, shell: &str, tty: bool, mark: &str) -> Vec<Vec<u8>> {
        let mut set: Vec<(&str, String)> = alloc::vec![("SHELL", String::from(shell)), (MARK, String::from(mark))];
        if !user.name.is_empty() {
            set.push(("USER", user.name.clone()));
            set.push(("LOGNAME", user.name.clone()));
        }
        if !user.home.is_empty() {
            set.push(("HOME", user.home.clone()));
        }
        if tty {
            set.push(("TERM", String::from("xterm-256color")));
            set.push(("COLORTERM", String::from("truecolor")));
        }
        let name = |e: &[u8]| -> Vec<u8> { e.split(|b| *b == b'=').next().unwrap_or(&[]).to_vec() };
        let have = |n: &str| own.iter().any(|e| name(e) == n.as_bytes());
        if !have("PATH") {
            set.push(("PATH", String::from("/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")));
        }
        // (a service has no language set, and every program would show "?" for an umlaut)
        if !have("LANG") && !have("LC_ALL") && !have("LC_CTYPE") {
            set.push(("LANG", String::from(if cfg!(target_os = "macos") { "en_US.UTF-8" } else { "C.UTF-8" })));
        }
        let mut out: Vec<Vec<u8>> = own.into_iter().filter(|e| {
            let n = name(e);
            !OURS.iter().any(|o| o.as_bytes() == n) && !set.iter().any(|(k, _)| k.as_bytes() == n)
        }).collect();
        out.extend(set.into_iter().map(|(k, v)| format!("{}={}", k, v).into_bytes()));
        for e in &mut out {
            e.push(0);
        }
        out
    }

    pub fn z(s: &str) -> Vec<u8> {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        v
    }

    /// pointers to the strings, and a null one behind them
    pub fn pointers(strings: &[Vec<u8>]) -> Vec<usize> {
        strings.iter().map(|s| s.as_ptr() as usize).chain(core::iter::once(0)).collect()
    }

    /// End a session: ask with SIGHUP, as a terminal that closes does, and after a moment end
    /// what is still there.  `members`: its processes now; `kill`: a signal to a process, or
    /// (negative) to a group; `front`: the process group in front.
    pub fn end(front: Option<i32>, members: &dyn Fn() -> Vec<i32>, kill: &dyn Fn(i32, i32)) {
        const SIGHUP: i32 = 1;
        const SIGKILL: i32 = 9;
        const SIGCONT: i32 = 18 + cfg!(target_os = "macos") as i32;
        if let Some(g) = front.filter(|g| *g > 1) {
            kill(-g, SIGHUP);
        }
        for p in members() {
            kill(p, SIGHUP);
            // (one that was stopped with Ctrl+Z hears nothing before it goes on)
            kill(p, SIGCONT);
        }
        for _ in 0..10 {
            if members().is_empty() {
                return;
            }
            plat::sleep_ms(50);
        }
        // (more than once: one of them may have started another while they were looked for)
        for _ in 0..5 {
            let left = members();
            if left.is_empty() {
                return;
            }
            for p in left {
                kill(p, SIGKILL);
            }
            plat::sleep_ms(20);
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::unix::{self, User};
    use super::Start;
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::sync::atomic::AtomicBool;
    use core::sync::atomic::Ordering::SeqCst;
    use plat::sync::Mutex;
    use rt::os::{syscall3, syscall6, AT_FDCWD, O_CLOEXEC, O_NONBLOCK, O_RDWR, SYS_CHDIR, SYS_CLOSE, SYS_CLOSE_RANGE, SYS_EXECVE, SYS_EXIT_GROUP, SYS_FCNTL, SYS_GETEUID, SYS_IOCTL, SYS_KILL, SYS_OPENAT, SYS_PIPE2, SYS_READ, SYS_RT_SIGACTION, SYS_RT_SIGPROCMASK, SYS_SETSID, SYS_WAIT4, SYS_WAITID, SYS_WRITE};

    const O_NOCTTY: usize = 0o400;
    const TIOCSCTTY: usize = 0x540E;
    const TIOCGPGRP: usize = 0x540F;
    const TIOCSWINSZ: usize = 0x5414;
    const TIOCGPTN: usize = 0x8004_5430;
    const TIOCSPTLCK: usize = 0x4004_5431;
    const TCGETS: usize = 0x5401;
    const TCSETS: usize = 0x5402;
    /// c_iflag: what is erased in a line is a character of UTF-8, not a byte
    const IUTF8: u32 = 0o40000;
    const EINTR: isize = -4;
    const EAGAIN: isize = -11;
    const POLLIN: u32 = 1;
    const POLLOUT: u32 = 4;

    struct Fd(i32);
    impl Drop for Fd {
        fn drop(&mut self) {
            // SAFETY: a descriptor this value owns.
            unsafe { syscall3(SYS_CLOSE, self.0 as usize, 0, 0) };
        }
    }

    pub struct Pty {
        pub shell: String,
        /// the terminal's other side, or the end of the pipe the shell writes to
        output: Fd,
        /// pipes only: the one it reads from
        input: Mutex<Option<Fd>>,
        tty: bool,
        pid: i32,
        mark: Vec<u8>,
        ended: AtomicBool,
        /// the exit code once it is known, and whether the shell's process was waited for (its
        /// id, and so its session's, belongs to no other until then)
        status: Mutex<(Option<i32>, bool)>,
    }

    /// a descriptor above the three standard ones, closed in what is started
    fn above(r: isize, what: &str) -> Result<Fd, String> {
        if r < 0 {
            return Err(format!("{} (system error {})", what, -r));
        }
        if r > 2 {
            return Ok(Fd(r as i32));
        }
        let low = Fd(r as i32);
        // SAFETY: fcntl(F_DUPFD_CLOEXEC) from 3 on.
        let n = unsafe { syscall3(SYS_FCNTL, low.0 as usize, 1030, 3) };
        if n < 0 { Err(format!("{} (system error {})", what, -n)) } else { Ok(Fd(n as i32)) }
    }

    fn open_file(path: &str, flags: usize) -> isize {
        let p = unix::z(path);
        // SAFETY: a path that ends with NUL.
        unsafe { syscall6(SYS_OPENAT, AT_FDCWD, p.as_ptr() as usize, flags, 0, 0, 0) }
    }

    /// (read end, write end)
    fn pipe() -> Result<(Fd, Fd), String> {
        let mut pair = [-1i32; 2];
        // SAFETY: the call writes two descriptors.
        let r = unsafe { syscall3(SYS_PIPE2, pair.as_mut_ptr() as usize, O_CLOEXEC, 0) };
        if r < 0 {
            return Err(format!("no pipe for the shell (system error {})", -r));
        }
        let (a, b) = (above(pair[0] as isize, "no pipe for the shell"), above(pair[1] as isize, "no pipe for the shell"));
        Ok((a?, b?))
    }

    fn uid() -> u32 {
        // SAFETY: no arguments.
        unsafe { syscall3(SYS_GETEUID, 0, 0, 0) as u32 }
    }

    /// this user's line of /etc/passwd (a user a server knows is not there: the environment then)
    fn user() -> User {
        let me = format!("{}", uid());
        let text = crate::sys::read_proc_file("/etc/passwd").unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let line = text.lines().map(|l| l.split(':').collect::<Vec<&str>>()).find(|f| f.len() >= 7 && f[2] == me);
        match line {
            Some(f) => User { name: String::from(f[0]), home: String::from(f[5]), shell: String::from(f[6].trim()) },
            None => User { name: plat::env("USER").unwrap_or_default(), home: plat::env("HOME").unwrap_or_default(), shell: String::new() },
        }
    }

    fn nonblock(fd: &Fd) {
        // SAFETY: fcntl(F_SETFL) on a descriptor of ours.
        unsafe { syscall3(SYS_FCNTL, fd.0 as usize, 4, O_NONBLOCK) };
    }

    fn winsize(cols: u16, rows: u16) -> [u16; 4] {
        [rows, cols, 0, 0]
    }

    pub fn open(s: &Start) -> Result<Pty, String> {
        // the two ends for the shell: the terminal (all three of its standard ones), or pipes
        let (mine, input, theirs): (Fd, Option<Fd>, [Option<Fd>; 2]) = if s.tty {
            let master = above(open_file("/dev/ptmx", O_RDWR | O_NOCTTY | O_CLOEXEC), "this system gives no pseudo terminal")?;
            let (mut n, unlock) = (0u32, 0u32);
            let size = winsize(s.cols, s.rows);
            // SAFETY: ioctls on the terminal just opened, with records of the size they take.
            let r = unsafe {
                syscall3(SYS_IOCTL, master.0 as usize, TIOCSPTLCK, &unlock as *const u32 as usize);
                syscall3(SYS_IOCTL, master.0 as usize, TIOCSWINSZ, size.as_ptr() as usize);
                syscall3(SYS_IOCTL, master.0 as usize, TIOCGPTN, &mut n as *mut u32 as usize)
            };
            if r < 0 {
                return Err(format!("the pseudo terminal has no number (system error {})", -r));
            }
            let slave = above(open_file(&format!("/dev/pts/{}", n), O_RDWR | O_NOCTTY | O_CLOEXEC), "the pseudo terminal does not open")?;
            // struct termios of the kernel: c_iflag first, 36 bytes
            let mut t = [0u32; 12];
            // SAFETY: the record is larger than what the kernel writes and reads.
            unsafe {
                if syscall3(SYS_IOCTL, slave.0 as usize, TCGETS, t.as_mut_ptr() as usize) == 0 {
                    t[0] |= IUTF8;
                    syscall3(SYS_IOCTL, slave.0 as usize, TCSETS, t.as_ptr() as usize);
                }
            }
            (master, None, [Some(slave), None])
        } else {
            let ((ir, iw), (or, ow)) = (pipe()?, pipe()?);
            (or, Some(iw), [Some(ir), Some(ow)])
        };
        let (failr, failw) = pipe()?;
        let user = user();
        let shell = unix::shell(&user);
        let own: Vec<Vec<u8>> = crate::sys::read_proc_file("/proc/self/environ").unwrap_or_default().split(|b| *b == 0).filter(|e| !e.is_empty()).map(|e| e.to_vec()).collect();
        let envs = unix::environment(own, &user, &shell, s.tty, s.mark);
        let envp = unix::pointers(&envs);
        let name = shell.rsplit('/').next().unwrap_or("sh");
        // (a dash before its name makes it a login shell: the person's PATH is set then)
        let args = [unix::z(&format!("-{}", name))];
        let argv = unix::pointers(&args);
        let exe = unix::z(&shell);
        let home = unix::z(if user.home.is_empty() { "/" } else { &user.home });
        let (dfl, nomask) = ([0usize; 4], [0u64; 1]);
        let first = theirs[0].as_ref().map_or(-1, |f| f.0);
        let second = theirs[1].as_ref().map_or(first, |f| f.0);
        // SAFETY: the child uses system calls and memory made before the fork only, until it
        // becomes the shell or ends.
        let pid = unsafe {
            let pid = rt::os::fork();
            if pid == 0 {
                let mut r = syscall3(SYS_SETSID, 0, 0, 0);
                if r >= 0 && s.tty {
                    r = syscall3(SYS_IOCTL, first as usize, TIOCSCTTY, 0);
                }
                for (fd, to) in [(first, 0), (second, 1), (second, 2)] {
                    if r >= 0 {
                        r = rt::os::dup2(fd as usize, to);
                    }
                }
                if r >= 0 {
                    // (a home that is not there: the shell starts where this program runs)
                    syscall3(SYS_CHDIR, home.as_ptr() as usize, 0, 0);
                    syscall3(SYS_CLOSE_RANGE, 3, 0xFFFF_FFFF, 4); // CLOSE_RANGE_CLOEXEC
                    // every signal as in a new session: a worker started with nohup ignores
                    // SIGHUP, and JFLib's programs ignore SIGPIPE
                    for sig in 1..32 {
                        syscall6(SYS_RT_SIGACTION, sig, dfl.as_ptr() as usize, 0, 8, 0, 0);
                    }
                    syscall6(SYS_RT_SIGPROCMASK, 2, nomask.as_ptr() as usize, 0, 8, 0, 0);
                    r = syscall3(SYS_EXECVE, exe.as_ptr() as usize, argv.as_ptr() as usize, envp.as_ptr() as usize);
                }
                let code = (-r) as u32;
                syscall3(SYS_WRITE, failw.0 as usize, &code as *const u32 as usize, 4);
                syscall3(SYS_EXIT_GROUP, 127, 0, 0);
                loop {
                    core::hint::spin_loop();
                }
            }
            pid
        };
        if pid < 0 {
            return Err(format!("no process for the shell (system error {})", -pid));
        }
        drop(theirs);
        drop(failw);
        nonblock(&mine);
        if let Some(i) = &input {
            nonblock(i);
        }
        let mut mark = format!("{}={}", unix::MARK, s.mark).into_bytes();
        mark.push(0);
        let pty = Pty { shell, output: mine, input: Mutex::new(input), tty: s.tty, pid: pid as i32, mark, ended: AtomicBool::new(false), status: Mutex::new((None, false)) };
        let mut code = 0u32;
        // SAFETY: a shell that started closed the pipe; one that did not wrote its error.
        let n = loop {
            let r = unsafe { syscall3(SYS_READ, failr.0 as usize, &mut code as *mut u32 as usize, 4) };
            if r != EINTR {
                break r;
            }
        };
        if n != 0 {
            return Err(format!("{} cannot be started (system error {})", pty.shell, code));
        }
        Ok(pty)
    }

    /// wait until a descriptor can be read or written, `ms` at most
    fn ready(fd: i32, events: u32, ms: i32) -> bool {
        let mut p = [fd as u32, events];
        // SAFETY: one struct pollfd: the descriptor, what is waited for, what is there.
        unsafe { rt::os::poll(p.as_mut_ptr() as usize, 1, ms) > 0 }
    }

    impl Pty {
        pub fn read(&self, buf: &mut [u8]) -> Option<usize> {
            // (looked at before the wait: what came before the end is read all the same)
            let ended = self.ended.load(SeqCst);
            ready(self.output.0, POLLIN, if ended { 0 } else { 200 });
            // SAFETY: the buffer is as long as the call is told.
            match unsafe { syscall3(SYS_READ, self.output.0 as usize, buf.as_mut_ptr() as usize, buf.len()) } {
                EAGAIN | EINTR if !ended => Some(0),
                n if n > 0 => Some(n as usize),
                // (EIO: nobody has the terminal open any more)
                _ => None,
            }
        }

        pub fn write(&self, mut bytes: &[u8]) -> bool {
            let input = self.input.lock();
            let fd = match (self.tty, input.as_ref()) {
                (true, _) => self.output.0,
                (false, Some(f)) => f.0,
                (false, None) => return false,
            };
            while !bytes.is_empty() {
                if self.ended.load(SeqCst) {
                    return false;
                }
                // SAFETY: the bytes live during the call.
                match unsafe { syscall3(SYS_WRITE, fd as usize, bytes.as_ptr() as usize, bytes.len()) } {
                    EAGAIN | EINTR => {
                        ready(fd, POLLOUT, 100);
                    }
                    n if n > 0 => bytes = &bytes[n as usize..],
                    _ => return false,
                }
            }
            true
        }

        pub fn close_input(&self) {
            self.input.lock().take();
        }

        pub fn resize(&self, cols: u16, rows: u16) {
            if self.tty {
                let size = winsize(cols, rows);
                // SAFETY: struct winsize; the kernel tells the programs in front (SIGWINCH).
                unsafe { syscall3(SYS_IOCTL, self.output.0 as usize, TIOCSWINSZ, size.as_ptr() as usize) };
            }
        }

        pub fn exited(&self) -> Option<i32> {
            let mut st = self.status.lock();
            if st.0.is_none() && !st.1 {
                let mut info = [0u64; 16];
                // SAFETY: waitid(P_PID, .., WEXITED | WNOHANG | WNOWAIT) into a siginfo_t (128
                // bytes): the process stays a zombie, so its id stays its own.
                let r = unsafe { syscall6(SYS_WAITID, 1, self.pid as usize, info.as_mut_ptr() as usize, 0x100_0005, 0, 0) };
                if r == 0 && info[2] as u32 != 0 {
                    let status = info[3] as u32 as i32;
                    st.0 = Some(if info[1] as u32 == 1 { status } else { 128 + status });
                }
            }
            st.0
        }

        /// the processes of the session that still run
        fn members(&self) -> Vec<i32> {
            let mut out = Vec::new();
            for e in plat::fs::read_dir("/proc").unwrap_or_default() {
                let Ok(pid) = e.name.parse::<i32>() else { continue };
                let Some(stat) = crate::sys::read_proc_file(&format!("/proc/{}/stat", pid)) else { continue };
                let stat = String::from_utf8_lossy(&stat);
                // behind the name: state, parent, process group, session
                let f: Vec<&str> = stat.rsplit(')').next().unwrap_or("").split_ascii_whitespace().take(4).collect();
                if f.len() < 4 || matches!(f[0], "Z" | "X") {
                    continue;
                }
                let ours = f[3].parse::<i32>() == Ok(self.pid)
                    || crate::sys::read_proc_file(&format!("/proc/{}/environ", pid)).is_some_and(|e| e.windows(self.mark.len()).any(|w| w == self.mark));
                if ours {
                    out.push(pid);
                }
            }
            out
        }

        pub fn end(&self) {
            if self.ended.swap(true, SeqCst) {
                return;
            }
            self.close_input();
            let mut front = 0i32;
            // SAFETY: the process group in front, into one word.
            let known = self.tty && unsafe { syscall3(SYS_IOCTL, self.output.0 as usize, TIOCGPGRP, &mut front as *mut i32 as usize) } == 0;
            unix::end(known.then_some(front), &|| self.members(), &|pid, sig| {
                // SAFETY: kill takes values; the ids are those of the session's processes.
                unsafe { syscall3(SYS_KILL, pid as isize as usize, sig as usize, 0) };
            });
            self.exited();
            let mut st = self.status.lock();
            if !st.1 {
                st.1 = true;
                let mut status = 0i32;
                // SAFETY: the shell is a child of ours that nobody else waits for.
                while unsafe { syscall6(SYS_WAIT4, self.pid as usize, &mut status as *mut i32 as usize, 0, 0, 0, 0) } == EINTR {}
                if st.0.is_none() {
                    st.0 = Some(if status & 127 == 0 { status >> 8 & 255 } else { 128 + (status & 127) });
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::unix::{self, User};
    use super::Start;
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::ffi::{c_char, c_int, c_ulong, c_void, CStr};
    use core::sync::atomic::AtomicBool;
    use core::sync::atomic::Ordering::SeqCst;
    use plat::sync::Mutex;

    type SpawnObj = *mut c_void;

    /// <pwd.h>
    #[repr(C)]
    struct Passwd {
        name: *const c_char,
        passwd: *const c_char,
        uid: u32,
        gid: u32,
        change: i64,
        class: *const c_char,
        gecos: *const c_char,
        dir: *const c_char,
        shell: *const c_char,
        expire: i64,
    }

    unsafe extern "C" {
        fn posix_openpt(flags: c_int) -> c_int;
        fn grantpt(fd: c_int) -> c_int;
        fn unlockpt(fd: c_int) -> c_int;
        fn ptsname(fd: c_int) -> *const c_char;
        #[link_name = "open"]
        fn c_open(path: *const c_char, flags: c_int, ...) -> c_int;
        fn close(fd: c_int) -> c_int;
        fn pipe(fds: *mut c_int) -> c_int;
        fn read(fd: c_int, buf: *mut u8, n: usize) -> isize;
        fn write(fd: c_int, buf: *const u8, n: usize) -> isize;
        fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
        fn select(n: c_int, read: *mut u32, write: *mut u32, except: *mut u32, timeout: *const Timeval) -> c_int;
        fn getsid(pid: c_int) -> c_int;
        fn kill(pid: c_int, sig: c_int) -> c_int;
        fn waitid(kind: c_int, id: u32, info: *mut u8, options: c_int) -> c_int;
        fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
        fn geteuid() -> u32;
        fn getpwuid(uid: u32) -> *const Passwd;
        fn __error() -> *mut c_int;
        fn _NSGetEnviron() -> *const *const *const c_char;
        fn posix_spawn(pid: *mut c_int, path: *const c_char, actions: *const SpawnObj, attr: *const SpawnObj, argv: *const *const c_char, envp: *const *const c_char) -> c_int;
        fn posix_spawn_file_actions_init(a: *mut SpawnObj) -> c_int;
        fn posix_spawn_file_actions_destroy(a: *mut SpawnObj) -> c_int;
        fn posix_spawn_file_actions_adddup2(a: *mut SpawnObj, fd: c_int, new: c_int) -> c_int;
        fn posix_spawn_file_actions_addchdir_np(a: *mut SpawnObj, path: *const c_char) -> c_int;
        fn posix_spawnattr_init(a: *mut SpawnObj) -> c_int;
        fn posix_spawnattr_destroy(a: *mut SpawnObj) -> c_int;
        fn posix_spawnattr_setflags(a: *mut SpawnObj, flags: i16) -> c_int;
        fn posix_spawnattr_setsigdefault(a: *mut SpawnObj, set: *const u32) -> c_int;
        fn posix_spawnattr_setsigmask(a: *mut SpawnObj, set: *const u32) -> c_int;
    }

    #[repr(C)]
    struct Timeval {
        sec: i64,
        usec: i32,
    }

    const O_RDWR: c_int = 2;
    const O_NONBLOCK: c_int = 4;
    const O_NOCTTY: c_int = 0x20000;
    const F_SETFD: c_int = 2;
    const F_SETFL: c_int = 4;
    const F_DUPFD_CLOEXEC: c_int = 67;
    const TIOCSWINSZ: c_ulong = 0x8008_7467;
    const TIOCGPGRP: c_ulong = 0x4004_7477;
    const EINTR: c_int = 4;
    const EAGAIN: c_int = 35;
    /// POSIX_SPAWN_SETSIGDEF | SETSIGMASK | SETSID | CLOEXEC_DEFAULT
    const SPAWN_FLAGS: i16 = 0x4 | 0x8 | 0x400 | 0x4000;
    /// The shell's start: a session of its own gets its terminal by being the first to open it.
    /// (posix_spawn makes the session; which of its steps come before which is not written down
    /// anywhere, so the terminal is opened here, when all of them are done.)
    const OPEN_AND_RUN: &str = "exec 0<>\"$1\" 1>&0 2>&0; exec \"$2\" -l";

    struct Fd(c_int);
    impl Drop for Fd {
        fn drop(&mut self) {
            // SAFETY: a descriptor this value owns.
            unsafe { close(self.0) };
        }
    }

    pub struct Pty {
        pub shell: String,
        output: Fd,
        input: Mutex<Option<Fd>>,
        tty: bool,
        pid: c_int,
        ended: AtomicBool,
        status: Mutex<(Option<i32>, bool)>,
    }

    fn errno() -> c_int {
        // SAFETY: the thread's own error number.
        unsafe { *__error() }
    }

    /// a descriptor above the three standard ones, closed in what is started
    fn above(fd: c_int, what: &str) -> Result<Fd, String> {
        if fd < 0 {
            return Err(format!("{} (system error {})", what, errno()));
        }
        let fd = Fd(fd);
        if fd.0 > 2 {
            // SAFETY: fcntl on a descriptor of ours.
            unsafe { fcntl(fd.0, F_SETFD, 1 as c_int) };
            return Ok(fd);
        }
        // SAFETY: as above.
        let n = unsafe { fcntl(fd.0, F_DUPFD_CLOEXEC, 3 as c_int) };
        if n < 0 { Err(format!("{} (system error {})", what, errno())) } else { Ok(Fd(n)) }
    }

    fn pipe_pair() -> Result<(Fd, Fd), String> {
        let mut pair = [-1; 2];
        // SAFETY: the call writes two descriptors.
        if unsafe { pipe(pair.as_mut_ptr()) } < 0 {
            return Err(format!("no pipe for the shell (system error {})", errno()));
        }
        let (a, b) = (above(pair[0], "no pipe for the shell"), above(pair[1], "no pipe for the shell"));
        Ok((a?, b?))
    }

    fn text(p: *const c_char) -> String {
        if p.is_null() {
            return String::new();
        }
        // SAFETY: a NUL-terminated string of the system's.
        String::from_utf8_lossy(unsafe { CStr::from_ptr(p) }.to_bytes()).into_owned()
    }

    fn user() -> User {
        // SAFETY: the record is the system's own; it is copied at once (one start at a time).
        unsafe {
            let p = getpwuid(geteuid());
            if p.is_null() {
                return User { name: plat::env("USER").unwrap_or_default(), home: plat::env("HOME").unwrap_or_default(), shell: String::new() };
            }
            User { name: text((*p).name), home: text((*p).dir), shell: text((*p).shell) }
        }
    }

    fn own_environment() -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        // SAFETY: the process's environment: pointers to strings, a null one at the end.
        unsafe {
            let mut p = *_NSGetEnviron();
            while !p.is_null() && !(*p).is_null() {
                out.push(CStr::from_ptr(*p).to_bytes().to_vec());
                p = p.add(1);
            }
        }
        out
    }

    fn winsize(cols: u16, rows: u16) -> [u16; 4] {
        [rows, cols, 0, 0]
    }

    pub fn open(s: &Start) -> Result<Pty, String> {
        let mut tty_path = String::new();
        let (mine, input, theirs): (Fd, Option<Fd>, [Option<Fd>; 2]) = if s.tty {
            // SAFETY: the calls take the descriptor they made; the name is copied at once.
            let master = above(unsafe { posix_openpt(O_RDWR | O_NOCTTY) }, "this system gives no pseudo terminal")?;
            if unsafe { grantpt(master.0) } < 0 || unsafe { unlockpt(master.0) } < 0 {
                return Err(format!("the pseudo terminal is not ours (system error {})", errno()));
            }
            tty_path = text(unsafe { ptsname(master.0) });
            let p = unix::z(&tty_path);
            let slave = above(unsafe { c_open(p.as_ptr().cast(), O_RDWR | O_NOCTTY) }, "the pseudo terminal does not open")?;
            let size = winsize(s.cols, s.rows);
            unsafe { ioctl(master.0, TIOCSWINSZ, size.as_ptr()) };
            (master, None, [Some(slave), None])
        } else {
            let ((ir, iw), (or, ow)) = (pipe_pair()?, pipe_pair()?);
            (or, Some(iw), [Some(ir), Some(ow)])
        };
        // (select() takes descriptors below 1024 only, and nothing else waits for a terminal here)
        if mine.0 >= 1024 || input.as_ref().is_some_and(|i| i.0 >= 1024) {
            return Err(String::from("too many files are open in the worker for a terminal"));
        }
        let user = user();
        let shell = unix::shell(&user);
        let envs = unix::environment(own_environment(), &user, &shell, s.tty, s.mark);
        let envp = unix::pointers(&envs);
        let args: Vec<Vec<u8>> = if s.tty { ["sh", "-c", OPEN_AND_RUN, "sh", &tty_path, &shell].into_iter().map(unix::z).collect() } else { [shell.as_str(), "-l"].into_iter().map(unix::z).collect() };
        let argv = unix::pointers(&args);
        let exe = unix::z(if s.tty { "/bin/sh" } else { &shell });
        let home = unix::z(if plat::file_exists(&user.home) == 2 { &user.home } else { "/" });
        let first = theirs[0].as_ref().map_or(-1, |f| f.0);
        let second = theirs[1].as_ref().map_or(first, |f| f.0);
        let (mut actions, mut attr): (SpawnObj, SpawnObj) = (core::ptr::null_mut(), core::ptr::null_mut());
        // every signal at its default (but SIGKILL and SIGSTOP, which have no other), none blocked
        let (signals, none) = (!(1u32 << 8 | 1 << 16), 0u32);
        let mut pid = 0;
        // SAFETY: both objects are made, used and destroyed here; the strings, the pointers to
        // them and the descriptors live until the call returned.
        let e = unsafe {
            posix_spawn_file_actions_init(&mut actions);
            posix_spawnattr_init(&mut attr);
            posix_spawnattr_setflags(&mut attr, SPAWN_FLAGS);
            posix_spawnattr_setsigdefault(&mut attr, &signals);
            posix_spawnattr_setsigmask(&mut attr, &none);
            for (fd, to) in [(first, 0), (second, 1), (second, 2)] {
                posix_spawn_file_actions_adddup2(&mut actions, fd, to);
            }
            posix_spawn_file_actions_addchdir_np(&mut actions, home.as_ptr().cast());
            let e = posix_spawn(&mut pid, exe.as_ptr().cast(), &actions, &attr, argv.as_ptr().cast(), envp.as_ptr().cast());
            posix_spawn_file_actions_destroy(&mut actions);
            posix_spawnattr_destroy(&mut attr);
            e
        };
        if e != 0 {
            return Err(format!("{} cannot be started (system error {})", shell, e));
        }
        for fd in core::iter::once(&mine).chain(input.iter()) {
            // SAFETY: fcntl on descriptors of ours.
            unsafe { fcntl(fd.0, F_SETFL, O_NONBLOCK) };
        }
        Ok(Pty { shell, output: mine, input: Mutex::new(input), tty: s.tty, pid, ended: AtomicBool::new(false), status: Mutex::new((None, false)) })
    }

    /// Wait until a descriptor can be read (or written), `ms` at most.  With select: poll and
    /// kqueue do not work on a terminal there.
    fn ready(fd: c_int, to_write: bool, ms: i32) -> bool {
        let mut set = [0u32; 32];
        set[fd as usize / 32] |= 1 << (fd % 32);
        let t = Timeval { sec: ms as i64 / 1000, usec: ms % 1000 * 1000 };
        let none = core::ptr::null_mut();
        // SAFETY: a set of 1024 bits, as the call takes it; the descriptor is below that.
        unsafe { select(fd + 1, if to_write { none } else { set.as_mut_ptr() }, if to_write { set.as_mut_ptr() } else { none }, none, &t) > 0 }
    }

    impl Pty {
        pub fn read(&self, buf: &mut [u8]) -> Option<usize> {
            let ended = self.ended.load(SeqCst);
            ready(self.output.0, false, if ended { 0 } else { 200 });
            // SAFETY: the buffer is as long as the call is told.
            match unsafe { read(self.output.0, buf.as_mut_ptr(), buf.len()) } {
                n if n > 0 => Some(n as usize),
                n if n < 0 && !ended && matches!(errno(), EAGAIN | EINTR) => Some(0),
                _ => None,
            }
        }

        pub fn write(&self, mut bytes: &[u8]) -> bool {
            let input = self.input.lock();
            let fd = match (self.tty, input.as_ref()) {
                (true, _) => self.output.0,
                (false, Some(f)) => f.0,
                (false, None) => return false,
            };
            while !bytes.is_empty() {
                if self.ended.load(SeqCst) {
                    return false;
                }
                // SAFETY: the bytes live during the call.
                match unsafe { write(fd, bytes.as_ptr(), bytes.len()) } {
                    n if n > 0 => bytes = &bytes[n as usize..],
                    n if n < 0 && matches!(errno(), EAGAIN | EINTR) => {
                        ready(fd, true, 100);
                    }
                    _ => return false,
                }
            }
            true
        }

        pub fn close_input(&self) {
            self.input.lock().take();
        }

        pub fn resize(&self, cols: u16, rows: u16) {
            if self.tty {
                let size = winsize(cols, rows);
                // SAFETY: struct winsize.
                unsafe { ioctl(self.output.0, TIOCSWINSZ, size.as_ptr()) };
            }
        }

        pub fn exited(&self) -> Option<i32> {
            let mut st = self.status.lock();
            if st.0.is_none() && !st.1 {
                // siginfo_t: the code at 8, the process at 12, the status at 20
                let mut info = [0u8; 104];
                // SAFETY: waitid(P_PID, .., WEXITED | WNOHANG | WNOWAIT): the process stays a
                // zombie, so its id stays its own.
                let r = unsafe { waitid(1, self.pid as u32, info.as_mut_ptr(), 0x04 | 0x01 | 0x20) };
                let word = |at: usize| i32::from_ne_bytes([info[at], info[at + 1], info[at + 2], info[at + 3]]);
                if r == 0 && word(12) != 0 {
                    st.0 = Some(if word(8) == 1 { word(20) } else { 128 + word(20) });
                }
            }
            st.0
        }

        /// The processes of the session that still run, and what they started (a program that
        /// left the session *and* its parent is not found: macOS tells no more).
        fn members(&self) -> Vec<i32> {
            let all = crate::sys::processes();
            let running = |pid: u32| crate::sys::started(pid).is_some_and(|(_, runs)| runs);
            // SAFETY: getsid takes a value.
            let mut out: Vec<u32> = all.iter().filter(|p| unsafe { getsid(p.pid as c_int) } == self.pid || p.pid == self.pid as u32).map(|p| p.pid).collect();
            loop {
                let more: Vec<u32> = all.iter().filter(|p| out.contains(&p.parent) && !out.contains(&p.pid)).map(|p| p.pid).collect();
                if more.is_empty() {
                    break;
                }
                out.extend(more);
            }
            out.into_iter().filter(|p| running(*p)).map(|p| p as i32).collect()
        }

        pub fn end(&self) {
            if self.ended.swap(true, SeqCst) {
                return;
            }
            self.close_input();
            let mut front: c_int = 0;
            // SAFETY: the process group in front, into one word.
            let known = self.tty && unsafe { ioctl(self.output.0, TIOCGPGRP, &mut front as *mut c_int) } == 0;
            unix::end(known.then_some(front), &|| self.members(), &|pid, sig| {
                // SAFETY: kill takes values; the ids are those of the session's processes.
                unsafe { kill(pid, sig) };
            });
            self.exited();
            let mut st = self.status.lock();
            if !st.1 {
                st.1 = true;
                let mut status = 0;
                // A process there only comes to its end once what it wrote to its terminal was
                // read, and the thread that did may be through: it is read here, and thrown
                // away.  (A shell that ended by itself is there at the first look, and its last
                // output stays for that thread.)
                let mut rest = [0u8; 4096];
                for _ in 0..500 {
                    // SAFETY: the shell is a child of ours that nobody else waits for.
                    let r = unsafe { waitpid(self.pid, &mut status, 1) };
                    if r > 0 || r < 0 && errno() != EINTR {
                        break;
                    }
                    for _ in 0..100 {
                        // SAFETY: the buffer is as long as the call is told; it does not wait.
                        if unsafe { read(self.output.0, rest.as_mut_ptr(), rest.len()) } <= 0 {
                            break;
                        }
                    }
                    plat::sleep_ms(10);
                }
                if st.0.is_none() {
                    st.0 = Some(if status & 127 == 0 { status >> 8 & 255 } else { 128 + (status & 127) });
                }
            }
        }
    }
}
