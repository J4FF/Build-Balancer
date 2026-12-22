// conf -- what the main machine keeps, and a project's settings
//
// In the user's config folder (Windows %APPDATA%\buildbalancer, Linux ~/.config/buildbalancer;
// --config DIR or the variable BB_CONFIG names another):
//
//   main.json          this machine's identity: relay, token, secret key, the fleet's data key
//   workers.json       the paired workers with their public keys, and what each is called here
//   jobs/<id>.json     a job's record;  jobs/<id>.log  its output  (jobs.cache, jobs.json: records.rs)
//   notify.json        what the person here is told, and their phone's address (notify.rs)
//   projects/<id>/known   what the last scan of a project hashed (so unchanged files are not read again)
//
// In a project, one file -- buildbalancer.ini in its root:
//
//   [project]  name, id (made by `bb init`: it names the project's workspace on every worker)
//   [sync]     gitignore = true | false, git = false | true, exclude = ..., include = ...
//   [setup]    sh = SCRIPT LINE that brings what the jobs need, run once on every worker before
//              the first one there; shell, check, timeout
//   [task.NAME]  run = COMMAND ARGS   or   sh = SCRIPT LINE
//                needs, worker, each, cpu, ram, timeout, outputs, slot, cwd, env
//   (run, sh, shell and check also per system, in place of the general one: sh.windows)
//
// Patterns for many files belong into .bbignore (the syntax of .gitignore).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use agent_core::record;
use base::Ini;
use bb_core::client::Relay;
use bb_core::crypt::{DataKey, Keys};
use bb_core::proto::{self, EnvVar, Setup, TreeRef};
use bb_core::util::below;

use crate::each::{self, SystemCommand};
use crate::records::JobList;

pub const PROJECT_FILE: &str = "buildbalancer.ini";

record! {
    pub struct MainConfig {
        pub id: String,
        pub name: String,
        pub relay: String,
        pub relay_fp: String,
        pub relay_id: String,
        pub token: String,
        /// this machine's X25519 secret (hex)
        pub secret: String,
        /// the fleet's data key (hex)
        pub data_key: String,
    }
}

record! {
    pub struct PairedWorker {
        pub id: String,
        /// what it is called here, whatever it calls itself (bb_core::names)
        pub name: String,
        /// the names it had here before, the newest first (rename::NAMES_KEPT): whoever still
        /// uses one is told the new one
        pub before: Vec<String>,
        /// its X25519 public key (hex)
        pub public: String,
        pub os: String,
        pub arch: String,
        pub host: String,
        pub added: i64,
    }
}

record! {
    pub struct WorkersFile {
        pub workers: Vec<PairedWorker>,
    }
}

record! {
    /// a system, or a machine, that has no job in a run on several (each.rs)
    pub struct Absent {
        pub system: String,
        /// "": none of that system's machines
        pub worker: String,
        pub why: String,
        /// it should have had one: the run did not succeed everywhere
        pub missing: bool,
    }
}

record! {
    /// what the main machine knows of a job
    pub struct JobRec {
        pub id: String,
        pub worker_id: String,
        pub worker: String,
        /// the system that worker runs
        pub system: String,
        /// a job of a run on several machines (each.rs): the run's id, "os" or "worker", and
        /// what the run has no job for ("" and none: a job by itself)
        pub batch: String,
        pub each: String,
        pub absent: Vec<Absent>,
        pub project_id: String,
        pub project: String,
        /// the project's folder on this machine (outputs come back into it)
        pub project_dir: String,
        pub slot: String,
        pub label: String,
        /// someone wants to be told when it ended (bb run --notify, started in the app)
        pub notify: bool,
        pub command: String,
        pub outputs: Vec<String>,
        pub state: String,
        pub detail: String,
        /// the number of the last event read from the job's channel
        pub after: u64,
        pub created: i64,
        pub started: i64,
        pub ended: i64,
        pub exit: i64,
        pub error: String,
        pub duration_ms: u64,
        pub peak_ram: u64,
        pub sync_files: u64,
        pub sync_bytes: u64,
        pub artifacts: TreeRef,
        /// they lie at the worker, or did when the job ended (Done::near)
        pub near: bool,
        /// what `bb run` said of the outputs, for whoever waits for the job later: leave them
        /// at the relay (--no-fetch), or write them to this folder (--to; "": the project)
        pub no_fetch: bool,
        pub fetch_to: String,
        /// the outputs were written to this folder ("" = not fetched yet)
        pub fetched_to: String,
        pub fetched_files: u64,
        pub log_bytes: u64,
        /// The workers it was offered to, their ids and names: the first with room for it runs
        /// it, and until one has it `worker_id` is empty (shared.rs).  Empty: sent to one.
        pub offered: Vec<String>,
        pub offered_names: Vec<String>,
        /// ... those of them it may not have reached (the relay did not answer)
        pub unsure: Vec<String>,
        /// when the relay was last asked who has it
        pub looked: i64,
        /// it goes before the jobs that are not urgent
        pub urgent: bool,
    }
}

