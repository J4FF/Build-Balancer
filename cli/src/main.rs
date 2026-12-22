// bb -- Build Balancer on the main machine: hand builds to the machines that lend their power
//
//   bb setup RELAY KEY            connect this machine to a relay (the relay prints the line)
//   bb pair                       add a worker: prints the command to run there, with a one-time code
//   bb workers                    what every worker is, lends and does right now
//   bb unpair WORKER
//   bb rename WORKER NEW-NAME     what a worker is called here (it is told, and shows the same)
//   bb limits WORKER [--cpu N] [--ram SIZE] [--disk SIZE] [--store DRIVE=SIZE] [--jobs N] [--priority P]
//                                 what a worker lends, set from here (where its owner lets this machine);
//                                 --auto yes: it lends by itself what the machine has free
//   bb top WORKER [-f]            the worker's machine as a task manager shows it
//   bb screenshot WORKER [-o FILE]  a picture of the worker's screen, as a PNG file here
//   bb shell WORKER               a terminal there, or commands from standard input
//   bb files WORKER [ls|put|get|mkdir]   the folder a worker shares: files there and back
//   bb init                       make the current folder a project (writes buildbalancer.ini)
//   bb run [options] COMMAND..    send the project to a worker, run COMMAND there, bring the outputs back
//   bb task NAME.. | --all        run tasks of buildbalancer.ini, several at once on different workers
//   bb tasks                      the project's tasks
//   bb sync [-w WORKER | --all]   send the project without running anything
//   bb jobs | status JOB | logs JOB [-f] | wait JOB.. | cancel JOB | fetch JOB | forget JOB
//   bb urgent JOB                 a job that waits goes before those that are not urgent
//   bb clean [-w WORKER | --all]  remove what a worker (every worker) keeps of the project
//   bb notify [--url URL|-] [--test] [--off] what the app tells the person here, and their phone's address
//   bb update [--check] [-w WORKER | --workers | --all]   the newest release: for this machine,
//                                 for workers (they fetch it themselves and start again), or both
//   bb relay                      what the relay holds
//   bb mcp                        the same as tools for an AI agent (Model Context Protocol on stdio)
//   bb guide                      how an agent (or a person) works with bb
//
// Every command takes --json (one JSON document on standard output, progress on standard
// error) and --config DIR.  A job's id, the start of it, or "last" names a job.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

mod guide;
mod mcp;
mod notify_cmd;
mod run;
mod terminal;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::j::{self, Json, Value};
use bb_core::proto::OfferChange;
use bb_core::util::{err, out, size_text, Cli};
// the library half of this program: its modules under the names the command files use
use bb_main::conf::Ctx;
use bb_main::{conf, direct, each, fleet, jobs, ops, records};

/// a command's result: text for people or a document for programs, and the exit code
pub struct Reply {
    pub code: i32,
    pub text: String,
    pub json: Value,
}

impl Reply {
    pub fn ok(text: impl Into<String>, json: Value) -> Reply {
        Reply { code: 0, text: text.into(), json }
    }
}

pub type CmdResult = Result<Reply, String>;

/// progress for people: a line on standard error
pub fn say(s: &str) {
    err(&format!("bb: {}\n", s));
}

