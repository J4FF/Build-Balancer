// svc -- the programs as system services, run as the right user
//
//   install(&Service) / uninstall(name) / start(name) / stop(name) / state_text(name)
//   sudo_user() / user_named(name) / user_of(uid)    who a service should run as
//   login_path(&User)                               the PATH that user's login shell has
//   user_data_dir(&User, "worker")                  that user's data folder of a program
//   account()                                       the user root's worker gets for its jobs
//   unit(name)                                      who an installed service runs as, and where
//   run_as(&User, program, args, input)             a command of root's, done as that user
//
// Windows and macOS: JFLib's plat::service as it is (the service runs as LocalSystem / root).
// Linux: JFLib's systemd unit plus what it has no field for -- the user the service runs as,
// that user's PATH and home.  A worker runs the main machine's commands: as root they would
// have every right on the machine and none of the tools of the person who installed rustup or
// nvm for themselves.  So a service runs as the user who installs it (the one who called sudo)
// on that user's data folder, and as root only when root itself asks for it.  Where nobody
// but root is there (a server, root's own ssh), the worker's service gets a user made for it:
// an account without a password and without rights.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use plat::service::ServiceState;

/// the worker's service, as the system calls it
pub const WORKER_SERVICE: &str = if cfg!(windows) {
    "BuildBalancerWorker"
} else if cfg!(target_os = "macos") {
    "org.buildbalancer.worker"
} else {
    "buildbalancer-worker"
};

/// a user of this machine
#[derive(Clone, Debug, PartialEq)]
pub struct User {
    pub name: String,
    pub uid: u32,
    pub home: String,
}

/// what to install
pub struct Service<'a> {
    /// Windows: the service name; Linux: the unit name; macOS: the label
    pub name: &'a str,
    pub display: &'a str,
    pub description: &'a str,
    /// the program (absolute) and its arguments
    pub exe: &'a str,
    pub args: &'a [String],
    /// Linux: the user it runs as (None: root).  Elsewhere the system's service account.
    pub user: Option<&'a User>,
    /// Linux: the PATH it gets (None: systemd's default)
    pub path: Option<&'a str>,
}

/// a line of /etc/passwd as a user
fn passwd_user(line: &str) -> Option<User> {
    let f: Vec<&str> = line.trim().split(':').collect();
    if f.len() < 6 || f[0].is_empty() || f[0].starts_with('#') {
        return None;
    }
    Some(User { name: String::from(f[0]), uid: f[2].parse().ok()?, home: String::from(f[5]) })
}

fn passwd_find(pick: &dyn Fn(&User) -> bool) -> Option<User> {
    users().into_iter().find(|u| pick(u))
}

/// the users of this machine's own list
pub fn users() -> Vec<User> {
    if !cfg!(unix) {
        return Vec::new();
    }
    let text = plat::read_file("/etc/passwd").map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    text.lines().filter_map(passwd_user).collect()
}

/// a user by name (the machine's own list; a directory service's users through getent)
pub fn user_named(name: &str) -> Option<User> {
    if name.is_empty() || name.contains([':', '/', ' ', '\n']) {
        return None;
    }
    passwd_find(&|u| u.name == name).or_else(|| crate::tools::run_brief("getent", &["passwd", name], 5000).filter(|(code, _)| *code == 0).and_then(|(_, out)| out.lines().find_map(passwd_user)).filter(|u| u.name == name))
}

/// a user by number
pub fn user_of(uid: u32) -> Option<User> {
    passwd_find(&|u| u.uid == uid)
}

/// the person behind `sudo`: who called it (None: not under sudo, or it was root)
pub fn sudo_user() -> Option<User> {
    if !cfg!(unix) || !plat::process::elevated() {
        return None;
    }
    let name = plat::env("SUDO_USER").filter(|n| !n.is_empty() && n != "root")?;
    user_named(&name).filter(|u| u.uid != 0)
}

/// The user this program runs as (None: not told by the environment, or not on this machine's
/// list).  For texts: the name in a line to copy.
pub fn me() -> Option<User> {
    if !cfg!(unix) {
        return None;
    }
    plat::env("USER").or_else(|| plat::env("LOGNAME")).and_then(|n| user_named(&n))
}

/// The account a worker's jobs run as where root sets the machine up and names nobody.
pub const ACCOUNT: &str = "buildbalancer";

