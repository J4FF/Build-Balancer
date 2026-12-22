// each -- one command on every system: what buildbalancer.ini says per system, and a run on
// several machines at once
//
//   commands(ini, ..)       the commands a task has per system (run.windows, sh.linux ...)
//   setups(ini, ..)         what the project needs per system: its [setup]
//   needs(project, ..)      what a worker must have, with the systems there is a command for
//   suit(spec, .., worker)  a job's command and setup as they are for that worker's system
//   plan(.., views)         which machine takes the run on each system, and which system none
//   send(..)                submit one job to each of them
//   table(docs, absent)     how it went, one line per machine, the failures below
//
// `bb run --each os`, `bb task NAME --each os`, `each = os` in a task, the app and the MCP
// tools send the same way: one job per machine, each naming its worker, all of them carrying
// the run's id (JobRec::batch) and what no machine was there for (JobRec::absent) -- so
// whoever looks later (`bb wait`, the app) sees the run as a whole.
//
// The outputs of such a run have the same paths on every machine.  They do not go into the
// project's folder, where the last one would win, but into a folder per system (or machine)
// below bb-out/, which neither git nor a later run takes for a part of the project.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use base::Ini;
use bb_core::j::{self, Value};
use bb_core::proto::{self, JobSpec, Setup};
use bb_core::util::dur_text;

use crate::conf::{split_args, Absent, Ctx, JobRec, Project};
use crate::fleet::{self, Needs, WorkerView};
use crate::jobs::{self, Request};

/// the systems a worker can run, as it names itself
pub const SYSTEMS: [&str; 3] = ["windows", "linux", "macos"];

/// a run on one machine of each system, and one on every machine that fits
pub const OS: &str = "os";
pub const WORKER: &str = "worker";

/// the folder below the project's that the outputs of such a run go to
pub const OUT_DIR: &str = "bb-out";

/// a task's command for one system (neither argv nor script: it has none there)
#[derive(Clone, Debug, Default)]
pub struct SystemCommand {
    pub os: String,
    pub argv: Vec<String>,
    pub script: String,
    pub shell: String,
}

impl SystemCommand {
    fn none(&self) -> bool {
        self.argv.is_empty() && self.script.is_empty()
    }
}

/// which run a job belongs to
#[derive(Clone, Debug, Default)]
pub struct Batch {
    pub id: String,
    /// OS or WORKER
    pub each: String,
    /// the folder of this job's outputs
    pub fetch_to: String,
    pub no_fetch: bool,
    /// the systems and machines the run has no job for
    pub absent: Vec<Absent>,
}

/// "os" or "worker", as an option, a task or a tool's argument says it ("": neither)
pub fn mode(text: &str) -> Result<&'static str, String> {
    match text.trim() {
        "" => Ok(""),
        t if t.eq_ignore_ascii_case(OS) => Ok(OS),
        t if t.eq_ignore_ascii_case(WORKER) => Ok(WORKER),
        t => Err(format!("each: \"{}\" is neither os (one machine of each system) nor worker (every machine that fits)", t)),
    }
}

/// `KEY.SYSTEM` of a section where it is there (also when it is empty: nothing for that
/// system), else `KEY`
fn own<'a>(ini: &'a Ini, sec: &str, key: &str, os: &str) -> &'a str {
    ini.get(sec, &format!("{}.{}", key, os)).or_else(|| ini.get(sec, key)).unwrap_or("").trim()
}

/// Err: a key like `run.mac`, whose system no worker names itself
fn check_systems(ini: &Ini, sec: &str, keys: &[&str]) -> Result<(), String> {
    for (k, _) in ini.section(sec) {
        if let Some((key, os)) = k.split_once('.')
            && keys.iter().any(|x| x.eq_ignore_ascii_case(key))
            && !SYSTEMS.iter().any(|s| s.eq_ignore_ascii_case(os))
        {
            return Err(format!("[{}] {}: the systems are {}", sec, k, SYSTEMS.join(", ")));
        }
    }
    Ok(())
}