fn usage() -> String {
    String::from(
        "bb setup RELAY KEY [--name NAME]      connect this machine to a relay (bb-relay prints the line)\n\
         bb pair [--minutes N]                 add a worker (prints the command for that machine)\n\
         bb workers                            what the workers are, lend and do\n\
         bb unpair WORKER\n\
         bb rename WORKER NEW-NAME             call a worker something else (blanks: in quotes)\n\
         bb limits WORKER [options]            what a worker lends; change it from here (where its owner lets you):\n\
         \x20   --cpu N|P%  --ram SIZE|P%  --disk SIZE|P% (in its data folder)  --jobs N  --priority low|normal\n\
         \x20   --store DRIVE=SIZE|off    a drive of its own   --no-wait   --timeout 30s\n\
         \x20   --auto yes|no             lend by itself what the machine has free of processors and memory,\n\
         \x20                             without getting in the way of whoever sits at it\n\
         bb top WORKER [-f]                    the worker's machine as a task manager shows it: how busy processors,\n\
         \x20                                     memory and graphics are, and which programs take the most (-f: go on)\n\
         bb screenshot WORKER [-o FILE.png]    a picture of the worker's screen, as a PNG file here (where its owner\n\
         \x20                                     lets it: bb-worker config --screenshots)\n\
         bb input WORKER STEP [-o FILE.png]    use the worker's mouse or keyboard once (where its owner lets it:\n\
         \x20                                     bb-worker config --control); -o: a picture of the screen afterwards\n\
         \x20   click X Y [right|middle] [double]   down|up|move X Y   scroll X Y [NOTCHES, up positive; -3]\n\
         \x20   key KEY (enter, ctrl+s, alt+f4 ...)   type TEXT      X, Y: pixels of bb screenshot's picture\n\
         \x20   paste TEXT|-     put a text (-: standard input) into its clipboard and paste it\n\
         \x20   copy             print the text in its clipboard\n\
         bb shell WORKER                       a terminal on the worker, as its user (where its owner allows it:\n\
         \x20                                     bb-worker config --terminal yes); commands also from a pipe:\n\
         \x20                                     echo uptime | bb shell WORKER\n\
         bb files WORKER [ls [FOLDER]]         what is in the folder the worker shares (bb-worker config --files)\n\
         \x20   put FILE.. [--to FOLDER]    bring files and folders there    --replace: over what is there already\n\
         \x20   get NAME.. [-o FOLDER]      bring files and folders here     mkdir FOLDER: make one there\n\
         \n\
         bb init [--name NAME]                 make this folder a project\n\
         bb run [options] [--] COMMAND ARGS..  run a command on a worker\n\
         \x20   -w, --worker NAME    this worker (default: the first with room for it of all that fit)\n\
         \x20   --needs \"os=linux cpu>=8 ram>=8G tool=cargo tag=gpu\"\n\
         \x20   --each os|worker     on one machine of every system at once, or on every machine that fits\n\
         \x20                        (outputs: bb-out/SYSTEM/; a task may say it: each = os)\n\
         \x20   --cpu N --ram SIZE   what the job holds on the worker (default: all it lends)\n\
         \x20   --out PATTERN        files to bring back (\"build/**/*.exe\"; repeatable)\n\
         \x20   --env NAME=VALUE     (repeatable)   --cwd DIR   --timeout 30m   --slot NAME\n\
         \x20   --sh \"SCRIPT\"        a shell script instead of COMMAND (--shell sh|bash|cmd|powershell)\n\
         \x20   -d, --detach         do not wait: prints the job's id\n\
         \x20   --no-sync            do not send the project's files first\n\
         \x20   --light              holds no processors: starts at once beside the other jobs\n\
         \x20                        (a screenshot, a look at a log; 10 minutes at most)\n\
         \x20   --urgent             before every waiting job that is not urgent (it stops none that runs)\n\
         \x20   --leave-running      start the program and leave it running (an app, a server):\n\
         \x20                        where the worker's owner allows it; otherwise everything a\n\
         \x20                        job starts -- also with nohup or & -- ends with the job\n\
         \x20   --no-fetch           leave the outputs at the relay (bb fetch JOB)   --to DIR\n\
         \x20   --notify             have the app tell you when the job ended (bb notify)\n\
         bb task NAME.. | --all [-w NAME | --each os] [-d]\n\
         \x20                                     run tasks of buildbalancer.ini (several: at once)\n\
         bb tasks                              list them\n\
         bb sync [-w NAME | --all]             send the project only\n\
         \n\
         bb jobs [--all | -n COUNT]            the jobs, newest first (20 without either)\n\
         \x20   --project NAME  --state STATE    only those (open: every one that has not ended)\n\
         \x20   --keep-days N       finished jobs go by themselves after N days (30; 0: never)\n\
         bb status JOB                         one job (JOB: an id, its start, or \"last\")\n\
         bb logs JOB [-f] [--tail N]           its output (-f: follow)\n\
         bb wait JOB.. [--timeout 30m]         until they ended (several: with a table of how)\n\
         bb cancel JOB\n\
         bb urgent JOB                         a job that waits goes before those that are not urgent\n\
         bb fetch JOB [--to DIR]               bring its outputs here\n\
         bb forget JOB | --done                drop job records\n\
         bb clean [-w NAME | --all]            remove what a worker (--all: every worker) keeps of this project\n\
         bb update [--check]                   fetch the newest release for this machine (--check: only look)\n\
         bb update -w NAME | --workers | --all have a worker, all workers, or them and this machine update\n\
         bb notify                             what the app tells you (jobs that ended, machines that are gone)\n\
         \x20   --url URL            ... on your phone, too: an ntfy topic, or a Discord webhook\n\
         \x20                        (--kind ntfy|discord where the address does not show which;\n\
         \x20                        --url -: from standard input, not in the shell's history)\n\
         \x20   --test               send a message there      --off   forget the address\n\
         \n\
         bb relay                              what the relay holds\n\
         bb mcp                                serve these as tools for an AI agent (MCP, stdio)\n\
         bb guide                              how to work with bb, for agents and people\n\
         \n\
         everywhere: --json (a JSON document instead of text), --config DIR, --version\n",
    )
}

fn main_cmd() -> i32 {
    let args: Vec<String> = plat::args().iter().skip(1).cloned().collect();
    // what an update left behind: the files it replaced
    bb_update::at_start();
    let Some(cmd) = args.first().map(String::as_str) else {
        out(&usage());
        return 2;
    };
    let rest = &args[1..];
    // --json and --config count wherever they stand before a command's own words
    // (`bb run` ends its options at the command's first word: what follows is the command's)
    let json = if cmd == "run" { run::run_wants_json(rest) } else { rest.iter().take_while(|a| *a != "--").any(|a| a == "--json") };
    let r = match cmd {
        "--version" | "-V" | "version" => Ok(Reply::ok(bb_core::version_line("bb"), j::obj([("version", j::s(bb_core::VERSION)), ("protocol", j::n(bb_core::PROTOCOL as u64))]))),
        "--help" | "-h" | "help" => Ok(Reply::ok(usage(), Value::Null)),
        "guide" => Ok(Reply::ok(guide::TEXT, j::obj([("guide", j::s(guide::TEXT))]))),
        "setup" => setup(rest),
        "pair" => pair(rest, json),
        "workers" | "ls" => workers(rest),
        "unpair" => unpair(rest),
        "rename" => rename(rest),
        "limits" => limits(rest),
        "top" => top(rest, json),
        "screenshot" | "screen" => screenshot(rest),
        "input" => input(rest),
        "files" => files(rest, json),
        "init" => init(rest),
        "relay" => relay_cmd(rest),
        "run" => run::run(rest, json),
        "task" => run::task(rest, json),
        "tasks" => run::tasks(rest),
        "sync" => run::sync(rest, json),
        "jobs" => run::jobs(rest),
        "status" => run::status(rest),
        "logs" | "log" => run::logs(rest, json),
        "wait" => run::wait(rest, json),
        "cancel" => run::cancel(rest),
        "urgent" => run::urgent(rest),
        "fetch" => run::fetch(rest),
        "forget" => run::forget(rest),
        "clean" => run::clean(rest),
        "notify" => notify_cmd::notify(rest),
        "update" => update(rest),
        "shell" => {
            return terminal::shell(rest).unwrap_or_else(|e| {
                err(&format!("bb: {}\n", e));
                255
            });
        }
        "mcp" => {
            return match Cli::parse(rest, &["--config"], &[], false) {
                Ok(c) => mcp::serve(&conf::config_dir(c.value("--config"))),
                Err(e) => {
                    err(&format!("bb: {}\n", e));
                    2
                }
            };
        }
        other => Err(format!("unknown command \"{}\" (bb help)", other)),
    };
    match r {
        Ok(rep) => {
            if json {
                if !print(&rep.json) {
                    return 1;
                }
            } else if !rep.text.is_empty() {
                out(&rep.text);
                if !rep.text.ends_with('\n') {
                    out("\n");
                }
            }
            // (the answer is out: now is the time for the look at old jobs, once a day)
            if matches!(cmd, "run" | "task" | "sync" | "wait" | "jobs") {
                records::tidy(&CONFIG.lock());
            }
            rep.code
        }
        Err(e) => {
            if json {
                print(&j::obj([("ok", Value::Bool(false)), ("error", j::s(&e))]));
            } else {
                err(&format!("bb: {}\n", e));
            }
            1
        }
    }
}

