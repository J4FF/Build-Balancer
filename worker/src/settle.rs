// settle -- the worker as a service: whose it is, and how it gets there
//
// A worker runs the main machine's commands, so its service must not run as root just because
// root set the machine up.  On a desktop the one who calls sudo is the person whose pairing
// and tools the jobs use.  On a server there is often nobody but root (ssh root@SERVER): then
// the jobs get a user made for them (svc::account), and the pairing goes there.  Either way
// one command is enough, and it says what it did instead of asking root to know all this:
//
//   bb-worker join RELAY CODE     as root: pairs, and installs the service right away
//   bb-worker service install     as root: a pairing that root made goes to the user the jobs
//                                 run as; one that another user made stays that user's
//   bb-worker status, config ...  as root: about the worker that is the service here, done as
//                                 its user (keeper, as_keeper)
//
// What another user keeps in their home is that user's word, not root's: root alone (nobody
// behind sudo, no --user) never pairs or ends another user's worker because a file says so.
//
// Windows and macOS: the service runs as the system's account (LocalSystem, root), on the
// data folder of who installs it, as before.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use agent_core::record;
use bb_core::util::{out, Cli};
use bb_exec::svc::{self, User};
use bb_exec::updater;
use plat::service::ServiceState;

use crate::{cleanup, config, engine};

pub const SERVICE: &str = svc::WORKER_SERVICE;

/// this program's argument when root hands a pairing to the user it runs it as (take_pairing)
pub const TAKE_PAIRING: &str = "--take-pairing";

record! {
    /// a pairing on its way to another user's data folder
    pub struct Pairing {
        pub config: config::Config,
        /// how far the orders were read: without it the old ones would run once more
        pub state: config::State,
    }
}

fn own_exe() -> String {
    plat::current_exe().unwrap_or_else(|| String::from("bb-worker"))
}

/// whether root works on this Linux machine
pub fn root() -> bool {
    cfg!(target_os = "linux") && plat::process::elevated()
}

/// The command that installs the service, as whoever reads it can run it -- by its full path:
/// sudo has a PATH of its own, without ~/.local/bin.  A user made for the jobs may not use
/// sudo, and has no password to give it.
fn install_command() -> String {
    if cfg!(windows) {
        return String::from("bb-worker service install   (in a terminal run as administrator)");
    }
    let exe = own_exe();
    if plat::process::elevated() {
        return format!("{} service install", exe);
    }
    match svc::me().filter(|_| cfg!(target_os = "linux")) {
        Some(u) => format!("sudo {} service install\n    (where {} may not use sudo, as root:  {} service install --user {})", exe, u.name, exe, u.name),
        None => format!("sudo {} service install", exe),
    }
}

/// how this machine comes to lend whenever it runs, for the end of a command's text
pub fn lend_always() -> String {
    if cfg!(target_os = "linux") && !svc::systemd() {
        return String::from("This system does not run systemd, so there is no service to install.  To lend whenever the\nmachine runs, let its own start-up scripts start  bb-worker run");
    }
    format!("To lend whenever the machine runs:\n\n    {}", install_command())
}

// ---------------------------------------------------------------- root's commands

fn known_user(name: &str) -> Result<User, String> {
    svc::user_named(name).ok_or_else(|| format!("this machine has no user \"{}\"", name))
}

/// the users who say they paired this machine (root reads their folders)
fn paired_users() -> Vec<User> {
    svc::users().into_iter().filter(|u| u.uid != 0 && config::load(&svc::user_data_dir(u, "worker")).is_some()).collect()
}