/// The first of these programs that is there.  (By their full paths: root that came with a
/// plain `su` has a PATH without the sbin folders.)
fn first_of(paths: &[&'static str]) -> Option<&'static str> {
    paths.iter().copied().find(|p| plat::file_exists(p) == 1)
}

/// The user ACCOUNT, made when it is not there yet: a system account with a home of its own
/// (the pairing, the projects, the tools jobs install) and a shell for the jobs, without a
/// password -- nobody logs in to it, and it may nothing but what every user may.
/// (useradd gets ten minutes: it copies /etc/skel, and where an image keeps whole toolchains
/// there, that takes a while.  Cut off, it would leave half a home behind.)
/// -> the user, and whether it was made now
pub fn account() -> Result<(User, bool), String> {
    if let Some(u) = user_named(ACCOUNT) {
        return if u.uid == 0 { Err(format!("the user {} of this machine is root by another name: name another one with --user NAME", ACCOUNT)) } else { Ok((u, false)) };
    }
    need_admin()?;
    let by_hand = format!("make a user for the jobs yourself and name it with --user NAME (for example  useradd --create-home {})", ACCOUNT);
    let Some(useradd) = first_of(&["/usr/sbin/useradd", "/usr/bin/useradd", "/sbin/useradd"]) else {
        return Err(format!("this system has no useradd: {}", by_hand));
    };
    let shell = first_of(&["/bin/bash", "/usr/bin/bash"]).unwrap_or("/bin/sh");
    match crate::tools::run_brief(useradd, &["--system", "--user-group", "--create-home", "--shell", shell, "--comment", "Build Balancer jobs", ACCOUNT], 600_000) {
        Some((0, _)) => user_named(ACCOUNT).map(|u| (u, true)).ok_or_else(|| format!("useradd made no user {}: {}", ACCOUNT, by_hand)),
        Some((_, out)) => Err(format!("the user {} could not be made ({}): {}", ACCOUNT, out.trim(), by_hand)),
        None => Err(format!("useradd gave no answer: {}", by_hand)),
    }
}

fn runuser() -> Result<&'static str, String> {
    first_of(&["/usr/sbin/runuser", "/usr/bin/runuser", "/sbin/runuser"]).ok_or_else(|| String::from("this system has no runuser (util-linux), which root needs to do something as another user"))
}

/// Whether a user can start a program: one that lies in root's home is closed to everybody
/// else, and a service that cannot start its program only fails in the system's log.
pub fn can_run(u: &User, exe: &str) -> bool {
    if u.uid == 0 {
        return true;
    }
    let Ok(tool) = runuser() else { return true };
    !matches!(crate::tools::run_brief(tool, &["-u", &u.name, "--", exe, "--version"], 10_000), Some((code, _)) if code != 0)
}

/// Make a folder as a user, where it is not there yet (root asks) -> whether that user can
/// write to it
pub fn mkdir_as(u: &User, path: &str) -> bool {
    let Ok(tool) = runuser() else { return false };
    matches!(crate::tools::run_brief(tool, &["-u", &u.name, "--", "/bin/sh", "-c", "mkdir -p -- \"$1\" && test -w \"$1\"", "sh", path], 10_000), Some((0, _)))
}

/// Root does something as another user: what is written then belongs to that user, and a link
/// that user put in the way leads to nothing the user could not write to anyway.  What the
/// program prints is printed here.  `input` is what it reads, up to its end; without one, its
/// standard input stays open and empty for as long as this program lives -- it ends when root
/// is gone (Ctrl+C reaches only this program), which the other one can wait for.
/// -> its exit code
pub fn run_as(u: &User, exe: &str, args: &[&str], input: Option<&[u8]>) -> Result<i32, String> {
    // (as root itself where the worker is root's)
    let tool = if u.uid == 0 { exe } else { runuser()? };
    let mut all: Vec<&str> = if u.uid == 0 { Vec::new() } else { alloc::vec!["-u", &u.name, "--", exe] };
    all.extend_from_slice(args);
    // (runuser leaves the environment as it is: root's folders are none of that user's)
    let env = [
        ("HOME", Some(u.home.as_str())),
        ("USER", Some(u.name.as_str())),
        ("LOGNAME", Some(u.name.as_str())),
        ("SUDO_USER", None),
        ("XDG_DATA_HOME", None),
        ("XDG_CONFIG_HOME", None),
        ("XDG_RUNTIME_DIR", None),
    ];
    let mut child = plat::process::Command { program: tool, args: &all, cwd: None, env: &env }.spawn().map_err(|e| format!("{} could not be started (system error {})", tool, e))?;
    let (mut left, mut buf, mut ended) = (input.unwrap_or(&[]), [0u8; 16 * 1024], None);
    loop {
        let mut any = false;
        while !left.is_empty() {
            match child.write_stdin(left) {
                Ok(Some(n)) if n > 0 => {
                    left = &left[n..];
                    any = true;
                }
                Ok(_) => break,
                // it reads no more: its exit code says why
                Err(_) => left = &[],
            }
        }
        if input.is_some() && left.is_empty() {
            child.close_stdin();
        }
        while let Ok(Some(n)) = child.read_stdout(&mut buf)
            && n > 0
        {
            plat::write_stdout(&buf[..n]);
            any = true;
        }
        while let Ok(Some(n)) = child.read_stderr(&mut buf)
            && n > 0
        {
            plat::write_stderr(&buf[..n]);
            any = true;
        }
        if any {
            continue;
        }
        // (looked at once more after it ended: what it wrote last)
        if let Some(code) = ended {
            return Ok(code);
        }
        ended = child.try_wait().map_err(|e| format!("{}: system error {}", tool, e))?;
        if ended.is_none() {
            plat::sleep_ms(15);
        }
    }
}

/// a user's data folder of one of the programs ("relay", "worker"), as that user gets it
pub fn user_data_dir(u: &User, program: &str) -> String {
    let base = if cfg!(target_os = "macos") { "Library/Application Support" } else { ".local/share" };
    bb_core::util::below(&u.home, &format!("{}/buildbalancer/{}", base, program))
}

/// The PATH a user's login shell has, so a service finds what that person installed for
/// themselves (rustup, pipx ...).  ~/.cargo/bin and ~/.local/bin are always part of it: tools
/// installed there later are found without installing the service again.
pub fn login_path(u: &User) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut add = |p: &str| {
        let p = p.trim();
        if p.starts_with('/') && !p.contains(['"', '\n', '\r', '%', '$', '\\']) && !parts.iter().any(|x| x == p) {
            parts.push(String::from(p));
        }
    };
    add(&format!("{}/.cargo/bin", u.home));
    add(&format!("{}/.local/bin", u.home));
    // the login shell's own answer (its profile files are read); the last line that is a PATH
    let asked = crate::tools::run_brief("su", &["-", &u.name, "-c", "printenv PATH"], 8000).filter(|(code, _)| *code == 0).map(|(_, out)| out).unwrap_or_default();
    if let Some(line) = asked.lines().rev().find(|l| l.trim().starts_with('/')) {
        line.split(':').for_each(&mut add);
    }
    if let Some(own) = plat::env("PATH") {
        own.split(':').for_each(&mut add);
    }
    for p in ["/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin"] {
        add(p);
    }
    parts.join(":")
}