/// A document on standard output -> whether it is there.  Never an empty line that looks like
/// an answer: what cannot be written is an error.
fn print(doc: &Value) -> bool {
    let text = j::pretty(doc);
    if text.is_empty() {
        err("bb: the answer cannot be written as JSON; without --json it comes as text\n");
        return false;
    }
    out(&format!("{}\n", text));
    true
}

/// a command's options: `valued` take a value, everything else in `flags` is a switch; --json
/// and --config belong to every command
pub fn parse(args: &[String], valued: &[&str], flags: &[&str], short: &[(&str, &str)], command: bool) -> Result<Cli, String> {
    let mut v: Vec<&str> = valued.to_vec();
    v.push("--config");
    let cli = Cli::parse(args, &v, short, command)?;
    let mut known = v.clone();
    known.extend_from_slice(flags);
    known.push("--json");
    cli.only(&known)?;
    Ok(cli)
}

/// the config folder this run works with, once ctx() opened it
static CONFIG: plat::sync::Mutex<String> = plat::sync::Mutex::new(String::new());

pub fn ctx(cli: &Cli) -> Result<Ctx, String> {
    let ctx = Ctx::load(&conf::config_dir(cli.value("--config")))?;
    *CONFIG.lock() = ctx.dir.clone();
    Ok(ctx)
}

fn setup(args: &[String]) -> CmdResult {
    // A setup key is random text and may begin with "-" (relays before this fix made such
    // keys): it is the key, not an option.
    let is_key = |a: &String| a.starts_with('-') && bb_core::crypt::setup_key_decode(a).is_some();
    let options: Vec<String> = args.iter().filter(|a| !is_key(a)).cloned().collect();
    let mut cli = parse(&options, &["--name"], &["--force"], &[], false)?;
    cli.pos.extend(args.iter().filter(|a| is_key(a)).cloned());
    let (Some(addr), Some(key)) = (cli.pos.first(), cli.pos.get(1)) else {
        return Err(String::from("bb setup RELAY KEY -- bb-relay prints this line when it starts (a relay that is taken already: `bb-relay setup-key` on the server)"));
    };
    let dir = conf::config_dir(cli.value("--config"));
    let m = ops::setup(&dir, addr, key, cli.value("--name"), cli.flag("--force"))?;
    Ok(Reply::ok(
        format!("This machine (\"{}\") is now the main machine of the relay {}.\n\nNext: add a machine that lends its power --\n\n    bb pair\n\nprints the command to run on it.\n", m.name, m.relay),
        j::obj([("ok", Value::Bool(true)), ("name", j::s(&m.name)), ("id", j::s(&m.id)), ("relay", j::s(&m.relay))]),
    ))
}

fn pair(args: &[String], json: bool) -> CmdResult {
    let cli = parse(args, &["--minutes"], &[], &[], false)?;
    let mut ctx = ctx(&cli)?;
    let minutes = cli.value("--minutes").and_then(|m| m.parse::<u32>().ok()).unwrap_or(ops::PAIR_MINUTES);
    let p = ops::pair_begin(&ctx, minutes)?;
    if json {
        // an agent shows this to its person and keeps waiting for the document that follows
        out(&format!("{}\n", j::text(&j::obj([("waiting", Value::Bool(true)), ("code", j::s(&p.code)), ("relay", j::s(&p.relay)), ("run_on_worker", j::s(&p.command)), ("minutes", j::n(p.minutes as u64))]))));
    } else {
        out(&format!(
            "On the machine that should lend its power, run:\n\n    {}\n\nIt pairs the machine and starts lending right away.  (Or start the Build Balancer app there and\nenter the relay {} and the code {}.)\n\nNo program on that machine yet?  {}\n\nThe code works once, for {} minutes.\nwaiting ...\n",
            p.command, p.relay, p.code, install_hint(&p), p.minutes
        ));
    }
    // say now and then how long the code still works: getting the program over can take a while
    let mut told = p.minutes;
    let worker = loop {
        if let Some(w) = ops::pair_poll(&mut ctx, &p, 20)? {
            break w;
        }
        let left = (p.deadline.saturating_sub(bb_core::util::tick_ms()) / 60_000) as u32;
        if !json && left < told && (left % 5 == 0 || left <= 2) && left > 0 {
            told = left;
            out(&format!("... {} minute{} left for the code\n", left, if left == 1 { "" } else { "s" }));
        }
    };
    Ok(Reply::ok(
        format!("Paired: \"{}\" ({}/{}, host {}).\nIt lends its power as soon as it runs there: `bb-worker join` goes on running by itself, so does the app.\n`bb workers` shows it.\n", worker.name, worker.os, worker.arch, worker.host),
        j::obj([("ok", Value::Bool(true)), ("worker", worker.to_json())]),
    ))
}

/// where the programs come from for a machine that has none yet
fn install_hint(p: &ops::Pairing) -> String {
    format!(
        "This line fetches it first, then pairs:\n\n    Linux, macOS:  {}\n    Windows:       {}\n\nOn a Linux server run it as root: the machine then lends as a service, also after the terminal is\nclosed, and its jobs do not run as root.",
        p.install_line_sh(),
        p.install_line_powershell()
    )
}

