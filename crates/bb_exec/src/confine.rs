// confine -- a job may write only into its own folders
//
//   kind()                  how this machine holds a job to its folders ("": it cannot)
//   apply(writable, spec)   from here on, what this process starts may write only below the
//                           folders `writable` (and the devices): called by a job's host process
//                           right before it starts the job
//
// What is lent for projects is counted in the worker's own folders.  A job that writes anywhere
// else -- a build folder in the home folder, the system's temporary folder, a tool's cache --
// would use the disk without being counted, and could fill it.  So it is not let:
//   Linux    Landlock (version 2 on, Linux 5.19): the process gives up writing anywhere else,
//            without any privilege, and what it starts inherits that.  Reading and running
//            programs stay as they were.  (Version 1 forbids every move of a file into another
//            folder, inside the allowed ones too, which breaks builds: not used.)
//   macOS    the system's sandbox (sandbox-exec) around the job's program, with the same rule.
//   Windows  not held.  The one way without privileges, low integrity, stops every program of
//            Git Bash, MSYS2 and Cygwin (bash, sh, make, perl ...): their runtime cannot start
//            there.  The free-space reserve guards the disk instead.
// The job is told where to put its temporary files and its tools' caches (the worker sets
// TMPDIR, CARGO_HOME ... into the counted folders), so ordinary builds do not notice -- on
// Windows that is what keeps them in their folders.

#[cfg(any(target_os = "macos", test))]
use alloc::format;
use alloc::string::String;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use alloc::vec::Vec;

use crate::run::Spec;
#[cfg(target_os = "linux")]
use crate::sys;

/// how jobs are held to their folders on this machine ("": they are not -- the quota and the
/// free-space reserve are all there is)
pub fn kind() -> &'static str {
    #[cfg(target_os = "linux")]
    return if sys::landlock_version() >= 2 { "landlock" } else { "" };
    #[cfg(target_os = "macos")]
    return if plat::file_exists(SANDBOX) == 1 { "sandbox" } else { "" };
    #[allow(unreachable_code)]
    ""
}

#[cfg(target_os = "macos")]
const SANDBOX: &str = "/usr/bin/sandbox-exec";

/// The sandbox's rule for a job (macOS): everything as usual, but writing only below these
/// folders and the devices.  Paths are written as the system resolves them: /var, /tmp and
/// /etc are links into /private there, and the sandbox compares resolved paths.
#[cfg(any(target_os = "macos", test))]
pub fn sandbox_profile(writable: &[String]) -> String {
    let quote = |p: &str| format!("\"{}\"", p.replace('\\', "\\\\").replace('"', "\\\""));
    let mut allow = String::from("(subpath \"/dev\")");
    for p in writable {
        let p = p.trim_end_matches('/');
        if p.is_empty() {
            continue;
        }
        allow += &format!(" (subpath {})", quote(p));
        for link in ["/var/", "/tmp/", "/etc/"] {
            if p.starts_with(link) {
                allow += &format!(" (subpath {})", quote(&format!("/private{}", p)));
            }
        }
    }
    format!("(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write* {})\n", allow)
}

/// From here on, what this process starts may write only below `writable` (each one there
/// already) and the devices.  Linux changes this process itself (call it right before the job
/// starts, in a process that starts nothing else); macOS wraps the job's program into the
/// sandbox (`spec`).  Only where kind() names a way.
pub fn apply(writable: &[String], spec: &mut Spec) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let _ = &spec;
        if kind().is_empty() {
            return Err(String::from("this kernel has no Landlock of version 2 or later (Linux 5.19 on, with Landlock switched on)"));
        }
        let mut folders: Vec<String> = writable.to_vec();
        // (/dev/null, a terminal, shared memory; /proc/self for the few that write there)
        folders.push(String::from("/dev"));
        folders.push(String::from("/proc"));
        sys::landlock(&folders).map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        let mut args: Vec<String> = alloc::vec![String::from("-p"), sandbox_profile(writable), spec.program.clone()];
        args.append(&mut spec.args);
        spec.program = String::from(SANDBOX);
        spec.args = args;
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (writable, spec);
        Err(String::from("jobs cannot be held to their folders on this system"))
    }
}