fn need_admin() -> Result<(), String> {
    if plat::process::elevated() {
        return Ok(());
    }
    Err(String::from(if cfg!(windows) { "this needs administrator rights: start the terminal with \"Run as administrator\" and run the command again" } else { "this needs root rights: run the command again with sudo" }))
}

/// Whether a job's host outlives this program here, so a restart need not wait for jobs
/// (worker/src/host.rs).  It does wherever the program was started by hand or by the app,
/// and in a Windows or macOS service (a host is a program on its own: a session of its own on
/// macOS, out of launchd's process group).  A systemd service ends everything in its control
/// group when its program ends -- unless the unit says KillMode=process, as the units do
/// that `service install` writes from 0.1.9 on.  What counts is what systemd uses (a drop-in
/// can say otherwise than the unit's file): when it cannot be asked, the jobs are waited for.
pub fn jobs_outlive_worker() -> bool {
    if !cfg!(target_os = "linux") {
        return true;
    }
    // (asked once: a worker that waits for its restart asks every few tenths of a second)
    static KNOWN: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
    match KNOWN.load(core::sync::atomic::Ordering::Relaxed) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    let outlive = outlive_here();
    KNOWN.store(if outlive { 1 } else { 2 }, core::sync::atomic::Ordering::Relaxed);
    outlive
}