/// bb update: the newest release for this machine, and the word to the workers to fetch it too
fn update(args: &[String]) -> CmdResult {
    let cli = parse(args, &["--worker"], &["--check", "--workers", "--all"], &[("-w", "--worker")], false)?;
    let (one, every) = (cli.value("--worker"), cli.flag("--workers") || cli.flag("--all"));
    let own = cli.flag("--all") || (one.is_none() && !every);
    let mut text = String::new();
    let mut doc = j::obj([]);
    // The releases are asked only for this machine's own programs: the word to a worker needs
    // no way to GitHub from here -- the worker looks for itself.
    if cli.flag("--check") || own {
        let c = bb_update::check()?;
        doc = j::obj([("current", j::s(&c.current)), ("latest", j::s(&c.latest)), ("newer", Value::Bool(c.newer))]);
        if cli.flag("--check") {
            text += &if c.newer { format!("Version {} is available (this is {}): bb update\n", c.latest, c.current) } else { format!("bb {} is the newest version.\n", c.current) };
        } else if c.newer {
            let dir = bb_update::own_dir().ok_or("the program's own folder is unknown")?;
            bb_update::install(&c.latest, &dir, &mut |m| err(&format!("{} ...\n", m)))?;
            text += &format!("Version {} is installed in {} (bb, bb-worker, bb-relay, BuildBalancer).\nThe app and a worker that run on this machine use it once they are started again: the app\ndoes that itself from its settings, `bb-worker update` asks a running worker to.\n", c.latest, dir);
            doc.insert("installed", j::s(&c.latest));
        } else {
            text += &format!("bb {} is the newest version.\n", c.current);
        }
    }
    if !cli.flag("--check") && (one.is_some() || every) {
        let ctx = ctx(&cli)?;
        let asked: Vec<&conf::PairedWorker> = match one {
            Some(w) => alloc::vec![ctx.worker(w)?],
            None => ctx.workers.iter().collect(),
        };
        // a worker that is too old for the order would take it and do nothing: say so instead
        let views = fleet::fleet(&ctx).unwrap_or_default();
        let version = |w: &conf::PairedWorker| views.iter().find(|v| v.paired.id == w.id).and_then(|v| v.status.as_ref()).map(|s| s.version.clone()).unwrap_or_default();
        let (mut names, mut old): (Vec<&str>, Vec<String>) = (Vec::new(), Vec::new());
        for w in &asked {
            let v = version(w);
            if !v.is_empty() && !bb_update::can_update_itself(&v) {
                old.push(format!("{} ({})", w.name, v));
                continue;
            }
            ops::ask_update(&ctx, w)?;
            names.push(w.name.as_str());
        }
        if asked.is_empty() {
            text += "No worker is paired.\n";
        }
        if !names.is_empty() {
            text += &format!("Asked {} to fetch the newest version: each does it as soon as that cuts no job off, starts again\nand reports back (`bb workers` shows the version, or why it did not work; one that is offline does it when it is back).\n", names.join(", "));
        }
        if !old.is_empty() {
            text += &format!("Not asked: {}.  Versions before {} cannot update themselves yet: run the install line on those\nmachines once more ({}#set-it-up-in-three-steps).\n", old.join(", "), bb_update::FIRST, bb_core::REPOSITORY);
        }
        doc.insert("asked", j::strs(&names));
        doc.insert("too_old", j::strs(&old));
    }
    Ok(Reply::ok(text, doc))
}

fn workers(args: &[String]) -> CmdResult {
    let cli = parse(args, &[], &[], &[], false)?;
    let ctx = ctx(&cli)?;
    let mut views = fleet::fleet(&ctx)?;
    direct::look(&ctx, &mut views, true);
    let json = j::obj([("relay", j::s(&ctx.main.relay)), ("workers", Value::Array(views.iter().map(fleet::view_json).collect()))]);
    let text = if views.is_empty() { String::from("No worker is paired yet.  `bb pair` adds one.\n") } else { fleet::table(&views) };
    Ok(Reply::ok(text, json))
}

const LIMITS_USAGE: &str = "bb limits WORKER [--auto yes|no] [--cpu N|P%] [--ram SIZE|P%] [--disk SIZE|P%] [--store DRIVE=SIZE|off] [--jobs N] [--priority low|normal]";