/// The commands a task has of its own per system: run.SYSTEM or sh.SYSTEM stands there in
/// place of both `run` and `sh`, shell.SYSTEM in place of `shell`.
pub fn commands(ini: &Ini, sec: &str) -> Result<Vec<SystemCommand>, String> {
    check_systems(ini, sec, &["run", "sh", "shell"])?;
    let has = |key: &str, os: &str| ini.get(sec, &format!("{}.{}", key, os)).is_some();
    Ok(SYSTEMS
        .iter()
        .filter(|os| ["run", "sh", "shell"].iter().any(|k| has(k, os)))
        .map(|os| {
            // (one of the two is named for this system: the general other one is not meant there)
            let of = |key: &str| if has("run", os) || has("sh", os) { ini.get(sec, &format!("{}.{}", key, os)).unwrap_or("").trim() } else { ini.get(sec, key).unwrap_or("").trim() };
            let (script, shell) = (String::from(of("sh")), own(ini, sec, "shell", os));
            SystemCommand { os: String::from(*os), argv: split_args(of("run")), shell: String::from(if script.is_empty() { "" } else if shell.is_empty() { "default" } else { shell }), script }
        })
        .collect())
}

/// What the project needs on each system, by its [setup] section (none: nothing there).
pub fn setups(ini: &Ini) -> Result<Vec<(String, Setup)>, String> {
    const SEC: &str = "setup";
    check_systems(ini, SEC, &["sh", "shell", "check"])?;
    let entries = ini.section(SEC);
    if let Some((k, _)) = entries.iter().find(|(k, _)| k.eq_ignore_ascii_case("run") || k.to_ascii_lowercase().starts_with("run.")) {
        return Err(format!("[setup] {}: a setup is a script: sh = SCRIPT (sh.windows, sh.linux, sh.macos)", k));
    }
    let limit = ini.get(SEC, "timeout").unwrap_or("").trim();
    let timeout = if limit.is_empty() { 0 } else { bb_core::util::dur_parse(limit).ok_or_else(|| format!("[setup] timeout = {}: a duration like 10m or 1h", limit))? };
    let list: Vec<(String, Setup)> = SYSTEMS
        .iter()
        .map(|os| {
            let shell = own(ini, SEC, "shell", os);
            (String::from(*os), Setup { shell: String::from(if shell.is_empty() { "default" } else { shell }), script: String::from(own(ini, SEC, "sh", os)), check: String::from(own(ini, SEC, "check", os)), timeout })
        })
        .filter(|(_, s)| !s.script.is_empty())
        .collect();
    if list.is_empty() && !entries.is_empty() {
        return Err(String::from("[setup] needs  sh = SCRIPT  (or sh.windows, sh.linux, sh.macos)"));
    }
    Ok(list)
}

/// the system a worker runs, by its last report or its pairing
pub fn system_of(v: &WorkerView) -> &str {
    v.status.as_ref().map(|s| s.os.as_str()).filter(|os| !os.is_empty()).unwrap_or(&v.paired.os)
}

/// The needs of a command: what `text` names, the systems there is a command for (`general`:
/// one for all of them), and those the project sets itself up on (a tool that is not there
/// yet is no reason against one).
pub fn needs(project: Option<&Project>, text: &str, general: bool, systems: &[SystemCommand]) -> Result<Needs, String> {
    let mut n = Needs::parse(text)?;
    if systems.iter().any(|c| c.none()) || !general && !systems.is_empty() {
        n.commands = SYSTEMS.iter().filter(|os| systems.iter().find(|c| c.os == **os).map_or(general, |c| !c.none())).map(|os| String::from(*os)).collect();
    }
    n.setup = project.map(|p| p.setup.iter().map(|(os, _)| os.clone()).collect()).unwrap_or_default();
    Ok(n)
}