fn outlive_here() -> bool {
    // "0::/system.slice/buildbalancer-worker.service": the unit this program runs in, if any
    let Some(cgroup) = plat::read_file("/proc/self/cgroup") else { return true };
    let cgroup = String::from_utf8_lossy(&cgroup);
    let Some(unit) = cgroup.lines().filter_map(|l| l.rsplit('/').next()).find(|u| u.ends_with(".service")) else { return true };
    // (a user's own session runs in user@UID.service, but the program in a scope below it)
    if cgroup.lines().any(|l| l.ends_with(".scope")) || unit.starts_with("user@") {
        return true;
    }
    // Only the unit's main process ending ends the unit: a worker that something else in
    // it started (a terminal, a CI runner) leaves its jobs where they are.
    let Some(show) = systemctl_show(unit, &["MainPID", "KillMode"]) else { return false };
    let value = |key: &str| show.lines().find_map(|l| l.strip_prefix(key).and_then(|v| v.strip_prefix('='))).map(str::trim);
    if value("MainPID").and_then(|p| p.parse::<u32>().ok()) != Some(crate::sys::own_pid()) {
        return true;
    }
    value("KillMode") == Some("process")
}

/// what systemd says of a unit's properties now, "NAME=VALUE" a line (None: it cannot be asked)
fn systemctl_show(unit: &str, names: &[&str]) -> Option<String> {
    let props: Vec<String> = names.iter().map(|n| format!("--property={}", n)).collect();
    let mut args: Vec<&str> = alloc::vec!["show"];
    args.extend(props.iter().map(String::as_str));
    args.push(unit);
    match crate::tools::run_brief("systemctl", &args, 15_000) {
        Some((0, out)) => Some(out),
        _ => None,
    }
}

/// the KillMode systemd uses for a unit now (None: it cannot be asked)
#[cfg(target_os = "linux")]
fn kill_mode(unit: &str) -> Option<String> {
    systemctl_show(unit, &["KillMode"]).and_then(|s| s.trim().strip_prefix("KillMode=").map(String::from))
}

/// the unit of a service: JFLib's, with the user, home and PATH added
pub fn unit_text(s: &Service) -> String {
    let spec = plat::service::ServiceSpec { name: s.name, display: s.display, description: s.description, exe: s.exe, args: s.args };
    let mut extra = String::new();
    if let Some(u) = s.user {
        extra += &format!("User={}\nWorkingDirectory={}\n", u.name, u.home);
    }
    if let Some(p) = s.path {
        extra += &format!("Environment=\"PATH={}\"\n", p);
    }
    // When the program ends, systemd ends only it: a job runs on in its own host process,
    // and the program that starts after an update takes it over (jobs_outlive_worker).  A
    // stopped service ends its jobs itself.
    extra += "KillMode=process\n";
    plat::service::unit_text(&spec).replacen("Type=simple\n", &format!("Type=simple\n{}", extra), 1)
}

/// what an installed service's unit says (Linux)
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Unit {
    /// the user it runs as ("": root)
    pub user: String,
    /// the data folder it was given
    pub data: String,
    /// the program it starts
    pub exe: String,
}

fn unit_path(name: &str) -> String {
    format!("/etc/systemd/system/{}.service", name)
}

/// the unit `install` wrote for a service (None: none is installed, or not on Linux)
pub fn unit(name: &str) -> Option<Unit> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    plat::read_file(&unit_path(name)).map(|b| unit_read(&String::from_utf8_lossy(&b)))
}

fn unit_read(text: &str) -> Unit {
    let value = |key: &str| text.lines().find_map(|l| l.trim().strip_prefix(key)).unwrap_or("");
    let exec = value("ExecStart=");
    let user = value("User=").trim();
    Unit { user: String::from(if user == "root" { "" } else { user }), data: exec.split_once(" --data ").map(|(_, a)| unit_word(a)).unwrap_or_default(), exe: unit_word(exec) }
}

