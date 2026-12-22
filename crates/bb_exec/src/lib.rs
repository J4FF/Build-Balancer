// bb_exec -- running a job on a machine, under the limits its owner set
//
//   sys     processors a process may use, priority, free memory, processor load, the process
//           list (with dir, pty, console, clip and desk/unix.rs the files with `unsafe`: system
//           calls JFLib's platform layer has no use for)
//   pty     a shell on a terminal of its own, for the main machine's terminal here
//   console the terminal this program runs in, while it shows another machine's
//   desk    Linux: the screen and its mouse and keyboard through the desktop's own ways
//           (GNOME's remote desktop with PipeWire, KWin, X11)
//   dir     the files of a folder with size and time, in one go (Windows: `unsafe` too)
//   confine a job may write only into its own folders (Linux: Landlock, macOS: the sandbox)
//   load    what the programs of the machine take right now: a task manager's list
//   screen  a picture of the screen (PNG), and its tiles in the live view
//   input   the mouse and keyboard, used from the main machine (the live view)
//   clip    the clipboard, for text pasted and copied in the live view
//   fake    development builds: a desktop in a folder, for tests
//   run     find a program, write a script, start it on its processors, read its output,
//           measure its memory, end it
//   tools   which build tools a machine has
//   svc     the programs as system services, run as the right user
//   updater new releases for a worker's service whose programs are root's
//   Cores   which processors are lent and which of them a running job holds
//   CpuMeter  how busy the whole machine is
#![no_std]

extern crate alloc;

pub mod clip;
pub mod confine;
pub mod console;
#[cfg(target_os = "linux")]
pub mod desk;
pub mod dir;
#[cfg(bb_fake_desk)]
pub mod fake;
pub mod input;
pub mod load;
pub mod run;
pub mod paint;
pub mod pty;
pub mod screen;
pub mod svc;
pub mod sys;
pub mod tools;
pub mod updater;

pub use load::{Load, LoadMeter, TaskLoad};
pub use run::{launch, resolve, script, spawn, Proc, ProcTree, Spec};

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// The processors a worker lends, and who holds them.  Jobs get distinct processors, so two
/// jobs with four each really run on eight.
pub struct Cores {
    /// the lent processors, bit n = processor n (0: this machine has more than 64, or the
    /// system does not say: nothing is pinned then, jobs only get the count as a hint)
    lent: u64,
    free: u64,
}

impl Cores {
    /// lend `count` of the processors this process may run on (the first ones)
    pub fn new(count: u32) -> Cores {
        let have = sys::affinity();
        let mut lent = 0u64;
        let mut n = 0;
        for bit in 0..64 {
            if n < count && have & (1 << bit) != 0 {
                lent |= 1 << bit;
                n += 1;
            }
        }
        // more than 64 processors: a mask of 64 would lock jobs out of most of them
        if plat::cpu_count() > 64 {
            lent = 0;
        }
        Cores { lent, free: lent }
    }

    /// how many processors are lent as a mask (0 when nothing is pinned)
    pub fn lent_count(&self) -> u32 {
        self.lent.count_ones()
    }

    /// whether jobs are really held to their processors
    pub fn pinning(&self) -> bool {
        self.lent != 0
    }

    /// how many of the lent processors no job holds
    pub fn free_count(&self) -> u32 {
        self.free.count_ones()
    }

    /// take `count` free processors -> their mask (0: not pinning, or not enough free ones)
    pub fn take(&mut self, count: u32) -> u64 {
        if self.lent == 0 || self.free.count_ones() < count {
            return 0;
        }
        let mut mask = 0u64;
        let mut n = 0;
        for bit in 0..64 {
            if n < count && self.free & (1 << bit) != 0 {
                mask |= 1 << bit;
                n += 1;
            }
        }
        self.free &= !mask;
        mask
    }