/// Make a job the one for this worker: the command its system has in the task, and what the
/// project needs there -> a word on what that worker cannot do of it.  (For every worker a
/// job could go to anew: what it says depends on the system.)
pub fn suit(spec: &mut JobSpec, project: Option<&Project>, systems: &[SystemCommand], v: &WorkerView) -> Result<Option<String>, String> {
    let os = system_of(v);
    if let Some(c) = systems.iter().find(|c| c.os == os) {
        (spec.argv, spec.script, spec.shell) = (c.argv.clone(), c.script.clone(), c.shell.clone());
    }
    let none = spec.argv.is_empty() && spec.script.is_empty();
    if none && !systems.is_empty() {
        return Err(format!("{} runs {}, and the task has no command for that system", v.paired.name, if os.is_empty() { "an unknown system" } else { os }));
    }
    spec.setup = Setup::default();
    if none {
        return Ok(None); // a sync without a command
    }
    if let Some((_, s)) = project.and_then(|p| p.setup.iter().find(|(o, _)| o == os)) {
        spec.setup = s.clone();
        if let Some(st) = v.status.as_ref().filter(|st| !st.knows_setup()) {
            return Ok(Some(format!("{} runs version {}, which does not know the project's [setup]: the job runs there without it (bb update -w {} brings it up to date)", v.paired.name, st.version, v.paired.name)));
        }
    }
    Ok(None)
}

/// one machine of a run -- or a system, or a machine, that has no part in it
#[derive(Clone, Debug, Default)]
struct Part {
    system: String,
    worker_id: String,
    /// why there is no job
    absent: Option<Absent>,
}

/// Who takes the run: one machine of each system in the fleet, the least busy one that fits,
/// or every machine that fits.  Systems and machines without a part say why.
fn plan(each: &str, project: Option<&Project>, req: &Request, views: &[WorkerView]) -> Result<Vec<Part>, String> {
    // (one that was removed at the relay is no machine of the fleet any more)
    let there: Vec<&WorkerView> = views.iter().filter(|v| v.admitted).collect();
    if there.is_empty() {
        return Err(String::from("no worker is paired yet: run `bb pair` and follow what it prints"));
    }
    let n = req.all_needs(project)?;
    let no = |system: &str, worker: &str, why: String, missing: bool| Part { system: String::from(system), worker_id: String::new(), absent: Some(Absent { system: String::from(system), worker: String::from(worker), why, missing }) };
    let mut parts = Vec::new();
    if each == WORKER {
        for v in &there {
            let os = system_of(v);
            parts.push(match fleet::why_not(v, &n, req.cpu, req.ram) {
                None => Part { system: String::from(os), worker_id: v.paired.id.clone(), absent: None },
                Some(why) => no(os, &v.paired.name, why, false),
            });
        }
    } else {
        let mut systems: Vec<&str> = SYSTEMS.to_vec();
        for v in &there {
            if !system_of(v).is_empty() && !systems.contains(&system_of(v)) {
                systems.push(system_of(v));
            }
        }
        for os in systems {
            let of: Vec<WorkerView> = there.iter().filter(|v| system_of(v) == os).map(|v| (*v).clone()).collect();
            // (needs that name a system: the others are not asked for)
            if of.is_empty() || !n.os.is_empty() && n.os != os {
                continue;
            }
            if !n.commands.is_empty() && !n.commands.iter().any(|c| c == os) {
                parts.push(no(os, "", String::from("the task has no command for this system"), false));
                continue;
            }
            parts.push(match fleet::pick(&of, "", &n, req.cpu, req.ram) {
                Ok(v) => Part { system: String::from(os), worker_id: v.paired.id.clone(), absent: None },
                Err(_) => {
                    let why: Vec<String> = of.iter().map(|v| format!("{} {}", v.paired.name, fleet::why_not(v, &n, req.cpu, req.ram).unwrap_or_default())).collect();
                    no(os, "", format!("no machine for it: {}", why.join("; ")), true)
                }
            });
        }
    }
    if parts.iter().all(|p| p.absent.is_some()) {
        let why: Vec<String> = parts.iter().filter_map(|p| p.absent.as_ref()).map(|a| format!("{}: {}", if a.worker.is_empty() { &a.system } else { &a.worker }, a.why)).collect();
        return Err(if why.is_empty() { format!("no machine in the fleet runs {}", n.os) } else { format!("no machine can take this: {}", why.join("; ")) });
    }
    Ok(parts)
}

