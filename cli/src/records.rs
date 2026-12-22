// records -- the job records as a list that opens only what is new, and old ones that go by
// themselves
//
// jobs/ holds a record, a log and, while somebody reads the job's channel, a lock for every
// job, and an agent makes thousands of them.  Opening them all took seconds, so a list reads
//
//   jobs.cache    what the records said when they were read last: one line per job, the
//                 record's size and time in front, a few members to choose by, the record
//
// beside the folder's listing: a record whose file still has the size and the time the cache
// names is taken from there, any other is opened.  The records stay the truth -- whoever
// changes one writes its file and knows nothing of the cache -- so any number of programs, of
// any version, can write at once, and a cache that is missing, damaged or of another format is
// only made anew.  A record written within the last seconds is never cached: written again
// within one tick of the clock it could keep size and time, and the cache its old content.
//
//   jobs.json     how long finished jobs are kept (bb jobs --keep-days), and when old ones
//                 were looked for last
//   jobs.lock     held by whoever removes old jobs, or changes jobs.json
//
// tidy() removes finished jobs after that many days: record, log and lock.  The commands
// around jobs call it once they have answered, and the app now and then.  It goes through all
// jobs once a day, a fraction of a second at a time: what is left is the next command's.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use agent_core::record;
use bb_core::j::{self, Json, Value};
use bb_core::proto;
use bb_core::util::{now, tick_ms};
use bb_exec::dir;

use crate::conf::{Ctx, JobRec};
use crate::jobs;

/// a record's file must be this old before the cache takes it (FAT counts in steps of 2 s)
const SETTLED_NS: i64 = 3_000_000_000;
/// The cache is written again once it is this many records behind.  Opening a few on every
/// list costs less than writing some megabytes for each job that ended.
const BEHIND: usize = 24;
/// how many days finished jobs are kept where nobody said otherwise
pub const KEEP_DAYS: u32 = 30;
/// how long tidy() may open records, then remove jobs, then single files, before it leaves the
/// rest
const TIDY_MS: u64 = 100;
const DAY: i64 = 86_400;

record! {
    /// jobs.json
    pub struct Keep {
        /// finished jobs go after so many days (0: never; missing: KEEP_DAYS)
        pub days: Option<u32>,
        /// when tidy() had gone through all jobs last
        pub tidied: i64,
    }
}

/// a job in the list: what it is chosen by
pub struct Row {
    pub id: String,
    pub created: i64,
    /// as its record says: an unfinished job may have moved on (jobs::pump)
    pub state: String,
    pub project: String,
    size: u64,
    mtime_ns: i64,
    from: From,
}

/// where a row's record is
enum From {
    /// in the cache's text, from .. to
    Cache(usize, usize),
    /// read from its file just now: it, and its line for the cache
    File(Box<JobRec>, String),
}

/// every job, newest first
pub struct JobList {
    config: String,
    cache: String,
    pub rows: Vec<Row>,
    /// no record was left out because the time for opening them was over
    whole: bool,
}

fn jobs_dir(config: &str) -> String {
    plat::fs::join(config, "jobs")
}

fn cache_path(config: &str) -> String {
    plat::fs::join(config, "jobs.cache")
}

/// A file's content (None: gone, or not to be read).  Windows opens no file that another
/// program puts a new one in the place of right now: it is tried again, 10 ms later each time,
/// while `tries` are left.
fn read(path: &str, tries: &mut u32) -> Option<Vec<u8>> {
    loop {
        let bytes = plat::read_file(path);
        if bytes.is_some() || *tries == 0 || plat::file_exists_checked(path) == Some(0) {
            return bytes;
        }
        *tries -= 1;
        plat::sleep_ms(10);
    }
}

/// a record from its file, and as JSON with every member the file has
fn read_record(config: &str, id: &str, tries: &mut u32) -> Option<(JobRec, Value)> {
    let v = j::parse(&read(&plat::fs::join(&jobs_dir(config), &format!("{}.json", id)), tries)?)?;
    JobRec::from_json(&v).filter(|r| !r.id.is_empty()).map(|r| (r, v))
}

/// a record from its file (None: gone, or not a record)
pub fn load(config: &str, id: &str) -> Option<JobRec> {
    read_record(config, id, &mut 20).map(|(r, _)| r)
}

/// The cache's first line: the number of its format and a sum over the lines below.  Whatever
/// does not match is damaged, or was written by a version with another format.  (Versions that
/// only know other members of a record share one cache: a line has all members of the file, also
/// those its writer did not know.  An app and a `bb` of two versions would else make it anew for
/// each other again and again.)
fn header(body: &str) -> String {
    format!("bb jobs 1 {:016x}\n", base::hashring::hash64(body.as_bytes()))
}