/// The worker root's command is about, where that is another user's: the service here; else
/// the worker of the user named with --user, who called sudo, or of the account made for
/// jobs -> that user and the data folder.  None: the command is about the folder it names, or
/// about root's own.  Err: it would be about another worker than its words say.
pub fn keeper(cli: &Cli, command: &str) -> Result<Option<(User, String)>, String> {
    if !root() || cli.value("--data").is_some() || cli.flag("--as-root") {
        return Ok(None);
    }
    let named = cli.value("--user").map(known_user).transpose()?;
    // (one that runs as root has a folder of its own choice, too: --as-root --data FOLDER)
    if let Some(unit) = svc::unit(SERVICE).filter(|u| !u.data.is_empty()) {
        let name = if unit.user.is_empty() { "root" } else { &unit.user };
        let user = svc::user_named(name).ok_or_else(|| format!("the service {} runs as {}, and this machine has no such user any more.  To remove it:\n\n    {} service uninstall", SERVICE, name, own_exe()))?;
        return match named {
            Some(n) if n.uid != user.uid => Err(format!("the worker that is the service of this machine is {}'s, not {}'s: nothing was done.  Leave --user away to mean that one; `bb-worker leave` ends it", user.name, n.name)),
            _ => Ok(Some((user, unit.data))),
        };
    }
    // (without systemd `join` lends in the terminal, as who typed it)
    if command == "join" && !svc::systemd() {
        return Ok(None);
    }
    let roots = config::load(config::system_dir()).is_some();
    // `join` goes on to install the service, so it pairs whom that will run as, also where
    // root has a pairing as well; the other commands are about root's own then
    if command != "join" && roots && named.is_none() {
        return Ok(None);
    }
    let alone = named.is_none() && svc::sudo_user().is_none();
    let user = named.clone().or_else(svc::sudo_user).or_else(|| svc::user_named(svc::ACCOUNT)).filter(|u| u.uid != 0);
    if let Some(u) = user {
        let data = svc::user_data_dir(&u, "worker");
        if config::load(&data).is_some() {
            return Ok(Some((u, data)));
        }
    }
    if matches!(command, "status" | "config" | "clean" | "leave") {
        if let Some(n) = named.filter(|n| n.uid != 0) {
            return Err(format!("{} has not paired this machine (there is no pairing in {})", n.name, svc::user_data_dir(&n, "worker")));
        }
        if alone
            && !roots
            && let Some(u) = paired_users().first()
        {
            return Err(format!("root has not paired this machine, but {} has: add  --user {}  to mean that worker", u.name, u.name));
        }
    }
    Ok(None)
}

/// Do root's command as the user whose worker it is about: what is written there stays that
/// user's, and the worker can read it.
pub fn as_keeper(cli: &Cli, command: &str, args: &[String], user: &User, data: &str) -> Result<i32, String> {
    runnable(user)?;
    let exe = own_exe();
    let mut all: Vec<&str> = args.iter().map(String::as_str).collect();
    all.extend(["--data", data]);
    match command {
        // Paired anew: the service goes on with the new pairing (a worker that runs does not
        // see it by itself), or there is one from now on.
        "join" if !cli.flag("--no-run") => {
            all.push("--service");
            let code = svc::run_as(user, &exe, &all, None)?;
            if code == 0 {
                give_named_drives(cli, user, data);
                out(&format!("{}\n", if svc::installed(SERVICE) { restart().map(|_| goes_on())? } else { install(cli, data)? }));
            }
            Ok(code)
        }
        // no pairing, nothing to lend: the service would only fail at every start
        "leave" => {
            if svc::installed(SERVICE) {
                // (removing a service does not say when its program could not be stopped)
                if plat::service::state(SERVICE) != ServiceState::Stopped {
                    svc::stop(SERVICE).map_err(|e| format!("the service {} could not be stopped, so nothing was removed: {}", SERVICE, e))?;
                }
                svc::uninstall(SERVICE)?;
                out(&format!("The service {} is removed.\n", SERVICE));
            }
            let code = svc::run_as(user, &exe, &all, None)?;
            if code == 0 && user.name == svc::ACCOUNT {
                out(&format!("The user {} the jobs ran as is still there, with what they left in {}:  userdel -r {}  removes both.\n", user.name, user.home, user.name));
            }
            Ok(code)
        }
        _ => {
            let code = svc::run_as(user, &exe, &all, None)?;
            if code == 0 {
                give_named_drives(cli, user, data);
            }
            Ok(code)
        }
    }
}