/// the config folder of this run
pub fn config_dir(cli_value: Option<&str>) -> String {
    if let Some(d) = cli_value.map(String::from).or_else(|| plat::env("BB_CONFIG")).filter(|d| !d.is_empty()) {
        return bb_core::util::abs_path(&d);
    }
    let base = plat::config_dir().unwrap_or_else(|| String::from("."));
    below(&base, "buildbalancer")
}

/// A settings file of the main machine that is there but cannot be read -> what to say: an
/// unreadable list is not an empty one, and settings that do not open are no machine that
/// was never set up.
pub fn read_problem(dir: &str) -> Option<String> {
    ["main.json", "workers.json"].iter().find_map(|f| bb_core::util::unreadable(&plat::fs::join(dir, f)))
}

/// What to say where `bb` finds no settings of a main machine.  Typed on a machine that lends
/// its power, the command belongs on the other one: "set it up with bb setup" would send its
/// owner the wrong way.
fn no_main() -> String {
    match lends_to() {
        Some(main) => format!(
            "this machine lends its power, it is not the main machine.  Run this command on the main machine{}; here the program is bb-worker (bb-worker status, bb-worker --help)",
            if main.is_empty() { String::new() } else { format!(", \"{}\"", main) }
        ),
        None => String::from(
            "this machine is not set up as the main machine yet.  Start bb-relay on a machine every device can reach; it prints the line to run here:  bb setup RELAY KEY\n(A machine that is to lend its power needs none of this: run `bb pair` on the main machine, it prints the line for the other one.)",
        ),
    }
}

/// whether a worker is paired here -> the main machine's name ("": its settings are another
/// user's, only its service is seen)
fn lends_to() -> Option<String> {
    let unit = bb_exec::svc::unit(bb_exec::svc::WORKER_SERVICE);
    let mut dirs: Vec<String> = plat::data_dir().map(|d| bb_core::util::below(&d, "buildbalancer/worker")).into_iter().collect();
    dirs.extend(unit.as_ref().map(|u| u.data.clone()));
    if cfg!(target_os = "linux") {
        dirs.push(String::from("/var/lib/buildbalancer/worker"));
    }
    let name = |d: &String| plat::read_file(&plat::fs::join(d, "worker.json")).and_then(|b| bb_core::j::parse(&b)).and_then(|v| v.get("main_name").and_then(|n| n.as_str()).map(String::from));
    dirs.iter().find_map(name).or(unit.map(|_| String::new()))
}

/// everything a command needs to talk to the fleet
pub struct Ctx {
    pub dir: String,
    pub main: MainConfig,
    pub keys: Keys,
    pub data: DataKey,
    pub relay: Relay,
    pub workers: Vec<PairedWorker>,
}

impl Ctx {
    pub fn load(dir: &str) -> Result<Ctx, String> {
        if let Some(why) = read_problem(dir) {
            return Err(why);
        }
        let main = bb_core::j::load::<MainConfig>(&plat::fs::join(dir, "main.json")).filter(|m| !m.id.is_empty()).ok_or_else(no_main)?;
        let keys = Keys::from_hex(&main.secret).ok_or("main.json: the secret key is damaged")?;
        let data = DataKey::new(&bb_core::crypt::key32(&main.data_key).ok_or("main.json: the data key is damaged")?);
        let relay = Relay::open(&main.relay, &main.relay_fp, &main.id, &main.token)?;
        let workers = bb_core::j::load::<WorkersFile>(&plat::fs::join(dir, "workers.json")).unwrap_or_default().workers;
        Ok(Ctx { dir: String::from(dir), main, keys, data, relay, workers })
    }