/// the first word of a unit's command line, as JFLib writes one: in quotes where it holds a space
fn unit_word(line: &str) -> String {
    let line = line.trim_start();
    let (mut word, mut escaped) = (String::new(), false);
    let quoted = line.starts_with('"');
    for c in line.chars().skip(quoted as usize) {
        match c {
            _ if escaped => {
                word.push(c);
                escaped = false;
            }
            '\\' if quoted => escaped = true,
            '"' if quoted => break,
            ' ' if !quoted => break,
            _ => word.push(c),
        }
    }
    word.replace("%%", "%").replace("$$", "$")
}

/// whether this is a Linux that systemd runs: where a service can be installed
pub fn systemd() -> bool {
    cfg!(target_os = "linux") && plat::fs::stat("/run/systemd/system").is_some()
}

/// Whether systemd answers: a container can show its folder and still not let anybody talk to
/// it.  Asked before anything is changed for a service.  -> why not
#[cfg(target_os = "linux")]
pub fn answers() -> Result<(), String> {
    systemctl(&["show", "--property=Version"])
}

#[cfg(not(target_os = "linux"))]
pub fn answers() -> Result<(), String> {
    Ok(())
}

/// Have an installed service start with the machine, where it does not: an `install` that was
/// cut off before that leaves one that is gone after the next restart.  -> whether it was so
#[cfg(target_os = "linux")]
pub fn enable(name: &str) -> Result<bool, String> {
    if systemctl(&["is-enabled", name]).is_ok() {
        return Ok(false);
    }
    need_admin()?;
    systemctl(&["enable", name]).map(|_| true)
}

#[cfg(not(target_os = "linux"))]
pub fn enable(_name: &str) -> Result<bool, String> {
    Ok(false)
}

#[cfg(target_os = "linux")]
pub(crate) fn systemctl(args: &[&str]) -> Result<(), String> {
    match crate::tools::run_brief("systemctl", args, 30_000) {
        Some((0, _)) => Ok(()),
        Some((_, out)) => Err(format!("systemctl {}: {}", args.join(" "), out.trim())),
        None => Err(format!("systemctl {} gave no answer", args.join(" "))),
    }
}

