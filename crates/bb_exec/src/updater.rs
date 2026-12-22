// updater -- new releases for a worker's service whose programs are root's (Linux, systemd)
//
//   install(exe, data) / remove()    root: have the system replace the programs when the worker asks
//   roots_alone(path)                whether nobody but root can change what a path leads to
//   active()                         any user: whether the system would hear the worker
//   ask(data) -> Asked::answer()     the worker: "a new release", and what came of it
//   tell(result)                     the program the system started: how it went
//
// install.sh run by root puts the programs into /usr/local/bin, and the worker runs as a user
// without rights: it cannot replace them, and it should not be able to -- root starts them, too.
// So it only says that there is something to fetch.  A systemd path unit watches one file in the
// worker's data folder; written to, it starts `bb-worker update` as root, which looks for the
// newest release itself, checks it as ever and puts it in place.  The worker sees that its
// program was replaced and starts again, as after any update from elsewhere.
//
// What the worker's user gets by this: that a newer release is installed at a time of its
// choice, nothing else.  Nothing it writes is read by root -- not the file's text, only that it
// was written.  And root starts nothing unattended that anybody else could have replaced: where
// the program, or a folder on the way to it, is not root's alone, nothing is installed, and what
// was installed before goes.  Rights can change with nobody telling this program, and then it may
// be another one that lies there: so the system looks itself, every time, before it starts it.

use alloc::format;
use alloc::string::String;

/// the two units, NAME.path and NAME.service
pub const NAME: &str = "buildbalancer-worker-update";

/// the argument of `bb-worker update` when the system starts it: it tells the worker (tell)
pub const ARG: &str = "--for-worker";

/// how the last one went, for the worker to read (only root can write there)
const ANSWER: &str = "/run/buildbalancer-worker-update";

/// as long as the worker waits for an answer: longer than the system lets the update run
const WAIT_MS: u64 = 12 * 60_000;

/// the file whose writing asks for a new release
fn request(data: &str) -> String {
    plat::fs::join(data, "update.request")
}

/// whether nobody but root can change what a path leads to: no link on the way, and every
/// folder root's, closed to others' writing
pub fn roots_alone(path: &str) -> bool {
    let mut at = path;
    loop {
        if !plat::fs::lstat(at).is_some_and(|m| m.is_dir() && !m.is_symlink() && m.uid == 0 && m.mode & 0o022 == 0) {
            return false;
        }
        let up = plat::fs::parent(at);
        if up.is_empty() || up == at {
            return at == "/";
        }
        at = up;
    }
}

/// whether root may start a program that nobody looks at: no other user can have replaced it
#[cfg(target_os = "linux")]
fn roots_program(exe: &str) -> bool {
    plat::fs::lstat(exe).is_some_and(|m| m.kind == Some(plat::fs::FileKind::File) && m.uid == 0 && m.mode & 0o022 == 0) && roots_alone(plat::fs::parent(exe))
}

/// the unit that watches: a path stands there as it is, but for systemd's own %
#[cfg(target_os = "linux")]
fn path_text(data: &str) -> String {
    format!("[Unit]\nDescription=Build Balancer: a new release for the worker, when it asks\n\n[Path]\nPathChanged={}\n\n[Install]\nWantedBy=paths.target\n", request(data).replace('%', "%%"))
}

/// a command line as JFLib writes one into a unit
#[cfg(target_os = "linux")]
fn command(exe: &str, args: &[String]) -> String {
    let whole = plat::service::unit_text(&plat::service::ServiceSpec { name: NAME, display: "", description: "", exe, args });
    String::from(whole.lines().find_map(|l| l.strip_prefix("ExecStart=")).unwrap_or(""))
}

/// roots_program() for the system's shell, which root can trust whatever lies in the programs'
/// folder by now: ends well where the program ($1) and every folder on the way to it are root's
/// alone, else says so to the worker (ANSWER).  (`find` prints a path that passes; its own
/// folder is named, as /usr/local/bin comes first on a service's PATH.)
#[cfg(target_os = "linux")]
const LOOK: &str = r#"PATH=/usr/bin:/bin; p=$1; while [ "$(find "$p" -prune ! -type l -user 0 ! -perm -020 ! -perm -002)" ]; do [ "$p" = / ] && exit 0; p=${p%/*}; p=${p:-/}; done; echo "error $p is not root's alone (its owner, its rights, or a link there), and root starts nothing unattended that somebody else could have put there" >ANSWER; exit 1"#;

/// The unit it starts.  (ExecStartPre=, not ExecCondition=: a systemd from before 243 does not
/// know that one, and would start the program without it.)
#[cfg(target_os = "linux")]
fn service_text(exe: &str) -> String {
    let look = command("/bin/sh", &[String::from("-c"), LOOK.replace("ANSWER", ANSWER), String::from(NAME), String::from(exe)]);
    let update = command(exe, &[String::from("update"), String::from(ARG)]);
    format!("[Unit]\nDescription=Build Balancer: a new release for the worker\nAfter=network-online.target\n\n[Service]\nType=oneshot\nExecStartPre={}\nExecStart={}\nTimeoutStartSec=10min\nUMask=0022\nNoNewPrivileges=yes\n", look, update)
}