    /// take processors a job holds already (one that ran on while the worker started again)
    pub fn claim(&mut self, mask: u64) {
        self.free &= !mask;
    }

    pub fn give_back(&mut self, mask: u64) {
        self.free |= mask & self.lent;
    }

    /// every lent processor (0: not pinning): where a light job runs, beside the others
    pub fn lent_mask(&self) -> u64 {
        self.lent
    }
}

/// A script that starts a program on its own, in `cwd`, with `env` (the worker's environment
/// plus these), its output -- and what goes wrong on the way to it -- appended to `log`; on
/// Linux and macOS it notes its process id in `pid` first (the program keeps it).  -> (the interpreter, its arguments before the script, the script, the
/// script's extension).  For plat::process::launch, which starts a program outside the
/// worker's process tree but has no folder, environment or output of its own.
pub fn launcher(program: &str, args: &[String], cwd: &str, env: &[(String, Option<String>)], log: &str, pid: &str) -> Result<(String, Vec<String>, String, &'static str), String> {
    let set: Vec<(&str, &str)> = env.iter().filter_map(|(k, v)| v.as_deref().map(|v| (k.as_str(), v))).collect();
    if cfg!(windows) {
        // cmd: in quotes everything is taken as it is, but a quote or a line break; a percent
        // sign is doubled in a batch file
        let bad = |t: &str| t.contains(['"', '\r', '\n', '\0']);
        if bad(program) || args.iter().any(|a| bad(a)) || bad(cwd) || set.iter().any(|(k, v)| bad(k) || bad(v)) {
            return Err(String::from("a quote or a line break cannot be handed to a program that is left running on Windows: put the command into a script (--sh)"));
        }
        let q = |t: &str| format!("\"{}\"", t.replace('%', "%%"));
        // An argument as a program reads its command line: backslashes before the closing
        // quote are doubled, or the last one would make the quote a part of the argument.
        let arg = |t: &str| {
            let tail = t.len() - t.trim_end_matches('\\').len();
            format!("\"{}{}\"", t.replace('%', "%%"), "\\".repeat(tail))
        };
        // (what goes wrong before the program starts lands in the log as well)
        let mut text = format!("@echo off\r\ncd /d {} 2>> {} || exit /b 1\r\n", q(cwd), q(log));
        for (k, v) in &set {
            text += &format!("set {}\r\n", q(&format!("{}={}", k, v)));
        }
        text += &q(program);
        for a in args {
            text.push(' ');
            text += &arg(a);
        }
        text += &format!(" >> {} 2>&1\r\n", q(log));
        return Ok((String::from("cmd.exe"), alloc::vec![String::from("/d"), String::from("/c")], text, "cmd"));
    }
    let q = |t: &str| format!("'{}'", t.replace('\'', "'\\''"));
    // (from the second line on everything goes to the log: also a folder that is not there,
    // or a program the system cannot start)
    let mut text = format!("#!/bin/sh\necho $$ > {}\nexec >> {} 2>&1 < /dev/null\ncd {} || exit 1\nexec env", q(pid), q(log), q(cwd));
    for (k, v) in &set {
        text.push(' ');
        text += &q(&format!("{}={}", k, v));
    }
    text.push(' ');
    text += &q(program);
    for a in args {
        text.push(' ');
        text += &q(a);
    }
    text.push('\n');
    Ok((String::from("/bin/sh"), Vec::new(), text, "sh"))
}

/// how busy all processors of the machine were since the last call, in percent
#[derive(Default)]
pub struct CpuMeter {
    last: (u64, u64),
}

impl CpuMeter {
    pub fn percent(&mut self) -> u32 {
        let now = sys::cpu_times();
        let (busy, total) = (now.0.saturating_sub(self.last.0), now.1.saturating_sub(self.last.1));
        let first = self.last.1 == 0;
        self.last = now;
        if first || total == 0 { 0 } else { (busy * 100 / total).min(100) as u32 }
    }
}