/// bb limits WORKER [options]: what a worker lends, and a change to it -- where its owner lets
/// this machine.  The worker checks the values as `bb-worker config` there would; this waits
/// until it says whether it took them.
fn limits(args: &[String]) -> CmdResult {
    let cli = parse(args, &["--cpu", "--ram", "--disk", "--store", "--jobs", "--priority", "--auto", "--timeout"], &["--no-wait"], &[], false)?;
    let ctx = ctx(&cli)?;
    let name = cli.pos.first().ok_or(LIMITS_USAGE)?;
    let w = ctx.worker(name)?.clone();
    let view = |ctx: &Ctx| -> Result<fleet::WorkerView, String> { fleet::fleet(ctx)?.into_iter().find(|v| v.paired.id == w.id).ok_or_else(|| format!("\"{}\" is no longer paired", w.name)) };
    let v = view(&ctx)?;
    let value = |n: &str| String::from(cli.value(n).unwrap_or(""));
    let mut change = OfferChange { cpu: value("--cpu"), ram: value("--ram"), disk: value("--disk"), stores: cli.values("--store"), jobs: value("--jobs"), priority: value("--priority"), auto: value("--auto"), ..OfferChange::default() };
    if change.is_empty() {
        let Some(s) = &v.status else {
            return Err(format!("\"{}\" has not reported yet: what it lends shows once it runs there", w.name));
        };
        return Ok(Reply::ok(format!("\"{}\" lends:\n{}\nchange it:  {}\n", w.name, fleet::offer_text(s), LIMITS_USAGE), fleet::view_json(&v)));
    }
    if let Some(s) = &v.status {
        if s.drives.is_empty() {
            return Err(format!("\"{}\" runs version {}, which cannot be told what to lend yet: `bb update -w {}` first", w.name, s.version, w.name));
        }
        // (what it can do, not whether it has measured yet: a worker that just started knows the order)
        if !change.auto.is_empty() && !s.knows_load() {
            return Err(format!("\"{}\" runs version {}, which cannot lend by itself yet: `bb update -w {}` first", w.name, s.version, w.name));
        }
        if s.offer_locked {
            return Err(format!("\"{}\" keeps what it lends to itself: its owner can let this machine set it (the switch in the app there, or  bb-worker config --main-may-set yes)", w.name));
        }
    }
    let id = ops::set_offer(&ctx, &w, &mut change)?;
    let sent = j::obj([("ok", Value::Bool(true)), ("change", j::s(&id)), ("taken", Value::Bool(false)), ("worker", j::s(&w.name))]);
    if !v.online {
        return Ok(Reply::ok(format!("\"{}\" is offline: it takes the change over when it is back (bb limits {} shows what it lends).\n", w.name, w.name), sent));
    }
    if cli.flag("--no-wait") {
        return Ok(Reply::ok(format!("Sent to \"{}\": it takes the change over within seconds (bb limits {} shows what it lends).\n", w.name, w.name), sent));
    }
    // its status names the change once it handled it
    let secs = match cli.value("--timeout") {
        Some(t) => bb_core::util::dur_parse(t).ok_or("--timeout takes a duration like 30s or 2m")?,
        None => 30,
    };
    let end = bb_core::util::tick_ms() + secs * 1000;
    loop {
        plat::sleep_ms(1000);
        let v = view(&ctx)?;
        if let Some(s) = v.status.as_ref().filter(|s| s.offer_change == id) {
            if !s.offer_error.is_empty() {
                return Err(format!("\"{}\" did not take the change: {}", w.name, s.offer_error));
            }
            let mut doc = fleet::view_json(&v);
            doc.insert("ok", Value::Bool(true));
            doc.insert("change", j::s(&id));
            doc.insert("taken", Value::Bool(true));
            return Ok(Reply::ok(format!("\"{}\" now lends:\n{}", w.name, fleet::offer_text(s)), doc));
        }
        if bb_core::util::tick_ms() >= end {
            return Err(format!("the change is sent, but \"{}\" did not answer within {}: it takes it over as soon as it reads its orders (bb limits {} shows what it lends)", w.name, bb_core::util::dur_text(secs * 1000), w.name));
        }
    }
}

/// bb top WORKER [-f]: the worker's machine as a task manager shows it -- how busy its
/// processors, memory and graphics processors are, and which programs take the most.  The
/// worker is asked to look every two seconds while this runs.
fn top(args: &[String], json: bool) -> CmdResult {
    let cli = parse(args, &[], &["--follow"], &[("-f", "--follow")], false)?;
    let ctx = ctx(&cli)?;
    let name = cli.pos.first().ok_or("bb top WORKER [-f]")?;
    let w = ctx.worker(name)?.clone();
    let view = |ctx: &Ctx| -> Result<fleet::WorkerView, String> { fleet::fleet(ctx)?.into_iter().find(|v| v.paired.id == w.id).ok_or_else(|| format!("\"{}\" is no longer paired", w.name)) };
    let mut v = view(&ctx)?;
    if !v.online {
        return Err(match fleet::hint(&v) {
            Some(h) => format!("\"{}\" is not there: {}", w.name, h),
            None => format!("\"{}\" is offline", w.name),
        });
    }
    let follow = cli.flag("--follow") && !json;
    let (mut seen, mut asked) = (v.status.as_ref().map_or(0, |s| s.load_time), 0u64);
    loop {
        // (the word lasts WATCH_SECS: said again before it runs out)
        if bb_core::util::tick_ms() >= asked {
            ops::watch(&ctx, &w)?;
            asked = bb_core::util::tick_ms() + bb_core::proto::WATCH_SECS * 500;
        }
        // a look newer than the one at hand: it comes within two seconds
        let end = bb_core::util::tick_ms() + 8000;
        loop {
            plat::sleep_ms(700);
            v = view(&ctx)?;
            if v.status.as_ref().is_some_and(|s| s.load_time > seen) || bb_core::util::tick_ms() >= end {
                break;
            }
        }
        let Some(s) = v.status.as_ref() else {
            return Err(format!("\"{}\" has not reported yet", w.name));
        };
        if !s.knows_load() {
            return Err(format!("\"{}\" runs version {}, which does not tell its load yet: `bb update -w {}` first", w.name, s.version, w.name));
        }
        if !s.has_load() {
            return Err(format!("\"{}\" has not looked at its machine yet (it does a moment after it starts): try again", w.name));
        }
        seen = s.load_time;
        let age = (bb_core::util::now() - s.load_time).max(0) as u64;
        let text = format!("\"{}\" ({}/{}{}{}), {}:\n{}", w.name, s.os, s.arch, if s.cpu_model.is_empty() { "" } else { ", " }, s.cpu_model, if age < 5 { String::from("right now") } else { format!("{} ago", bb_core::util::dur_text(age * 1000)) }, s.load_text());
        if !follow {
            return Ok(Reply::ok(text, fleet::view_json(&v)));
        }
        out(&format!("{}\n", text));
    }
}

/// bb screenshot WORKER [-o FILE]: a picture of the worker's screen, as a PNG file here
/// (default: NAME-screen-TIME.png in this folder)
fn screenshot(args: &[String]) -> CmdResult {
    let cli = parse(args, &["--out"], &[], &[("-o", "--out")], false)?;
    let ctx = ctx(&cli)?;
    let name = cli.pos.first().ok_or("bb screenshot WORKER [-o FILE.png]")?;
    let w = ctx.worker(name)?.clone();
    let shot = ops::take_shot(&ctx, &w, 90)?;
    let file = match cli.value("--out") {
        Some(f) => bb_core::util::abs_path(f),
        None => {
            let safe: String = w.name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
            plat::fs::join(&plat::cwd(), &format!("{}-screen-{}.png", safe, shot.time))
        }
    };
    ops::fetch_shot(&ctx, &shot, &file)?;
    let doc = j::obj([("ok", Value::Bool(true)), ("worker", j::s(&w.name)), ("file", j::s(&file)), ("width", j::n(shot.width as u64)), ("height", j::n(shot.height as u64)), ("time", j::n(shot.time.max(0) as u64))]);
    Ok(Reply::ok(format!("\"{}\"'s screen ({} x {}): {}\n", w.name, shot.width, shot.height, file), doc))
}

