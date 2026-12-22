// sys -- what JFLib's platform layer does not offer and a worker needs: which processors a
// process may run on, a lower priority, free memory, how busy the processors are, and the
// processes below a process with their memory.
//
//   affinity() / set_affinity(mask)   the processors (bit n = processor n) of this process
//                                     (Windows) or of the calling thread (Linux); a child takes
//                                     over what its parent has when it is started
//   lower_priority() / restore_priority()   below normal / nice 10 around the start of a child,
//                                     which takes it over
//   urgent()                          the calling thread goes before those that build: somebody
//                                     looks at what it makes (the live view)
//   mem_available()                   memory that programs can still get without swapping
//   cpu_times()                       (busy, total) processor time of the whole machine so far
//   own_pid(), processes(), rss(pid)  every process with its parent; a process's resident memory
//   volumes()                         the drives files can be kept on, with their free space
//   signals_default() / signals_restore(set)   Linux, macOS: the ending signals this process
//                                     ignores, at their default for the moment a child starts
//   input(&[Act], picture)            Windows, macOS: the mouse and keyboard (Linux: desk/,
//                                     or input.rs runs ydotool)
//
// With dir.rs, pty.rs, console.rs, desk/unix.rs and bb_sync's place.rs the only file of Build
// Balancer with `unsafe`:
// Windows calls through raw-dylib imports (no import libraries), Linux through the system calls
// of rt::os and the files of /proc, macOS through libSystem.
#![allow(unsafe_code)]

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// One step of the mouse or the keyboard.  Places are pixels of the screen's picture as
/// screen.rs takes it; input() maps them onto the screen.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// the pointer to a place
    Move { x: f64, y: f64 },
    /// a button (0 left, 1 right, 2 middle) down or up at a place; `count`: its click in a row
    Button { x: f64, y: f64, button: u8, down: bool, count: u32 },
    /// the wheel at a place: 120 a notch, upwards and to the right positive
    Wheel { x: f64, y: f64, dx: i32, dy: i32 },
    /// a key (proto::KEYS, a letter, a digit) with modifiers held (MOD_* bits)
    Key { key: String, mods: u8 },
    /// text typed as it is
    Text(String),
}

pub const MOD_CTRL: u8 = 1;
pub const MOD_SHIFT: u8 = 2;
pub const MOD_ALT: u8 = 4;
pub const MOD_SUPER: u8 = 8;

/// a drive of this machine that files can be kept on
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Volume {
    /// where it is: "E:/" on Windows, the folder it is mounted on elsewhere ("/", "/media/me/Stick")
    pub path: String,
    pub free: u64,
    pub total: u64,
}

/// a process as the system lists it
#[derive(Clone, Copy, Debug)]
pub struct ProcInfo {
    pub pid: u32,
    pub parent: u32,
    /// resident memory in bytes (Linux; 0 on Windows, where rss() reads it)
    pub rss: u64,
}

/// a process as a task manager lists it
#[derive(Clone, Debug, Default)]
pub struct Task {
    pub pid: u32,
    pub parent: u32,
    /// its program's name ("cargo.exe", "rustc")
    pub name: String,
    /// resident memory in bytes
    pub rss: u64,
    /// ... and what of it is the process's alone: pages it shares with others (a library
    /// that several of them load) count once per process in `rss`, and would be counted
    /// several times in a sum.  Windows: the private working set; Linux: RssAnon; macOS tells
    /// no such figure: `rss`.
    pub private: u64,
    /// the processor time it took so far, in the unit of cpu_times()
    pub cpu: u64,
    /// When it started, as a number that grows with time (the unit is the system's own; 0:
    /// not known).  With the id it names this process and no other: ids are used again.
    pub start: u64,
}

/// a graphics processor right now
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Gpu {
    pub name: String,
    /// how busy it is, in percent
    pub busy: u32,
    /// its own memory in bytes (0: the system does not say)
    pub mem_used: u64,
    pub mem_total: u64,
}

#[cfg(windows)]
mod imp {
    use super::{Gpu, ProcInfo, Task};
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::sync::atomic::AtomicIsize;
    use core::sync::atomic::Ordering::Relaxed;

    #[repr(C)]
    struct MemStatus {
        length: u32,
        load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page: u64,
        avail_page: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_ext: u64,
    }

    #[repr(C)]
    struct ProcessEntry {
        size: u32,
        usage: u32,
        pid: u32,
        heap: usize,
        module: u32,
        threads: u32,
        parent: u32,
        pri: i32,
        flags: u32,
        exe: [u16; 260],
    }