/// The folder the outputs of a run go to, one folder in it for each of its jobs: `to`, or
/// bb-out in the project's.
fn out_dir(project: Option<&Project>, to: Option<&str>) -> String {
    if let Some(d) = to {
        return bb_core::util::abs_path(d);
    }
    let dir = plat::fs::join(&project.map_or_else(plat::cwd, |p| p.dir.clone()), OUT_DIR);
    // (its own word that nothing in it belongs to the project: git and bb read these)
    for name in [".gitignore", ".bbignore"] {
        let p = plat::fs::join(&dir, name);
        if plat::file_exists(&p) == 0 {
            bb_core::util::put_file(&p, b"# outputs of `bb run --each`, a folder per system\n*\n");
        }
    }
    dir
}

/// Send a run: one job to each machine of the plan -> their records.  What has no part in it
/// is in every record (JobRec::absent), also a machine that could not be sent its job.
#[allow(clippy::too_many_arguments)]
pub fn send(ctx: &Ctx, project: Option<&Project>, req: &Request, each: &str, to: Option<&str>, no_fetch: bool, views: &mut [WorkerView], say: &mut dyn FnMut(&str)) -> Result<Vec<JobRec>, String> {
    let parts = plan(each, project, req, views)?;
    let mut absent: Vec<Absent> = parts.iter().filter_map(|p| p.absent.clone()).collect();
    for a in &absent {
        say(&format!("note: {}: {}", if a.worker.is_empty() { &a.system } else { &a.worker }, a.why));
    }
    let on = |os: &str| parts.iter().any(|p| p.absent.is_none() && (p.system == "windows") == (os == "windows"));
    if req.shell == "default" && req.systems.is_empty() && on("windows") && on("") {
        say("note: the script runs in cmd on Windows and in sh elsewhere; one shell for all: --shell bash, or a task with sh.windows = ...");
    }
    let dir = if req.outputs.is_empty() { String::new() } else { out_dir(project, to) };
    let id = bb_core::util::new_id("b");
    let mut taken: Vec<String> = Vec::new();
    let mut recs: Vec<JobRec> = Vec::new();
    let mut failed = String::new();
    for p in parts.iter().filter(|p| p.absent.is_none()) {
        let name = views.iter().find(|v| v.paired.id == p.worker_id).map(|v| v.paired.name.clone()).unwrap_or_default();
        let mut folder = if each == WORKER { bb_core::util::slug(&name) } else { p.system.clone() };
        if folder.is_empty() || taken.contains(&folder) {
            folder = p.worker_id.clone();
        }
        taken.push(folder.clone());
        let mut one = req.clone();
        one.worker = p.worker_id.clone();
        one.batch = Batch { id: id.clone(), each: String::from(each), fetch_to: if dir.is_empty() { String::new() } else { plat::fs::join(&dir, &folder) }, no_fetch, absent: absent.clone() };
        // (the project is sent once: what the first said of that is said)
        let first = recs.is_empty();
        match jobs::submit(ctx, project, &one, views, &mut |m| if first || m.starts_with("note:") && !m.contains("special files") { say(m) }) {
            Ok(r) => {
                say(&format!("{} -> {} as {}", p.system, r.worker, r.id));
                recs.push(r);
            }
            Err(e) => {
                say(&format!("{}: {}", name, e));
                absent.push(Absent { system: p.system.clone(), worker: name, why: format!("not sent: {}", e), missing: true });
                failed = e;
            }
        }
    }
    if recs.is_empty() {
        return Err(failed);
    }
    if !failed.is_empty() {
        // the records of those that were sent before it do not know of it yet
        for r in recs.iter_mut() {
            // (whoever follows the job meanwhile -- the app -- writes its record as well)
            let end = bb_core::util::tick_ms() + 3000;
            let mut _lock = plat::FileLock::acquire(&ctx.job_path(&r.id, "lock"));
            while _lock.is_none() && bb_core::util::tick_ms() < end {
                plat::sleep_ms(50);
                _lock = plat::FileLock::acquire(&ctx.job_path(&r.id, "lock"));
            }
            if let Some(now) = ctx.load_job(&r.id) {
                *r = now;
            }
            r.absent = absent.clone();
            ctx.save_job(r);
        }
    }
    Ok(recs)
}