/// `join --service`, as as_keeper starts it: root's own command watches over it, and pairs
/// nothing any more when that one is gone (Ctrl+C, the ssh connection lost) -- nobody would
/// start the service with the new pairing.  It holds the other end of this program's input.
pub fn end_with_root() {
    let _ = plat::thread_spawn(
        0,
        Box::new(|| {
            let mut buf = [0u8; 64];
            while plat::read_stdin(&mut buf).is_ok_and(|n| n > 0) {}
            plat::exit(130);
        }),
    );
}

/// after restart(), with a new pairing
pub fn goes_on() -> String {
    format!("The service {} works with this pairing now: this machine lends its power, also without this terminal.", SERVICE)
}

/// the service once more from the start, with the pairing that is there now
pub fn restart() -> Result<(), String> {
    if plat::service::state(SERVICE) != ServiceState::Stopped {
        svc::stop(SERVICE)?;
    }
    svc::start(SERVICE)
}

/// The drives root named on this command line (--store DRIVE=SIZE): the worker's user may not
/// be allowed to make a folder there.  Only those -- what else that user's settings name is
/// not root's word.
fn give_named_drives(cli: &Cli, user: &User, data: &str) {
    let named = cli.opts.iter().filter(|(n, _)| n == "--store").filter_map(|(_, v)| v.rsplit_once('=')).map(|(path, _)| config::clean_path(path));
    let Some(c) = config::load(data) else { return };
    for path in named {
        if c.stores.iter().any(|s| s.disk > 0 && config::same_path(&s.path, &path)) {
            give_drive(user, &path, &c.id);
        }
    }
}

/// Have a worker's folder on a drive, for the user it works as.  That user makes it where it
/// may.  Else root does, and gives it away -- but only below folders that are root's alone: in
/// any other, somebody could put a link in the way between a look and the making, and root
/// would give away a folder in another place.  The folder above it, which all workers share on
/// a drive, goes with it when it is made here: the last worker to leave removes it.
fn give_drive(user: &User, path: &str, worker_id: &str) {
    let (shared, own) = (plat::fs::join(path, "BuildBalancer"), config::store_root(path, worker_id));
    if user.uid == 0 || svc::mkdir_as(user, &own) {
        return;
    }
    let made = plat::fs::lstat(&shared).is_none();
    let owner = format!("{}:", user.name);
    let give = |p: &str| matches!(bb_exec::tools::run_brief("chown", &["-h", &owner, p], 10_000), Some((0, _)));
    // (the shared folder last: until then nobody but root can change anything in it)
    let ok = updater::roots_alone(if made { path } else { &shared }) && plat::mkdir(&own) && give(&own) && (!made || give(&shared));
    if !ok {
        out(&format!("Note: {} has no folder on {}: no project is kept there until that user can write to  {}\n", user.name, path, own));
    }
}

// ---------------------------------------------------------------- installing

/// who the service runs as, and on what
struct Place {
    dir: String,
    /// None: root (or the system's service account)
    user: Option<User>,
    /// the user was made for this just now
    made: bool,
    /// the pairing was root's and is that user's now
    taken: bool,
}