    /// Change the list of paired workers.  Another bb or the app may have changed it since this
    /// one read it, so `change` works on the list as the file holds it now, under a lock, and
    /// only a list that was written counts.
    pub fn update_workers(&mut self, change: &mut dyn FnMut(&mut Vec<PairedWorker>)) -> Result<(), String> {
        let path = plat::fs::join(&self.dir, "workers.json");
        let lock_path = plat::fs::join(&self.dir, "workers.lock");
        let mut lock = plat::FileLock::acquire(&lock_path);
        for _ in 0..100 {
            if lock.is_some() {
                break;
            }
            plat::sleep_ms(50);
            lock = plat::FileLock::acquire(&lock_path);
        }
        let _lock = lock.ok_or_else(|| format!("{} is held by another program for too long", lock_path))?;
        let mut list = match plat::file_exists(&path) {
            0 => Vec::new(),
            // a list that cannot be read is not replaced by an empty one
            _ => bb_core::j::load::<WorkersFile>(&path).ok_or_else(|| format!("{} cannot be read; repair or remove it", path))?.workers,
        };
        change(&mut list);
        if !bb_core::j::save(&path, &WorkersFile { workers: list.clone() }) {
            return Err(format!("{} cannot be written", path));
        }
        self.workers = list;
        Ok(())
    }

    /// the key shared with a worker
    pub fn pair_key(&self, w: &PairedWorker) -> Option<[u8; 32]> {
        bb_core::crypt::pair_key(&self.keys, &bb_core::crypt::key32(&w.public)?)
    }

    /// a paired worker by name or id (names compare without case)
    pub fn worker(&self, name: &str) -> Result<&PairedWorker, String> {
        self.workers.iter().find(|w| w.called(name)).ok_or_else(|| if self.workers.is_empty() { String::from("no worker is paired yet: bb pair") } else { crate::rename::unknown(self.workers.iter(), name) })
    }

    pub fn jobs_dir(&self) -> String {
        plat::fs::join(&self.dir, "jobs")
    }

    pub fn job_path(&self, id: &str, ext: &str) -> String {
        plat::fs::join(&self.jobs_dir(), &format!("{}.{}", id, ext))
    }

    pub fn save_job(&self, r: &JobRec) -> bool {
        bb_core::j::file_text(r).is_some_and(|text| bb_core::util::put_file(&self.job_path(&r.id, "json"), text.as_bytes()))
    }

    pub fn load_job(&self, id: &str) -> Option<JobRec> {
        crate::records::load(&self.dir, id).map(|r| self.named(r))
    }

    /// A record with its worker's name of today: one that was renamed since is found by that.
    pub fn named(&self, mut r: JobRec) -> JobRec {
        if let Some(w) = self.workers.iter().find(|w| w.id == r.worker_id) {
            r.worker = w.name.clone();
        }
        if r.open() {
            for (id, name) in r.offered.iter().zip(r.offered_names.iter_mut()) {
                if let Some(w) = self.workers.iter().find(|w| w.id == *id) {
                    *name = w.name.clone();
                }
            }
            if r.state == proto::ST_QUEUED {
                r.detail = crate::shared::waits_text(&r.offered_names);
            }
        }
        r
    }

    /// Remove a job's files.
    pub fn forget_job(&self, id: &str) {
        for ext in ["json", "log", "lock"] {
            plat::delete(&self.job_path(id, ext));
        }
    }

    /// Every job record, newest first.  (Where a few are enough, records::pick and JobList read
    /// only those.)
    pub fn jobs(&self) -> Vec<JobRec> {
        let list = JobList::load(&self.dir, None);
        list.rows.iter().filter_map(|r| list.record(r)).map(|r| self.named(r)).collect()
    }

    /// A job by its id, the start of its id, or "last" for the newest.
    pub fn find_job(&self, name: &str) -> Result<JobRec, String> {
        if let Some(r) = self.load_job(name) {
            return Ok(r);
        }
        if name == "last" {
            let list = JobList::load(&self.dir, None);
            return list.rows.iter().find_map(|r| list.record(r)).map(|r| self.named(r)).ok_or_else(|| String::from("there is no job yet"));
        }
        // (the files' names say it: no record is opened but the one meant)
        let files = bb_exec::dir::files(&self.jobs_dir(), ".json").unwrap_or_default();
        let hits: Vec<&str> = files.iter().filter_map(|f| f.name.strip_suffix(".json")).filter(|id| id.starts_with(name) || id.trim_start_matches("j-").starts_with(name)).collect();
        match hits.as_slice() {
            [] => Err(format!("no job \"{}\" (bb jobs lists them)", name)),
            [id] => self.load_job(id).ok_or_else(|| format!("{} cannot be read", self.job_path(id, "json"))),
            _ => Err(format!("\"{}\" fits {} jobs: {}{}", name, hits.len(), hits[..hits.len().min(10)].join(", "), if hits.len() > 10 { " ..." } else { "" })),
        }
    }
}