    #[repr(C)]
    #[derive(Default)]
    struct MemCounters {
        cb: u32,
        page_faults: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged: usize,
        quota_paged: usize,
        quota_peak_nonpaged: usize,
        quota_nonpaged: usize,
        pagefile: usize,
        peak_pagefile: usize,
    }

    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetCurrentProcessId() -> u32;
        fn SetProcessAffinityMask(process: isize, mask: usize) -> i32;
        fn GetProcessAffinityMask(process: isize, mask: *mut usize, system: *mut usize) -> i32;
        fn SetPriorityClass(process: isize, class: u32) -> i32;
        fn GetCurrentThread() -> isize;
        fn SetThreadPriority(thread: isize, priority: i32) -> i32;
        fn GetPriorityClass(process: isize) -> u32;
        fn GlobalMemoryStatusEx(status: *mut MemStatus) -> i32;
        fn GetSystemTimes(idle: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
        fn Process32FirstW(snapshot: isize, entry: *mut ProcessEntry) -> i32;
        fn Process32NextW(snapshot: isize, entry: *mut ProcessEntry) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        fn CloseHandle(handle: isize) -> i32;
        fn GetProcessTimes(process: isize, creation: *mut u64, exit: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
        fn GetExitCodeProcess(process: isize, code: *mut u32) -> i32;
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut MemCounters, size: u32) -> i32;
        fn LoadLibraryExW(name: *const u16, file: isize, flags: u32) -> isize;
        fn FreeLibrary(module: isize) -> i32;
        fn GetProcAddress(module: isize, name: *const u8) -> usize;
    }

    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(class: u32, info: *mut u8, len: u32, ret: *mut u32) -> i32;
    }

    #[link(name = "user32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn GetDC(window: isize) -> isize;
        fn ReleaseDC(window: isize, dc: isize) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
    }

    #[link(name = "gdi32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn CreateCompatibleDC(dc: isize) -> isize;
        fn CreateDIBSection(dc: isize, info: *const u32, usage: u32, bits: *mut *mut u8, section: isize, offset: u32) -> isize;
        fn SelectObject(dc: isize, object: isize) -> isize;
        fn BitBlt(dst: isize, x: i32, y: i32, w: i32, h: i32, src: isize, sx: i32, sy: i32, rop: u32) -> i32;
        fn GdiFlush() -> i32;
        fn DeleteObject(object: isize) -> i32;
        fn DeleteDC(dc: isize) -> i32;
    }

    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
        fn GetLastError() -> u32;
    }

    static USER32: AtomicIsize = AtomicIsize::new(0);

    /// A picture of all screens together (the virtual desktop), or of a part of it (x, y, width,
    /// height, as screens() tells them), in its own pixels whatever the scaling -> width,
    /// height, the pixels as B, G, R, x from the top row down.  A part is read by itself: one
    /// of three monitors takes a third of the time.
    pub fn screen(part: Option<[i32; 4]>) -> Result<(u32, u32, Vec<u8>), String> {
        if in_service_session() {
            return Err(String::from("it runs as a system service, which has no screen (the app, or bb-worker run in a terminal, has the one of whoever is logged in)"));
        }
        per_monitor(|| grab_screen(part))
    }

    /// the screen in its own pixels, not what a program unaware of the scaling is shown: `f`
    /// runs on this thread aware of each screen's scaling (Windows 10 1607 on; before it, as
    /// it is)
    fn per_monitor<T>(f: impl FnOnce() -> T) -> T {
        type SetAwareness = unsafe extern "system" fn(isize) -> isize;
        let user32 = system_library("user32.dll", &USER32);
        // SAFETY: the name ends with NUL; a function of that name has this signature.
        let set: Option<SetAwareness> = unsafe {
            let f = if user32 == 0 { 0 } else { GetProcAddress(user32, b"SetThreadDpiAwarenessContext\0".as_ptr()) };
            if f == 0 { None } else { Some(core::mem::transmute::<usize, SetAwareness>(f)) }
        };
        // (-4: DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
        // SAFETY: a value the function knows.
        let before = set.map(|f| unsafe { f(-4) });
        let r = f();
        if let (Some(f), Some(b)) = (set, before) {
            // SAFETY: the context this thread had.
            unsafe { f(b) };
        }
        r
    }

    /// whether this process runs in session 0, the system services' (it has no screen)
    pub fn in_service_session() -> bool {
        let mut session = 0u32;
        // SAFETY: values and a live u32.
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) != 0 && session == 0 }
    }

    /// The bitmap pictures of the screen are copied into, in memory this program reads by
    /// itself: kept from one picture to the next (a live view takes many of one size).
    struct Canvas {
        w: i32,
        h: i32,
        mem: isize,
        bitmap: isize,
        old: isize,
        bits: *mut u8,
    }

    // SAFETY: GDI objects and memory of this process, used by one thread at a time (CANVAS).
    unsafe impl Send for Canvas {}

    static CANVAS: plat::sync::Mutex<Option<Canvas>> = plat::sync::Mutex::new(None);

    impl Canvas {
        fn new(screen: isize, w: i32, h: i32) -> Option<Canvas> {
            // BITMAPINFOHEADER: 32 bits, top row first (negative height), no colour table
            let mut info = [0u32; 11];
            info[0] = 40;
            info[1] = w as u32;
            info[2] = (-h) as u32;
            info[3] = 1 | (32 << 16);
            // SAFETY: live buffers of the sizes the functions know; what was made before a
            // failure is given back.
            unsafe {
                let mem = CreateCompatibleDC(screen);
                let mut bits: *mut u8 = core::ptr::null_mut();
                let bitmap = if mem == 0 { 0 } else { CreateDIBSection(screen, info.as_ptr(), 0, &mut bits, 0, 0) };
                if bitmap == 0 || bits.is_null() {
                    if bitmap != 0 {
                        DeleteObject(bitmap);
                    }
                    if mem != 0 {
                        DeleteDC(mem);
                    }
                    return None;
                }
                let old = SelectObject(mem, bitmap);
                Some(Canvas { w, h, mem, bitmap, old, bits })
            }
        }
    }

    impl Drop for Canvas {
        fn drop(&mut self) {
            // SAFETY: made by Canvas::new, given back once.
            unsafe {
                SelectObject(self.mem, self.old);
                DeleteObject(self.bitmap);
                DeleteDC(self.mem);
            }
        }
    }

    /// the live view is over: the bitmap kept for its pictures goes
    pub fn release() {
        *CANVAS.lock() = None;
    }

    fn grab_screen(part: Option<[i32; 4]>) -> Result<(u32, u32, Vec<u8>), String> {
        const SM_XVIRTUALSCREEN: i32 = 76;
        // (without CAPTUREBLT: the desktop is composed, layered windows are in it anyway, and
        // with it the pointer of whoever sits there flickers at every picture)
        const SRCCOPY: u32 = 0x00CC_0020;
        // SAFETY: values only.
        let (vx, vy, vw, vh) = unsafe { (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_XVIRTUALSCREEN + 1), GetSystemMetrics(SM_XVIRTUALSCREEN + 2), GetSystemMetrics(SM_XVIRTUALSCREEN + 3)) };
        if vw <= 0 || vh <= 0 {
            return Err(String::from("there is no screen"));
        }
        let [x, y, w, h] = part.unwrap_or([0, 0, vw, vh]);
        if x < 0 || y < 0 || w <= 0 || h <= 0 || w > vw - x || h > vh - y {
            return Err(String::from("the screen asked for is not there any more"));
        }
        let mut canvas = CANVAS.lock();
        // SAFETY: the DC is given back below; the canvas' memory holds w * h * 4 bytes, and
        // GdiFlush has the copy done before they are read.
        unsafe {
            let screen = GetDC(0);
            if screen == 0 {
                return Err(format!("the screen cannot be read (system error {})", GetLastError()));
            }
            if canvas.as_ref().is_none_or(|c| (c.w, c.h) != (w, h)) {
                *canvas = None;
                *canvas = Canvas::new(screen, w, h);
            }
            let r = match canvas.as_ref() {
                None => Err(format!("the picture of the screen cannot be made (system error {})", GetLastError())),
                Some(c) if BitBlt(c.mem, 0, 0, w, h, screen, vx + x, vy + y, SRCCOPY) == 0 => Err(format!("the screen cannot be read -- is the machine locked? (system error {})", GetLastError())),
                Some(c) => {
                    GdiFlush();
                    Ok((w as u32, h as u32, core::slice::from_raw_parts(c.bits, w as usize * h as usize * 4).to_vec()))
                }
            };
            ReleaseDC(0, screen);
            r
        }
    }

    #[link(name = "user32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn SendInput(count: u32, inputs: *const RawInput, size: i32) -> u32;
        fn SetCursorPos(x: i32, y: i32) -> i32;
        fn MapVirtualKeyW(code: u32, kind: u32) -> u32;
    }

    /// MOUSEINPUT
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MouseInput {
        dx: i32,
        dy: i32,
        data: u32,
        flags: u32,
        time: u32,
        extra: usize,
    }

    /// KEYBDINPUT
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct KeyInput {
        vk: u16,
        scan: u16,
        flags: u32,
        time: u32,
        extra: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union InputData {
        mi: MouseInput,
        ki: KeyInput,
    }

    /// INPUT: the kind (0 mouse, 1 keyboard) and its record
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct RawInput {
        kind: u32,
        u: InputData,
    }

    const MOUSE_WHEEL: u32 = 0x0800;
    const MOUSE_HWHEEL: u32 = 0x1000;
    const KEY_EXTENDED: u32 = 1;
    const KEY_UP: u32 = 2;
    const KEY_UNICODE: u32 = 4;

    fn mouse(flags: u32, data: i32) -> RawInput {
        RawInput { kind: 0, u: InputData { mi: MouseInput { dx: 0, dy: 0, data: data as u32, flags, time: 0, extra: 0 } } }
    }

    fn key(vk: u16, flags: u32) -> RawInput {
        // (the scan code too: some programs look at it and not at the virtual key)
        // SAFETY: values only.
        let scan = if vk == 0 { 0 } else { (unsafe { MapVirtualKeyW(vk as u32, 0) }) as u16 };
        RawInput { kind: 1, u: InputData { ki: KeyInput { vk, scan, flags, time: 0, extra: 0 } } }
    }

    fn unicode(unit: u16, up: bool) -> RawInput {
        RawInput { kind: 1, u: InputData { ki: KeyInput { vk: 0, scan: unit, flags: KEY_UNICODE | if up { KEY_UP } else { 0 }, time: 0, extra: 0 } } }
    }

    /// a key's virtual key code, and whether it is one of the extended keys
    fn vk(name: &str) -> Option<(u16, bool)> {
        let b = name.as_bytes();
        if b.len() == 1 && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) {
            return Some((b[0].to_ascii_uppercase() as u16, false));
        }
        if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()).filter(|n| (1..=12).contains(n)) {
            return Some((0x6F + n, false));
        }
        Some(match name {
            "enter" => (0x0D, false),
            "tab" => (0x09, false),
            "escape" => (0x1B, false),
            "backspace" => (0x08, false),
            "space" => (0x20, false),
            "delete" => (0x2E, true),
            "insert" => (0x2D, true),
            "up" => (0x26, true),
            "down" => (0x28, true),
            "left" => (0x25, true),
            "right" => (0x27, true),
            "home" => (0x24, true),
            "end" => (0x23, true),
            "pageup" => (0x21, true),
            "pagedown" => (0x22, true),
            "menu" => (0x5D, true),
            _ => return None,
        })
    }

    fn send(inputs: &[RawInput]) -> Result<(), String> {
        if inputs.is_empty() {
            return Ok(());
        }
        // SAFETY: the records are INPUTs, as many as said.
        let n = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), core::mem::size_of::<RawInput>() as i32) };
        if n as usize == inputs.len() {
            return Ok(());
        }
        // SAFETY: no arguments.
        let err = unsafe { GetLastError() };
        Err(refused(format!("Windows took the mouse and keyboard only in part (system error {})", err)))
    }

    #[link(name = "user32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn EnumDisplayMonitors(dc: isize, clip: *const [i32; 4], each: unsafe extern "system" fn(isize, isize, *mut [i32; 4], isize) -> i32, data: isize) -> i32;
        fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfo) -> i32;
        fn GetForegroundWindow() -> isize;
        fn SetForegroundWindow(window: isize) -> i32;
        fn SwitchToThisWindow(window: isize, alt_tab: i32);
        fn WindowFromPoint(at: Point) -> isize;
        fn GetAncestor(window: isize, flags: u32) -> isize;
        fn GetWindowThreadProcessId(window: isize, pid: *mut u32) -> u32;
        fn GetWindowTextW(window: isize, text: *mut u16, max: i32) -> i32;
    }

    #[link(name = "advapi32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
        fn GetTokenInformation(token: isize, class: u32, info: *mut u8, len: u32, ret: *mut u32) -> i32;
    }

    /// MONITORINFOEXW
    #[repr(C)]
    struct MonitorInfo {
        size: u32,
        monitor: [i32; 4],
        work: [i32; 4],
        flags: u32,
        device: [u16; 32],
    }

    /// POINT
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: i32,
        y: i32,
    }

    unsafe extern "system" fn each_monitor(monitor: isize, _dc: isize, _rect: *mut [i32; 4], data: isize) -> i32 {
        // SAFETY: `data` is the list screens() hands over, alive for the whole enumeration.
        unsafe { (*(data as *mut Vec<isize>)).push(monitor) };
        1
    }

    /// The screens, where they lie in screen()'s picture (none where there is one).
    pub fn screens() -> Vec<bb_core::proto::LiveScreen> {
        if in_service_session() {
            return Vec::new();
        }
        per_monitor(|| {
            let mut monitors: Vec<isize> = Vec::new();
            // SAFETY: the callback only pushes into the list, which outlives the call.
            unsafe { EnumDisplayMonitors(0, core::ptr::null(), each_monitor, &mut monitors as *mut Vec<isize> as isize) };
            // SAFETY: values only.
            let (vx, vy) = unsafe { (GetSystemMetrics(76), GetSystemMetrics(77)) };
            let mut out = Vec::new();
            for m in monitors {
                let mut info = MonitorInfo { size: core::mem::size_of::<MonitorInfo>() as u32, monitor: [0; 4], work: [0; 4], flags: 0, device: [0; 32] };
                // SAFETY: a monitor the system named, and a record of the size said.
                if unsafe { GetMonitorInfoW(m, &mut info) } == 0 {
                    continue;
                }
                let [l, t, r, b] = info.monitor;
                if r <= l || b <= t {
                    continue;
                }
                let len = info.device.iter().position(|&c| c == 0).unwrap_or(info.device.len());
                let device = String::from_utf16_lossy(&info.device[..len]);
                let name = String::from(device.trim_start_matches("\\\\.\\"));
                out.push(bb_core::proto::LiveScreen { x: l - vx, y: t - vy, width: (r - l) as u32, height: (b - t) as u32, name, primary: info.flags & 1 != 0 });
            }
            out
        })
    }

    /// whether a process runs elevated (as administrator); None: it cannot be told -- one
    /// above this program, as a rule (another user's, the system's)
    fn elevated(pid: u32) -> Option<bool> {
        // SAFETY: handles opened here are closed here; the buffer is as long as said.
        unsafe {
            let p = if pid == GetCurrentProcessId() { GetCurrentProcess() } else { OpenProcess(0x1000, 0, pid) };
            if p == 0 {
                return None;
            }
            let mut token = 0isize;
            let opened = OpenProcessToken(p, 8, &mut token) != 0;
            if pid != GetCurrentProcessId() {
                CloseHandle(p);
            }
            if !opened {
                return None;
            }
            // (TokenElevation: a u32, not 0 when elevated)
            let mut v = [0u8; 4];
            let mut n = 0u32;
            let ok = GetTokenInformation(token, 20, v.as_mut_ptr(), 4, &mut n) != 0;
            CloseHandle(token);
            ok.then_some(u32::from_le_bytes(v) != 0)
        }
    }

    /// The window in front, when it belongs to a program above this one (run as administrator,
    /// or another user's): Windows passes it nothing from here, and lets nothing past it while
    /// it is in front -> its title.
    fn front_above() -> Option<String> {
        // SAFETY: no arguments.
        if elevated(unsafe { GetCurrentProcessId() }) == Some(true) {
            return None;
        }
        // SAFETY: values only; the buffer is as long as said.
        unsafe {
            let front = GetForegroundWindow();
            let mut pid = 0u32;
            if front == 0 || GetWindowThreadProcessId(front, &mut pid) == 0 || pid == 0 || elevated(pid) == Some(false) {
                return None;
            }
            let mut buf = [0u16; 128];
            let n = GetWindowTextW(front, buf.as_mut_ptr(), buf.len() as i32).clamp(0, buf.len() as i32) as usize;
            Some(String::from_utf16_lossy(&buf[..n]))
        }
    }

    /// what is said when Windows refused the mouse and keyboard
    fn refused(what: String) -> String {
        match front_above() {
            Some(title) => format!(
                "{}: the window in front{} runs as administrator, and Windows lets a program that does not neither reach it nor click past it while it is in front -- close it or bring another window to the front at the machine, or run the worker as administrator",
                what,
                if title.is_empty() { String::new() } else { format!(" (\"{}\")", title) }
            ),
            None => format!("{}: the lock screen, the prompt of the user account control and the windows of programs run as administrator take none from a program that is not", what),
        }
    }

    /// A press at (sx, sy) while a window of a program above this one is in front: the window
    /// there is brought to the front first, as the press would -- Windows would let the press
    /// itself go nowhere.  (Where Windows does not let it, the press fails as before.)
    fn front_for_press(sx: i32, sy: i32) {
        if front_above().is_none() {
            return;
        }
        // SAFETY: values only.
        unsafe {
            let at = WindowFromPoint(Point { x: sx, y: sy });
            // (GA_ROOT: the top window the place belongs to)
            let top = if at == 0 { 0 } else { GetAncestor(at, 2) };
            if top == 0 || top == GetForegroundWindow() {
                return;
            }
            let mut pid = 0u32;
            if GetWindowThreadProcessId(top, &mut pid) == 0 || elevated(pid) != Some(false) {
                return;
            }
            if SetForegroundWindow(top) == 0 || GetForegroundWindow() != top {
                SwitchToThisWindow(top, 1);
            }
        }
        plat::sleep_ms(30);
    }

    /// Do what `acts` say with the mouse and the keyboard, places in the pixels of a picture
    /// of `pic` (width, height) of all screens together (screen()).
    pub fn input(acts: &[super::Act], pic: (u32, u32)) -> Result<(), String> {
        use super::Act;
        if in_service_session() {
            return Err(String::from("it runs as a system service, which has no screen, mouse or keyboard (the app, or bb-worker run in a terminal, has the ones of whoever is logged in)"));
        }
        per_monitor(|| {
            const SM_XVIRTUALSCREEN: i32 = 76;
            // SAFETY: values only.
            let (vx, vy, vw, vh) = unsafe { (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_XVIRTUALSCREEN + 1), GetSystemMetrics(SM_XVIRTUALSCREEN + 2), GetSystemMetrics(SM_XVIRTUALSCREEN + 3)) };
            if vw <= 0 || vh <= 0 {
                return Err(String::from("there is no screen"));
            }
            let (pw, ph) = (pic.0.max(1) as f64, pic.1.max(1) as f64);
            let place = |x: f64, y: f64| (vx + ((x * vw as f64 / pw) as i32).clamp(0, vw - 1), vy + ((y * vh as f64 / ph) as i32).clamp(0, vh - 1));
            let to = |x: f64, y: f64| -> Result<(), String> {
                let (sx, sy) = place(x, y);
                // SAFETY: values only.
                if unsafe { SetCursorPos(sx, sy) } == 0 {
                    // SAFETY: no arguments.
                    let err = unsafe { GetLastError() };
                    return Err(if err == 5 { refused(format!("the pointer cannot be moved (system error {})", err)) } else { format!("the pointer cannot be moved (system error {}): is the machine locked?", err) });
                }
                Ok(())
            };
            for a in acts {
                match a {
                    Act::Move { x, y } => to(*x, *y)?,
                    Act::Button { x, y, button, down, .. } => {
                        if *down {
                            let (sx, sy) = place(*x, *y);
                            front_for_press(sx, sy);
                        }
                        to(*x, *y)?;
                        let flag = match (button, down) {
                            (1, true) => 0x08,
                            (1, false) => 0x10,
                            (2, true) => 0x20,
                            (2, false) => 0x40,
                            (_, true) => 0x02,
                            (_, false) => 0x04,
                        };
                        send(&[mouse(flag, 0)])?;
                    }
                    Act::Wheel { x, y, dx, dy } => {
                        to(*x, *y)?;
                        let mut ins = Vec::new();
                        if *dy != 0 {
                            ins.push(mouse(MOUSE_WHEEL, *dy));
                        }
                        if *dx != 0 {
                            ins.push(mouse(MOUSE_HWHEEL, *dx));
                        }
                        send(&ins)?;
                    }
                    Act::Key { key: name, mods } => {
                        let (code, ext) = vk(name).ok_or_else(|| format!("no such key: {}", name))?;
                        let held: Vec<(u16, bool)> = [(super::MOD_CTRL, 0x11, false), (super::MOD_SHIFT, 0x10, false), (super::MOD_ALT, 0x12, false), (super::MOD_SUPER, 0x5B, true)]
                            .iter()
                            .filter(|m| mods & m.0 != 0)
                            .map(|m| (m.1, m.2))
                            .collect();
                        let ext_flag = |e: bool| if e { KEY_EXTENDED } else { 0 };
                        let mut ins: Vec<RawInput> = held.iter().map(|&(v, e)| key(v, ext_flag(e))).collect();
                        ins.push(key(code, ext_flag(ext)));
                        ins.push(key(code, ext_flag(ext) | KEY_UP));
                        ins.extend(held.iter().rev().map(|&(v, e)| key(v, ext_flag(e) | KEY_UP)));
                        send(&ins)?;
                    }
                    Act::Text(text) => {
                        let mut ins = Vec::new();
                        for c in text.chars() {
                            match c {
                                '\r' => {}
                                // (most programs take a new line and a tab only as the keys)
                                '\n' | '\t' => {
                                    let v = if c == '\n' { 0x0D } else { 0x09 };
                                    ins.push(key(v, 0));
                                    ins.push(key(v, KEY_UP));
                                }
                                _ => {
                                    let mut buf = [0u16; 2];
                                    for &u in c.encode_utf16(&mut buf).iter() {
                                        ins.push(unicode(u, false));
                                        ins.push(unicode(u, true));
                                    }
                                }
                            }
                        }
                        send(&ins)?;
                    }
                }
            }
            Ok(())
        })
    }

    /// a value of type T at `off` bytes behind `p`, wherever that lies
    ///
    /// SAFETY: `p + off .. p + off + size_of::<T>()` has to lie inside a live buffer.
    unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
        // SAFETY: the caller's.
        unsafe { core::ptr::read_unaligned(p.add(off) as *const T) }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(core::iter::once(0)).collect()
    }

    /// Every process with its name, memory and processor time, in one call: what the task
    /// manager asks as well.  It also tells of the processes a plain user may not open (the
    /// system's, the virus scanner's), which are often the busy ones.
    pub fn tasks() -> Vec<Task> {
        /// SystemProcessInformation, and "the buffer is too small"
        const PROCESSES: u32 = 5;
        const TOO_SMALL: i32 = 0xC000_0004u32 as i32;
        /// the fixed part of SYSTEM_PROCESS_INFORMATION that is read here (64-bit Windows)
        const RECORD: usize = 0x98;
        let mut out = Vec::new();
        if core::mem::size_of::<usize>() != 8 {
            return out;
        }
        // (64-bit words: the records hold such values and start at multiples of eight)
        let mut buf = alloc::vec![0u64; 1 << 16];
        for _ in 0..5 {
            let len = buf.len() * 8;
            let mut need = 0u32;
            // SAFETY: the buffer is as long as the call is told.
            let r = unsafe { NtQuerySystemInformation(PROCESSES, buf.as_mut_ptr() as *mut u8, len as u32, &mut need) };
            if r == TOO_SMALL {
                // (processes come between two calls: with room to spare)
                buf = alloc::vec![0u64; (need as usize).max(len) / 8 + (1 << 14)];
                continue;
            }
            if r < 0 {
                break;
            }
            let base = buf.as_ptr() as *const u8;
            let mut off = 0usize;
            while off + RECORD <= len {
                // SAFETY: the record's fixed part lies inside the buffer (the loop's condition).
                let (next, private, start, user, kernel, name_len, name_at, pid, parent, rss) = unsafe {
                    let p = base.add(off);
                    (rd::<u32>(p, 0), rd::<u64>(p, 0x08), rd::<u64>(p, 0x20), rd::<u64>(p, 0x28), rd::<u64>(p, 0x30), rd::<u16>(p, 0x38) as usize, rd::<usize>(p, 0x40), rd::<usize>(p, 0x50), rd::<usize>(p, 0x58), rd::<usize>(p, 0x90))
                };
                // the name is a pointer into the same buffer
                let at = name_at.wrapping_sub(base as usize);
                let name = if name_len > 0 && name_at >= base as usize && at.saturating_add(name_len) <= len {
                    // SAFETY: the name lies inside the buffer (checked just now).
                    let units: Vec<u16> = (0..name_len / 2).map(|i| unsafe { rd::<u16>(base, at + i * 2) }).collect();
                    String::from_utf16_lossy(&units)
                } else {
                    String::new()
                };
                // (process 0 is the idle time, not a program)
                if pid != 0 {
                    // (the private working set is part of the working set; a system that does
                    // not fill it in says 0)
                    let rss = rss as u64;
                    out.push(Task { pid: pid as u32, parent: parent as u32, name, rss, private: if private == 0 { rss } else { private.min(rss) }, cpu: user.saturating_add(kernel), start });
                }
                if next == 0 {
                    break;
                }
                off += next as usize;
            }
            break;
        }
        out
    }

    type PdhOpen = unsafe extern "system" fn(*const u16, usize, *mut isize) -> u32;
    type PdhAdd = unsafe extern "system" fn(isize, *const u16, usize, *mut isize) -> u32;
    type PdhCollect = unsafe extern "system" fn(isize) -> u32;
    type PdhArray = unsafe extern "system" fn(isize, u32, *mut u32, *mut u32, *mut u8) -> u32;

    /// pdh.dll and dxgi.dll, once they are loaded (0: not yet, or not there)
    static PDH: AtomicIsize = AtomicIsize::new(0);
    static DXGI: AtomicIsize = AtomicIsize::new(0);

    /// A library of the system's own folder only -- never one that lies beside the program --,
    /// loaded once and kept for as long as the program runs: a meter made anew (the app
    /// lends, stops, lends again) takes no further hold of it, and nothing is ever unloaded
    /// under code that may still be in it.
    fn system_library(name: &str, loaded: &AtomicIsize) -> isize {
        const SEARCH_SYSTEM32: u32 = 0x800;
        let have = loaded.load(Relaxed);
        if have != 0 {
            return have;
        }
        // SAFETY: the name ends with NUL.
        let lib = unsafe { LoadLibraryExW(wide(name).as_ptr(), 0, SEARCH_SYSTEM32) };
        if lib == 0 {
            return 0;
        }
        match loaded.compare_exchange(0, lib, Relaxed, Relaxed) {
            Ok(_) => lib,
            // another thread was first: its hold is the one that stays
            Err(first) => {
                // SAFETY: the handle LoadLibraryExW just gave; the library stays loaded by the first hold.
                unsafe { FreeLibrary(lib) };
                first
            }
        }
    }

    /// The graphics processors, by the system's performance counters ("GPU Engine", "GPU
    /// Adapter Memory": what the task manager shows) and DXGI for their names and memory.
    /// Both libraries are loaded when asked for: a Windows without them has no reading, and
    /// the programs start there all the same.
    pub struct GpuMeter {
        collect: Option<PdhCollect>,
        array: Option<PdhArray>,
        close: Option<PdhCollect>,
        query: isize,
        engine: isize,
        memory: isize,
        /// (luid low, luid high, name, its own memory)
        adapters: Vec<(u32, i32, String, u64)>,
    }

    impl GpuMeter {
        pub fn new() -> GpuMeter {
            let mut m = GpuMeter { collect: None, array: None, close: None, query: 0, engine: 0, memory: 0, adapters: adapters() };
            let lib = system_library("pdh.dll", &PDH);
            if lib == 0 {
                return m;
            }
            // SAFETY: the names end with NUL; each address is checked before it is called, and
            // the signatures are those of pdh.h.
            unsafe {
                let f = |n: &[u8]| GetProcAddress(lib, n.as_ptr());
                let (open, add, collect, array, close) = (f(b"PdhOpenQueryW\0"), f(b"PdhAddEnglishCounterW\0"), f(b"PdhCollectQueryData\0"), f(b"PdhGetFormattedCounterArrayW\0"), f(b"PdhCloseQuery\0"));
                if open == 0 || add == 0 || collect == 0 || array == 0 || close == 0 {
                    return m;
                }
                // (PdhCloseQuery takes a query and returns a status, as PdhCollectQueryData does)
                let (open, add, collect, array, close): (PdhOpen, PdhAdd, PdhCollect, PdhArray, PdhCollect) = (core::mem::transmute(open), core::mem::transmute(add), core::mem::transmute(collect), core::mem::transmute(array), core::mem::transmute(close));
                let mut query = 0isize;
                if open(core::ptr::null(), 0, &mut query) != 0 {
                    return m;
                }
                // (a machine without such a counter -- no graphics driver that tells -- has no reading)
                if add(query, wide("\\GPU Engine(*)\\Utilization Percentage").as_ptr(), 0, &mut m.engine) != 0 {
                    m.engine = 0;
                }
                if add(query, wide("\\GPU Adapter Memory(*)\\Dedicated Usage").as_ptr(), 0, &mut m.memory) != 0 {
                    m.memory = 0;
                }
                // the first look: a rate needs two
                collect(query);
                m.query = query;
                m.collect = Some(collect);
                m.array = Some(array);
                m.close = Some(close);
            }
            m
        }

        /// a counter's instances with their values now
        fn values(&self, counter: isize) -> Vec<(String, f64)> {
            const DOUBLE: u32 = 0x200;
            const MORE_DATA: u32 = 0x8000_07D2;
            let mut out = Vec::new();
            let Some(array) = self.array.filter(|_| counter != 0) else { return out };
            let mut buf: Vec<u64> = Vec::new();
            for _ in 0..3 {
                let (mut size, mut count) = ((buf.len() * 8) as u32, 0u32);
                // SAFETY: the buffer is as long as the call is told (none at first: it says how long).
                let r = unsafe { array(counter, DOUBLE, &mut size, &mut count, if buf.is_empty() { core::ptr::null_mut() } else { buf.as_mut_ptr() as *mut u8 }) };
                if r == MORE_DATA {
                    // (instances come and go: some room to spare)
                    buf = alloc::vec![0u64; size as usize / 8 + 512];
                    continue;
                }
                if r != 0 || buf.is_empty() {
                    return out;
                }
                // an item: the name's address, a status, the value -- three words; the names
                // lie behind the items in the same buffer
                let (base, len) = (buf.as_ptr() as usize, buf.len() * 8);
                for i in 0..(count as usize).min(buf.len() / 3) {
                    let (name_at, status, value) = (buf[i * 3] as usize, buf[i * 3 + 1] as u32, f64::from_bits(buf[i * 3 + 2]));
                    // (0 and 1: valid data, new data)
                    if status > 1 || name_at < base || name_at >= base + len {
                        continue;
                    }
                    let mut units = Vec::new();
                    let mut at = name_at - base;
                    while at + 2 <= len {
                        // SAFETY: inside the buffer (the loop's condition).
                        let c = unsafe { rd::<u16>(buf.as_ptr() as *const u8, at) };
                        if c == 0 {
                            break;
                        }
                        units.push(c);
                        at += 2;
                    }
                    out.push((String::from_utf16_lossy(&units), value));
                }
                return out;
            }
            out
        }

        /// the graphics processors now, and what each process takes of them (process id, percent)
        pub fn read(&mut self) -> (Vec<Gpu>, Vec<(u32, u32)>) {
            let Some(collect) = self.collect else { return (Vec::new(), Vec::new()) };
            // SAFETY: the query was opened by new() and is open as long as this meter lives.
            unsafe { collect(self.query) };
            // "pid_1234_luid_0x00000000_0x0000C5B4_phys_0_eng_3_engtype_Copy": the busy share of
            // one process on one engine.  An engine is as busy as its processes together, and
            // a processor as busy as its busiest engine -- two engines of one kind (a card
            // has several that copy) are two, not one of twice the load.
            struct Engine {
                luid: (u32, i32),
                /// "0_eng_3": which one of the adapter's
                id: String,
                kind: String,
                busy: f64,
            }
            let mut by_engine: Vec<Engine> = Vec::new();
            let mut by_pid: Vec<(u32, (u32, i32), String, f64)> = Vec::new();
            for (name, value) in self.values(self.engine) {
                let (Some(luid), Some(kind)) = (luid_of(&name), name.split("engtype_").nth(1)) else { continue };
                let Some(id) = name.split("_phys_").nth(1).and_then(|r| r.split("_engtype_").next()) else { continue };
                match by_engine.iter_mut().find(|e| e.luid == luid && e.id == id) {
                    Some(e) => e.busy += value,
                    None => by_engine.push(Engine { luid, id: String::from(id), kind: String::from(kind), busy: value }),
                }
                if let Some(pid) = name.strip_prefix("pid_").and_then(|r| r.split('_').next()).and_then(|p| p.parse::<u32>().ok()).filter(|_| value >= 0.05) {
                    match by_pid.iter_mut().find(|e| e.0 == pid && e.1 == luid && e.2 == id) {
                        Some(e) => e.3 += value,
                        None => by_pid.push((pid, luid, String::from(id), value)),
                    }
                }
            }
            // No engine told anything -- the counter is not there, or could not be read: no
            // reading at all, rather than every processor "0 % busy".  (One that nothing uses
            // has no engines either, but then another has, or the desktop itself.)
            if by_engine.is_empty() {
                return (Vec::new(), Vec::new());
            }
            let memory: Vec<((u32, i32), f64)> = self.values(self.memory).into_iter().filter_map(|(n, v)| luid_of(&n).map(|l| (l, v))).collect();
            let percent = |v: f64| (v + 0.5).clamp(0.0, 100.0) as u32;
            let busy = |luid: (u32, i32)| percent(by_engine.iter().filter(|e| e.luid == luid).map(|e| e.busy).fold(0.0, f64::max));
            let used = |luid: (u32, i32)| memory.iter().filter(|m| m.0 == luid).map(|m| m.1.max(0.0) as u64).sum::<u64>();
            // DXGI did not answer (no adapters): the counters' own, without names
            let mut list: Vec<((u32, i32), String, u64)> = self.adapters.iter().map(|(low, high, name, total)| ((*low, *high), name.clone(), *total)).collect();
            if list.is_empty() {
                for e in &by_engine {
                    if !list.iter().any(|a| a.0 == e.luid) {
                        list.push((e.luid, String::from("GPU"), 0));
                    }
                }
            }
            // A virtual display (a remote screen's driver, a display hub) shows as one more
            // adapter under the name of the processor that renders for it.  It has one kind of
            // engine, a real one several: of adapters with one name, only those with the most.
            let kinds = |luid: (u32, i32)| {
                let mut seen: Vec<&str> = Vec::new();
                for e in by_engine.iter().filter(|e| e.luid == luid) {
                    if !seen.contains(&e.kind.as_str()) {
                        seen.push(e.kind.as_str());
                    }
                }
                seen.len()
            };
            let most = |name: &str| list.iter().filter(|a| a.1 == name).map(|a| kinds(a.0)).max().unwrap_or(0);
            let gpus: Vec<Gpu> = list.iter().filter(|a| kinds(a.0) > 1 || most(&a.1) <= 1).map(|(luid, name, total)| Gpu { name: name.clone(), busy: busy(*luid), mem_used: used(*luid), mem_total: *total }).collect();
            // a process: its busiest engine
            let mut pids: Vec<(u32, u32)> = Vec::new();
            for e in &by_pid {
                let p = percent(e.3);
                match pids.iter_mut().find(|x| x.0 == e.0) {
                    Some(x) => x.1 = x.1.max(p),
                    None => pids.push((e.0, p)),
                }
            }
            pids.retain(|p| p.1 > 0);
            (gpus, pids)
        }
    }

    impl Drop for GpuMeter {
        fn drop(&mut self) {
            if let Some(close) = self.close.take().filter(|_| self.query != 0) {
                // SAFETY: the query was opened by new(), and nothing uses it after this.
                unsafe { close(self.query) };
            }
        }
    }

    /// the adapter in a counter instance's name: "..luid_0xHIGH_0xLOW.."
    fn luid_of(name: &str) -> Option<(u32, i32)> {
        let rest = name.split("luid_0x").nth(1)?;
        let mut parts = rest.split('_');
        let high = u32::from_str_radix(parts.next()?, 16).ok()?;
        let low = u32::from_str_radix(parts.next()?.strip_prefix("0x")?, 16).ok()?;
        Some((low, high as i32))
    }

    /// the graphics adapters as DXGI lists them: (luid low, luid high, name, own memory)
    fn adapters() -> Vec<(u32, i32, String, u64)> {
        /// IDXGIFactory1 {770aae78-f26f-4dba-a829-253c83d1b387}, as the bytes of a GUID
        const FACTORY1: [u8; 16] = [0x78, 0xae, 0x0a, 0x77, 0x6f, 0xf2, 0xba, 0x4d, 0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87];
        /// DXGI_ADAPTER_FLAG_SOFTWARE: the "Basic Render Driver", no processor of its own
        const SOFTWARE: u32 = 2;
        type Create = unsafe extern "system" fn(*const u8, *mut *mut usize) -> i32;
        type Enum = unsafe extern "system" fn(*mut usize, u32, *mut *mut usize) -> i32;
        type Desc = unsafe extern "system" fn(*mut usize, *mut u8) -> i32;
        type Release = unsafe extern "system" fn(*mut usize) -> u32;
        let mut out: Vec<(u32, i32, String, u64)> = Vec::new();
        let lib = system_library("dxgi.dll", &DXGI);
        if lib == 0 || core::mem::size_of::<usize>() != 8 {
            return out;
        }
        // SAFETY: COM by hand.  An object starts with the address of its table of methods;
        // the slots are those of dxgi.h (IUnknown 0..2, IDXGIObject 3..6, IDXGIFactory 7..11,
        // IDXGIFactory1::EnumAdapters1 12; IDXGIAdapter 7..9, IDXGIAdapter1::GetDesc1 10).
        // Every object that was handed out is released, and DXGI_ADAPTER_DESC1 (312 bytes on
        // 64-bit Windows) fits the buffer.
        unsafe {
            let create = GetProcAddress(lib, b"CreateDXGIFactory1\0".as_ptr());
            if create == 0 {
                return out;
            }
            let create: Create = core::mem::transmute(create);
            let mut factory: *mut usize = core::ptr::null_mut();
            if create(FACTORY1.as_ptr(), &mut factory) < 0 || factory.is_null() {
                return out;
            }
            let table = *factory as *const usize;
            let (enum1, release): (Enum, Release) = (core::mem::transmute(*table.add(12)), core::mem::transmute(*table.add(2)));
            for i in 0..16 {
                let mut adapter: *mut usize = core::ptr::null_mut();
                if enum1(factory, i, &mut adapter) < 0 || adapter.is_null() {
                    break;
                }
                let table = *adapter as *const usize;
                let (desc1, release): (Desc, Release) = (core::mem::transmute(*table.add(10)), core::mem::transmute(*table.add(2)));
                let mut d = [0u64; 40];
                if desc1(adapter, d.as_mut_ptr() as *mut u8) >= 0 {
                    let p = d.as_ptr() as *const u8;
                    let name: Vec<u16> = (0..128).map(|k| rd::<u16>(p, k * 2)).take_while(|c| *c != 0).collect();
                    let (memory, low, high, flags) = (rd::<u64>(p, 272), rd::<u32>(p, 296), rd::<i32>(p, 300), rd::<u32>(p, 304));
                    if flags & SOFTWARE == 0 && !out.iter().any(|a| a.0 == low && a.1 == high) {
                        out.push((low, high, String::from(String::from_utf16_lossy(&name).trim()), memory));
                    }
                }
                release(adapter);
            }
            release(factory);
        }
        out
    }

    pub fn affinity() -> u64 {
        let (mut mask, mut system) = (0usize, 0usize);
        // SAFETY: both pointers lead to live usize values; the pseudo handle needs no closing.
        let ok = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut mask, &mut system) };
        if ok != 0 { mask as u64 } else { 0 }
    }

    pub fn set_affinity(mask: u64) -> bool {
        // SAFETY: a plain call with values.
        mask != 0 && unsafe { SetProcessAffinityMask(GetCurrentProcess(), mask as usize) } != 0
    }

    pub fn lower_priority() -> u32 {
        const BELOW_NORMAL: u32 = 0x4000;
        const IDLE: u32 = 0x40;
        // SAFETY: plain calls with values.
        unsafe {
            let old = GetPriorityClass(GetCurrentProcess());
            if old == 0 || old == BELOW_NORMAL || old == IDLE || SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL) == 0 {
                return 0;
            }
            old
        }
    }

    pub fn urgent() {
        const HIGHEST: i32 = 2;
        // SAFETY: plain calls with values.
        unsafe { SetThreadPriority(GetCurrentThread(), HIGHEST) };
    }

    pub fn restore_priority(old: u32) {
        if old != 0 {
            // SAFETY: a plain call with values.
            unsafe { SetPriorityClass(GetCurrentProcess(), old) };
        }
    }

    pub fn mem_available() -> Option<u64> {
        // SAFETY: MemStatus is the layout of MEMORYSTATUSEX, its length field says so.
        let mut s: MemStatus = unsafe { core::mem::zeroed() };
        s.length = core::mem::size_of::<MemStatus>() as u32;
        // SAFETY: the pointer leads to a live structure of the announced size.
        (unsafe { GlobalMemoryStatusEx(&mut s) } != 0).then_some(s.avail_phys)
    }

    pub fn cpu_times() -> (u64, u64) {
        let (mut idle, mut kernel, mut user) = (0u64, 0u64, 0u64);
        // SAFETY: a FILETIME is two 32-bit halves, low first: the layout of a u64 here.
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return (0, 0);
        }
        // kernel time includes idle time
        let total = kernel + user;
        (total.saturating_sub(idle), total)
    }

    pub fn own_pid() -> u32 {
        // SAFETY: no arguments.
        unsafe { GetCurrentProcessId() }
    }

    pub fn processes() -> Vec<ProcInfo> {
        const SNAP_PROCESS: u32 = 2;
        let mut out = Vec::new();
        // SAFETY: the snapshot handle is checked and closed; the entry announces its size.
        unsafe {
            let snap = CreateToolhelp32Snapshot(SNAP_PROCESS, 0);
            if snap == -1 || snap == 0 {
                return out;
            }
            let mut e: ProcessEntry = core::mem::zeroed();
            e.size = core::mem::size_of::<ProcessEntry>() as u32;
            let mut more = Process32FirstW(snap, &mut e);
            while more != 0 {
                out.push(ProcInfo { pid: e.pid, parent: e.parent, rss: 0 });
                more = Process32NextW(snap, &mut e);
            }
            CloseHandle(snap);
        }
        out
    }

    /// When a process started (its creation time: what tasks() says of it) and whether it
    /// still runs -- a process that ended stays to be asked about while anyone holds it.
    pub fn started(pid: u32) -> Option<(u64, bool)> {
        const QUERY_LIMITED: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        // SAFETY: the handle is checked and closed; the times are four live 64-bit values.
        unsafe {
            let h = OpenProcess(QUERY_LIMITED, 0, pid);
            if h == 0 {
                return None;
            }
            let (mut creation, mut exit, mut kernel, mut user, mut code) = (0u64, 0u64, 0u64, 0u64, 0u32);
            let times = GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user) != 0;
            let running = GetExitCodeProcess(h, &mut code) != 0 && code == STILL_ACTIVE;
            CloseHandle(h);
            times.then_some((creation, running))
        }
    }

    pub fn rss(pid: u32) -> u64 {
        const QUERY_LIMITED: u32 = 0x1000;
        let mut c = MemCounters::default();
        c.cb = core::mem::size_of::<MemCounters>() as u32;
        // SAFETY: the handle is checked and closed; the counters announce their size.
        unsafe {
            let h = OpenProcess(QUERY_LIMITED, 0, pid);
            if h == 0 {
                return 0;
            }
            let ok = K32GetProcessMemoryInfo(h, &mut c, c.cb);
            CloseHandle(h);
            if ok != 0 { c.working_set as u64 } else { 0 }
        }
    }
}

