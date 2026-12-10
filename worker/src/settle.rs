// settle -- the worker as a service: whose it is, and how it gets there
//
// A worker runs the main machine's commands, so its service must not run as root just because
// root set the machine up.  On a desktop the one who calls sudo is the person whose pairing
// and tools the jobs use.  On a server there is often nobody but root (ssh root@SERVER): then
// the jobs get a user made for them (svc::account), and the pairing goes there.  Either way
// one command is enough, and it says what it did instead of asking root to know all this:
//
//   bb-worker join RELAY CODE     as root: pairs, and installs the service right away
//   bb-worker service install     as root: for the user who paired this machine; a pairing
//                                 that was made as root goes to the user the jobs run as
//   bb-worker status, config ...  as root: about the worker that is the service here, done as
//                                 its user (keeper, as_keeper)
//
// Windows and macOS: the service runs as the system's account (LocalSystem, root), on the
// data folder of who installs it, as before.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use agent_core::record;
use bb_core::util::{out, Cli};
use bb_exec::svc::{self, User};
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
fn root() -> bool {
    cfg!(target_os = "linux") && plat::process::elevated()
}

/// The command that installs the service, as whoever reads it can run it -- by its full path:
/// sudo has a PATH of its own, without ~/.local/bin.  A user made for the jobs may not use
/// sudo, and has no password to give it.
pub fn install_command() -> String {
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

// ---------------------------------------------------------------- root's commands

/// The worker root's command is about, where that is another user's: the service here, or the
/// pairing of the user a service would run as (who called sudo, the one user who paired this
/// machine) -- that user and the data folder.  None: the command is about the folder it names,
/// or about root's own.
pub fn keeper(cli: &Cli, command: &str) -> Option<(User, String)> {
    if !root() || cli.value("--data").is_some() || cli.flag("--as-root") {
        return None;
    }
    if let Some(unit) = svc::unit(SERVICE) {
        return svc::user_named(&unit.user).filter(|u| u.uid != 0 && !unit.data.is_empty()).map(|u| (u, unit.data));
    }
    // `join` goes on to install the service, so it pairs whom that will run as -- also where
    // root has a pairing, too.  (Without systemd it lends in the terminal, as who typed it.)
    if if command == "join" { !svc::systemd() } else { config::load(config::system_dir()).is_some() } {
        return None;
    }
    let named = cli.value("--user").map_or_else(svc::sudo_user, svc::user_named);
    let user = match named {
        Some(u) => u,
        None => <[User; 1]>::try_from(paired_users()).ok()?.into_iter().next()?,
    };
    let data = svc::user_data_dir(&user, "worker");
    (user.uid != 0 && config::load(&data).is_some()).then_some((user, data))
}

/// the users who paired this machine (root reads their folders)
fn paired_users() -> Vec<User> {
    svc::users().into_iter().filter(|u| u.uid != 0 && config::load(&svc::user_data_dir(u, "worker")).is_some()).collect()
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
            let code = svc::run_as(user, &exe, &all, &[])?;
            if code == 0 {
                out(&format!("{}\n", if svc::installed(SERVICE) { restart().map(|_| service_goes_on())? } else { install(cli, data)? }));
            }
            Ok(code)
        }
        // no pairing, nothing to lend: the service would only fail at every start
        "leave" => {
            if svc::installed(SERVICE) {
                svc::uninstall(SERVICE)?;
                out(&format!("The service {} is removed.\n", SERVICE));
            }
            let code = svc::run_as(user, &exe, &all, &[])?;
            if code == 0 && user.name == svc::ACCOUNT {
                out(&format!("The user {} the jobs ran as is still there, with what they left in {}:  userdel -r {}  removes both.\n", user.name, user.home, user.name));
            }
            Ok(code)
        }
        _ => svc::run_as(user, &exe, &all, &[]),
    }
}

/// after restart(), with a new pairing
pub fn service_goes_on() -> String {
    format!("The service {} works with this pairing now: this machine lends its power, also without this terminal.", SERVICE)
}