/// Who the service runs as.  Linux: the one named with --user, or who called sudo.  Root
/// itself names nobody: then the account made for jobs, with the pairing root made -- or,
/// when root made none, the user who did.  As root only with --as-root.  Windows and macOS:
/// the system's service account (LocalSystem, root), as JFLib installs it.
fn place(cli: &Cli, dir: &str) -> Result<Place, String> {
    if !cfg!(target_os = "linux") || cli.flag("--as-root") {
        config::load(dir).ok_or_else(|| engine::not_paired(dir))?;
        return Ok(Place { dir: String::from(dir), user: None, made: false, taken: false });
    }
    if !plat::process::elevated() {
        return Err(format!("only root can install a service.  The jobs will run as you, not as root:\n\n    {}", install_command()));
    }
    let system = config::system_dir();
    let roots = config::load(system).is_some();
    let named = match cli.value("--user") {
        Some(name) => Some(known_user(name)?),
        None => svc::sudo_user(),
    };
    if let Some(u) = named.as_ref().filter(|u| u.uid == 0) {
        config::load(dir).ok_or_else(|| engine::not_paired(dir))?;
        return Ok(Place { dir: String::from(dir), user: Some(u.clone()), made: false, taken: false });
    }
    if let Some(data) = cli.value("--data").map(bb_core::util::abs_path) {
        let user = named.ok_or("with --data, say whose folder that is: --user NAME (or --as-root)")?;
        config::load(&data).ok_or_else(|| engine::not_paired(&data))?;
        runnable(&user)?;
        return Ok(Place { dir: data, user: Some(user), made: false, taken: false });
    }
    let (user, made) = match named {
        Some(u) => (u, false),
        None => {
            let mut paired = paired_users();
            if roots || paired.iter().any(|u| u.name == svc::ACCOUNT) {
                if svc::user_named(svc::ACCOUNT).is_none() {
                    out(&format!("Making the user {} for the jobs ...\n", svc::ACCOUNT));
                }
                svc::account()?
            } else {
                match paired.len() {
                    0 => return Err(engine::not_paired(dir)),
                    1 => (paired.remove(0), false),
                    _ => {
                        let names: Vec<&str> = paired.iter().map(|u| u.name.as_str()).collect();
                        return Err(format!("more than one user paired this machine ({}): say whose worker it is with --user NAME", names.join(", ")));
                    }
                }
            }
        }
    };
    runnable(&user)?;
    let own = svc::user_data_dir(&user, "worker");
    if config::load(&own).is_some() {
        return Ok(Place { dir: own, user: Some(user), made, taken: false });
    }
    if !roots {
        return Err(format!("{} has not paired this machine (there is no pairing in {}).  Run `bb pair` on the main machine, then here, as root:\n\n    {} join RELAY CODE --user {}", user.name, own, own_exe(), user.name));
    }
    hand_over(system, &user, &own)?;
    Ok(Place { dir: own, user: Some(user), made, taken: true })
}

/// A service whose user cannot start its program would fail where nobody looks.
fn runnable(u: &User) -> Result<(), String> {
    let exe = own_exe();
    if svc::can_run(u, &exe) {
        return Ok(());
    }
    Err(format!(
        "this machine's worker is {}'s, and that user cannot start {} (its folder is closed to others).\nPut the program where everybody finds it, and go on with it there:\n\n    cp {} /usr/local/bin/ && /usr/local/bin/bb-worker service install",
        u.name, exe, exe
    ))
}

/// Give a pairing that was made as root to the user the jobs run as.  The projects' files
/// stay behind and are removed: they are copies of root's, and the next job brings them again.
fn hand_over(from: &str, user: &User, to: &str) -> Result<(), String> {
    // (held to the end: a worker started here meanwhile would work with the same pairing)
    let Some(_lock) = plat::FileLock::acquire(&plat::fs::join(from, "worker.lock")) else {
        return Err(String::from("a worker lends here as root right now, in another terminal (`bb-worker run` or `join`): end it there with Ctrl+C, then run this again"));
    };
    let config = config::load(from).ok_or_else(|| engine::not_paired(from))?;
    // (what lies on a drive that is not there would stay root's, and nobody's)
    if let Some(s) = config.stores.iter().find(|s| s.disk > 0 && !config::store_there(s)) {
        return Err(format!("{} is not there, and this worker keeps projects on it: plug it in, or give it up with  {} config --store \"{}=off\" --data {}", s.path, own_exe(), s.path, from));
    }
    let (id, drives): (String, Vec<String>) = (config.id.clone(), config.stores.iter().filter(|s| s.disk > 0).map(|s| s.path.clone()).collect());
    let state = bb_core::j::load::<config::State>(&plat::fs::join(from, "state.json")).unwrap_or_default();
    let doc = bb_core::j::text(&bb_core::j::Json::to_json(&Pairing { config, state }));
    // (written by that user, not by root into a home that is not root's)
    if svc::run_as(user, &own_exe(), &[TAKE_PAIRING, to], Some(doc.as_bytes()))? != 0 {
        return Err(format!("the pairing could not be given to {}: nothing was changed", user.name));
    }
    let purged = cleanup::purge(from);
    // From here on the pairing is that user's alone, whatever else could not be removed: two
    // workers with one pairing would both run its orders.
    for f in ["worker.json", "state.json"] {
        let p = plat::fs::join(from, f);
        if plat::file_exists(&p) != 0 && !plat::delete(&p) {
            return Err(format!("{} has the pairing now, but {} could not be removed: remove it by hand, then run this again", user.name, p));
        }
    }
    if let Err(e) = purged {
        out(&format!("Note: some of what the worker left as root is still in {}: {}\n", from, e));
    }
    for d in &drives {
        give_drive(user, d, &id);
    }
    Ok(())
}