/// macOS: libSystem's calls (it is linked into every program there).  The system has no way to
/// hold a process to chosen processors, so nothing is pinned: jobs get the lent number as a
/// hint (BB_CPUS and the tools' own variables).  A lower priority comes from `nice` in front
/// of the job's command (run.rs): a process there cannot lower what it starts and keep its own.
#[cfg(target_os = "macos")]
mod imp {
    use super::{Gpu, ProcInfo, Task};
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::ffi::{c_char, c_int, c_void};

    /// proc_pidinfo flavours and the sizes of their records (<sys/proc_info.h>)
    const PROC_PIDTBSDINFO: c_int = 3;
    const PROC_PIDTASKINFO: c_int = 4;
    const BSDINFO_SIZE: usize = 136;
    const TASKINFO_SIZE: usize = 96;
    /// host_statistics flavours (<mach/host_info.h>)
    const HOST_CPU_LOAD_INFO: c_int = 3;
    const HOST_VM_INFO64: c_int = 4;

    unsafe extern "C" {
        fn getpid() -> c_int;
        fn sysctlbyname(name: *const c_char, oldp: *mut c_void, oldlenp: *mut usize, newp: *const c_void, newlen: usize) -> c_int;
        fn proc_listallpids(buffer: *mut c_void, buffersize: c_int) -> c_int;
        fn proc_pidinfo(pid: c_int, flavor: c_int, arg: u64, buffer: *mut c_void, buffersize: c_int) -> c_int;
        fn mach_host_self() -> u32;
        fn host_statistics(host: u32, flavor: c_int, info: *mut u32, count: *mut u32) -> c_int;
        fn host_statistics64(host: u32, flavor: c_int, info: *mut u32, count: *mut u32) -> c_int;
        fn sigaction(sig: c_int, act: *const SigAction, old: *mut SigAction) -> c_int;
        fn signal(sig: c_int, handler: usize) -> usize;
        fn mach_timebase_info(info: *mut [u32; 2]) -> c_int;
        fn kill(pid: c_int, sig: c_int) -> c_int;
        // (the Objective-C runtime: JFLib's plat links it for its windows)
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
    }