/// bb files WORKER [ls | put | get | mkdir]: the folder a worker shares
fn files(args: &[String], json: bool) -> CmdResult {
    use bb_main::files::{self, Stage};
    let usage = "bb files WORKER [ls [FOLDER] | put FILE.. [--to FOLDER] | get NAME.. [-o FOLDER] | mkdir FOLDER] [--replace]";
    let cli = parse(args, &["--to", "--out"], &["--replace"], &[("-o", "--out")], false)?;
    let ctx = ctx(&cli)?;
    let w = ctx.worker(cli.pos.first().ok_or(usage)?)?.clone();
    let verb = cli.pos.get(1).map_or("ls", String::as_str);
    let names = cli.pos.get(2..).unwrap_or(&[]);
    // (a folder there is written as it is shown: "a/b", with or without a slash around it)
    let there = |p: &str| String::from(p.replace('\\', "/").trim_matches('/'));
    let replace = if cli.flag("--replace") { files::Replace::All } else { files::Replace::Nothing };
    files::ready(&ctx, &w)?;
    let mut last = 0u64;
    let mut on = |stage: Stage, done: u64, total: u64| -> bool {
        let t = bb_core::util::tick_ms();
        if !json && t.saturating_sub(last) > 2000 && done > 0 {
            last = t;
            let what = match stage {
                Stage::Reading => "reading",
                Stage::Up => "sending",
                Stage::Comparing => "comparing with what is there:",
                Stage::Down => "writing",
            };
            say(&if total > 0 { format!("{} {} of {}", what, size_text(done), size_text(total)) } else { format!("{} {}", what, size_text(done)) });
        }
        true
    };
    let moved = match (verb, names) {
        ("ls" | "list", [] | [_]) => {
            let r = files::list(&ctx, &w, &there(names.first().map_or("", String::as_str)))?;
            let mut text = format!("{} on \"{}\":\n", files::shown(&r), w.name);
            for i in &r.items {
                text += &format!("  {:>10}  {:>12}  {}{}\n", if i.dir { String::new() } else { size_text(i.size) }, if i.time > 0 { bb_core::util::ago_text(i.time) } else { String::new() }, i.name, if i.dir { "/" } else { "" });
            }
            if r.items.is_empty() {
                text += "  nothing yet: bb files NAME put FILE brings something there\n";
            }
            if r.more {
                text += "  ... and more\n";
            }
            let items = r.items.iter().map(Json::to_json).collect();
            return Ok(Reply::ok(text, j::obj([("ok", Value::Bool(true)), ("worker", j::s(&w.name)), ("folder", j::s(&files::shown(&r))), ("items", Value::Array(items)), ("more", Value::Bool(r.more))])));
        }
        ("put" | "send", [_, ..]) => files::put(&ctx, &w, names, &there(cli.value("--to").unwrap_or("")), &replace, &mut on)?,
        ("get" | "fetch", [_, ..]) => {
            let to = bb_core::util::abs_path(cli.value("--out").unwrap_or("."));
            // (what lies in one folder there comes as one)
            let mut from: alloc::collections::BTreeMap<String, Vec<String>> = Default::default();
            for n in names {
                let n = there(n);
                let (dir, name) = n.rsplit_once('/').unwrap_or(("", &n));
                from.entry(String::from(dir)).or_default().push(String::from(name));
            }
            let mut all = files::Moved { to: to.clone(), ..Default::default() };
            for (dir, names) in &from {
                let m = files::get(&ctx, &w, dir, names, &to, &replace, &mut on)?;
                (all.files, all.bytes, all.skipped, all.count) = (all.files + m.files, all.bytes + m.bytes, all.skipped + m.skipped, all.count + m.count);
                all.there.extend(m.there);
            }
            all
        }
        ("mkdir", [one]) => {
            let one = there(one);
            files::mkdir(&ctx, &w, "", &one)?;
            return Ok(Reply::ok(format!("\"{}\" has the folder {} now\n", w.name, one), j::obj([("ok", Value::Bool(true)), ("worker", j::s(&w.name)), ("folder", j::s(&one))])));
        }
        _ => return Err(String::from(usage)),
    };
    if !moved.there.is_empty() {
        let some: Vec<&str> = moved.there.iter().take(5).map(String::as_str).collect();
        // (names from several folders there come one folder after the other)
        let came = if moved.files > 0 { format!("; {} files from other folders are in {} now", moved.files, moved.to) } else { String::new() };
        return Err(format!("{} there already with other content, nothing was written over: {}{} (--replace writes them anew){}", moved.count, some.join(", "), if moved.count > 5 { " ..." } else { "" }, came));
    }
    let on_it = if matches!(verb, "put" | "send") { format!(" on \"{}\"", w.name) } else { String::new() };
    let mut text = format!("{} file{} ({}) in {}{}\n", moved.files, if moved.files == 1 { "" } else { "s" }, size_text(moved.bytes), moved.to, on_it);
    if moved.skipped > 0 {
        text += &format!("{} links and names not every system can have were left out\n", moved.skipped);
    }
    Ok(Reply::ok(text, j::obj([("ok", Value::Bool(true)), ("worker", j::s(&w.name)), ("to", j::s(&moved.to)), ("files", j::n(moved.files)), ("bytes", j::n(moved.bytes)), ("skipped", j::n(moved.skipped))])))
}