/// Have the system replace the programs when the worker on `data` asks for it (as root) ->
/// whether that is new.  Units that are there and say the same are left alone, also when
/// somebody switched them off.  When it cannot be, none are left: not one whose program others
/// can replace by now, and not one that was written but never started, which would look
/// installed the next time.
#[cfg(target_os = "linux")]
pub fn install(exe: &str, data: &str) -> Result<bool, String> {
    let r = set_up(exe, data);
    if r.is_err() {
        remove();
    }
    r
}

#[cfg(target_os = "linux")]
fn set_up(exe: &str, data: &str) -> Result<bool, String> {
    if !roots_program(exe) {
        return Err(format!("others than root can write to {}, or to a folder on the way there, and root starts nothing unattended that somebody else could have put there", exe));
    }
    if !data.starts_with('/') || data.chars().any(char::is_control) {
        return Err(format!("systemd cannot watch {:?}", data));
    }
    let units = [(unit_path("service"), service_text(exe)), (unit_path("path"), path_text(data))];
    if units.iter().all(|(path, text)| plat::read_file(path).is_some_and(|b| b == text.as_bytes())) {
        return Ok(false);
    }
    for (path, text) in &units {
        if !plat::write_file(path, text.as_bytes()) {
            return Err(format!("{} cannot be written", path));
        }
    }
    let watch = format!("{}.path", NAME);
    crate::svc::systemctl(&["daemon-reload"])?;
    crate::svc::systemctl(&["enable", &watch])?;
    // (not `enable --now`: one that watches another folder already goes on with that)
    crate::svc::systemctl(&["restart", &watch])?;
    Ok(true)
}

#[cfg(not(target_os = "linux"))]
pub fn install(_exe: &str, _data: &str) -> Result<bool, String> {
    Ok(false)
}

#[cfg(target_os = "linux")]
fn unit_path(kind: &str) -> String {
    format!("/etc/systemd/system/{}.{}", NAME, kind)
}

/// nobody asks any more (the worker's service is removed), or nobody may
#[cfg(target_os = "linux")]
pub fn remove() {
    if ["path", "service"].iter().all(|k| plat::file_exists(&unit_path(k)) == 0) {
        return;
    }
    // (stopped by itself first: a unit that cannot be disabled must not go on watching)
    let watch = format!("{}.path", NAME);
    let _ = crate::svc::systemctl(&["stop", &watch]);
    let _ = crate::svc::systemctl(&["disable", &watch]);
    for kind in ["path", "service"] {
        plat::delete(&unit_path(kind));
    }
    plat::delete(ANSWER);
    let _ = crate::svc::systemctl(&["daemon-reload"]);
}

#[cfg(not(target_os = "linux"))]
pub fn remove() {}

/// whether the system listens for the worker's word (any user may ask)
#[cfg(target_os = "linux")]
pub fn active() -> bool {
    crate::svc::systemctl(&["is-active", "--quiet", &format!("{}.path", NAME)]).is_ok()
}

#[cfg(not(target_os = "linux"))]
pub fn active() -> bool {
    false
}

/// the answer that is there now: another one is another file, or was written at another time
fn stamp() -> (u64, i64) {
    plat::fs::stat(ANSWER).map_or((0, 0), |m| (m.ino, m.mtime_ns))
}

/// a word to the system that waits for its answer
pub struct Asked {
    before: (u64, i64),
    until: u64,
}

/// The worker asks for the newest release.  (The file stays: its going would be a change as
/// well, and ask once more.)
pub fn ask(data: &str) -> Result<Asked, String> {
    let before = stamp();
    let path = request(data);
    if !plat::write_file(&path, format!("{}\n", bb_core::VERSION).as_bytes()) {
        return Err(format!("{} cannot be written", path));
    }
    Ok(Asked { before, until: bb_core::util::tick_ms() + WAIT_MS })
}

impl Asked {
    /// what came of it (None: nothing yet)
    pub fn answer(&self) -> Option<Result<(), String>> {
        if stamp() != self.before
            && let Some(text) = plat::read_file(ANSWER)
            // (the line's end is written last)
            && let Some(line) = String::from_utf8_lossy(&text).strip_suffix('\n')
        {
            return Some(match line.strip_prefix("error ") {
                Some(why) => Err(String::from(why)),
                None => Ok(()),
            });
        }
        (bb_core::util::tick_ms() > self.until).then(|| Err(format!("the system's service {} gave no answer (on that machine, `journalctl -u {}` says more, and `sudo bb-worker update` does what it should have done)", NAME, NAME)))
    }
}

/// The update the system started is through: a line for the worker, which another user must
/// be able to read.
pub fn tell(result: &Result<(), String>) {
    let line = match result {
        Ok(()) => String::from("ok\n"),
        Err(e) => format!("error {}\n", e.replace(['\r', '\n'], " ")),
    };
    plat::write_file(ANSWER, line.as_bytes());
    plat::fs::set_mode(ANSWER, 0o644);
}