    /// NSApplicationActivationPolicyAccessory: no Dock icon, no menu bar of its own
    const ACCESSORY: isize = 1;

    pub fn no_dock_icon() {
        // SAFETY: the main thread's NSApplication, which exists already; objc_msgSend is called
        // with the types of the two methods: +sharedApplication, -setActivationPolicy:(NSInteger).
        unsafe {
            let class = objc_getClass(c"NSApplication".as_ptr());
            if class.is_null() {
                return;
            }
            let get: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void = core::mem::transmute(objc_msgSend as *const c_void);
            let app = get(class, sel_registerName(c"sharedApplication".as_ptr()));
            if !app.is_null() {
                let set: unsafe extern "C" fn(*mut c_void, *mut c_void, isize) -> bool = core::mem::transmute(objc_msgSend as *const c_void);
                set(app, sel_registerName(c"setActivationPolicy:".as_ptr()), ACCESSORY);
            }
        }
    }

    /// struct sigaction of <sys/signal.h> as the kernel takes it (handler, mask, flags)
    #[repr(C)]
    struct SigAction {
        handler: usize,
        mask: u32,
        flags: c_int,
    }

    const SIG_DFL: usize = 0;
    const SIG_IGN: usize = 1;
    /// SIGHUP, SIGINT, SIGQUIT, SIGTERM: what ends a program when it is asked to end
    const ENDING: [c_int; 4] = [1, 2, 3, 15];