fn input(args: &[String]) -> CmdResult {
    let usage = "bb input WORKER STEP [-o FILE.png] -- STEP: click X Y [right|middle] [double], down|up|move X Y, scroll X Y [NOTCHES], key KEY, type TEXT, paste TEXT|-, copy";
    // (by hand: a step may hold words like -3 that are no options)
    let (mut pos, mut out_file, mut config): (Vec<String>, Option<String>, Option<String>) = (Vec::new(), None, None);
    let mut it = args.iter();
    let mut words_only = false;
    while let Some(a) = it.next() {
        match a.as_str() {
            _ if words_only => pos.push(a.clone()),
            "--" => words_only = true,
            "-o" | "--out" => out_file = Some(it.next().ok_or("-o takes a file")?.clone()),
            "--config" => config = Some(it.next().ok_or("--config takes a folder")?.clone()),
            "--json" => {}
            _ => pos.push(a.clone()),
        }
    }
    let ctx = Ctx::load(&conf::config_dir(config.as_deref()))?;
    let name = pos.first().ok_or(usage)?;
    let w = ctx.worker(name)?.clone();
    if matches!(pos.get(1).map(String::as_str), Some("paste" | "copy")) {
        return clip(&ctx, &w, &pos[1..], out_file.is_some());
    }
    let mut step = bb_main::live::parse_input(&pos[1..]).map_err(|e| format!("{}\n{}", e, usage))?;
    let mut live = bb_main::live::Live::open(&ctx, &w, true, false)?;
    let r = input_on(&mut live, &mut step, out_file.as_deref());
    live.stop();
    let (frame, file) = r?;
    let mut doc = j::obj([("ok", Value::Bool(true)), ("worker", j::s(&w.name)), ("input", step.to_json()), ("width", j::n(frame.width as u64)), ("height", j::n(frame.height as u64))]);
    let mut text = format!("done on \"{}\": {}\n", w.name, pos[1..].join(" "));
    if let Some(f) = file {
        doc.insert("file", j::s(&f));
        text.push_str(&format!("the screen afterwards ({} x {}): {}\n", frame.width, frame.height, f));
    }
    Ok(Reply::ok(text, doc))
}

/// `bb input WORKER paste [TEXT|-]` and `copy`: a text into the worker's clipboard, and pasted
/// there; the text that is in it now
fn clip(ctx: &Ctx, w: &conf::PairedWorker, words: &[String], out: bool) -> CmdResult {
    let paste = words[0] == "paste";
    if out || (!paste && words.len() > 1) || (paste && words.len() < 2) {
        return Err(String::from("bb input WORKER paste TEXT (or -: from standard input), bb input WORKER copy"));
    }
    let text = match words.get(1).map(String::as_str) {
        Some("-") if words.len() == 2 => {
            let (mut all, mut buf) = (Vec::new(), alloc::vec![0u8; 64 << 10]);
            while let Ok(n) = plat::read_stdin(&mut buf)
                && n > 0
                && all.len() <= bb_core::proto::CLIP_MAX
            {
                all.extend_from_slice(&buf[..n]);
            }
            String::from_utf8(all).map_err(|_| "standard input is no text in UTF-8")?
        }
        _ => words[1..].join(" "),
    }
    .replace("\r\n", "\n");
    if paste && text.is_empty() {
        return Err(String::from("there is no text to paste"));
    }
    if !bb_core::proto::clip_fits(&text) {
        return Err(bb_exec::clip::too_large());
    }
    let mut live = bb_main::live::Live::open(ctx, w, true, false)?;
    let step = bb_core::proto::Input { kind: words[0].clone(), text, id: 1, ..Default::default() };
    let r = clip_on(&mut live, &step);
    live.stop();
    let r = r?;
    // (what was copied was asked for; what was pasted is not said again)
    let mut doc = j::obj([("ok", Value::Bool(true)), ("worker", j::s(&w.name)), ("chars", j::n(r.chars))]);
    if paste {
        return Ok(Reply::ok(format!("{} characters pasted on \"{}\"\n", r.chars, w.name), doc));
    }
    doc.insert("text", j::s(&r.text));
    let end = if r.text.is_empty() || r.text.ends_with('\n') { "" } else { "\n" };
    Ok(Reply::ok(format!("{}{}", r.text, end), doc))
}

/// a paste or a copy in a live view: its first frame, the step, what became of it
fn clip_on(live: &mut bb_main::live::Live, step: &bb_core::proto::Input) -> Result<bb_core::proto::ClipReply, String> {
    let name = live.worker.name.clone();
    if !live.clip {
        return Err(format!("\"{}\" runs a version that does not paste and copy text yet: `bb update -w {}` first", name, name));
    }
    // (before its first frame a worker does not take what it is told to do)
    let end = bb_core::util::tick_ms() + 60_000;
    loop {
        match live.next(5, |_, _, _, _| ())? {
            Some((f, ())) if f.error.is_empty() => break,
            Some((f, ())) => return Err(format!("\"{}\" shows no picture of its screen: {}", name, f.error)),
            None if bb_core::util::tick_ms() > end => return Err(format!("\"{}\" sent no picture of its screen within a minute", name)),
            None => {}
        }
    }
    live.orders().send(core::slice::from_ref(step))?;
    let end = bb_core::util::tick_ms() + 30_000;
    loop {
        if let Some(r) = live.clips().into_iter().find(|r| r.id == step.id) {
            return match r {
                r if !r.error.is_empty() => Err(format!("the clipboard of \"{}\": {}", name, r.error)),
                r if r.nothing => Err(format!("there is no text in the clipboard of \"{}\"", name)),
                r => Ok(r),
            };
        }
        if bb_core::util::tick_ms() > end {
            return Err(format!("\"{}\" did not say what became of the text within half a minute", name));
        }
        live.next(1, |_, _, _, _| ())?;
    }
}