/// the cache's lines ("": none that can be used)
fn read_cache(config: &str) -> String {
    let Some(mut text) = read(&cache_path(config), &mut 50).and_then(|b| String::from_utf8(b).ok()) else { return String::new() };
    let body = text.find('\n').map_or(text.len(), |n| n + 1);
    if header(&text[body..]) != text[..body] {
        return String::new();
    }
    text.drain(..body);
    text
}

/// a line of the cache: (id, size, time, created, state, project, where the record begins in it)
fn columns(line: &str) -> Option<(&str, u64, i64, i64, &str, &str, usize)> {
    let mut f = line.splitn(7, '\t');
    let (id, size, time, created) = (f.next()?, f.next()?.parse().ok()?, f.next()?.parse().ok()?, f.next()?.parse().ok()?);
    let (state, project, record) = (f.next()?, f.next()?, f.next()?);
    Some((id, size, time, created, state, project, line.len() - record.len()))
}

/// a text that fits into a column
fn plain(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// a record on one line, without the members that say what a missing one means
fn short(record: Value, empty: &Value) -> String {
    match record {
        Value::Object(members) => j::text(&Value::Object(members.into_iter().filter(|(k, v)| empty.get(k) != Some(v)).collect())),
        other => j::text(&other),
    }
}

impl JobList {
    /// Every job of a config folder.  `until` (tick_ms): open no more records after that.
    pub fn load(config: &str, until: Option<u64>) -> JobList {
        let started = plat::unix_time_ns() as i64;
        let mut list = JobList { config: String::from(config), cache: String::new(), rows: Vec::new(), whole: true };
        // (no folder: no job yet)
        let Some(files) = dir::files(&jobs_dir(config), ".json") else { return list };
        list.cache = read_cache(config);
        let mut known = BTreeMap::new();
        let mut at = 0;
        for line in list.cache.split_inclusive('\n') {
            if let Some(c) = columns(line.trim_end_matches('\n')) {
                known.insert(c.0, (c, at));
            }
            at += line.len();
        }
        // records the cache does not have but could, and those it has for nothing
        let (mut fresh, mut stale) = (0, known.len());
        let mut tries = 100;
        let empty = JobRec::default().to_json();
        for f in files {
            let id = &f.name[..f.name.len() - ".json".len()];
            if let Some(((_, size, time, created, state, project, record), at)) = known.get(id)
                && (*size, *time) == (f.size, f.mtime_ns)
            {
                let end = at + list.cache[*at..].find('\n').unwrap_or(list.cache.len() - at);
                list.rows.push(Row { id: String::from(id), created: *created, state: String::from(*state), project: String::from(*project), size: f.size, mtime_ns: f.mtime_ns, from: From::Cache(at + record, end) });
                stale -= 1;
                continue;
            }
            if until.is_some_and(|t| tick_ms() >= t) {
                list.whole = false;
                continue;
            }
            let Some((rec, v)) = read_record(config, id, &mut tries) else { continue };
            list.rows.push(Row { id: String::from(id), created: rec.created, state: plain(&rec.state), project: plain(&rec.project), size: f.size, mtime_ns: f.mtime_ns, from: From::File(Box::new(rec), short(v, &empty)) });
            fresh += (f.mtime_ns + SETTLED_NS < started) as usize;
        }
        if fresh + stale > BEHIND || (!list.whole && fresh > 0) {
            list.write_cache(started);
        }
        list.rows.sort_by(|a, b| (b.created, b.mtime_ns, &b.id).cmp(&(a.created, a.mtime_ns, &a.id)));
        list
    }

    fn write_cache(&self, started: i64) {
        let mut body = String::with_capacity(self.cache.len() + 4096);
        for r in self.rows.iter().filter(|r| r.mtime_ns + SETTLED_NS < started) {
            body += &format!("{}\t{}\t{}\t{}\t{}\t{}\t", r.id, r.size, r.mtime_ns, r.created, r.state, r.project);
            match &r.from {
                From::Cache(a, b) => body += &self.cache[*a..*b],
                From::File(_, line) => body += line,
            }
            body.push('\n');
        }
        // (not written: the next list opens the records again, nothing else is lost)
        bb_core::util::put_file(&cache_path(&self.config), format!("{}{}", header(&body), body).as_bytes());
    }

    /// a row's record
    pub fn record(&self, row: &Row) -> Option<JobRec> {
        match &row.from {
            From::File(r, _) => Some((**r).clone()),
            From::Cache(a, b) => j::parse(self.cache[*a..*b].as_bytes()).and_then(|v| JobRec::from_json(&v)).or_else(|| load(&self.config, &row.id)),
        }
    }
}

/// which jobs a list shows
pub struct Filter {
    /// a project's name ("": every project)
    pub project: String,
    /// a state, or "open" for every unfinished one ("": all)
    pub state: String,
    pub count: usize,
}

impl Filter {
    /// Err for a state no job can have: a typo must not look like "there is none"
    pub fn check(&self) -> Result<(), String> {
        if self.state.is_empty() || self.state == "open" || proto::STATES.contains(&self.state.as_str()) {
            return Ok(());
        }
        Err(format!("no job can be \"{}\"; the states are {}, and \"open\" for every job that has not ended", self.state, proto::STATES.join(", ")))
    }

    fn fits(&self, state: &str) -> bool {
        self.state.is_empty() || self.state == state || (self.state == "open" && !proto::is_final(state))
    }
}

/// The newest jobs a filter lets through, those not finished yet brought up to date on the way
/// -> they, and how many older ones fit as well (by what their records say)
pub fn pick(ctx: &Ctx, filter: &Filter) -> (Vec<JobRec>, usize) {
    pick_of(ctx, &JobList::load(&ctx.dir, None), filter)
}

/// The newest `count` jobs for the app, and with them, however old: the job it shows (`shown`),
/// and all jobs of the newest run on several machines of the project it has open -- a run of
/// which only some are there would look as if it had gone well.
pub fn pick_shown(ctx: &Ctx, count: usize, shown: &str, project_id: &str) -> Vec<JobRec> {
    let list = JobList::load(&ctx.dir, None);
    let (mut out, more) = pick_of(ctx, &list, &Filter { project: String::new(), state: String::new(), count });
    if more == 0 {
        return out;
    }
    let run = out.iter().find(|r| r.project_id == project_id && !r.batch.is_empty()).map_or(String::new(), |r| r.batch.clone());
    for row in &list.rows {
        // (the run's id is looked for in the text: 12,000 records are not read for it)
        let fits = row.id == shown || !run.is_empty() && match &row.from {
            From::File(r, _) => r.batch == run,
            From::Cache(a, b) => list.cache[*a..*b].contains(&run),
        };
        if !fits || out.iter().any(|r| r.id == row.id) {
            continue;
        }
        let Some(mut rec) = list.record(row).map(|r| ctx.named(r)).filter(|r| r.id == shown || r.batch == run) else { continue };
        if !proto::is_final(&rec.state) {
            let _ = jobs::pump(ctx, &mut rec, 0);
        }
        out.push(rec);
    }
    out
}

fn pick_of(ctx: &Ctx, list: &JobList, filter: &Filter) -> (Vec<JobRec>, usize) {
    let project = plain(&filter.project);
    let (mut out, mut more) = (Vec::new(), 0);
    // a relay that does not answer is asked once, not once per job
    let mut away = false;
    for row in list.rows.iter().filter(|r| project.is_empty() || r.project.eq_ignore_ascii_case(&project)) {
        let open = !proto::is_final(&row.state);
        if out.len() >= filter.count {
            more += filter.fits(&row.state) as usize;
            continue;
        }
        if !open && !filter.fits(&row.state) {
            continue;
        }
        let Some(mut rec) = list.record(row).map(|r| ctx.named(r)) else { continue };
        if open && !away {
            let asked = tick_ms();
            away = jobs::pump(ctx, &mut rec, 0).is_err() && tick_ms() - asked > 2000;
        }
        if filter.fits(&rec.state) {
            out.push(rec);
        }
    }
    (out, more)
}

// ------------------------------------------------------------------- old jobs go

fn keep_path(config: &str) -> String {
    plat::fs::join(config, "jobs.json")
}

/// jobs.json (None: it is there but cannot be read, and then nothing may be removed by a
/// guess: it could have said "never")
fn keep(config: &str) -> Option<Keep> {
    let path = keep_path(config);
    if plat::file_exists_checked(&path) == Some(0) { Some(Keep::default()) } else { j::load::<Keep>(&path) }
}

/// after how many days finished jobs go (0: never)
pub fn keep_days(config: &str) -> u32 {
    keep(config).map_or(0, |k| k.days.unwrap_or(KEEP_DAYS))
}

/// say after how many days finished jobs go (0: never): the next command around jobs begins
pub fn set_keep_days(config: &str, days: u32) -> Result<(), String> {
    let lock_path = plat::fs::join(config, "jobs.lock");
    let mut lock = plat::FileLock::acquire(&lock_path);
    for _ in 0..100 {
        if lock.is_some() {
            break;
        }
        plat::sleep_ms(50);
        lock = plat::FileLock::acquire(&lock_path);
    }
    let _lock = lock.ok_or_else(|| format!("{} is held by another program for too long", lock_path))?;
    let path = keep_path(config);
    if j::save(&path, &Keep { days: Some(days), tidied: 0 }) { Ok(()) } else { Err(format!("{} cannot be written", path)) }
}

/// Release a job's lock that nobody needs any more: its file goes, too.  Only for a job that
/// is finished -- whoever opened the file before or makes it anew reads that first and leaves.
pub fn drop_lock(lock: plat::FileLock, path: &str) {
    if cfg!(windows) {
        // (held, it cannot be deleted there; if somebody else has it by now, it stays)
        drop(lock);
        plat::delete(path);
    } else {
        plat::delete(path);
        drop(lock);
    }
}

/// what a job left at the relay is still to come here: nobody fetched it, and nobody said that
/// it is not wanted (--no-fetch)
fn waits(r: &JobRec) -> bool {
    !r.artifacts.is_empty() && r.fetched_to.is_empty() && !r.no_fetch
}

/// Remove a finished job if it is old: its record is from before `before` (seconds since 1970).
fn let_go(config: &str, id: &str, before: i64) {
    let path = |ext: &str| plat::fs::join(&jobs_dir(config), &format!("{}.{}", id, ext));
    // somebody works on the job right now (jobs::fetch holds the lock, too): another day
    let Some(lock) = plat::FileLock::acquire(&path("lock")) else { return };
    // as its files are now, not as the list had them
    let old = plat::fs::stat(&path("json")).is_some_and(|m| m.mtime_ns / 1_000_000_000 < before);
    if old && load(config, id).is_some_and(|r| proto::is_final(&r.state) && !waits(&r)) {
        // the record last: a job whose log could not go is still in the list, and gone tomorrow
        if plat::delete(&path("log")) || plat::file_exists_checked(&path("log")) == Some(0) {
            plat::delete(&path("json"));
        }
    }
    drop_lock(lock, &path("lock"));
}

/// Let old jobs go (see the head of this file).  Never a job that is not finished, nor one whose
/// outputs still wait at the relay.
pub fn tidy(config: &str) {
    let due = |k: &Keep| !(0..DAY).contains(&(now() - k.tidied));
    // (a machine without jobs: nothing to do, and nothing to leave in its folder)
    if config.is_empty() || !keep(config).is_some_and(|k| due(&k)) || plat::file_exists(&jobs_dir(config)) != 2 {
        return;
    }
    let Some(_lock) = plat::FileLock::acquire(&plat::fs::join(config, "jobs.lock")) else { return };
    let Some(mut k) = keep(config).filter(|k| due(k)) else { return };
    let list = JobList::load(config, Some(tick_ms() + TIDY_MS));
    let mut whole = list.whole;
    let until = tick_ms() + TIDY_MS;
    let days = k.days.unwrap_or(KEEP_DAYS) as i64;
    let before = now() - days * DAY;
    if days > 0 {
        for row in list.rows.iter().rev() {
            // (its file's time is when this machine learned of its end, or fetched its outputs)
            if !proto::is_final(&row.state) || row.created >= before || row.mtime_ns / 1_000_000_000 >= before {
                continue;
            }
            // (`ended` is the worker's clock: it counts where this machine's was wrong)
            if list.record(row).is_none_or(|r| waits(&r) || r.ended >= before) {
                continue;
            }
            let_go(config, &row.id, before);
            if tick_ms() >= until {
                whole = false;
                break;
            }
        }
    }
    if whole {
        whole = sweep(config, &list);
    }
    if whole {
        k.tidied = now();
        j::save(&keep_path(config), &k);
    }
}

/// Files beside the records that nobody needs: the locks of finished jobs, and what is left of
/// a job whose record is gone or of a record that was never written to its end -> whether all
/// were looked at.
fn sweep(config: &str, list: &JobList) -> bool {
    let folder = jobs_dir(config);
    let done: BTreeMap<&str, bool> = list.rows.iter().map(|r| (r.id.as_str(), proto::is_final(&r.state))).collect();
    let files = plat::fs::read_dir(&folder).unwrap_or_default();
    let until = tick_ms() + TIDY_MS;
    for e in files {
        let Some((id, rest)) = e.name.split_once('.').filter(|(id, _)| bb_core::util::id_ok(id)) else { continue };
        let path = plat::fs::join(&folder, &e.name);
        // (nobody writes for a day at a record, or at the files of a job without one)
        let left = || plat::fs::stat(&path).is_some_and(|m| m.mtime_ns / 1_000_000_000 < now() - DAY);
        let gone = || !done.contains_key(id) && plat::file_exists_checked(&plat::fs::join(&folder, &format!("{}.json", id))) == Some(0);
        match rest {
            "lock" if done.get(id) == Some(&true) || (gone() && left()) => {
                if let Some(lock) = plat::FileLock::acquire(&path) {
                    drop_lock(lock, &path);
                }
            }
            "log" if gone() && left() => {
                plat::delete(&path);
            }
            _ if rest.starts_with("json.tmp-") && left() => {
                plat::delete(&path);
            }
            _ => continue,
        }
        if tick_ms() >= until {
            return false;
        }
    }
    true
}