    /// The ending signals this process ignores, set to their default -> which (bit n: signal
    /// n), for signals_restore.  A child takes ignored signals over -- posix_spawn resets only
    /// the ones it is told to, JFLib's only SIGPIPE --, and the app ignores SIGTERM (it hears
    /// it through a dispatch source instead).  A job that ignored it could not be ended with
    /// it, nor could what it starts.
    pub fn signals_default() -> u32 {
        let mut set = 0u32;
        for sig in ENDING {
            let mut old = SigAction { handler: 0, mask: 0, flags: 0 };
            // SAFETY: a query (no new action) into a record of the kernel's layout.
            let ignored = unsafe { sigaction(sig, core::ptr::null(), &mut old) } == 0 && old.handler == SIG_IGN;
            if ignored {
                // SAFETY: the default action for a valid signal number.
                unsafe { signal(sig, SIG_DFL) };
                set |= 1 << sig;
            }
        }
        set
    }

    /// ignore again what signals_default set to its default
    pub fn signals_restore(set: u32) {
        for sig in ENDING {
            if set & (1 << sig) != 0 {
                // SAFETY: SIG_IGN for a valid signal number.
                unsafe { signal(sig, SIG_IGN) };
            }
        }
    }

    pub fn affinity() -> u64 {
        0
    }

    pub fn set_affinity(_mask: u64) -> bool {
        false
    }

    pub fn lower_priority() -> u32 {
        0
    }

    pub fn restore_priority(_old: u32) {}