/// one step in a live view: its first frame, the step, the frame after it (and its picture
/// in `out_file`) -> that frame and the file
fn input_on(live: &mut bb_main::live::Live, step: &mut bb_core::proto::Input, out_file: Option<&str>) -> Result<(bb_core::proto::LiveFrame, Option<String>), String> {
    let name = live.worker.name.clone();
    if !live.control {
        return Err(format!("the owner of \"{}\" switched its mouse and keyboard off (there: bb-worker config --control yes)", name));
    }
    // the first frame after so many steps, and its picture as a PNG file where one is wanted
    let frame = |live: &mut bb_main::live::Live, after: u64, png: bool| -> Result<(bb_core::proto::LiveFrame, Vec<u8>), String> {
        let end = bb_core::util::tick_ms() + 60_000;
        loop {
            let look = |f: &bb_core::proto::LiveFrame, w: u32, h: u32, px: &[u8]| if png && f.error.is_empty() && f.inputs >= after { bb_exec::screen::png(w, h, px) } else { Vec::new() };
            if let Some((f, file)) = live.next(5, look)? {
                if !f.error.is_empty() {
                    return Err(format!("\"{}\" shows no picture of its screen: {}", name, f.error));
                }
                if f.inputs >= after {
                    return Ok((f, file));
                }
            }
            if bb_core::util::tick_ms() > end {
                return Err(format!("\"{}\" sent no picture of its screen within a minute", name));
            }
        }
    };
    // the places are pixels of the picture the worker sends, of the screen it shows
    let (first, _) = frame(live, 0, false)?;
    (step.w, step.h, step.screen, step.layout) = (first.width, first.height, first.screen, first.layout);
    live.orders().send(core::slice::from_ref(step))?;
    let (after, picture) = frame(live, first.inputs + 1, out_file.is_some())?;
    if !after.input_error.is_empty() {
        return Err(format!("the mouse and keyboard of \"{}\" did nothing: {}", name, after.input_error));
    }
    let file = match out_file {
        Some(f) => {
            let f = bb_core::util::abs_path(f);
            if !bb_core::util::put_file(&f, &picture) {
                return Err(format!("{} cannot be written", f));
            }
            Some(f)
        }
        None => None,
    };
    Ok((after, file))
}

fn unpair(args: &[String]) -> CmdResult {
    let cli = parse(args, &[], &[], &[], false)?;
    let mut ctx = ctx(&cli)?;
    let name = cli.pos.first().ok_or("bb unpair WORKER")?;
    let w = ops::unpair(&mut ctx, name)?;
    Ok(Reply::ok(format!("\"{}\" is removed: the relay no longer admits it.  (`bb-worker leave --purge` there removes what it kept.)\n", w.name), j::obj([("ok", Value::Bool(true)), ("removed", j::s(&w.name))])))
}

/// bb rename WORKER NEW-NAME: the name counts here at once; the worker is told where it can be
fn rename(args: &[String]) -> CmdResult {
    use bb_main::rename::Told;
    let cli = parse(args, &[], &[], &[], false)?;
    let mut ctx = ctx(&cli)?;
    let [worker, new] = cli.pos.as_slice() else {
        return Err(String::from("bb rename WORKER NEW-NAME   (a name with blanks in quotes: bb rename tower \"Office PC\")"));
    };
    let r = bb_main::rename::rename(&mut ctx, worker, new)?;
    let name = &r.worker.name;
    let mut text = if r.before == *name { format!("\"{}\" is its name already.  ", name) } else { format!("\"{}\" is called \"{}\" now.  ", r.before, name) };
    text += &match &r.told {
        Told::Now => String::from("It is told, and shows the same there.\n"),
        Told::Later => String::from("It is offline and hears it when it is back.\n"),
        Told::TooOld(v) => format!("That counts on this machine only: it runs version {}, which cannot be told a name yet.\n", v),
        Told::Locked => String::from("That counts on this machine only: its owner keeps its settings to itself.\n"),
        Told::Not(e) => format!("That counts on this machine, but the worker could not be told ({}).  Tell it again later:  bb rename \"{}\" \"{}\"\n", e, name, name),
    };
    let told = matches!(r.told, Told::Now | Told::Later);
    Ok(Reply::ok(text, j::obj([("ok", Value::Bool(true)), ("id", j::s(&r.worker.id)), ("name", j::s(name)), ("before", j::s(&r.before)), ("told", Value::Bool(told))])))
}

fn init(args: &[String]) -> CmdResult {
    let cli = parse(args, &["--name"], &[], &[], false)?;
    let dir = plat::cwd();
    let (p, created) = ops::init_project(&dir, cli.value("--name"))?;
    let doc = j::obj([("ok", Value::Bool(true)), ("project", j::s(&p.name)), ("id", j::s(&p.id)), ("created", Value::Bool(created)), ("file", j::s(&plat::fs::join(&dir, conf::PROJECT_FILE)))]);
    if !created {
        return Ok(Reply::ok(format!("{} is already a project (\"{}\", {}).\n", dir, p.name, p.id), doc));
    }
    Ok(Reply::ok(
        format!(
            "{} written: this folder is the project \"{}\".\n\n  bb run -- COMMAND          sends its files to a worker and runs COMMAND there\n  bb run --out \"build/**\" -- COMMAND     ... and brings build/ back\n  bb task NAME               runs a task you define in {}\n\nWhat is sent: every file here except what .gitignore and .bbignore leave out.\n",
            conf::PROJECT_FILE,
            p.name,
            conf::PROJECT_FILE
        ),
        doc,
    ))
}

fn relay_cmd(args: &[String]) -> CmdResult {
    let cli = parse(args, &[], &[], &[], false)?;
    let ctx = ctx(&cli)?;
    let s = ctx.relay.stats()?;
    let n = |k: &str| j::u64_of(&s, k);
    let text = format!(
        "relay {} ({}), version {}\n  devices   {}\n  blobs     {} in {} files (limit {})\n  channels  {} holding {}\n  disk      {} free of {}\n",
        ctx.main.relay,
        j::str_of(&s, "relay_id"),
        j::str_of(&s, "version"),
        n("devices"),
        size_text(n("blob_bytes")),
        n("blobs"),
        size_text(n("blob_limit")),
        n("channels"),
        size_text(n("channel_bytes")),
        size_text(n("disk_free")),
        size_text(n("disk_total"))
    );
    Ok(Reply::ok(text, s))
}

rt::main!(main_cmd());