/// what the runs of these jobs had no job for, each once
pub fn absent(recs: &[JobRec]) -> Vec<Absent> {
    let mut seen: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    for r in recs.iter().filter(|r| !r.batch.is_empty()) {
        if !seen.contains(&r.batch.as_str()) {
            seen.push(&r.batch);
            out.extend(r.absent.iter().cloned());
        }
    }
    out
}

/// Where the outputs of a job go when a command names the folder `to` only now (bb wait --to):
/// for one of a run, the folder of its system in there.
pub fn fetch_to(rec: &JobRec, to: Option<&str>) -> Option<String> {
    let own = (!rec.fetch_to.is_empty()).then(|| rec.fetch_to.clone());
    match (to, &own) {
        (Some(d), Some(o)) if !rec.each.is_empty() => Some(plat::fs::join(&bb_core::util::abs_path(d), o.rsplit(['/', '\\']).next().unwrap_or(""))),
        (Some(d), _) => Some(String::from(d)),
        (None, _) => own,
    }
}

/// how a job is called in front of its output: by its task, and in a run on several machines
/// by the system (or the machine)
pub fn name(rec: &JobRec, recs: &[JobRec]) -> String {
    let place = if rec.each == OS && !rec.system.is_empty() { &rec.system } else { &rec.worker };
    if rec.label.is_empty() {
        // (nobody has it yet: shared.rs)
        if place.is_empty() { rec.id.clone() } else { place.clone() }
    } else if rec.each.is_empty() {
        rec.label.clone()
    } else if recs.iter().all(|r| r.label == rec.label) {
        place.clone()
    } else {
        format!("{} {}", rec.label, place)
    }
}

pub fn absent_json(list: &[Absent]) -> Value {
    Value::Array(list.iter().map(|a| j::obj([("system", j::s(&a.system)), ("worker", if a.worker.is_empty() { Value::Null } else { j::s(&a.worker) }), ("why", j::s(&a.why)), ("missing", Value::Bool(a.missing))])).collect())
}

/// the lines of a job's output the table shows of a failure
const TAIL: usize = 12;