/// bb-worker --take-pairing FOLDER: started by root as the user who gets the pairing, which
/// comes through standard input -> the exit code
pub fn take_pairing(dir: &str) -> i32 {
    let (mut text, mut buf) = (Vec::new(), [0u8; 16 * 1024]);
    while let Ok(n) = plat::read_stdin(&mut buf)
        && n > 0
        && text.len() < 4 << 20
    {
        text.extend_from_slice(&buf[..n]);
    }
    let Some(p) = bb_core::j::parse(&text).and_then(|v| <Pairing as bb_core::j::Json>::from_json(&v)).filter(|p| !p.config.id.is_empty() && !dir.is_empty()) else {
        bb_core::util::err("bb-worker: no pairing arrived\n");
        return 1;
    };
    // the state first: a pairing without it would start from the oldest order
    let state = plat::fs::mkdir_private(dir) && bb_core::j::save(&plat::fs::join(dir, "state.json"), &p.state);
    let saved = if state { config::save(dir, &p.config) } else { Err(format!("{} cannot be written", dir)) };
    match saved {
        Ok(()) => 0,
        Err(e) => {
            bb_core::util::err(&format!("bb-worker: {}\n", e));
            1
        }
    }
}

/// `bb-worker service install`, and what `join` does as root -> what to say about it
pub fn install(cli: &Cli, dir: &str) -> Result<String, String> {
    let exe = plat::current_exe().ok_or("the program's own path is unknown")?;
    if svc::installed(SERVICE) {
        return again(&exe);
    }
    // (before anything is made or handed over for a service that cannot be)
    if cfg!(target_os = "linux") && !svc::systemd() {
        return Err(lend_always());
    }
    svc::answers().map_err(|e| format!("systemd does not answer, so no service can be installed, and nothing was changed: {}", e))?;
    let Place { dir, user, made, taken } = place(cli, dir)?;
    let path = user.as_ref().map(svc::login_path);
    let args = alloc::vec![String::from("run"), String::from("--service"), String::from("--data"), dir.clone()];
    let service = svc::Service {
        name: SERVICE,
        display: "Build Balancer Worker",
        description: "Build Balancer: runs build jobs of the paired main machine within the limits set with bb-worker config",
        exe: &exe,
        args: &args,
        user: user.as_ref(),
        path: path.as_deref(),
    };
    svc::install(&service).and_then(|_| svc::start(SERVICE))?;
    // systemd calls a program started that ends at once: look again a moment later
    if svc::systemd() {
        plat::sleep_ms(1500);
        if plat::service::state(SERVICE) != ServiceState::Running {
            return Err(format!("the service {} is installed, but its program does not stay up.  What it said:\n\n    journalctl -u {} -n 20", SERVICE, SERVICE));
        }
    }
    let who = match &user {
        Some(u) => format!(
            "Jobs run as {}{}, with the PATH of that user's login shell (so rustup, pipx and the like are found):\n  {}\nTools installed later into {}/.cargo/bin or {}/.local/bin are found as well; for anything else,\ninstall the service again.",
            u.name,
            match (made, taken) {
                (true, _) => ", a user made for them just now: without a password, and without root's rights",
                (false, true) => " -- the pairing was made as root and belongs to that user now",
                _ => "",
            },
            path.as_deref().unwrap_or(""),
            u.home,
            u.home
        ),
        None => format!(
            "Jobs run as the service's account ({}): tools that live only in your own user profile\n(rustup, nvm ...) are not on its PATH.",
            if cfg!(windows) { "LocalSystem" } else { "root" }
        ),
    };
    Ok(format!(
        "service {} installed and started: this machine lends its power from now on, also after a restart,\nand without this terminal -- it can be closed (data: {})\n{}{}\n`bb workers` on the main machine shows the machine and the tools it found.",
        SERVICE,
        dir,
        who,
        keep_updated().map(|m| format!("\n{}", m)).unwrap_or_default()
    ))
}