/// a task of a project file
#[derive(Clone, Debug, Default)]
pub struct Task {
    pub name: String,
    pub argv: Vec<String>,
    pub script: String,
    pub shell: String,
    /// the commands it has of its own per system (each::commands)
    pub systems: Vec<SystemCommand>,
    pub needs: String,
    pub worker: String,
    /// it runs on several machines: each::OS or each::WORKER ("": on one)
    pub each: &'static str,
    pub cpu: u32,
    pub ram: u64,
    pub timeout: u64,
    pub outputs: Vec<String>,
    pub slot: String,
    pub cwd: String,
    pub env: Vec<EnvVar>,
    pub urgent: bool,
}

/// a project: its folder and what buildbalancer.ini says
#[derive(Clone, Debug, Default)]
pub struct Project {
    pub dir: String,
    pub id: String,
    pub name: String,
    pub sync: bb_sync::Options,
    /// what it needs on a worker, per system ([setup]; each::setups)
    pub setup: Vec<(String, Setup)>,
    pub tasks: Vec<Task>,
}

/// a command line as one text -> its words; "double quotes" keep blanks together
pub fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut any) = (false, false);
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(core::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

/// a list in one settings value: parts between ';', or between blanks when there is no ';'
pub fn split_list(s: &str) -> Vec<String> {
    let parts: Vec<&str> = if s.contains(';') { s.split(';').collect() } else { s.split_whitespace().collect() };
    parts.iter().map(|p| String::from(p.trim())).filter(|p| !p.is_empty()).collect()
}

/// "NAME=value" pairs
pub fn parse_env(items: &[String]) -> Result<Vec<EnvVar>, String> {
    items.iter().map(|e| e.split_once('=').filter(|(k, _)| !k.trim().is_empty()).map(|(k, v)| EnvVar { name: String::from(k.trim()), value: String::from(v) }).ok_or_else(|| format!("\"{}\": a variable is NAME=value", e))).collect()
}

impl Project {
    /// the project whose folder is `start` or lies above it
    pub fn find(start: &str) -> Option<Project> {
        let mut dir = String::from(start);
        loop {
            if plat::file_exists(&plat::fs::join(&dir, PROJECT_FILE)) == 1 {
                return Project::load(&dir).ok();
            }
            let parent = String::from(plat::fs::parent(&dir));
            if parent.is_empty() || parent == dir {
                return None;
            }
            dir = parent;
        }
    }

    pub fn load(dir: &str) -> Result<Project, String> {
        let path = plat::fs::join(dir, PROJECT_FILE);
        let ini = Ini::load_checked(&path).ok_or_else(|| format!("{} cannot be read", path))?;
        let id = String::from(ini.get("project", "id").unwrap_or(""));
        if !bb_core::util::id_ok(&id) {
            return Err(format!("{}: [project] id is missing or not an id; `bb init` writes one", path));
        }
        let name = ini.get("project", "name").map(String::from).filter(|n| !n.is_empty()).unwrap_or_else(|| id.clone());
        let flag = |key: &str, def: bool| ini.get_int("sync", key, def as i64) != 0;
        let sync = bb_sync::Options {
            gitignore: flag("gitignore", true),
            git_dir: flag("git", false),
            exclude: split_list(ini.get("sync", "exclude").unwrap_or("")),
            include: split_list(ini.get("sync", "include").unwrap_or("")),
        };
        let mut tasks = Vec::new();
        for sec in ini.sections() {
            let Some(tname) = sec.strip_prefix("task.").or_else(|| sec.strip_prefix("Task.")) else { continue };
            let get = |k: &str| ini.get(sec, k).unwrap_or("").trim();
            let t = Task {
                name: String::from(tname),
                argv: split_args(get("run")),
                script: String::from(get("sh")),
                shell: String::from(get("shell")),
                systems: each::commands(&ini, sec).map_err(|e| format!("{}: {}", path, e))?,
                needs: String::from(get("needs")),
                worker: String::from(get("worker")),
                each: each::mode(get("each")).map_err(|e| format!("{}: [{}] {}", path, sec, e))?,
                cpu: get("cpu").parse().unwrap_or(0),
                ram: bb_core::util::size_parse(get("ram")).unwrap_or(0),
                timeout: bb_core::util::dur_parse(get("timeout")).unwrap_or(0),
                outputs: split_list(get("outputs")),
                slot: String::from(get("slot")),
                cwd: String::from(get("cwd")),
                urgent: ini.get_int(sec, "urgent", 0) != 0,
                env: parse_env(&split_list(get("env"))).map_err(|e| format!("{}: [{}] env: {}", path, sec, e))?,
            };
            if !t.each.is_empty() && !t.worker.is_empty() {
                return Err(format!("{}: [{}] names a worker and each = {}: one of them", path, sec, t.each));
            }
            if t.argv.is_empty() && t.script.is_empty() && !t.systems.iter().any(|c| !c.argv.is_empty() || !c.script.is_empty()) {
                return Err(format!("{}: [{}] needs  run = COMMAND  or  sh = SCRIPT", path, sec));
            }
            tasks.push(t);
        }
        let setup = each::setups(&ini).map_err(|e| format!("{}: {}", path, e))?;
        Ok(Project { dir: String::from(dir), id, name, sync, setup, tasks })
    }

    pub fn task(&self, name: &str) -> Result<&Task, String> {
        self.tasks.iter().find(|t| t.name.eq_ignore_ascii_case(name)).ok_or_else(|| {
            let names: Vec<&str> = self.tasks.iter().map(|t| t.name.as_str()).collect();
            if names.is_empty() { format!("{} defines no task yet: add a section [task.NAME] with run = COMMAND", PROJECT_FILE) } else { format!("no task \"{}\"; there are: {}", name, names.join(", ")) }
        })
    }
}

/// the text `bb init` writes
pub fn project_template(name: &str, id: &str) -> String {
    format!(
        "# Build Balancer: this folder is a project that can be built on other machines.\n\
         # `bb run -- COMMAND` sends its files to a worker and runs COMMAND there;\n\
         # `bb task NAME` runs a task defined below.  `bb guide` explains everything.\n\
         \n\
         [project]\n\
         name = {name}\n\
         # names this project's workspace on every worker: keep it\n\
         id = {id}\n\
         \n\
         [sync]\n\
         # what the workers get: every file here except what .gitignore and .bbignore leave out\n\
         # (so build output stays at home and each worker keeps its own).\n\
         gitignore = true\n\
         # the .git folder itself (only for builds that read the commit from it)\n\
         git = false\n\
         # more to leave out / to take along after all (.gitignore syntax, ';' between patterns)\n\
         exclude =\n\
         include =\n\
         \n\
         # A task is a command with what it needs and what comes back.  Examples:\n\
         #\n\
         # [task.build-linux]\n\
         # run = cargo build --release\n\
         # needs = os=linux tool=cargo cpu>=4\n\
         # outputs = target/release/myapp\n\
         #\n\
         # [task.tests]\n\
         # sh = make -j$BB_CPUS && make test\n\
         # needs = os=linux ram>=8G\n\
         # cpu = 8\n\
         # ram = 8G\n\
         # timeout = 1h\n\
         # outputs = reports/*.xml\n\
         #\n\
         # [task.everywhere]\n\
         # one machine of every system in the fleet, at once (outputs: bb-out/SYSTEM/)\n\
         # each = os\n\
         # run = cargo test\n\
         # run.windows = cargo test --features winapi\n\
         \n\
         # What the project needs that a worker may not have: a script that every worker runs\n\
         # once, as a job of yours, before the first one there.  It writes into the worker's\n\
         # cache only: programs into $BB_CACHE/bin; CARGO_HOME and RUSTUP_HOME lie there too.\n\
         # Where `check` ends with 0 all of it is there already.  Example (Rust through rustup):\n\
         #\n\
         # [setup]\n\
         # check = cargo --version\n\
         # sh = curl -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal\n\
         # sh.windows = curl -sSfLo \"%BB_TMP%\\rustup-init.exe\" https://win.rustup.rs/x86_64 && \"%BB_TMP%\\rustup-init.exe\" -y --no-modify-path --profile minimal\n\
         # timeout = 20m\n"
    )
}