/// How several jobs went, for people: a line for each (docs: jobs::job_json) and for what has
/// none, then for each that went wrong why, with the end of its output.
pub fn table(docs: &[Value], absent: &[Absent]) -> String {
    let labels: Vec<&str> = docs.iter().map(|d| j::str_of(d, "task")).collect();
    let tasks = labels.iter().any(|l| *l != labels[0]);
    let mut rows: Vec<Vec<String>> = alloc::vec![["TASK", "SYSTEM", "MACHINE", "STATE", "EXIT", "TIME", "JOB"].map(String::from).to_vec()];
    let time = |d: &Value| if j::bool_of(d, "finished") { dur_text(j::u64_of(d, "duration_ms")) } else { String::from("-") };
    for d in docs {
        let exit = d.get("exit_code").and_then(Value::as_i64).filter(|c| *c >= 0).map_or(String::from("-"), |c| format!("{}", c));
        rows.push(alloc::vec![String::from(j::str_of(d, "task")), String::from(j::str_of(d, "system")), String::from(match j::str_of(d, "worker") {
            "" => "-",
            w => w,
        }), String::from(j::str_of(d, "state")), exit, time(d), String::from(j::str_of(d, "job"))]);
    }
    for a in absent {
        let dash = || String::from("-");
        rows.push(alloc::vec![dash(), a.system.clone(), if a.worker.is_empty() { dash() } else { a.worker.clone() }, String::from(if a.missing { "not run" } else { "left out" }), dash(), dash(), a.why.clone()]);
    }
    if !tasks {
        for r in rows.iter_mut() {
            r.remove(0);
        }
    }
    let last = rows[0].len() - 1;
    let width: Vec<usize> = (0..last).map(|i| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0)).collect();
    let mut t = String::new();
    for r in &rows {
        for (i, c) in r[..last].iter().enumerate() {
            t += c;
            t.extend(core::iter::repeat_n(' ', width[i] - c.chars().count() + 2));
        }
        t += &r[last];
        t.push('\n');
    }
    for d in docs.iter().filter(|d| j::bool_of(d, "finished") && !j::bool_of(d, "ok")) {
        let (job, error) = (j::str_of(d, "job"), j::str_of(d, "error"));
        let place = if j::str_of(d, "system").is_empty() { String::new() } else { format!(" ({})", j::str_of(d, "system")) };
        let on = Some(j::str_of(d, "worker")).filter(|w| !w.is_empty()).map_or(String::new(), |w| format!(" on {}", w));
        t += &format!("\n{}{}{}: {}{}\n", if tasks { format!("{} ", j::str_of(d, "task")) } else { String::new() }, j::str_of(d, "state"), on, if error.is_empty() { format!("exit code {}", d.get("exit_code").and_then(Value::as_i64).unwrap_or(-1)) } else { String::from(error) }, place);
        let lines: Vec<&str> = j::str_of(d, "log_tail").lines().collect();
        if !lines.is_empty() {
            for l in &lines[lines.len().saturating_sub(TAIL)..] {
                t += &format!("  | {}\n", l);
            }
            t += &format!("  all of it: bb logs {}\n", job);
        }
    }
    for d in docs.iter().filter(|d| j::bool_of(d, "ok") && !j::str_of(d, "error").is_empty()) {
        t += &format!("\n{} on {}: {}\n", j::str_of(d, "job"), j::str_of(d, "worker"), j::str_of(d, "error"));
    }
    let brought: Vec<(&Value, &str)> = docs.iter().filter_map(|d| Some((d, d.get("outputs")?))).map(|(d, o)| (o, j::str_of(d, "job"))).collect();
    for (o, job) in brought {
        let files = j::u64_of(o, "files");
        if o.get("patterns").and_then(Value::as_array).is_none_or(|p| p.is_empty()) || files == 0 {
            continue;
        }
        let at = j::str_of(o, "fetched_to");
        t += &format!("\noutputs of {}: {} files, {} {}", job, files, bb_core::util::size_text(j::u64_of(o, "bytes")), if at.is_empty() { format!("not fetched yet (bb fetch {})", job) } else { format!("-> {}", at) });
    }
    if !t.ends_with('\n') {
        t.push('\n');
    }
    t
}

/// how a job of a run stands, for the app and the tools: whether all of the run is over, and
/// whether all of it went well
pub fn verdict(recs: &[JobRec], absent: &[Absent]) -> (bool, bool) {
    let over = recs.iter().all(|r| proto::is_final(&r.state));
    (over, over && recs.iter().all(|r| r.state == proto::ST_DONE) && !absent.iter().any(|a| a.missing))
}