/// Root's part in keeping the worker's service up to date (Linux).  The service's user cannot
/// replace programs that are root's (/usr/local/bin): then the system does it when that worker
/// asks (bb_exec::updater).  Where that is not so, or not any more, what was installed for it
/// goes: root would start a program unattended that the worker's user can replace.  -> what is
/// new about that, or why it cannot be
pub fn keep_updated() -> Option<String> {
    let unit = svc::unit(SERVICE).filter(|_| root())?;
    let dir = plat::fs::parent(&unit.exe);
    // (a worker that runs as root replaces its programs itself, and so does one that may write to
    // their folder; a package's programs are the package manager's to replace: bb_update says so)
    if unit.user.is_empty() || unit.exe.is_empty() || bb_update::package_managed(dir).is_some() || svc::user_named(&unit.user).is_some_and(|u| svc::mkdir_as(&u, dir)) {
        updater::remove();
        return None;
    }
    match updater::install(&unit.exe, &unit.data) {
        Ok(true) => Some(format!("New releases: {} cannot replace the programs in {}, so the system does ({}.service),\nwhen the main machine asks for it (`bb update`, or the app).", unit.user, dir, updater::NAME)),
        Ok(false) => None,
        Err(e) => Some(format!("Note: this worker cannot be updated from the main machine: {}.\nTo update it here:  sudo {} update", e, unit.exe)),
    }
}

/// `service install` where the service is installed already (the line that set the machine up
/// run again, or the command a second time): nothing is installed twice, and nothing is
/// stopped -- a job may be running.  The worker that runs sees the new programs by itself and
/// starts again with them; all there is to do is to put the program where the service starts
/// it from (Windows), to let jobs outlive the program in a unit from before 0.1.9 (Linux), and
/// to start a service that does not run.
fn again(exe: &str) -> Result<String, String> {
    svc::refresh_program(SERVICE, exe)?;
    let kept = svc::keep_jobs(SERVICE)?;
    let enabled = svc::enable(SERVICE)?;
    let updates = keep_updated();
    // (only one that stands still is started: one on its way up or down is left to get there)
    let stopped = plat::service::state(SERVICE) == ServiceState::Stopped;
    if stopped {
        svc::start(SERVICE)?;
    }
    Ok(format!(
        "The service {} is installed already{}.{}\nA worker that runs sees new programs by itself and starts again with them; the jobs that run then run on\n(a worker before 0.1.9 waits until no job runs, and one from before 0.1.2 does not start again by itself:\n`bb-worker service stop`, then `bb-worker service start` -- that ends a job that runs).{}{}\nTo install it anew, with another user or data folder: `bb-worker service uninstall` first.",
        SERVICE,
        if stopped { ": it was started" } else { " and running" },
        if kept { "\nIts unit now lets the jobs run on when the program starts again (KillMode=process)." } else { "" },
        if enabled { "\nIt did not start with the machine: it does now." } else { "" },
        updates.map(|m| format!("\n{}", m)).unwrap_or_default()
    ))
}