/// install a service so that it starts with the machine (it is not started yet)
#[cfg(target_os = "linux")]
pub fn install(s: &Service) -> Result<(), String> {
    need_admin()?;
    if !systemd() {
        return Err(String::from("this machine does not run systemd, so there is no service to install: start the program from the system's own start-up scripts instead"));
    }
    let path = unit_path(s.name);
    if plat::fs::stat(&path).is_some() {
        return Err(format!("the service {} is installed already (`service uninstall` removes it, `service start` starts it)", s.name));
    }
    if !plat::write_file(&path, unit_text(s).as_bytes()) {
        return Err(format!("{} cannot be written", path));
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", s.name])
}

/// A unit from before 0.1.9 (Linux) gets KillMode=process, so the jobs outlive the program
/// from now on (jobs_outlive_worker); systemd reads the unit again, and the service is not
/// stopped -- a job may be running.  -> whether the unit was changed.
#[cfg(target_os = "linux")]
pub fn keep_jobs(name: &str) -> Result<bool, String> {
    let path = unit_path(name);
    let Some(text) = plat::read_file(&path) else { return Ok(false) };
    let text = String::from_utf8_lossy(&text).into_owned();
    if text.lines().any(|l| l.trim().starts_with("KillMode=")) || !text.contains("[Service]\n") {
        // (written before, but systemd was not told: a reload that failed then)
        if text.lines().any(|l| l.trim() == "KillMode=process") && kill_mode(&format!("{}.service", name)).is_some_and(|m| m != "process") {
            need_admin()?;
            systemctl(&["daemon-reload"])?;
            return Ok(true);
        }
        return Ok(false);
    }
    need_admin()?;
    if !plat::write_file(&path, text.replacen("[Service]\n", "[Service]\nKillMode=process\n", 1).as_bytes()) {
        return Err(format!("{} cannot be written", path));
    }
    systemctl(&["daemon-reload"])?;
    Ok(true)
}

#[cfg(not(target_os = "linux"))]
pub fn keep_jobs(_name: &str) -> Result<bool, String> {
    Ok(false)
}

#[cfg(not(target_os = "linux"))]
pub fn install(s: &Service) -> Result<(), String> {
    need_admin()?;
    let spec = plat::service::ServiceSpec { name: s.name, display: s.display, description: s.description, exe: s.exe, args: s.args };
    plat::service::install(&spec)
}

pub fn start(name: &str) -> Result<(), String> {
    need_admin()?;
    plat::service::start(name)
}

pub fn stop(name: &str) -> Result<(), String> {
    need_admin()?;
    plat::service::stop(name)
}

pub fn uninstall(name: &str) -> Result<(), String> {
    need_admin()?;
    if plat::service::state(name) == ServiceState::NotInstalled {
        return Err(format!("the service {} is not installed", name));
    }
    plat::service::uninstall(name)?;
    if name == WORKER_SERVICE {
        crate::updater::remove();
    }
    Ok(())
}

pub fn installed(name: &str) -> bool {
    plat::service::state(name) != ServiceState::NotInstalled
}

/// The file a service's manager starts for the program `exe`.  Windows: a copy of its own in
/// Program Files, when the program lies anywhere else (JFLib makes it at `install`: a program
/// in a folder of the user's could be replaced by any program of that user, and the service
/// has the system's rights).  On the other systems it is the program itself.
pub fn program_file(name: &str, exe: &str) -> Option<String> {
    plat::service::program_path(&plat::service::ServiceSpec { name, display: "", description: "", exe, args: &[] })
}

/// Whether the file a service starts is a copy of the program (Windows) that is not the
/// program as it is now: an update replaced the one and not the other -- or the copy is gone,
/// with the one from before still beside it (what a replacing leaves that was cut short), or
/// gone altogether though the service is installed.  refresh_program sets all of it right.
pub fn program_stale(name: &str, exe: &str) -> bool {
    let Some(place) = program_file(name, exe) else { return false };
    if place == exe {
        return false;
    }
    if plat::file_exists(&place) == 0 {
        return plat::file_exists(&format!("{}.old", place)) != 0 || installed(name);
    }
    plat::read_file(exe).is_some_and(|new| plat::read_file(&place).is_none_or(|old| old != new))
}

/// After the programs were replaced: make the file the service starts the new program, too.
/// Only Windows has anything to do here (program_file) -- there an update of the programs
/// would leave the service with the copy from before.  A copy that is running cannot be
/// written over, but it can be moved aside: it goes at a later start (it is named as an
/// update names what it replaced), so this works on a service that runs.  A service is
/// never left without its program: if the new one cannot be put there, the old one is back.
pub fn refresh_program(name: &str, exe: &str) -> Result<(), String> {
    let Some(place) = program_file(name, exe) else { return Ok(()) };
    if place == exe {
        return Ok(());
    }
    let aside = format!("{}.old", place);
    if plat::file_exists(&place) == 0 {
        if plat::file_exists(&aside) != 0 {
            // A replacing that was cut short left the copy under its other name: back with it
            // first.  A service without its program does not start, so this may not fail unsaid.
            need_admin()?;
            if !plat::rename(&aside, &place) {
                return Err(format!("the service's program, {}, is missing, and the copy kept beside it ({}) could not be put back", place, aside));
            }
        } else if !installed(name) {
            // no copy there, none kept, and no service: there is nothing here to keep up
            // (a relay in a terminal, a program that lies in Program Files itself)
            return Ok(());
        }
        // (a service that is installed and has lost its file altogether gets it anew below)
    }
    let new = plat::read_file(exe).ok_or_else(|| format!("{} cannot be read", exe))?;
    if plat::read_file(&place).is_some_and(|old| old == new) {
        return Ok(());
    }
    need_admin()?;
    let failed = || format!("the service's own copy of the program, {}, could not be replaced by the new one", place);
    if !plat::write_file(&place, &new) {
        plat::delete(&aside);
        // (nothing there to move aside: the file could simply not be written)
        if plat::file_exists(&place) == 0 || !plat::rename(&place, &aside) {
            return Err(failed());
        }
        if !plat::write_file(&place, &new) {
            plat::delete(&place);
            plat::rename(&aside, &place);
            return Err(failed());
        }
    }
    Ok(())
}

/// a service's state in words
pub fn state_text(name: &str) -> &'static str {
    match plat::service::state(name) {
        ServiceState::NotInstalled => "not installed",
        ServiceState::Stopped => "stopped",
        ServiceState::Starting => "starting",
        ServiceState::Running => "running",
        ServiceState::Stopping => "stopping",
        _ => "unknown",
    }
}