    pub fn urgent() {
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, relative: c_int) -> c_int;
        }
        const USER_INTERACTIVE: u32 = 0x21;
        // SAFETY: a plain call with values.
        unsafe { pthread_set_qos_class_self_np(USER_INTERACTIVE, 0) };
    }

    fn page_size() -> u64 {
        let mut v = 0u64;
        let mut len = core::mem::size_of::<u64>();
        // SAFETY: the name ends with NUL; the value and its length are live and as long as said.
        let r = unsafe { sysctlbyname(c"hw.pagesize".as_ptr(), &mut v as *mut u64 as *mut c_void, &mut len, core::ptr::null(), 0) };
        if r == 0 && v != 0 { v } else { 16384 }
    }

    pub fn mem_available() -> Option<u64> {
        // vm_statistics64 starts with free, active, inactive and wired page counts (32 bit each);
        // the buffer is larger than every version of the record
        let mut info = [0u32; 64];
        let mut count = info.len() as u32;
        // SAFETY: the buffer holds `count` 32-bit values; the port needs no release for one call.
        if unsafe { host_statistics64(mach_host_self(), HOST_VM_INFO64, info.as_mut_ptr(), &mut count) } != 0 {
            return None;
        }
        Some((info[0] as u64 + info[2] as u64) * page_size())
    }

    pub fn cpu_times() -> (u64, u64) {
        // host_cpu_load_info: ticks of user, system, idle, nice
        let mut ticks = [0u32; 4];
        let mut count = 4u32;
        // SAFETY: the buffer holds the four values the flavour gives.
        if unsafe { host_statistics(mach_host_self(), HOST_CPU_LOAD_INFO, ticks.as_mut_ptr(), &mut count) } != 0 {
            return (0, 0);
        }
        let total: u64 = ticks.iter().map(|t| *t as u64).sum();
        (total - ticks[2] as u64, total)
    }

    pub fn own_pid() -> u32 {
        // SAFETY: no arguments.
        unsafe { getpid() as u32 }
    }

    /// the ids of every process
    fn pids() -> Vec<i32> {
        // SAFETY: a null buffer asks for the number of processes.
        let n = unsafe { proc_listallpids(core::ptr::null_mut(), 0) };
        if n <= 0 {
            return Vec::new();
        }
        let mut pids = alloc::vec![0i32; n as usize + 64];
        // SAFETY: the buffer is as long as the call is told, in bytes.
        let got = unsafe { proc_listallpids(pids.as_mut_ptr() as *mut c_void, (pids.len() * 4) as c_int) };
        pids.truncate(got.max(0) as usize);
        pids.retain(|p| *p > 0);
        pids
    }

    /// proc_bsdinfo of a process: flags, status, xstatus, pid, ppid (32 bit each) come first
    fn bsdinfo(pid: i32) -> Option<[u32; BSDINFO_SIZE / 4]> {
        let mut info = [0u32; BSDINFO_SIZE / 4];
        // SAFETY: the buffer has the record's size; a process of another user gives 0.
        let r = unsafe { proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, info.as_mut_ptr() as *mut c_void, BSDINFO_SIZE as c_int) };
        (r as usize == BSDINFO_SIZE).then_some(info)
    }

    pub fn processes() -> Vec<ProcInfo> {
        pids().into_iter().filter_map(|pid| bsdinfo(pid).map(|info| ProcInfo { pid: pid as u32, parent: info[4], rss: 0 })).collect()
    }

    /// pbi_start_tvsec and pbi_start_tvusec, the record's last two 64-bit values (bytes 120
    /// and 128), as microseconds
    fn start_of(info: &[u32; BSDINFO_SIZE / 4]) -> u64 {
        let word = |at: usize| info[at / 4] as u64 | (info[at / 4 + 1] as u64) << 32;
        word(120).saturating_mul(1_000_000).saturating_add(word(128))
    }

    /// when a process started (what tasks() says of it), and whether it still runs (not a zombie)
    pub fn started(pid: u32) -> Option<(u64, bool)> {
        /// pbi_status of a process that ended and was not waited for
        const SZOMB: u32 = 5;
        let info = bsdinfo(pid as i32)?;
        Some((start_of(&info), info[1] != SZOMB))
    }

    /// end a process group: SIGKILL to every process in it
    pub fn kill_group(pgid: u32) {
        if pgid > 1 {
            // SAFETY: a negative pid addresses a group, never this program's (the caller's job).
            unsafe { kill(-(pgid as c_int), 9) };
        }
    }

    /// The processes this user may ask about (its own; all of them as root), each with its
    /// name, memory and processor time.
    pub fn tasks() -> Vec<Task> {
        // a process's times count in the units of mach's clock: how many nanoseconds one is
        let mut base = [0u32; 2];
        // SAFETY: the record is two 32-bit values (numerator, denominator).
        if unsafe { mach_timebase_info(&mut base) } != 0 || base[1] == 0 {
            base = [1, 1];
        }
        let mut out = Vec::new();
        for pid in pids() {
            let Some(info) = bsdinfo(pid) else { continue };
            // proc_taskinfo: virtual size, resident size, time as user, time in the system (64 bit each)
            let mut task = [0u64; TASKINFO_SIZE / 8];
            // SAFETY: the buffer has the record's size.
            let r = unsafe { proc_pidinfo(pid, PROC_PIDTASKINFO, 0, task.as_mut_ptr() as *mut c_void, TASKINFO_SIZE as c_int) };
            if r as usize != TASKINFO_SIZE {
                continue;
            }
            // the name: pbi_name (32 bytes behind twelve 32-bit values and the 16 of pbi_comm), else pbi_comm
            let bytes: Vec<u8> = info.iter().flat_map(|w| w.to_ne_bytes()).collect();
            let text = |b: &[u8]| String::from_utf8_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())]).into_owned();
            let mut name = text(&bytes[64..96]);
            if name.is_empty() {
                name = text(&bytes[48..64]);
            }
            // (host_statistics, which cpu_times() reads, counts hundredths of a second)
            let nanos = (task[2] as u128 + task[3] as u128) * base[0] as u128 / base[1] as u128;
            out.push(Task { pid: pid as u32, parent: info[4], name, rss: task[1], private: task[1], cpu: (nanos / 10_000_000) as u64, start: start_of(&info) });
        }
        out
    }

    /// macOS tells no program how busy the graphics processor is: no reading there
    pub struct GpuMeter;

    impl GpuMeter {
        pub fn new() -> GpuMeter {
            GpuMeter
        }

        pub fn read(&mut self) -> (Vec<Gpu>, Vec<(u32, u32)>) {
            (Vec::new(), Vec::new())
        }
    }

    pub fn rss(pid: u32) -> u64 {
        // proc_taskinfo: the virtual size, then the resident size (64 bit each)
        let mut info = [0u64; TASKINFO_SIZE / 8];
        // SAFETY: the buffer has the record's size.
        let r = unsafe { proc_pidinfo(pid as c_int, PROC_PIDTASKINFO, 0, info.as_mut_ptr() as *mut c_void, TASKINFO_SIZE as c_int) };
        if r as usize == TASKINFO_SIZE { info[1] } else { 0 }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CgPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CgSize {
        w: f64,
        h: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CgRect {
        origin: CgPoint,
        size: CgSize,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayPixelsWide(display: u32) -> usize;
        fn CGDisplayPixelsHigh(display: u32) -> usize;
        fn CGDisplayBounds(display: u32) -> CgRect;
        fn CGEventCreateMouseEvent(source: *const c_void, kind: u32, at: CgPoint, button: u32) -> *mut c_void;
        fn CGEventCreateScrollWheelEvent2(source: *const c_void, units: u32, count: u32, w1: i32, w2: i32, w3: i32) -> *mut c_void;
        fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> *mut c_void;
        fn CGEventKeyboardSetUnicodeString(ev: *mut c_void, len: usize, s: *const u16);
        fn CGEventSetFlags(ev: *mut c_void, flags: u64);
        fn CGEventSetIntegerValueField(ev: *mut c_void, field: u32, value: i64);
        fn CGEventPost(tap: u32, ev: *mut c_void);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(p: *const c_void);
        fn CFDictionaryCreate(alloc: *const c_void, keys: *const *const c_void, values: *const *const c_void, n: isize, kcb: *const c_void, vcb: *const c_void) -> *const c_void;
        static kCFBooleanTrue: *const c_void;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
        static kAXTrustedCheckOptionPrompt: *const c_void;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGImageGetWidth(image: *const c_void) -> usize;
        fn CGImageGetHeight(image: *const c_void) -> usize;
        fn CGImageGetBitsPerPixel(image: *const c_void) -> usize;
        fn CGImageGetBitsPerComponent(image: *const c_void) -> usize;
        fn CGImageGetBytesPerRow(image: *const c_void) -> usize;
        fn CGImageGetBitmapInfo(image: *const c_void) -> u32;
        fn CGImageGetDataProvider(image: *const c_void) -> *const c_void;
        fn CGDataProviderCopyData(provider: *const c_void) -> *const c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
        fn CFDataGetLength(data: *const c_void) -> isize;
    }

    unsafe extern "C" {
        fn dlsym(handle: isize, name: *const c_char) -> *mut c_void;
    }

    /// A picture of a display -> width, height, the pixels as B, G, R, x from the top row
    /// down.  CGDisplayCreateImage is asked for by its name: newer systems' headers leave it
    /// out, and one that has it no more gets None here (as does one without the right
    /// "Screen Recording", where it would show the background only): screencapture then.
    pub fn display_picture(id: u32) -> Option<(u32, u32, Vec<u8>)> {
        const RTLD_DEFAULT: isize = -2;
        type Allowed = unsafe extern "C" fn() -> bool;
        type CreateImage = unsafe extern "C" fn(u32) -> *const c_void;
        // SAFETY: functions of these names have these signatures; what "Create" and "Copy" gave
        // is released once, the data after its last use; each row read lies within its length.
        unsafe {
            let allowed = dlsym(RTLD_DEFAULT, c"CGPreflightScreenCaptureAccess".as_ptr());
            let create = dlsym(RTLD_DEFAULT, c"CGDisplayCreateImage".as_ptr());
            if allowed.is_null() || create.is_null() || !core::mem::transmute::<*mut c_void, Allowed>(allowed)() {
                return None;
            }
            let image = core::mem::transmute::<*mut c_void, CreateImage>(create)(display_or_main(id));
            if image.is_null() {
                return None;
            }
            let (w, h, row) = (CGImageGetWidth(image), CGImageGetHeight(image), CGImageGetBytesPerRow(image));
            // (32 bits, little end first: B, G, R, x in memory -- what displays give)
            let plain = CGImageGetBitsPerPixel(image) == 32 && CGImageGetBitsPerComponent(image) == 8 && CGImageGetBitmapInfo(image) & 0x7000 == 0x2000;
            let data = if plain && w > 0 && h > 0 && row >= w * 4 { CGDataProviderCopyData(CGImageGetDataProvider(image)) } else { core::ptr::null() };
            let mut out = None;
            if !data.is_null() {
                let (p, len) = (CFDataGetBytePtr(data), CFDataGetLength(data) as usize);
                if !p.is_null() && len >= row * (h - 1) + w * 4 {
                    let mut px = Vec::with_capacity(w * h * 4);
                    for y in 0..h {
                        px.extend_from_slice(core::slice::from_raw_parts(p.add(y * row), w * 4));
                    }
                    out = Some((w as u32, h as u32, px));
                }
                CFRelease(data);
            }
            CFRelease(image);
            out
        }
    }

    /// the mouse buttons held (bit 0 left, 1 right, 2 middle): a move with one held is a drag
    static HELD: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

    /// the active displays, the main one first (as screencapture -D counts them)
    pub fn displays() -> Vec<(u32, bb_core::proto::LiveScreen)> {
        let mut ids = [0u32; 16];
        let mut n = 0u32;
        // SAFETY: room for as many as said.
        if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) } != 0 {
            return Vec::new();
        }
        // SAFETY: values only.
        let main = unsafe { CGMainDisplayID() };
        let mut out: Vec<(u32, bb_core::proto::LiveScreen)> = Vec::new();
        for &id in &ids[..(n as usize).min(ids.len())] {
            // SAFETY: values only.
            let (b, w, h) = unsafe { (CGDisplayBounds(id), CGDisplayPixelsWide(id), CGDisplayPixelsHigh(id)) };
            // (in points, as the system places the displays: a Retina display's picture has
            // more pixels, and tells its own size)
            let s = bb_core::proto::LiveScreen { x: b.origin.x as i32, y: b.origin.y as i32, width: w as u32, height: h as u32, name: String::new(), primary: id == main };
            out.push((id, s));
        }
        // (the main display first, the others as the system lists them)
        out.sort_by_key(|d| !d.1.primary);
        out
    }

    /// `id` while it is still there, else the main display
    fn display_or_main(id: u32) -> u32 {
        if id != 0 && displays().iter().any(|d| d.0 == id) {
            return id;
        }
        // SAFETY: values only.
        unsafe { CGMainDisplayID() }
    }

    /// the system was asked once to let this program use the mouse and keyboard
    static ASKED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

    /// Whether this program may send the mouse and keyboard ("Accessibility" in Privacy &
    /// Security).  The first time it may not, the system asks whoever sits there.
    fn trusted() -> bool {
        use core::sync::atomic::Ordering::Relaxed;
        // SAFETY: the constants the frameworks export; the dictionary lives until it is released.
        unsafe {
            if ASKED.swap(true, Relaxed) {
                return AXIsProcessTrustedWithOptions(core::ptr::null());
            }
            let (k, v) = (kAXTrustedCheckOptionPrompt, kCFBooleanTrue);
            let d = CFDictionaryCreate(core::ptr::null(), &k, &v, 1, core::ptr::null(), core::ptr::null());
            let t = AXIsProcessTrustedWithOptions(d);
            if !d.is_null() {
                CFRelease(d);
            }
            t
        }
    }

    /// send an event made by one of the CGEventCreate functions, and let it go
    fn post(ev: *mut c_void) -> Result<(), String> {
        if ev.is_null() {
            return Err(String::from("the system made no event"));
        }
        // SAFETY: an event of ours, released once.
        unsafe {
            CGEventPost(0, ev);
            CFRelease(ev);
        }
        Ok(())
    }

    /// a key's virtual key code (US layout's places)
    fn keycode(name: &str) -> Option<u16> {
        const LETTERS: [u16; 26] = [
            0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D, 0x1F, 0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06,
        ];
        const DIGITS: [u16; 10] = [0x1D, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19];
        const FKEYS: [u16; 12] = [0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F];
        let b = name.as_bytes();
        if b.len() == 1 && b[0].is_ascii_lowercase() {
            return Some(LETTERS[(b[0] - b'a') as usize]);
        }
        if b.len() == 1 && b[0].is_ascii_digit() {
            return Some(DIGITS[(b[0] - b'0') as usize]);
        }
        if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<usize>().ok()).filter(|n| (1..=12).contains(n)) {
            return Some(FKEYS[n - 1]);
        }
        Some(match name {
            "enter" => 0x24,
            "tab" => 0x30,
            "space" => 0x31,
            "backspace" => 0x33,
            "escape" => 0x35,
            "delete" => 0x75,
            "insert" => 0x72,
            "home" => 0x73,
            "end" => 0x77,
            "pageup" => 0x74,
            "pagedown" => 0x79,
            "left" => 0x7B,
            "right" => 0x7C,
            "down" => 0x7D,
            "up" => 0x7E,
            "menu" => 0x6E,
            _ => return None,
        })
    }

    /// Do what `acts` say with the mouse and the keyboard, places in the pixels of a picture
    /// of `pic` (width, height) of `display` (what screencapture takes of it; 0, or one that is
    /// gone: the main one).
    pub fn input(acts: &[super::Act], pic: (u32, u32), display: u32) -> Result<(), String> {
        use super::Act;
        use core::sync::atomic::Ordering::Relaxed;
        if !trusted() {
            return Err(String::from("the worker needs the right \"Accessibility\" to use the mouse and keyboard (System Settings, Privacy & Security): the system asked whoever sits there"));
        }
        // SAFETY: values only.
        let b = unsafe { CGDisplayBounds(display_or_main(display)) };
        let (pw, ph) = (pic.0.max(1) as f64, pic.1.max(1) as f64);
        let at = |x: f64, y: f64| CgPoint { x: b.origin.x + (x * b.size.w / pw).clamp(0.0, b.size.w - 1.0), y: b.origin.y + (y * b.size.h / ph).clamp(0.0, b.size.h - 1.0) };
        let null = core::ptr::null();
        for a in acts {
            match a {
                Act::Move { x, y } => {
                    // (with a button held: a drag of that button)
                    let held = HELD.load(Relaxed);
                    let (kind, button) = if held & 1 != 0 { (6, 0) } else if held & 2 != 0 { (7, 1) } else if held & 4 != 0 { (27, 2) } else { (5, 0) };
                    // SAFETY: values only; the event goes to post.
                    post(unsafe { CGEventCreateMouseEvent(null, kind, at(*x, *y), button) })?;
                }
                Act::Button { x, y, button, down, count } => {
                    let kind = match (button, down) {
                        (1, true) => 3,
                        (1, false) => 4,
                        (2, true) => 25,
                        (2, false) => 26,
                        (_, true) => 1,
                        (_, false) => 2,
                    };
                    // SAFETY: values only; the event goes to post.
                    let ev = unsafe { CGEventCreateMouseEvent(null, kind, at(*x, *y), (*button).min(2) as u32) };
                    if !ev.is_null() {
                        // (kCGMouseEventClickState: a Mac counts no clicks of events it is sent)
                        // SAFETY: a live event.
                        unsafe { CGEventSetIntegerValueField(ev, 1, (*count).max(1) as i64) };
                    }
                    post(ev)?;
                    // (held only once the press went out, free only once the release did)
                    let bit = 1u8 << (*button).min(2);
                    if *down {
                        HELD.fetch_or(bit, Relaxed);
                    } else {
                        HELD.fetch_and(!bit, Relaxed);
                    }
                }
                Act::Wheel { x, y, dx, dy } => {
                    // SAFETY: values only; the event goes to post.
                    post(unsafe { CGEventCreateMouseEvent(null, 5, at(*x, *y), 0) })?;
                    let lines = |v: i32| if v == 0 { 0 } else if v.abs() < 120 { v.signum() } else { v / 120 };
                    // (units: lines; the second wheel is the horizontal one, positive to the left)
                    // SAFETY: values only; the event goes to post.
                    post(unsafe { CGEventCreateScrollWheelEvent2(null, 1, 2, lines(*dy), -lines(*dx), 0) })?;
                }
                Act::Key { key, mods } => {
                    let code = keycode(key).ok_or_else(|| alloc::format!("no such key: {}", key))?;
                    let mut flags = 0u64;
                    for (m, f) in [(super::MOD_SHIFT, 0x0002_0000u64), (super::MOD_CTRL, 0x0004_0000), (super::MOD_ALT, 0x0008_0000), (super::MOD_SUPER, 0x0010_0000)] {
                        if mods & m != 0 {
                            flags |= f;
                        }
                    }
                    for down in [true, false] {
                        // SAFETY: values only; the event goes to post.
                        let ev = unsafe { CGEventCreateKeyboardEvent(null, code, down) };
                        if !ev.is_null() {
                            // SAFETY: a live event.
                            unsafe { CGEventSetFlags(ev, flags) };
                        }
                        post(ev)?;
                    }
                }
                Act::Text(text) => {
                    // (an event carries 20 UTF-16 units at most, and whole characters: the two
                    // halves of an emoji go in one)
                    let mut parts: Vec<Vec<u16>> = Vec::new();
                    let mut part: Vec<u16> = Vec::new();
                    for c in text.chars().filter(|&c| c != '\r') {
                        let mut buf = [0u16; 2];
                        let units = c.encode_utf16(&mut buf);
                        if part.len() + units.len() > 20 {
                            parts.push(core::mem::take(&mut part));
                        }
                        part.extend_from_slice(units);
                    }
                    if !part.is_empty() {
                        parts.push(part);
                    }
                    for part in &parts {
                        for down in [true, false] {
                            // SAFETY: values only; the event goes to post.
                            let ev = unsafe { CGEventCreateKeyboardEvent(null, 0, down) };
                            if !ev.is_null() {
                                // SAFETY: a live event, and `part` as long as said.
                                unsafe { CGEventKeyboardSetUnicodeString(ev, part.len(), part.as_ptr()) };
                            }
                            post(ev)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{Gpu, ProcInfo, Task};
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;

    #[cfg(target_arch = "x86_64")]
    const SYS_SCHED_SETAFFINITY: usize = 203;
    #[cfg(target_arch = "aarch64")]
    const SYS_SCHED_SETAFFINITY: usize = 122;
    #[cfg(target_arch = "x86_64")]
    const SYS_SETPRIORITY: usize = 141;
    #[cfg(target_arch = "aarch64")]
    const SYS_SETPRIORITY: usize = 140;

    /// SIGHUP, SIGINT, SIGQUIT, SIGTERM: what ends a program when it is asked to end
    const ENDING: [usize; 4] = [1, 2, 3, 15];

    /// the handler of a signal (0: default, 1: ignored), from the kernel's sigaction record
    /// (handler, flags, restorer, mask: four words on x86_64 and aarch64)
    fn handler(sig: usize) -> Option<usize> {
        let mut old = [0usize; 4];
        // SAFETY: a query (no new action) into a buffer of the kernel's record size.
        (unsafe { rt::os::syscall6(rt::os::SYS_RT_SIGACTION, sig, 0, old.as_mut_ptr() as usize, 8, 0, 0) } == 0).then_some(old[0])
    }

    fn set_handler(sig: usize, h: usize) {
        let act = [h, 0usize, 0, 0];
        // SAFETY: SIG_DFL or SIG_IGN (no handler code, so no restorer) for a valid signal.
        unsafe { rt::os::syscall6(rt::os::SYS_RT_SIGACTION, sig, act.as_ptr() as usize, 0, 8, 0, 0) };
    }

    /// The ending signals this process ignores, set to their default -> which: a worker
    /// started with nohup (SIGHUP ignored), or by anything that ignores SIGTERM, would hand
    /// that on to every job (fork and exec keep what is ignored).
    pub fn signals_default() -> u32 {
        let mut set = 0u32;
        for sig in ENDING {
            if handler(sig) == Some(1) {
                set_handler(sig, 0);
                set |= 1 << sig;
            }
        }
        set
    }

    pub fn signals_restore(set: u32) {
        for sig in ENDING {
            if set & (1 << sig) != 0 {
                set_handler(sig, 1);
            }
        }
    }

    /// a file of /proc: its size is unknown before it is read
    pub fn read_proc(path: &str) -> Option<Vec<u8>> {
        let f = plat::File::open(path, plat::FO_READ)?;
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match f.read_at(out.len() as u64, &mut buf) {
                Some(0) | None => break,
                Some(n) => out.extend_from_slice(&buf[..n]),
            }
            if out.len() > 1 << 20 {
                break;
            }
        }
        Some(out)
    }

    pub fn affinity() -> u64 {
        // room for 1024 processors: the kernel refuses a mask shorter than its own
        let mut mask = [0u64; 16];
        // SAFETY: the buffer is as long as the call is told.
        let r = unsafe { rt::os::syscall3(rt::os::SYS_SCHED_GETAFFINITY, 0, core::mem::size_of_val(&mask), mask.as_mut_ptr() as usize) };
        if r > 0 { mask[0] } else { 0 }
    }

    pub fn set_affinity(mask: u64) -> bool {
        let mut m = [0u64; 16];
        m[0] = mask;
        // SAFETY: the buffer is as long as the call is told; pid 0 is the calling thread.
        mask != 0 && unsafe { rt::os::syscall3(SYS_SCHED_SETAFFINITY, 0, core::mem::size_of_val(&m), m.as_ptr() as usize) } == 0
    }

    pub fn lower_priority() -> u32 {
        // SAFETY: setpriority(PRIO_PROCESS, 0, 10) takes values only.  On Linux "0" is the calling
        // thread, and a child forked from it takes its nice value over.
        unsafe { rt::os::syscall3(SYS_SETPRIORITY, 0, 0, 10) };
        0
    }

    pub fn restore_priority(_old: u32) {
        // raising a priority again needs a privilege: the thread that started a job stays at
        // nice 10, and it ends with its job
    }

    pub fn urgent() {
        // (more than nice 0 needs a privilege; jobs run at nice 10 -- lower_priority)
    }

    fn field_kb(text: &str, name: &str) -> Option<u64> {
        let line = text.lines().find(|l| l.starts_with(name))?;
        line[name.len()..].trim().trim_end_matches("kB").trim().parse::<u64>().ok()
    }

    pub fn mem_available() -> Option<u64> {
        read_proc("/proc/meminfo").and_then(|b| field_kb(&String::from_utf8_lossy(&b), "MemAvailable:")).map(|kb| kb << 10)
    }

    pub fn cpu_times() -> (u64, u64) {
        let Some(b) = read_proc("/proc/stat") else { return (0, 0) };
        let text = String::from_utf8_lossy(&b);
        let Some(line) = text.lines().next().filter(|l| l.starts_with("cpu ")) else { return (0, 0) };
        let v: Vec<u64> = line.split_ascii_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
        if v.len() < 5 {
            return (0, 0);
        }
        // user nice system idle iowait irq softirq steal: guest time is part of user time
        let total: u64 = v.iter().take(8).sum();
        (total - v[3] - v[4], total)
    }

    pub fn own_pid() -> u32 {
        // SAFETY: getpid takes no arguments.
        unsafe { rt::os::syscall3(rt::os::SYS_GETPID, 0, 0, 0) as u32 }
    }

    pub fn processes() -> Vec<ProcInfo> {
        let mut out = Vec::new();
        for e in plat::fs::read_dir("/proc").unwrap_or_default() {
            let Ok(pid) = e.name.parse::<u32>() else { continue };
            let Some(b) = read_proc(&format!("/proc/{}/status", pid)) else { continue };
            let text = String::from_utf8_lossy(&b);
            let parent = field_kb(&text, "PPid:").unwrap_or(0) as u32;
            out.push(ProcInfo { pid, parent, rss: field_kb(&text, "VmRSS:").map_or(0, |kb| kb << 10) });
        }
        out
    }

    pub fn rss(pid: u32) -> u64 {
        read_proc(&format!("/proc/{}/status", pid)).and_then(|b| field_kb(&String::from_utf8_lossy(&b), "VmRSS:")).map_or(0, |kb| kb << 10)
    }

    /// when a process started (ticks since the machine started: what tasks() says of it), and
    /// whether it still runs (not a zombie)
    pub fn started(pid: u32) -> Option<(u64, bool)> {
        let stat = read_proc(&format!("/proc/{}/stat", pid))?;
        let stat = String::from_utf8_lossy(&stat);
        let values: Vec<&str> = stat.rsplit(')').next().unwrap_or("").split_ascii_whitespace().collect();
        let start = values.get(19)?.parse::<u64>().ok()?;
        Some((start, values.first().is_some_and(|s| *s != "Z" && *s != "X")))
    }

    /// end a process group: SIGKILL to every process in it
    pub fn kill_group(pgid: u32) {
        if pgid > 1 {
            // SAFETY: kill takes values only; a negative pid addresses a group, never this
            // program's (the caller's job).
            unsafe { rt::os::syscall3(rt::os::SYS_KILL, (-(pgid as isize)) as usize, 9, 0) };
        }
    }

    // Landlock (Linux 5.13 on): a process gives up writing anywhere but below some folders,
    // without any privilege, and everything it starts afterwards has given it up as well.
    // Reading and running programs stay as they were.
    const SYS_LANDLOCK_CREATE_RULESET: usize = 444;
    const SYS_LANDLOCK_ADD_RULE: usize = 445;
    const SYS_LANDLOCK_RESTRICT_SELF: usize = 446;
    const LANDLOCK_CREATE_RULESET_VERSION: usize = 1;
    const LANDLOCK_RULE_PATH_BENEATH: usize = 1;
    const PR_SET_NO_NEW_PRIVS: usize = 38;
    const O_PATH: usize = 0o10000000;
    const O_CLOEXEC: usize = 0o2000000;
    const AT_FDCWD: isize = -100;
    /// what writes, in the rights of each version: write to a file, remove a folder or a file,
    /// make a device, folder, file, socket, pipe, block device or link; (2) move or link a file
    /// into another folder; (3) cut a file short
    const WRITES_V1: u64 = (1 << 1) | (1 << 4) | (1 << 5) | (1 << 6) | (1 << 7) | (1 << 8) | (1 << 9) | (1 << 10) | (1 << 11) | (1 << 12);
    const REFER: u64 = 1 << 13;
    const TRUNCATE: u64 = 1 << 14;

    /// the version of Landlock this kernel speaks (0: none -- too old, or switched off)
    pub fn landlock_version() -> u32 {
        // SAFETY: the version query takes no buffer.
        let r = unsafe { rt::os::syscall3(SYS_LANDLOCK_CREATE_RULESET, 0, 0, LANDLOCK_CREATE_RULESET_VERSION) };
        if r > 0 { r as u32 } else { 0 }
    }

    /// Give up writing anywhere but below `folders` (each one that is there), for this thread
    /// and all it starts from now on -> the Landlock version it was done with.
    pub fn landlock(folders: &[String]) -> Result<u32, String> {
        let version = landlock_version();
        if version == 0 {
            return Err(String::from("this kernel has no Landlock (Linux 5.13 or later, with Landlock switched on)"));
        }
        let mut handled = WRITES_V1;
        if version >= 2 {
            handled |= REFER;
        }
        if version >= 3 {
            handled |= TRUNCATE;
        }
        // struct landlock_ruleset_attr: the first field is all the first version knows
        let attr = [handled];
        // SAFETY: the record is as long as the call is told.
        let ruleset = unsafe { rt::os::syscall3(SYS_LANDLOCK_CREATE_RULESET, attr.as_ptr() as usize, 8, 0) };
        if ruleset < 0 {
            return Err(format!("Landlock refused a rule set (error {})", -ruleset));
        }
        let close = |fd: isize| {
            // SAFETY: a descriptor this function opened.
            unsafe { rt::os::syscall3(rt::os::SYS_CLOSE, fd as usize, 0, 0) };
        };
        for folder in folders {
            let mut path: Vec<u8> = folder.as_bytes().to_vec();
            path.push(0);
            // SAFETY: the path ends with NUL; O_PATH opens nothing but a handle on the place.
            let fd = unsafe { rt::os::syscall6(rt::os::SYS_OPENAT, AT_FDCWD as usize, path.as_ptr() as usize, O_PATH | O_CLOEXEC, 0, 0, 0) };
            if fd < 0 {
                continue;
            }
            // struct landlock_path_beneath_attr (packed): the rights, then the folder's descriptor
            let mut rule = [0u8; 12];
            rule[..8].copy_from_slice(&handled.to_ne_bytes());
            rule[8..].copy_from_slice(&(fd as i32).to_ne_bytes());
            // SAFETY: the rule is the kernel's record of 12 bytes.
            let r = unsafe { rt::os::syscall6(SYS_LANDLOCK_ADD_RULE, ruleset as usize, LANDLOCK_RULE_PATH_BENEATH, rule.as_ptr() as usize, 0, 0, 0) };
            close(fd);
            if r < 0 {
                close(ruleset);
                return Err(format!("Landlock refused the folder {} (error {})", folder, -r));
            }
        }
        // (no program it starts may gain rights on the way: also no setuid program, sudo)
        // SAFETY: prctl and restrict_self take values only.
        let r = unsafe {
            let n = rt::os::syscall6(rt::os::SYS_PRCTL, PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0, 0);
            if n < 0 { n } else { rt::os::syscall3(SYS_LANDLOCK_RESTRICT_SELF, ruleset as usize, 0, 0) }
        };
        close(ruleset);
        if r < 0 {
            return Err(format!("Landlock could not be switched on (error {})", -r));
        }
        Ok(version)
    }

    /// every process with its name, memory and processor time: /proc/<pid>/status and stat
    pub fn tasks() -> Vec<Task> {
        let mut out = Vec::new();
        for e in plat::fs::read_dir("/proc").unwrap_or_default() {
            let Ok(pid) = e.name.parse::<u32>() else { continue };
            let (Some(status), Some(stat)) = (read_proc(&format!("/proc/{}/status", pid)), read_proc(&format!("/proc/{}/stat", pid))) else { continue };
            let status = String::from_utf8_lossy(&status);
            let name = status.lines().find_map(|l| l.strip_prefix("Name:")).map(|n| String::from(n.trim())).unwrap_or_default();
            // stat: "pid (name) state ppid ..." -- the name may hold blanks and brackets, so
            // count from the last bracket: utime and stime are the 12th and 13th value behind
            // it, starttime (ticks since the machine started) the 20th
            let stat = String::from_utf8_lossy(&stat);
            let values: Vec<&str> = stat.rsplit(')').next().unwrap_or("").split_ascii_whitespace().collect();
            let value = |i: usize| values.get(i).and_then(|v| v.parse::<u64>().ok());
            let (Some(user), Some(system), Some(start)) = (value(11), value(12), value(19)) else { continue };
            let rss = field_kb(&status, "VmRSS:").map_or(0, |kb| kb << 10);
            // (RssAnon: the pages that are the process's alone; a kernel before 4.5 does not tell)
            let private = field_kb(&status, "RssAnon:").map_or(rss, |kb| (kb << 10).min(rss));
            out.push(Task { pid, parent: field_kb(&status, "PPid:").unwrap_or(0) as u32, name, rss, private, cpu: user + system, start });
        }
        out
    }

    /// The graphics processors: NVIDIA's through its own nvidia-smi (when it is installed),
    /// AMD's through the files its driver shows.  Others tell nothing a program could read.
    pub struct GpuMeter {
        /// nvidia-smi, where it is installed
        nvidia: Option<String>,
        /// it failed this many times in a row, and is not asked again before `nvidia_at` (tick_ms)
        nvidia_fails: u32,
        nvidia_at: u64,
    }

    impl GpuMeter {
        pub fn new() -> GpuMeter {
            GpuMeter { nvidia: crate::resolve("nvidia-smi", &plat::cwd()), nvidia_fails: 0, nvidia_at: 0 }
        }

        pub fn read(&mut self) -> (Vec<Gpu>, Vec<(u32, u32)>) {
            let mut out = Vec::new();
            if let Some(path) = self.nvidia.as_ref().filter(|_| bb_core::util::tick_ms() >= self.nvidia_at) {
                match crate::tools::run_brief(path, &["--query-gpu=name,utilization.gpu,memory.used,memory.total", "--format=csv,noheader,nounits"], 4000) {
                    Some((0, text)) => {
                        self.nvidia_fails = 0;
                        for line in text.lines() {
                            let f: Vec<&str> = line.split(',').map(str::trim).collect();
                            if f.len() >= 4 {
                                let mib = |v: &str| v.parse::<u64>().unwrap_or(0) << 20;
                                out.push(Gpu { name: String::from(f[0]), busy: f[1].parse::<u32>().unwrap_or(0).min(100), mem_used: mib(f[2]), mem_total: mib(f[3]) });
                            }
                        }
                    }
                    // It hangs or fails -- a driver that is being loaded, or is not there at
                    // all: asked again later, half a minute at first and ever more rarely (ten
                    // minutes at most), so one that recovers is read again without a restart.
                    _ => {
                        self.nvidia_fails = (self.nvidia_fails + 1).min(6);
                        self.nvidia_at = bb_core::util::tick_ms() + (15_000u64 << self.nvidia_fails).min(600_000);
                    }
                }
            }
            let value = |path: &str| read_proc(path).and_then(|b| String::from_utf8_lossy(&b).trim().parse::<u64>().ok());
            let mut cards: Vec<String> = plat::fs::read_dir("/sys/class/drm").unwrap_or_default().into_iter().map(|e| e.name).filter(|n| n.starts_with("card") && !n.contains('-')).collect();
            cards.sort();
            for card in cards {
                let dev = format!("/sys/class/drm/{}/device", card);
                // (only a driver that tells how busy it is: amdgpu does)
                let Some(busy) = value(&format!("{}/gpu_busy_percent", dev)) else { continue };
                let vendor = read_proc(&format!("{}/vendor", dev)).map(|b| String::from(String::from_utf8_lossy(&b).trim())).unwrap_or_default();
                let name = match vendor.as_str() {
                    "0x1002" => "AMD Radeon",
                    "0x8086" => "Intel",
                    "0x10de" => "NVIDIA",
                    _ => "GPU",
                };
                out.push(Gpu { name: String::from(name), busy: (busy as u32).min(100), mem_used: value(&format!("{}/mem_info_vram_used", dev)).unwrap_or(0), mem_total: value(&format!("{}/mem_info_vram_total", dev)).unwrap_or(0) });
            }
            (out, Vec::new())
        }
    }
}

/// the processors this process may run on: bit n = processor n (0: unknown, or more than 64)
pub fn affinity() -> u64 {
    imp::affinity()
}

/// Limit the processors: of the whole process on Windows, of the calling thread on Linux.  A
/// child started afterwards takes the mask over, so set it, start the child, and set it back.
pub fn set_affinity(mask: u64) -> bool {
    imp::set_affinity(mask)
}

/// Lower the priority a child started now takes over (Windows: of this process, below normal;
/// Linux: of the calling thread, nice 10) -> what to hand to restore_priority() right after
/// the child is started.
pub fn lower_priority() -> u32 {
    imp::lower_priority()
}

/// undo lower_priority() (Windows; on Linux the calling thread keeps its nice value)
pub fn restore_priority(old: u32) {
    imp::restore_priority(old)
}

/// The calling thread goes before those of jobs and other programs from now on: somebody waits
/// for each thing it makes.  For threads that are busy for moments only.
pub fn urgent() {
    imp::urgent()
}

/// Take this process's icon out of the Dock again (macOS: showing a symbol in the menu bar makes
/// a process an application, which gets one).  On the main thread, after the symbol is there.
pub fn no_dock_icon() {
    #[cfg(target_os = "macos")]
    imp::no_dock_icon();
}

/// memory programs can still get without swapping (0: unknown -- or none: mem_free() tells
/// the two apart)
pub fn mem_available() -> u64 {
    imp::mem_available().unwrap_or(0)
}

/// Memory programs can still get without swapping; None when the system does not say.  A
/// machine that is out of memory says Some(0), which is not "unknown" to whoever watches it.
pub fn mem_free() -> Option<u64> {
    imp::mem_available()
}

/// (busy, total) processor time of the whole machine since it started, in the system's own unit
pub fn cpu_times() -> (u64, u64) {
    imp::cpu_times()
}

pub fn own_pid() -> u32 {
    imp::own_pid()
}

/// every process with its parent; on Linux also its resident memory (it comes from the same
/// file), on Windows that takes rss()
pub fn processes() -> Vec<ProcInfo> {
    imp::processes()
}

/// the resident memory of one process in bytes (0: gone, or not allowed to ask)
pub fn rss(pid: u32) -> u64 {
    imp::rss(pid)
}

/// Every process as a task manager lists it: name, memory, processor time so far.  (macOS: the
/// processes of this user only, unless run as root.)
pub fn tasks() -> Vec<Task> {
    imp::tasks()
}

/// When a process started, as tasks() says (Task::start), and whether it still runs.  None:
/// there is no such process, or this user may not ask about it.
pub fn started(pid: u32) -> Option<(u64, bool)> {
    if pid == 0 {
        return None;
    }
    imp::started(pid)
}

/// whether the process `pid` that started at `start` still runs -- and not another one that
/// got its id since
pub fn alive(pid: u32, start: u64) -> bool {
    started(pid).is_some_and(|(s, running)| running && s == start)
}

/// The Landlock version of this kernel (Linux; 0: none, and on every other system)
pub fn landlock_version() -> u32 {
    #[cfg(target_os = "linux")]
    return imp::landlock_version();
    #[cfg(not(target_os = "linux"))]
    0
}

/// Linux: a file of /proc, or another small one whose size need not be known (1 MiB at most)
#[cfg(target_os = "linux")]
pub(crate) fn read_proc_file(path: &str) -> Option<Vec<u8>> {
    imp::read_proc(path)
}

/// Linux: give up writing anywhere but below `folders`, for this thread and all it starts
/// from now on (Landlock) -> the version it was done with
#[cfg(target_os = "linux")]
pub fn landlock(folders: &[String]) -> Result<u32, String> {
    imp::landlock(folders)
}

/// Windows: a picture of all screens together, or of a part of it (x, y, width, height) ->
/// width, height, pixels (B, G, R, x; top row first)
#[cfg(windows)]
pub fn screen(part: Option<[i32; 4]>) -> Result<(u32, u32, Vec<u8>), String> {
    imp::screen(part)
}

/// Windows: whether this process runs in session 0, the system services'
#[cfg(windows)]
pub fn in_service_session() -> bool {
    imp::in_service_session()
}

/// Windows: the live view is over, what was kept for its pictures goes
#[cfg(windows)]
pub fn release_screen() {
    imp::release();
}

/// macOS: a picture of a display without a program run for it (screen.rs; None: not here)
#[cfg(target_os = "macos")]
pub fn display_picture(id: u32) -> Option<(u32, u32, Vec<u8>)> {
    imp::display_picture(id)
}

/// Windows: where the screens lie in screen()'s picture (none where there is one)
#[cfg(windows)]
pub fn screens() -> Vec<bb_core::proto::LiveScreen> {
    imp::screens()
}

/// macOS: the active displays, the main one first -- each one's id and where it lies (in
/// points, as the system places them)
#[cfg(target_os = "macos")]
pub fn displays() -> Vec<(u32, bb_core::proto::LiveScreen)> {
    imp::displays()
}

/// Do what `acts` say with this machine's mouse and keyboard, places in the pixels of a
/// picture of `pic` (width, height) as screen.rs takes it (Windows, macOS; Linux has its tools
/// in input.rs) -- on macOS of `display` (0: the main one).
pub fn input(acts: &[Act], pic: (u32, u32), display: u32) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return imp::input(acts, pic, display);
    #[cfg(windows)]
    {
        let _ = display;
        imp::input(acts, pic)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (acts, pic, display);
        Err(String::from("the mouse and keyboard are not used from here on this system"))
    }
}

/// End every process of a process group at once (Linux, macOS: a job's process is the leader
/// of a group of its own; Windows has none -- a job's processes end with its job object).
pub fn kill_group(pgid: u32) {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    imp::kill_group(pgid);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let _ = pgid;
}

/// The graphics processors: `GpuMeter::new()` once, then `read()` for each look -> how busy
/// each one is with its memory, and (Windows) what each process takes of them in percent.
/// Windows: every processor the system's counters know; Linux: NVIDIA (nvidia-smi) and AMD;
/// macOS: none.  A rate needs two looks: the first tells nothing yet.
pub use imp::GpuMeter;

impl Default for GpuMeter {
    fn default() -> GpuMeter {
        GpuMeter::new()
    }
}

/// The ending signals (SIGHUP, SIGINT, SIGQUIT, SIGTERM) this process ignores, at their
/// default until signals_restore -- for the moment a child is started, which would take them
/// over ignored.  Windows has no such thing (0).
pub fn signals_default() -> u32 {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return imp::signals_default();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    0
}

pub fn signals_restore(set: u32) {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    imp::signals_restore(set);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let _ = set;
}

/// the ids of the processes this process started and that still run
pub fn children() -> Vec<u32> {
    let me = own_pid();
    processes().iter().filter(|p| p.parent == me && p.pid != me).map(|p| p.pid).collect()
}

/// One line of /proc/mounts -> the folder a drive with files of its own is mounted on.  Left
/// out: what is no drive (proc, tmpfs, overlays ...), what the system mounts for itself
/// (/boot, /snap ...), and network folders, which come and go with the network.
pub fn mount_point(line: &str) -> Option<String> {
    let mut f = line.split(' ');
    let (_device, at, kind) = (f.next()?, f.next()?, f.next()?);
    const KINDS: &[&str] = &["ext2", "ext3", "ext4", "xfs", "btrfs", "f2fs", "zfs", "bcachefs", "vfat", "exfat", "ntfs", "ntfs3", "fuseblk", "hfsplus", "apfs", "udf"];
    if !KINDS.contains(&kind) {
        return None;
    }
    // "\040" is a blank, "\011" a tab, "\134" the backslash itself
    let mut path = String::new();
    let mut rest = at;
    while let Some(i) = rest.find('\\') {
        path.push_str(&rest[..i]);
        match rest.get(i + 1..i + 4).and_then(|o| u8::from_str_radix(o, 8).ok()) {
            Some(c) => {
                path.push(c as char);
                rest = &rest[i + 4..];
            }
            None => {
                path.push('\\');
                rest = &rest[i + 1..];
            }
        }
    }
    path.push_str(rest);
    const OWN: &[&str] = &["/boot", "/efi", "/snap", "/proc", "/sys", "/dev", "/var/lib/docker", "/var/lib/containers", "/var/snap", "/nix"];
    if OWN.iter().any(|o| path == *o || path.starts_with(&format!("{}/", o))) {
        return None;
    }
    Some(path)
}

/// The drives of this machine that files can be kept on -- built in, plugged in, a card --
/// each once, with its free space.  Windows: the drive letters that hold a medium.  Linux:
/// what is mounted from a drive (mount_point).  macOS: the start volume and what lies under
/// /Volumes.
pub fn volumes() -> Vec<Volume> {
    let paths: Vec<String> = if cfg!(windows) {
        plat::drives()
    } else if cfg!(target_os = "macos") {
        let mut list = alloc::vec![String::from("/")];
        list.extend(plat::fs::read_dir("/Volumes").unwrap_or_default().into_iter().map(|e| format!("/Volumes/{}", e.name)));
        list
    } else {
        let mounts = plat::read_file("/proc/mounts").unwrap_or_default();
        String::from_utf8_lossy(&mounts).lines().filter_map(mount_point).collect()
    };
    let mut seen: Vec<u64> = Vec::new();
    let mut out = Vec::new();
    for path in paths {
        // (a letter without a medium, a folder that is no drive of its own: no space of its own)
        let Some((free, total)) = plat::fs::free_space(&path).filter(|s| s.1 > 0) else { continue };
        // the same drive under two names (a link under /Volumes, a folder mounted twice)
        let Some(dev) = plat::fs::stat(&path).map(|m| m.dev) else { continue };
        if seen.contains(&dev) {
            continue;
        }
        seen.push(dev);
        out.push(Volume { path, free, total });
    }
    out
}