/// the service once more from the start, with the pairing that is there now
pub fn restart() -> Result<(), String> {
    if plat::service::state(SERVICE) != ServiceState::Stopped {
        svc::stop(SERVICE)?;
    }
    svc::start(SERVICE)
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
/// itself names nobody: then the user who paired this machine, or -- when root paired it --
/// the account made for jobs.  As root only with --as-root.  Windows and macOS: the system's
/// service account (LocalSystem, root), as JFLib installs it.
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
        Some(name) => Some(svc::user_named(name).ok_or_else(|| format!("this machine has no user \"{}\" (without --user the jobs get one made for them)", name))?),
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
            match paired.len() {
                1 => (paired.remove(0), false),
                0 if roots => svc::account()?,
                0 => return Err(engine::not_paired(dir)),
                _ => {
                    let names: Vec<&str> = paired.iter().map(|u| u.name.as_str()).collect();
                    return Err(format!("more than one user paired this machine ({}): say whose worker it is with --user NAME", names.join(", ")));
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
        return Err(format!("{} has no pairing (in {}).  Run `bb pair` on the main machine, then here, as root:\n\n    {} join RELAY CODE --user {}", user.name, own, own_exe(), user.name));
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
    let Some(lock) = plat::FileLock::acquire(&plat::fs::join(from, "worker.lock")) else {
        return Err(String::from("a worker lends here as root right now, in another terminal (`bb-worker run` or `join`): end it there with Ctrl+C, then run this again"));
    };
    let config = config::load(from).ok_or_else(|| engine::not_paired(from))?;
    let drives: Vec<String> = config.stores.iter().filter(|s| s.disk > 0 && config::store_there(s)).map(|s| config::store_root(&s.path, &config.id)).collect();
    let state = bb_core::j::load::<config::State>(&plat::fs::join(from, "state.json")).unwrap_or_default();
    let doc = bb_core::j::text(&bb_core::j::Json::to_json(&Pairing { config, state }));
    // (written by that user, not by root into a home that is not root's)
    if svc::run_as(user, &own_exe(), &[TAKE_PAIRING, to], doc.as_bytes())? != 0 {
        return Err(format!("the pairing could not be given to {}: nothing was changed", user.name));
    }
    drop(lock);
    if let Err(e) = cleanup::purge(from) {
        out(&format!("Note: what the worker left as root is still in {}: {}\n", from, e));
    }
    // the folders on other drives: root's are gone with the rest, and the user may not be
    // allowed to make new ones there
    for d in &drives {
        let given = plat::mkdir(d) && matches!(bb_exec::tools::run_brief("chown", &["-h", &format!("{}:", user.name), d], 10_000), Some((0, _)));
        if !given {
            out(&format!("Note: {} could not be given to {}: no project is kept there until it is (chown {} {})\n", d, user.name, user.name, d));
        }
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
    let saved = (plat::fs::mkdir_private(dir) && bb_core::j::save(&plat::fs::join(dir, "state.json"), &p.state)).then_some(()).ok_or_else(|| format!("{} cannot be written", dir)).and_then(|_| config::save(dir, &p.config));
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
        "service {} installed and started: this machine lends its power from now on, also after a restart,\nand without this terminal -- it can be closed (data: {})\n{}\n`bb workers` on the main machine shows the machine and the tools it found.",
        SERVICE, dir, who
    ))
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
    // (only one that stands still is started: one on its way up or down is left to get there)
    let stopped = plat::service::state(SERVICE) == ServiceState::Stopped;
    if stopped {
        svc::start(SERVICE)?;
    }
    Ok(format!(
        "The service {} is installed already{}.{}\nA worker that runs sees new programs by itself and starts again with them; the jobs that run then run on\n(a worker before 0.1.9 waits until no job runs, and one from before 0.1.2 does not start again by itself:\n`bb-worker service stop`, then `bb-worker service start` -- that ends a job that runs).\nTo install it anew, with another user or data folder: `bb-worker service uninstall` first.",
        SERVICE,
        if stopped { ": it was started" } else { " and running" },
        if kept { "\nIts unit now lets the jobs run on when the program starts again (KillMode=process)." } else { "" }
    ))
}
