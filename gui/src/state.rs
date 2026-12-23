// state -- what the window knows and what it has running in the background
//
// Everything that waits (the relay, a pairing, a scan and upload, removing a large folder)
// runs as a task on JFLib's blocking pool; the frame only looks at the finished results
// (poll_tasks).  A tick every second refreshes what the open page shows.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use bb_core::proto::{self, JobBrief, Offer, Tool, WorkerStatus, Workspace};
use bb_core::util::{now, size_text};
use bb_main::conf::{Ctx, JobRec, MainConfig, PairedWorker, Project};
use bb_main::fleet::WorkerView;
use bb_main::jobs::Request;
use bb_main::ops::{self, Pairing};
use bb_main::records;
use bb_worker::cleanup;
use bb_worker::config::{self, Config};
use bb_worker::{Engine, Worker};
use plat::task::{spawn_blocking, spawn_cancellable, Task};
use ui::*;

use crate::tr::{t, tf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Connect,
    Worker,
    Fleet,
    Jobs,
    Project,
    Settings,
}

pub(crate) type Outcome<T> = Option<Task<Result<T, String>>>;

/// what another machine lends, as the sliders of its card on the machines page say
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OfferValues {
    pub cpu: i32,
    /// in half GiB
    pub ram: i32,
    /// GiB in each place of OfferEdit::paths (0: nothing)
    pub disk: Vec<i32>,
    pub jobs: i32,
    /// jobs run with low priority
    pub low: i32,
    /// it lends by itself what the machine has free
    pub auto: i32,
}

/// a worker's lending being changed on the machines page
#[derive(Clone, Debug, Default)]
pub struct OfferEdit {
    pub worker: String,
    /// its places that are there ("": the data folder), and how far each slider goes (GiB)
    pub paths: Vec<String>,
    pub max: Vec<i32>,
    /// what the projects take in each
    pub used: Vec<u64>,
    pub free: Vec<u64>,
    /// the memory that is set there, to the byte (the slider counts in steps)
    pub ram_set: u64,
    /// as it lent when the card was opened, and as the sliders say now: only what was moved
    /// is sent (anything else may have been changed on the machine itself meanwhile)
    pub start: OfferValues,
    pub now: OfferValues,
}

/// half a GiB, the step of the memory sliders
pub const HALF_GIB: u64 = 1 << 29;

impl OfferEdit {
    pub fn new(worker: &str, s: &WorkerStatus) -> OfferEdit {
        let there: Vec<&proto::DriveOffer> = s.drives.iter().filter(|d| d.there).collect();
        // What is set there.  A machine that lends by itself lends something else right now
        // -- and goes back to what is set when that is switched off: the sliders have to
        // show that, or "off" would leave it with limits nobody saw.
        let (cpu, ram) = if s.auto && s.set_cpu > 0 { (s.set_cpu, s.set_ram) } else { (s.offer.cpu, s.offer.ram) };
        let v = OfferValues {
            cpu: cpu.max(1) as i32,
            ram: ((ram / HALF_GIB) as i32).max(1),
            disk: there.iter().map(|d| (d.lent >> 30) as i32).collect(),
            jobs: s.offer.jobs.max(1) as i32,
            low: (s.priority != "normal") as i32,
            auto: s.auto as i32,
        };
        OfferEdit {
            worker: String::from(worker),
            paths: there.iter().map(|d| d.path.clone()).collect(),
            // up to what is free there plus what the projects take already
            max: there.iter().map(|d| (((d.free + d.used) >> 30) as i32).max((d.lent >> 30) as i32).max(1)).collect(),
            used: there.iter().map(|d| d.used).collect(),
            free: there.iter().map(|d| d.free).collect(),
            ram_set: ram,
            start: v.clone(),
            now: v,
        }
    }

    /// what was moved, as the worker's order takes it
    pub fn change(&self) -> proto::OfferChange {
        let (a, b) = (&self.start, &self.now);
        let mut c = proto::OfferChange::default();
        if a.cpu != b.cpu {
            c.cpu = format!("{}", b.cpu);
        }
        if a.ram != b.ram {
            c.ram = format!("{}", b.ram as u64 * HALF_GIB);
        }
        for (i, path) in self.paths.iter().enumerate() {
            if a.disk[i] == b.disk[i] {
                continue;
            }
            let bytes = if b.disk[i] == 0 { String::from("off") } else { format!("{}", (b.disk[i] as u64) << 30) };
            if path.is_empty() {
                // (the data folder: 0 lends nothing there)
                c.disk = if b.disk[i] == 0 { String::from("0") } else { bytes };
            } else {
                c.stores.push(format!("{}={}", path, bytes));
            }
        }
        if a.jobs != b.jobs {
            c.jobs = format!("{}", b.jobs);
        }
        // (by itself, jobs run low whatever is set: the switch is not asked then)
        if a.low != b.low && b.auto == 0 {
            c.priority = String::from(if b.low != 0 { "low" } else { "normal" });
        }
        if a.auto != b.auto {
            c.auto = String::from(if b.auto != 0 { "yes" } else { "no" });
        }
        c
    }
}

/// a change sent to a worker that has not said yet whether it took it
pub struct OfferSent {
    pub worker: String,
    pub name: String,
    pub change: String,
    /// when to stop waiting for its answer (tick_ms)
    pub until: u64,
}

/// a picture of a worker's screen as it came (shot_task): whose (the worker's id), the PNG
/// file's bytes, its pixels, when it was taken
pub struct ShotTaken {
    pub worker: String,
    pub png: Vec<u8>,
    pub surface: gfx::Surface,
    pub time: i64,
}

/// the picture the screen dialog shows
pub struct ShotShown {
    pub png: Vec<u8>,
    pub surface: Rc<gfx::Surface>,
    pub time: i64,
    /// when it came here (for the name "Speichern unter …" suggests)
    pub date: plat::Date,
    pub ver: u32,
}

pub struct Gui {
    pub demo: bool,
    pub main_dir: String,
    pub worker_dir: String,
    /// --config and --data as this window was started with them (a restart passes them on)
    arg_config: Option<String>,
    arg_data: Option<String>,

    // settings: a newer version
    /// this window was started by an update of the app
    pub updated: bool,
    /// look for a newer version when the app starts
    pub upd_auto: i32,
    pub upd_check: Outcome<bb_update::Check>,
    pub upd_found: Option<bb_update::Check>,
    pub upd_error: String,
    /// the update runs: fetch, check, install -> the version (None: there was none after all)
    pub upd_install: Outcome<Option<String>>,
    /// the update waits until the jobs on this machine are done
    pub upd_waiting: bool,
    /// the main machine asked for the update that runs (nobody may be at this machine: an
    /// update that fails is tried again by itself a few times)
    upd_ordered: bool,
    upd_tries: u32,
    upd_retry_at: u64,
    /// this window could not start itself again (it said so, and does not try over and over)
    restart_failed: bool,
    /// a drive was switched off while a removal ran: emptied once that is through
    give_up_pending: bool,
    /// another worker holds this machine's data folder (the install line's window, bb-worker
    /// run, the service): the app takes over as soon as it is gone
    pub engine_busy: bool,
    /// the worker that lends in the background, as its status file last said (engine_busy)
    pub bg: Option<bb_worker::engine::LocalStatus>,
    /// when this window last started one (it takes the data folder a moment later)
    bg_launched: u64,
    /// lending starts at login, in the background (plat::autostart)
    pub autostart: i32,
    pub nav: NavState,
    pub page: Page,
    ticks: u32,

    // connect: 0 = this machine lends power, 1 = this is the main machine
    pub role: i32,
    pub f_addr: String,
    pub f_secret: String,
    pub f_name: String,
    pub connect_task: Outcome<String>,

    // this machine as a worker
    pub wcfg: Option<Config>,
    pub engine: Option<Engine>,
    /// an engine that was switched off and still ends its jobs
    winding: Option<Arc<Worker>>,
    pub lend: i32,
    /// a slider moved and the settings file does not say so yet
    pub offer_dirty: bool,
    pub engine_error: String,
    pub wstatus: Option<WorkerStatus>,
    pub projects: Vec<cleanup::Project>,
    /// the drives of this machine, and what the projects take in each place it lends
    /// ("": the data folder) -- looked at every few seconds, not in every frame
    pub volumes: Vec<bb_exec::sys::Volume>,
    pub place_used: Vec<(String, u64)>,
    pub clean_task: Outcome<String>,
    pub ask_leave: Shared<i32>,
    pub ask_close: Shared<i32>,
    close_ok: bool,

    // this machine as the main machine
    pub main: Option<MainConfig>,
    pub fleet: Vec<WorkerView>,
    pub fleet_error: String,
    pub fleet_loaded: bool,
    fleet_task: Outcome<Vec<WorkerView>>,
    pub pairing: Option<Pairing>,
    pub pair_begin: Outcome<Pairing>,
    pub pair_wait: Outcome<PairedWorker>,
    pub act_task: Outcome<String>,
    pub ask_unpair: Shared<i32>,
    pub unpair_name: String,
    /// another name for a device, being typed in its card (rename.rs)
    pub rename: Option<crate::rename::Edit>,
    /// what another machine lends, being changed in its card
    pub offer_edit: Option<OfferEdit>,
    offer_task: Outcome<OfferSent>,
    pub offer_sent: Vec<OfferSent>,
    /// the last change of the main machine's this machine's worker told of (id, error)
    offer_told: (String, String),
    /// the worker whose load shows in its card: it is asked to look at its machine often
    pub load_worker: Option<PairedWorker>,
    watch_task: Outcome<String>,
    /// the worker whose screen shows in its card: the picture, the view of it
    pub shot_worker: Option<PairedWorker>,
    shot_task: Outcome<ShotTaken>,
    pub shot: Option<ShotShown>,
    pub shot_error: String,
    pub shot_view: ImageViewState,
    shot_ver: u32,
    /// its "Speichern unter …": the dialog, the file
    pub shot_save: Shared<i32>,
    pub shot_path: String,
    /// "Fernsteuern": the live view of a worker's screen in its window (remote.rs), and its
    /// tasks: the view opening, the next frame, the mouse and keyboard on their way, its end
    pub remote: Option<crate::remote::Remote>,
    pub remote_open: Outcome<bb_main::live::Live>,
    pub remote_next: Outcome<(bb_main::live::Live, Option<proto::LiveFrame>, Option<gfx::Surface>)>,
    pub remote_send: Outcome<(bb_main::live::LiveOrders, String)>,
    pub remote_stops: Vec<Task<Result<(), String>>>,
    /// views that were opening when the window went to another machine
    pub remote_displaced: Vec<Task<Result<bb_main::live::Live, String>>>,

    /// "Terminal": the shells on devices, each in its window (term.rs)
    pub terms: Vec<crate::term::Terminal>,

    /// "Dateien": the folder of a device in its window, and what is on its way (files.rs)
    pub files: crate::files::State,
    /// "Dieses Gerät": another folder for the main machine's files is chosen
    pub share_pick: Shared<i32>,
    /// what is told, and the process in the background that does (notify.rs)
    pub notify: crate::notify::State,

    /// how long finished jobs are kept (keep.rs)
    pub keep: crate::keep::State,
    pub jobs: Vec<JobRec>,
    jobs_task: Outcome<(Vec<JobRec>, String)>,
    pub job_sel: String,
    pub job_log: String,

    pub project_dir: String,
    pub project: Option<Project>,
    pub project_error: String,
    pub fd_open: Shared<i32>,
    pub f_cmd: String,
    pub f_out: String,
    /// 0 = the least busy worker that fits, 1 = one of every system, 2.. = fleet[i - 2]
    pub run_on: i32,
    pub run_task: Outcome<JobRec>,
    pub each: crate::each::Runs,
}

impl Gui {
    pub fn new(config: Option<&str>, data: Option<&str>, demo: bool) -> Gui {
        let main_dir = bb_main::conf::config_dir(config);
        let worker_dir = bb_core::util::abs_path(&data.map(String::from).unwrap_or_else(config::default_dir));
        Gui {
            demo,
            main_dir,
            worker_dir,
            arg_config: config.map(String::from),
            arg_data: data.map(String::from),
            updated: false,
            upd_auto: 1,
            upd_check: None,
            upd_found: None,
            upd_error: String::new(),
            upd_install: None,
            upd_waiting: false,
            upd_ordered: false,
            restart_failed: false,
            give_up_pending: false,
            engine_busy: false,
            bg: None,
            bg_launched: 0,
            autostart: 0,
            upd_tries: 0,
            upd_retry_at: 0,
            nav: NavState::default(),
            page: Page::Connect,
            ticks: 0,
            role: 0,
            f_addr: String::new(),
            f_secret: String::new(),
            f_name: plat::net::hostname(),
            connect_task: None,
            wcfg: None,
            engine: None,
            winding: None,
            lend: 0,
            offer_dirty: false,
            engine_error: String::new(),
            wstatus: None,
            projects: Vec::new(),
            volumes: Vec::new(),
            place_used: Vec::new(),
            clean_task: None,
            ask_leave: Shared::new(0),
            ask_close: Shared::new(0),
            close_ok: false,
            main: None,
            fleet: Vec::new(),
            fleet_error: String::new(),
            fleet_loaded: false,
            fleet_task: None,
            pairing: None,
            pair_begin: None,
            pair_wait: None,
            act_task: None,
            ask_unpair: Shared::new(0),
            unpair_name: String::new(),
            rename: None,
            offer_edit: None,
            offer_task: None,
            offer_sent: Vec::new(),
            offer_told: (String::new(), String::new()),
            load_worker: None,
            watch_task: None,
            shot_worker: None,
            shot_task: None,
            shot: None,
            shot_error: String::new(),
            shot_view: ImageViewState::default(),
            shot_ver: 0,
            shot_save: Shared::new(0),
            shot_path: String::new(),
            remote: None,
            remote_open: None,
            remote_next: None,
            remote_send: None,
            remote_stops: Vec::new(),
            remote_displaced: Vec::new(),
            terms: Vec::new(),
            files: Default::default(),
            share_pick: Shared::new(0),
            keep: Default::default(),
            notify: Default::default(),
            jobs: Vec::new(),
            jobs_task: None,
            job_sel: String::new(),
            job_log: String::new(),
            project_dir: String::new(),
            project: None,
            project_error: String::new(),
            fd_open: Shared::new(0),
            f_cmd: String::new(),
            f_out: String::new(),
            run_on: 0,
            run_task: None,
            each: Default::default(),
        }
    }

    /// before the first frame: who this machine is, and a worker starts lending at once
    pub fn start(&mut self, ui: &mut Ui) {
        if self.demo {
            crate::pages::demo(self);
            return;
        }
        self.wcfg = config::load(&self.worker_dir);
        self.main = ops::main_config(&self.main_dir);
        self.page = match (&self.wcfg, &self.main) {
            (Some(_), _) => Page::Worker,
            (None, Some(_)) => Page::Fleet,
            (None, None) => Page::Connect,
        };
        let prefs = base::Ini::load(&plat::fs::join(&self.main_dir, "app.ini"));
        if self.wcfg.is_some() {
            // (as the owner left it: a switch that was turned off stays off, and a pause of the
            // symbol's menu stays one -- the menu offers to go on)
            let lend = prefs.get("worker", "lend") != Some("0");
            self.set_lending(lend);
            if !lend && prefs.get("worker", "paused") == Some("1") {
                self.save_pref("worker", "paused", "1");
            }
            self.ensure_autostart(ui);
        }
        if let Some(d) = prefs.get("project", "dir").filter(|d| plat::file_exists(d) == 2) {
            self.open_project(String::from(d));
        }
        self.upd_auto = (prefs.get("update", "check") != Some("0")) as i32;
        if self.updated {
            ui.toast(IB_SUCCESS, t("Aktualisiert"), &tf("Build Balancer läuft jetzt in Version {}.", &[bb_core::VERSION]), 8000);
        } else if self.upd_auto != 0 {
            self.check_updates(ui);
        }
        self.refresh(ui);
        self.notify_start(ui);
    }

    // ---------------------------------------------------------------- a newer version

    /// look at the project's releases (in the background)
    pub fn check_updates(&mut self, ui: &mut Ui) {
        if self.demo {
            self.upd_found = Some(bb_update::Check { current: String::from(bb_core::VERSION), latest: String::from("0.2.0"), newer: true });
            return;
        }
        if self.upd_check.is_none() {
            self.upd_error.clear();
            self.upd_check = Some(ui.spawn(spawn_blocking(bb_update::check)));
        }
    }

    pub fn set_update_auto(&mut self, on: bool) {
        self.upd_auto = on as i32;
        if !self.demo {
            let path = plat::fs::join(&self.main_dir, "app.ini");
            let mut prefs = base::Ini::load(&path);
            prefs.set("update", "check", if on { "1" } else { "0" });
            prefs.save(&path);
        }
    }

    /// One click: fetch the newest release, put it in the programs' place and start the app
    /// again.  Jobs that run here are waited for first -- an update is no reason to lose a build.
    pub fn update_now(&mut self, ui: &mut Ui) {
        if self.demo {
            ui.toast(IB_INFO, t("Demo"), t("In der Demo wird nichts verändert."), 0);
            return;
        }
        if self.upd_install.is_some() {
            return;
        }
        // From here on no job starts on this machine (one that arrives waits, and runs after
        // the restart); one that runs is waited for.
        if self.engine.as_ref().is_some_and(|e| !e.hold()) {
            self.upd_waiting = true;
            return;
        }
        self.upd_waiting = false;
        self.upd_install = Some(ui.spawn(spawn_blocking(|| bb_worker::update::programs(&mut |_| {}))));
    }

    /// the update did not happen: jobs may start again
    fn release_jobs(&self) {
        if let Some(e) = &self.engine {
            e.release();
        }
    }

    /// Start the program that is in this one's place now and close this window.  The new
    /// window waits until this one is gone, then lends again and reconnects by itself.
    fn restart_app(&mut self, ui: &mut Ui) {
        // the jobs that run in their hosts run on: the window that starts takes them over
        if let Some(e) = self.engine.take() {
            e.hand_over();
        }
        let mut args: Vec<String> = Vec::new();
        for (name, value) in [("--config", &self.arg_config), ("--data", &self.arg_data)] {
            if let Some(v) = value {
                args.extend([String::from(name), v.clone()]);
            }
        }
        args.extend([String::from("--after-update"), format!("{}", bb_exec::sys::own_pid())]);
        // for tests: more arguments for the window that starts (a script, so it needs no screen)
        if let Some(more) = plat::env("BB_RESTART_ARGS") {
            args.extend(more.split_whitespace().map(String::from));
        }
        if bb_update::restart(&args) {
            self.close_ok = true;
            ui.quit();
        } else {
            ui.toast(IB_WARNING, t("Update eingespielt"), t("Build Balancer konnte sich nicht selbst neu starten: bitte schließen und wieder öffnen."), 0);
            self.restart_failed = true;
            if self.wcfg.is_some() {
                self.set_lending(true);
            }
        }
    }

    pub fn go(&mut self, page: Page) {
        self.page = page;
        self.ticks = 0;
        if page == Page::Settings && !self.demo {
            self.keep.read(&self.main_dir);
        }
    }

    /// what the page says where this machine has no role yet
    pub fn is_worker(&self) -> bool {
        self.wcfg.is_some()
    }

    pub fn is_main(&self) -> bool {
        self.main.is_some()
    }

    // ---------------------------------------------------------------- this machine lends

    /// Start this program without a window, lending on this machine's data folder
    /// (main.rs, --background) -> whether it started.  (It takes the data folder a moment later.)
    pub fn launch_background(&mut self) -> bool {
        // (for tests: as where it cannot start, so the window lends itself)
        if plat::env("BB_LEND_IN_WINDOW").is_some() {
            return false;
        }
        let Some(exe) = plat::current_exe() else { return false };
        let args = self.background_args();
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let ok = bb_exec::launch(&exe, &refs).is_ok();
        if ok {
            self.bg_launched = bb_core::util::tick_ms();
        }
        ok
    }

    /// the arguments of this program lending in the background: the folders this window uses
    fn background_args(&self) -> Vec<String> {
        let mut args = alloc::vec![String::from("--background")];
        for (name, value) in [("--config", &self.arg_config), ("--data", &self.arg_data)] {
            if let Some(v) = value {
                args.extend([String::from(name), v.clone()]);
            }
        }
        // (a script shows nothing real: neither does what it starts)
        if self.notify.dry {
            args.push(String::from("--tray-dry-run"));
        }
        args
    }

    /// A worker that lends in the background, as its status file says -- None while there is
    /// none, or it has not written for half a minute (it ended without a word).
    fn background(&self) -> Option<&bb_worker::engine::LocalStatus> {
        self.bg.as_ref().filter(|b| (now() - b.time).abs() < 30)
    }

    /// whether the worker of this machine reaches the relay
    pub fn worker_online(&self) -> bool {
        match &self.engine {
            Some(e) => e.online(),
            None => self.background().is_some_and(|b| b.online),
        }
    }

    /// whether the relay no longer admits the worker of this machine
    pub fn worker_unpaired(&self) -> bool {
        match &self.engine {
            Some(e) => e.unpaired(),
            None => self.background().is_some_and(|b| b.unpaired),
        }
    }

    /// why the worker of this machine cannot reach the relay ("" while it can)
    pub fn worker_relay_error(&self) -> String {
        match &self.engine {
            Some(e) => e.relay_error(),
            None => self.background().map(|b| b.relay_error.clone()).unwrap_or_default(),
        }
    }

    pub fn save_pref(&self, section: &str, key: &str, value: &str) {
        if self.demo {
            return;
        }
        let path = plat::fs::join(&self.main_dir, "app.ini");
        let mut prefs = base::Ini::load(&path);
        prefs.set(section, key, value);
        prefs.save(&path);
    }

    /// Start lending in the background when the user logs in -- without a window, so it gets
    /// in nobody's way -- or not.  Not for a window started on other folders than this
    /// machine's own (a test, a second pairing): the login has no such folders.
    pub fn set_autostart(&mut self, ui: &mut Ui, on: bool) {
        if self.demo {
            self.autostart = on as i32;
            return;
        }
        self.save_pref("worker", "autostart", if on { "1" } else { "0" });
        if self.arg_config.is_some() || self.arg_data.is_some() {
            self.autostart = 0;
            return;
        }
        match plat::autostart::autostart_set(on, &["--background"]) {
            Ok(()) => self.autostart = on as i32,
            Err(e) => {
                self.autostart = plat::autostart::autostart_get() as i32;
                ui.toast(IB_WARNING, t("Autostart nicht geändert"), &alloc::format!("{}", e), 10_000);
            }
        }
    }

    /// A machine that lends starts lending at login, unless its owner switched that off, and
    /// one that goes on in the background to tell what happens does that: the entry is made
    /// once, and again where it points to a program that moved.
    pub fn ensure_autostart(&mut self, ui: &mut Ui) {
        // (the demo shows what a machine that lends has; other folders than the machine's own
        // never start at login)
        if self.demo || self.arg_config.is_some() || self.arg_data.is_some() {
            self.autostart = self.demo as i32;
            return;
        }
        if self.wcfg.is_none() && !self.keeps_running() {
            self.autostart = plat::autostart::autostart_get() as i32;
            return;
        }
        let prefs = base::Ini::load(&plat::fs::join(&self.main_dir, "app.ini"));
        if prefs.get("worker", "autostart") == Some("0") {
            self.autostart = plat::autostart::autostart_get() as i32;
            return;
        }
        let exe = plat::current_exe().unwrap_or_default();
        let right = plat::autostart::autostart_get() && plat::autostart::autostart_entry().is_some_and(|e| e.contains(&exe) && e.contains("--background"));
        if right {
            self.autostart = 1;
        } else {
            self.set_autostart(ui, true);
        }
    }

    /// the switch "lend power": start or stop the engine
    pub fn set_lending(&mut self, on: bool) {
        if self.demo {
            self.lend = on as i32;
            return;
        }
        // (remembered: a worker that starts in the background at login asks for it)
        self.save_pref("worker", "lend", if on { "1" } else { "0" });
        // (switched here, it is no pause of the symbol's menu any more)
        self.save_pref("worker", "paused", "0");
        if !on {
            // a worker that lends in the background: asked to stop (it ends its jobs)
            if self.engine.is_none() && bb_worker::engine::lends(&self.worker_dir) {
                bb_core::util::put_file(&bb_worker::engine::stop_request(&self.worker_dir), b"1");
            }
            self.engine_busy = false;
            self.bg = None;
            if let Some(e) = self.engine.take() {
                // it ends its jobs on its own threads; the window does not wait for that
                self.winding = Some(e.w.clone());
                drop(e);
            }
            self.lend = 0;
            self.wstatus = None;
            return;
        }
        if self.engine.is_some() {
            return;
        }
        // A worker lends here already -- this app's in the background, bb-worker run, the
        // service: it lends, and what the page sets reaches it (worker.json).
        if bb_worker::engine::lends(&self.worker_dir) {
            self.engine_busy = true;
            self.engine_error.clear();
            self.lend = 1;
            return;
        }
        // In the background: it goes on lending when this window closes, and starts at login
        // without a window (autostart).  Only where that cannot start, in this window.  One
        // that is there already, to tell what happens, sees the switch by itself.
        if crate::background::there(&self.main_dir) {
            self.bg_launched = bb_core::util::tick_ms();
            self.engine_busy = true;
            self.engine_error.clear();
            self.lend = 1;
            return;
        }
        if self.launch_background() {
            self.engine_busy = true;
            self.engine_error.clear();
            self.lend = 1;
            return;
        }
        if self.upd_install.is_some() {
            // The programs are being replaced: an engine started now would not know of it,
            // and a job it took would be cut off by the restart.  The window that starts
            // after the update lends again.
            self.lend = 0;
            return;
        }
        if self.winding.as_ref().is_some_and(|w| !w.sched.lock().running.is_empty()) {
            self.engine_error = String::from(t("Die letzten Aufträge werden noch beendet – gleich noch einmal einschalten."));
            self.lend = 0;
            return;
        }
        self.winding = None;
        match Engine::start(&self.worker_dir) {
            Ok(e) => {
                self.engine = Some(e);
                self.engine_error.clear();
                self.engine_busy = false;
                self.lend = 1;
            }
            // Another worker lends on this folder already: no error -- it lends, and what the
            // page sets reaches it.  The app takes over once it is gone (tick).
            Err(e) if e == bb_worker::engine::BUSY => {
                self.engine_busy = true;
                self.engine_error.clear();
                self.lend = 0;
            }
            Err(e) => {
                self.engine_error = e;
                self.engine_busy = false;
                self.lend = 0;
            }
        }
    }

    /// Lending stopped or went on from the menu of the app's symbol: the switch here follows.
    pub fn follow_lending(&mut self) {
        if self.demo || self.wcfg.is_none() || self.engine.is_some() {
            return;
        }
        let on = base::Ini::load(&plat::fs::join(&self.main_dir, "app.ini")).get("worker", "lend") != Some("0");
        if !on && self.lend != 0 {
            (self.lend, self.engine_busy) = (0, false);
            (self.bg, self.wstatus) = (None, None);
        } else if on && self.lend == 0 && bb_worker::engine::lends(&self.worker_dir) {
            (self.lend, self.engine_busy) = (1, true);
            self.engine_error.clear();
        }
    }

    /// write what the sliders say; a running engine follows within seconds
    pub fn save_offer(&mut self, ui: &mut Ui) {
        if self.demo {
            return;
        }
        let Some(c) = self.wcfg.as_mut() else { return };
        // a drive that was switched off and holds nothing any more is forgotten
        cleanup::forget_given_up(c);
        // (never in the middle of the running worker's own change: config::lock)
        let written = config::lock(&self.worker_dir).and_then(|_held| {
            // (this page does not set the name: one the main machine gave meanwhile stays)
            if let Some(there) = config::load(&self.worker_dir) {
                c.name = there.name;
            }
            config::save(&self.worker_dir, c)
        });
        if let Err(e) = written {
            ui.toast(IB_ERROR, t("Nicht gespeichert"), &e, 0);
            return;
        }
        self.give_up(ui);
    }

    /// A drive that was switched off: a running worker empties it (it knows where a job is at
    /// work); without one it is emptied here -- once a removal that runs is through.
    fn give_up(&mut self, ui: &mut Ui) {
        let Some(c) = self.wcfg.clone() else { return };
        let given_up = (c.disk == 0 && !config::workspaces_in(&self.worker_dir).is_empty()) || c.stores.iter().any(|s| s.disk == 0 && plat::file_exists(&config::store_root(&s.path, &c.id)) != 0);
        if self.engine.is_some() || !given_up {
            return;
        }
        if self.clean_task.is_some() {
            self.give_up_pending = true;
            return;
        }
        {
            let dir = self.worker_dir.clone();
            // (a worker that was switched off may still be ending its jobs: it holds their
            // workspaces free of removal until they are through)
            let winding = self.winding.clone();
            self.clean_task = Some(ui.spawn(spawn_blocking(move || {
                let _lock = plat::FileLock::acquire(&plat::fs::join(&dir, "worker.lock")).ok_or_else(|| String::from(t("Ein anderer Worker arbeitet auf diesem Datenordner: er leert das Laufwerk.")))?;
                let remove = |r: &str, p: &str, s: &str| match &winding {
                    Some(w) => w.remove_in(r, p, s),
                    None => cleanup::remove_in(r, p, s),
                };
                if cleanup::give_up(&dir, &c, &remove) {
                    Ok(String::from(t("Was auf dem ausgeschalteten Laufwerk lag, ist entfernt.")))
                } else {
                    Err(String::from(t("Nicht alles auf dem ausgeschalteten Laufwerk ließ sich entfernen (eine Datei ist in einem anderen Programm geöffnet).")))
                }
            })));
        }
    }

    /// one click: everything of a project on this machine goes (`id` "": of every project)
    pub fn remove_project(&mut self, ui: &mut Ui, id: &str) {
        if self.clean_task.is_some() {
            return;
        }
        if self.demo {
            let before: u64 = self.projects.iter().map(|p| p.bytes).sum();
            self.projects.retain(|p| !id.is_empty() && p.id != id);
            let after: u64 = self.projects.iter().map(|p| p.bytes).sum();
            ui.toast(IB_SUCCESS, t("Entfernt"), &tf("{} frei", &[&size_text(before - after)]), 0);
            return;
        }
        let (dir, id) = (self.worker_dir.clone(), String::from(id));
        let worker = self.engine.as_ref().map(|e| e.w.clone());
        self.clean_task = Some(ui.spawn(spawn_blocking(move || {
            // the running worker keeps jobs out of a workspace while it goes
            let remove = |p: &str, s: &str| match &worker {
                Some(w) => w.remove_project(p, s),
                // a worker in the background removes it: asked, and waited for
                None if bb_worker::engine::lends(&dir) => {
                    let before: u64 = cleanup::projects(&dir).iter().filter(|q| q.id == p).map(|q| q.bytes).sum();
                    let asked = cleanup::request(&dir, p, s).ok_or("the request cannot be written")?;
                    let end = bb_core::util::tick_ms() + 15_000;
                    while bb_core::util::tick_ms() < end && plat::file_exists(&asked) != 0 {
                        plat::sleep_ms(200);
                    }
                    if cleanup::projects(&dir).iter().any(|q| q.id == p) {
                        return Err(String::from(t("Noch da: dort läuft gerade ein Auftrag.")));
                    }
                    Ok(before)
                }
                None => cleanup::remove_idle(&dir, p, s),
            };
            if id.is_empty() {
                let (gone, bytes, kept) = cleanup::remove_all(&dir, &remove);
                Ok(if kept == 0 { tf("{} Projekte entfernt, {} frei", &[&format!("{}", gone), &size_text(bytes)]) } else { tf("{} Projekte entfernt, {} frei; {} bleiben, weil dort ein Auftrag läuft", &[&format!("{}", gone), &size_text(bytes), &format!("{}", kept)]) })
            } else {
                Ok(tf("{} frei", &[&size_text(remove(&id, "")?)]))
            }
        })));
    }

    /// forget the pairing and remove everything this machine kept for it
    pub fn leave(&mut self, ui: &mut Ui) {
        self.set_lending(false);
        if !self.demo
            && let Err(e) = cleanup::purge(&self.worker_dir)
        {
            // (the pairing stays: what is left is found again by a second try)
            ui.toast(IB_WARNING, t("Nicht alles entfernt"), &e, 0);
            return;
        }
        self.wcfg = None;
        self.projects.clear();
        self.go(Page::Connect);
        ui.toast(IB_SUCCESS, t("Kopplung aufgehoben"), t("Auf diesem Gerät ist nichts mehr von Build Balancer übrig."), 0);
    }

    // ---------------------------------------------------------------- connect

    /// the button of the page "Connect": pair this machine, or make it the main machine
    pub fn connect(&mut self, ui: &mut Ui) {
        if self.connect_task.is_some() {
            return;
        }
        let (mut addr, mut secret) = (String::from(self.f_addr.trim()), String::from(self.f_secret.trim()));
        // a whole line pasted into the first field
        let line = format!("{} {}", addr, secret);
        if let Some((a, s)) = bb_worker::join::parse_line(&line).or_else(|| ops::parse_setup_line(&line)) {
            (addr, secret) = (a, s);
        }
        if addr.is_empty() || secret.is_empty() {
            ui.toast(IB_WARNING, t("Es fehlt noch etwas"), t("Adresse und Code (oder Schlüssel) eintragen – oder die ganze Zeile einfügen."), 0);
            return;
        }
        let name = String::from(self.f_name.trim());
        if self.demo {
            ui.toast(IB_INFO, t("Demo"), t("In der Demo wird nichts verbunden."), 0);
            return;
        }
        if self.role == 0 {
            let dir = self.worker_dir.clone();
            self.connect_task = Some(ui.spawn(spawn_blocking(move || {
                let mut cfg = bb_worker::join::fresh_config(&dir);
                if !name.is_empty() {
                    cfg.name = name;
                }
                let cfg = bb_worker::join::pair(&dir, &addr, &secret, cfg, &mut |_| {})?;
                Ok(tf("Gekoppelt mit {} als {}", &[&cfg.main_name, &cfg.name]))
            })));
        } else {
            let dir = self.main_dir.clone();
            self.connect_task = Some(ui.spawn(spawn_blocking(move || {
                let m = ops::setup(&dir, &addr, &secret, (!name.is_empty()).then_some(name.as_str()), true)?;
                Ok(tf("{} ist jetzt das Hauptgerät von {}", &[&m.name, &m.relay]))
            })));
        }
    }

    // ---------------------------------------------------------------- the main machine

    pub fn refresh_fleet(&mut self, ui: &mut Ui) {
        if self.demo || !self.is_main() || self.fleet_task.is_some() {
            return;
        }
        let dir = self.main_dir.clone();
        self.fleet_task = Some(ui.spawn(spawn_blocking(move || {
            let ctx = Ctx::load(&dir)?;
            let mut views = bb_main::fleet::fleet(&ctx)?;
            bb_main::direct::look(&ctx, &mut views, false);
            Ok(views)
        })));
    }

    fn refresh_jobs(&mut self, ui: &mut Ui) {
        if self.demo || !self.is_main() || self.jobs_task.is_some() {
            return;
        }
        let (dir, sel) = (self.main_dir.clone(), self.job_sel.clone());
        let project = self.project.as_ref().map_or(String::new(), |p| p.id.clone());
        self.jobs_task = Some(ui.spawn(spawn_blocking(move || {
            let ctx = Ctx::load(&dir)?;
            let all = records::pick_shown(&ctx, 60, &sel, &project);
            let log = all.iter().find(|r| r.id == sel).map(|r| bb_main::jobs::log_tail(&ctx, r, 400)).unwrap_or_default();
            records::tidy(&dir);
            Ok((all, log))
        })));
    }

    /// open a pairing: the code shows as soon as the relay has the slot
    pub fn pair(&mut self, ui: &mut Ui) {
        if self.pair_begin.is_some() || self.pairing.is_some() {
            return;
        }
        if self.demo {
            self.pairing = Some(crate::pages::demo_pairing());
            return;
        }
        let dir = self.main_dir.clone();
        self.pair_begin = Some(ui.spawn(spawn_blocking(move || ops::pair_begin(&Ctx::load(&dir)?, ops::PAIR_MINUTES))));
    }

    pub fn pair_cancel(&mut self) {
        self.pairing = None;
        self.pair_wait = None; // dropping the task tells its loop to stop
    }

    /// something the main machine does that ends in one line: unpair, clean, cancel, fetch
    pub fn act(&mut self, ui: &mut Ui, f: impl FnOnce(&mut Ctx) -> Result<String, String> + Send + 'static) {
        if self.demo {
            ui.toast(IB_INFO, t("Demo"), t("In der Demo wird nichts verändert."), 0);
            return;
        }
        if self.act_task.is_some() {
            return;
        }
        let dir = self.main_dir.clone();
        self.act_task = Some(ui.spawn(spawn_blocking(move || f(&mut Ctx::load(&dir)?))));
    }

    /// Send what the sliders of a worker's card say.  Its next status tells whether it took it
    /// (poll_tasks); the card waits for that.
    /// (`worker` comes from the card: while the machines page is drawn, its cards hold the fleet)
    pub fn send_offer(&mut self, ui: &mut Ui, worker: PairedWorker) {
        let Some(e) = self.offer_edit.clone().filter(|e| e.worker == worker.id) else { return };
        if !e.now.disk.is_empty() && e.now.disk.iter().all(|d| *d == 0) {
            ui.toast(IB_WARNING, t("Nicht möglich"), t("Mindestens ein Laufwerk muss Platz für Projekte hergeben."), 0);
            return;
        }
        let mut change = e.change();
        self.offer_edit = None;
        if change.is_empty() {
            return;
        }
        if self.demo {
            ui.toast(IB_INFO, t("Demo"), t("In der Demo wird nichts verändert."), 0);
            return;
        }
        if self.offer_task.is_some() {
            return;
        }
        let dir = self.main_dir.clone();
        self.offer_task = Some(ui.spawn(spawn_blocking(move || {
            let id = ops::set_offer(&Ctx::load(&dir)?, &worker, &mut change)?;
            // (an answer comes within seconds; one that is offline gets a minute to come back)
            Ok(OfferSent { worker: worker.id.clone(), name: worker.name.clone(), change: id, until: bb_core::util::tick_ms() + 60_000 })
        })));
    }

    /// Show a picture of a worker's screen in its card (a new one), or put it away again.
    pub fn toggle_shot(&mut self, ui: &mut Ui, worker: &PairedWorker) {
        if self.shot_worker.as_ref().is_some_and(|w| w.id == worker.id) {
            // (one on its way is dropped when it comes: show_shot)
            (self.shot_worker, self.shot) = (None, None);
            self.shot_error.clear();
            return;
        }
        self.take_shot(ui, worker);
    }

    /// Ask a worker for a picture of its screen; its card shows it once it came.  One at a
    /// time: the buttons wait while a picture is on its way (shot_busy).
    pub fn take_shot(&mut self, ui: &mut Ui, worker: &PairedWorker) {
        if self.shot_task.is_some() {
            return;
        }
        if self.shot_worker.as_ref().is_none_or(|w| w.id != worker.id) {
            self.shot = None;
        }
        self.shot_worker = Some(worker.clone());
        self.shot_error.clear();
        if self.demo {
            self.show_shot(ShotTaken { worker: worker.id.clone(), png: Vec::new(), surface: demo_screen(), time: now() });
            return;
        }
        let (dir, worker) = (self.main_dir.clone(), worker.clone());
        self.shot_task = Some(ui.spawn(spawn_blocking(move || {
            let ctx = Ctx::load(&dir)?;
            let shot = ops::take_shot(&ctx, &worker, 90)?;
            // (through a file in the main machine's folder, which goes again at once)
            let file = plat::fs::join(&ctx.dir, &format!("shots/{}.png", shot.id));
            let fetched = ops::fetch_shot(&ctx, &shot, &file);
            let png = plat::read_file(&file);
            plat::delete(&file);
            fetched?;
            let png = png.ok_or("the picture did not arrive")?;
            let surface = img_core::io::decode(&png).map_err(|e| format!("the picture cannot be read (error {})", e))?;
            Ok(ShotTaken { worker: worker.id.clone(), png, surface, time: shot.time })
        })));
    }

    /// whether a picture of a screen is on its way
    pub fn shot_busy(&self) -> bool {
        self.shot_task.is_some()
    }

    fn show_shot(&mut self, s: ShotTaken) {
        let Some(w) = self.shot_worker.as_ref().filter(|w| w.id == s.worker) else { return };
        // (a new picture is a new Rc: the view fits it)
        self.shot_view.label = tf("Bildschirm von „{}“", &[&w.name]);
        self.shot_ver = self.shot_ver.wrapping_add(1);
        self.shot = Some(ShotShown { png: s.png, surface: Rc::new(s.surface), time: s.time, date: plat::date().0, ver: self.shot_ver });
    }

    /// "Speichern unter …": the dialog starts at NAME-screen-DATE.png in the pictures folder
    pub fn ask_save_shot(&mut self) {
        let (Some(s), Some(w)) = (&self.shot, &self.shot_worker) else { return };
        let safe: String = w.name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
        let d = &s.date;
        let name = format!("{}-screen-{:04}-{:02}-{:02}_{:02}-{:02}-{:02}.png", safe, d.year, d.month, d.day, d.hour, d.min, d.sec);
        let home = plat::home().unwrap_or_default();
        let pictures = plat::fs::join(&home, "Pictures");
        let dir = if plat::file_exists(&pictures) == 2 { pictures } else { home };
        self.shot_path = if dir.is_empty() { name } else { plat::fs::join(&dir, &name) };
        self.shot_save.set(1);
    }

    /// Write the picture the dialog shows into the PNG file `path`.
    pub fn save_shot(&mut self, ui: &mut Ui, path: &str) {
        let Some(s) = &self.shot else { return };
        if self.demo {
            ui.toast(IB_INFO, t("Demo"), t("In der Demo wird nichts gespeichert."), 0);
        } else if bb_core::util::put_file(path, &s.png) {
            ui.toast(IB_SUCCESS, t("Gespeichert"), path, 0);
        } else {
            ui.toast(IB_ERROR, t("Nicht gespeichert"), &tf("{} lässt sich nicht schreiben.", &[path]), 12_000);
        }
    }

    /// Show a worker's load in its card, or put it away again.  While it shows, the worker
    /// is asked to look at its machine every two seconds (tick).
    pub fn toggle_load(&mut self, ui: &mut Ui, worker: &PairedWorker) {
        if self.load_worker.as_ref().is_some_and(|w| w.id == worker.id) {
            self.load_worker = None;
            return;
        }
        self.load_worker = Some(worker.clone());
        self.watch(ui);
        self.refresh_fleet(ui);
    }

    /// tell the worker whose load shows that someone is looking (the word lasts WATCH_SECS)
    fn watch(&mut self, ui: &mut Ui) {
        let Some(worker) = self.load_worker.clone() else { return };
        if self.demo || self.watch_task.is_some() {
            return;
        }
        let dir = self.main_dir.clone();
        self.watch_task = Some(ui.spawn(spawn_blocking(move || ops::watch(&Ctx::load(&dir)?, &worker).map(|_| String::new()))));
    }

    /// whether a change sent to this worker waits for its answer
    pub fn offer_waits(&self, worker: &str) -> bool {
        self.offer_task.is_some() || self.offer_sent.iter().any(|s| s.worker == worker)
    }

    /// the changes the workers answered, as the fleet just loaded says
    fn offer_answers(&mut self, ui: &mut Ui) {
        let now = bb_core::util::tick_ms();
        let fleet = &self.fleet;
        self.offer_sent.retain(|sent| {
            let status = fleet.iter().find(|v| v.paired.id == sent.worker).and_then(|v| v.status.as_ref());
            match status.filter(|s| s.offer_change == sent.change) {
                Some(s) if s.offer_error.is_empty() => {
                    // (by itself: what that is, it measures from now on)
                    let what = if s.auto {
                        tf("von selbst, was dort gerade frei ist · {} für Projekte", &[&size_text(s.offer.disk)])
                    } else {
                        tf("{} Prozessoren, {} RAM, {} für Projekte", &[&format!("{}", s.offer.cpu), &size_text(s.offer.ram), &size_text(s.offer.disk)])
                    };
                    ui.toast(IB_SUCCESS, &tf("{} verleiht jetzt", &[&sent.name]), &what, 0);
                    false
                }
                Some(s) => {
                    ui.toast(IB_ERROR, &tf("{} hat die Änderung nicht übernommen", &[&sent.name]), &s.offer_error, 12_000);
                    false
                }
                None if now >= sent.until => {
                    ui.toast(IB_INFO, &tf("{} hat noch nicht geantwortet", &[&sent.name]), t("Es übernimmt die Änderung, sobald es wieder online ist."), 0);
                    false
                }
                None => true,
            }
        });
    }

    pub fn select_job(&mut self, ui: &mut Ui, id: &str) {
        self.job_sel = String::from(id);
        self.job_log.clear();
        if self.demo {
            self.job_log = String::from(crate::pages::DEMO_LOG);
        }
        self.jobs_task = None;
        self.refresh_jobs(ui);
    }

    /// read the records of the jobs now, whatever look at them is on its way
    pub fn look_at_jobs(&mut self, ui: &mut Ui) {
        self.jobs_task = None;
        self.refresh_jobs(ui);
    }

    pub fn open_project(&mut self, dir: String) {
        self.project_error.clear();
        self.project = if plat::file_exists(&plat::fs::join(&dir, bb_main::conf::PROJECT_FILE)) == 1 {
            match Project::load(&dir) {
                Ok(p) => Some(p),
                Err(e) => {
                    self.project_error = e;
                    None
                }
            }
        } else {
            None
        };
        self.project_dir = dir;
        if !self.demo {
            let path = plat::fs::join(&self.main_dir, "app.ini");
            let mut prefs = base::Ini::load(&path);
            prefs.set("project", "dir", &self.project_dir);
            prefs.save(&path);
        }
    }

    /// send a job: a task of the project (`task` its name) or the command of the text field
    pub fn run(&mut self, ui: &mut Ui, task: Option<String>) {
        if self.run_task.is_some() {
            return;
        }
        if self.demo {
            ui.toast(IB_INFO, t("Demo"), t("In der Demo wird nichts gestartet."), 0);
            return;
        }
        let Some(project) = self.project.clone() else { return };
        let worker = if self.run_on >= crate::each::FIRST_MACHINE { self.fleet.get((self.run_on - crate::each::FIRST_MACHINE) as usize).map(|v| v.paired.name.clone()).unwrap_or_default() } else { String::new() };
        // (urgent: whoever clicks here waits for it, and agents fill the queue with their jobs)
        let req = match &task {
            Some(name) => {
                let Ok(t) = project.task(name) else { return };
                Request {
                    worker: if worker.is_empty() { t.worker.clone() } else { worker },
                    needs: t.needs.clone(),
                    cpu: t.cpu,
                    ram: t.ram,
                    timeout: t.timeout,
                    argv: t.argv.clone(),
                    script: t.script.clone(),
                    shell: if t.script.is_empty() { String::new() } else if t.shell.is_empty() { String::from("default") } else { t.shell.clone() },
                    systems: t.systems.clone(),
                    cwd: t.cwd.clone(),
                    env: t.env.clone(),
                    outputs: t.outputs.clone(),
                    slot: t.slot.clone(),
                    label: t.name.clone(),
                    sync: true,
                    urgent: true,
                    notify: true,
                    ..Request::default()
                }
            }
            None => {
                let argv = bb_main::conf::split_args(&self.f_cmd);
                if argv.is_empty() {
                    ui.toast(IB_WARNING, t("Kein Befehl"), t("Einen Befehl eintragen, zum Beispiel: cargo build --release"), 0);
                    return;
                }
                Request { worker, argv, outputs: bb_main::conf::split_list(&self.f_out), sync: true, urgent: true, notify: true, ..Request::default() }
            }
        };
        let mode = crate::each::mode(self.run_on, task.and_then(|n| project.task(&n).ok()).map_or("", |t| t.each));
        if !mode.is_empty() {
            crate::each::start(self, ui, project, req, mode);
            return;
        }
        let dir = self.main_dir.clone();
        self.run_task = Some(ui.spawn(spawn_blocking(move || {
            let ctx = Ctx::load(&dir)?;
            let mut views = bb_main::fleet::fleet(&ctx)?;
            bb_main::jobs::submit(&ctx, Some(&project), &req, &mut views, &mut |_| {})
        })));
    }

    // ---------------------------------------------------------------- the clock

    /// once a second: what the open page shows is brought up to date
    pub fn tick(&mut self, ui: &mut Ui) {
        self.ticks += 1;
        if self.demo {
            return;
        }
        self.notify_tick(ui, self.ticks);
        // an update that waited for the jobs here, or one that was asked for from outside: the
        // main machine's word, or `bb-worker update` that replaced the programs already
        if self.upd_waiting {
            self.update_now(ui);
        }
        let wanted = self.engine.as_ref().map_or(0, |e| e.w.restart.load(core::sync::atomic::Ordering::Relaxed));
        if wanted == bb_worker::engine::RESTART_ONLY {
            // the programs were replaced already -- by `bb-worker update`, `bb update`, an
            // installer --: start again as soon as that cuts no job off (an update of this window's
            // own ends in a restart by itself)
            if self.upd_install.is_none() && !self.restart_failed && self.engine.as_ref().is_some_and(|e| e.hold()) {
                self.restart_app(ui);
                return;
            }
        } else if wanted != 0 && self.upd_install.is_none() && !self.upd_waiting && bb_core::util::tick_ms() >= self.upd_retry_at {
            // the main machine's word: taken from the engine now, and tried again from here if it fails
            if let Some(e) = &self.engine {
                e.w.restart.swap(0, core::sync::atomic::Ordering::Relaxed);
            }
            self.upd_ordered = true;
            self.update_now(ui);
        }
        // the worker that lends in the background: what it does, and that it does -- one that
        // ended (it was stopped, it crashed) is started again while the switch is on
        if self.engine_busy && self.engine.is_none() {
            self.bg = bb_core::j::load::<bb_worker::engine::LocalStatus>(&bb_worker::engine::status_file(&self.worker_dir));
            self.wstatus = self.background().map(|b| b.status.clone());
            if self.ticks % 3 == 0 && self.lend != 0 && bb_core::util::tick_ms() > self.bg_launched + 15_000 && !bb_worker::engine::lends(&self.worker_dir) {
                self.engine_busy = false;
                self.set_lending(true);
            }
        }
        // this machine: cheap, and the navigation shows its running jobs on every page
        if let Some(e) = &self.engine {
            self.wstatus = e.status();
        }
        if self.is_worker() && (self.page == Page::Worker || self.ticks % 5 == 0) {
            self.projects = cleanup::projects(&self.worker_dir);
        }
        // (a drive that was plugged in shows within a few seconds)
        if self.is_worker() && self.page == Page::Worker && self.ticks % 3 == 1 {
            self.refresh_drives();
        }
        if self.wcfg.is_some() && self.ticks % 3 == 0 && !self.offer_dirty {
            // settings changed from outside (bb-worker config)
            if let Some(c) = config::load(&self.worker_dir) {
                self.wcfg = Some(c);
            }
        }
        // the main machine changed what this machine lends: the sliders follow (above), and a
        // note says who moved them
        let reply = match &self.engine {
            Some(e) => Some(e.w.offer_reply.lock().clone()),
            None => self.background().map(|b| (b.offer_change.clone(), b.offer_error.clone())),
        };
        if let Some(reply) = reply {
            // (an engine started anew has told of none)
            if reply != self.offer_told && !reply.0.is_empty() {
                let main = self.wcfg.as_ref().map(|c| c.main_name.clone()).unwrap_or_default();
                if reply.1.is_empty() {
                    ui.toast(IB_INFO, t("Vom Hauptgerät geändert"), &tf("„{}“ hat eingestellt, was dieses Gerät verleiht.", &[&main]), 0);
                    // (the sliders show it now, not with the next look at the file)
                    if let Some(c) = config::load(&self.worker_dir).filter(|_| !self.offer_dirty) {
                        self.wcfg = Some(c);
                    }
                } else {
                    ui.toast(IB_WARNING, t("Änderung des Hauptgeräts nicht übernommen"), &reply.1, 12_000);
                }
                self.offer_told = reply;
            }
        }
        // a worker's load shows: it is asked to go on looking, and what it tells is fetched as
        // often as it looks
        // (a machine that was unpaired meanwhile is looked at no more; one that is offline,
        // or too old to tell, is not asked -- the words would only pile up in its inbox)
        if self.fleet_loaded && self.load_worker.as_ref().is_some_and(|w| !self.fleet.iter().any(|v| v.paired.id == w.id)) {
            self.load_worker = None;
        }
        let watching = self.page == Page::Fleet && self.load_worker.as_ref().is_some_and(|w| self.fleet.iter().any(|v| v.paired.id == w.id && v.online && v.status.as_ref().is_some_and(|s| s.knows_load())));
        if watching && self.ticks % 12 == 0 {
            self.watch(ui);
        }
        match self.page {
            _ if watching && self.ticks % 2 == 0 => self.refresh_fleet(ui),
            // (a change sent to a worker: its answer is looked for every other second)
            _ if !self.offer_sent.is_empty() && self.ticks % 2 == 1 => self.refresh_fleet(ui),
            Page::Fleet | Page::Project if self.ticks % 4 == 1 => self.refresh_fleet(ui),
            Page::Jobs if self.ticks % 2 == 1 => self.refresh_jobs(ui),
            _ => {}
        }
        if self.ticks % 6 == 0 || self.page == Page::Project && self.ticks % 2 == 1 && crate::each::open(self) {
            self.refresh_jobs(ui);
        }
        ui.invalidate();
    }

    pub fn refresh(&mut self, ui: &mut Ui) {
        self.refresh_fleet(ui);
        self.refresh_jobs(ui);
        if self.is_worker() {
            self.projects = cleanup::projects(&self.worker_dir);
            self.refresh_drives();
        }
    }

    /// the drives, and what the projects take in each place
    pub fn refresh_drives(&mut self) {
        if self.demo {
            return;
        }
        self.volumes = bb_exec::sys::volumes();
        self.place_used = match &self.wcfg {
            Some(c) => config::places(&self.worker_dir, c).into_iter().map(|p| (p.path.clone(), config::workspaces_in(&p.root).iter().map(|w| w.bytes).sum())).collect(),
            None => Vec::new(),
        };
    }

    /// which of the drives holds the data folder
    pub fn data_volume(&self) -> Option<usize> {
        if self.demo {
            return Some(0);
        }
        // (the folder may not be there yet: the nearest one above it that is)
        let mut p = self.worker_dir.as_str();
        let dev = loop {
            if let Some(m) = plat::fs::stat(p) {
                break m.dev;
            }
            let up = plat::fs::parent(p);
            if up.is_empty() || up == p {
                return None;
            }
            p = up;
        };
        self.volumes.iter().position(|v| plat::fs::stat(&v.path).is_some_and(|m| m.dev == dev))
    }

    /// take what the background tasks finished
    pub fn poll_tasks(&mut self, ui: &mut Ui) {
        self.poll_remote(ui);
        self.poll_files(ui);
        self.poll_terms(ui);
        self.notify_poll(ui);
        if let Some(r) = done(&mut self.upd_check) {
            match r {
                Ok(c) => self.upd_found = Some(c),
                Err(e) => self.upd_error = e,
            }
        }
        if let Some(r) = done(&mut self.upd_install) {
            match r {
                Ok(Some(_)) => {
                    self.restart_app(ui);
                    return;
                }
                Ok(None) => {
                    self.release_jobs();
                    if let Some(en) = &self.engine {
                        bb_worker::update::tell(&en.w, "");
                        // (one that does not get on starts again all the same: tick)
                        if self.upd_ordered {
                            bb_worker::stuck::start_again(&en.w);
                        }
                    }
                    (self.upd_ordered, self.upd_tries) = (false, 0);
                    self.upd_found = Some(bb_update::Check { current: String::from(bb_core::VERSION), latest: String::from(bb_core::VERSION), newer: false });
                }
                Err(e) => {
                    self.release_jobs();
                    // (whoever asked from afar sees nothing of this window)
                    if let Some(en) = self.engine.as_ref().filter(|_| self.upd_ordered) {
                        bb_worker::update::tell(&en.w, &e);
                    }
                    self.upd_tries += 1;
                    if self.upd_ordered && self.engine.as_ref().is_some_and(|en| bb_worker::stuck::start_again(&en.w)) {
                        (self.upd_ordered, self.upd_tries) = (false, 0);
                    } else if self.upd_ordered && self.upd_tries < 4 {
                        // asked for from afar: a download can fail, so once more in a minute
                        self.upd_retry_at = bb_core::util::tick_ms() + 60_000;
                        if let Some(en) = &self.engine {
                            en.w.restart.fetch_max(bb_worker::engine::RESTART_UPDATE, core::sync::atomic::Ordering::Relaxed);
                        }
                    } else {
                        (self.upd_ordered, self.upd_tries) = (false, 0);
                        ui.toast(IB_ERROR, t("Update fehlgeschlagen"), &e, 15_000);
                    }
                }
            }
        }
        if let Some(r) = done(&mut self.connect_task) {
            match r {
                Ok(msg) => {
                    ui.toast(IB_SUCCESS, t("Verbunden"), &msg, 0);
                    self.f_secret.clear();
                    let was_worker = self.is_worker();
                    self.wcfg = config::load(&self.worker_dir);
                    self.main = ops::main_config(&self.main_dir);
                    if self.role == 0 && self.wcfg.is_some() {
                        if !was_worker || self.engine.is_none() {
                            self.set_lending(false);
                            self.set_lending(true);
                        }
                        self.ensure_autostart(ui);
                        self.go(Page::Worker);
                    } else if self.main.is_some() {
                        self.go(Page::Fleet);
                        self.refresh_fleet(ui);
                    }
                }
                Err(e) => {
                    ui.toast(IB_ERROR, t("Das hat nicht geklappt"), &e, 12_000);
                }
            }
        }
        if let Some(r) = done(&mut self.clean_task) {
            match r {
                Ok(msg) => ui.toast(IB_SUCCESS, t("Entfernt"), &msg, 0),
                Err(e) => ui.toast(IB_WARNING, t("Nicht entfernt"), &e, 10_000),
            };
            self.projects = cleanup::projects(&self.worker_dir);
            self.refresh_drives();
            if core::mem::take(&mut self.give_up_pending) {
                self.give_up(ui);
            }
        }
        if let Some(r) = done(&mut self.fleet_task) {
            self.fleet_loaded = true;
            match r {
                Ok(v) => {
                    self.fleet = v;
                    self.fleet_error.clear();
                }
                Err(e) => self.fleet_error = e,
            }
            self.offer_answers(ui);
        }
        // (a worker that does not hear it goes on looking every ten seconds: nothing to say)
        let _ = done(&mut self.watch_task);
        if let Some(r) = done(&mut self.shot_task) {
            match r {
                Ok(s) => self.show_shot(s),
                Err(e) if self.shot_worker.is_some() => self.shot_error = e,
                Err(_) => {}
            }
        }
        if let Some(r) = done(&mut self.offer_task) {
            match r {
                Ok(sent) => {
                    self.offer_sent.retain(|s| s.worker != sent.worker);
                    self.offer_sent.push(sent);
                    self.refresh_fleet(ui);
                }
                Err(e) => {
                    ui.toast(IB_ERROR, t("Nicht geschickt"), &e, 12_000);
                }
            }
        }
        if let Some(r) = done(&mut self.pair_begin) {
            match r {
                Ok(p) => {
                    // wait for the other machine until the code runs out or the card is closed
                    let (dir, p2) = (self.main_dir.clone(), p.clone());
                    self.pair_wait = Some(ui.spawn(spawn_cancellable(move |stop| {
                        let mut ctx = Ctx::load(&dir)?;
                        loop {
                            if stop.is_cancelled() {
                                return Err(String::new());
                            }
                            if let Some(w) = ops::pair_poll(&mut ctx, &p2, 5)? {
                                return Ok(w);
                            }
                        }
                    })));
                    self.pairing = Some(p);
                }
                Err(e) => {
                    ui.toast(IB_ERROR, t("Kein Code"), &e, 10_000);
                }
            }
        }
        if let Some(r) = done(&mut self.pair_wait) {
            self.pairing = None;
            match r {
                Ok(w) => {
                    ui.toast(IB_SUCCESS, t("Gerät gekoppelt"), &tf("{} ({}) gehört jetzt dazu.", &[&w.name, &w.os]), 0);
                    self.refresh_fleet(ui);
                }
                Err(e) if !e.is_empty() => {
                    ui.toast(IB_WARNING, t("Nicht gekoppelt"), &e, 10_000);
                }
                Err(_) => {}
            }
        }
        if let Some(r) = done(&mut self.act_task) {
            match r {
                Ok(msg) => ui.toast(IB_SUCCESS, t("Erledigt"), &msg, 0),
                Err(e) => ui.toast(IB_ERROR, t("Das hat nicht geklappt"), &e, 12_000),
            };
            self.keep.tried(&self.main_dir);
            // (a list that was asked for before does not know of it yet)
            self.fleet_task = None;
            self.refresh_fleet(ui);
            self.jobs_task = None;
            self.refresh_jobs(ui);
        }
        if let Some(r) = done(&mut self.jobs_task) {
            if let Ok((jobs, log)) = r {
                self.jobs = jobs;
                if !self.job_sel.is_empty() {
                    self.job_log = log;
                }
            }
        }
        crate::each::poll(self, ui);
        if let Some(r) = done(&mut self.run_task) {
            match r {
                Ok(rec) => {
                    ui.toast(IB_SUCCESS, t("Auftrag unterwegs"), &if rec.open() { tf("{} geht an das erste freie von: {}.", &[&rec.id, &rec.offered_names.join(", ")]) } else { tf("{} läuft auf {}.", &[&rec.id, &rec.worker]) }, 0);
                    self.job_sel = rec.id.clone();
                    self.job_log.clear();
                    self.go(Page::Jobs);
                    // (a look already on its way would bring the log of the one before)
                    self.look_at_jobs(ui);
                }
                Err(e) => {
                    ui.toast(IB_ERROR, t("Nicht gestartet"), &e, 15_000);
                }
            }
        }
    }

    // ---------------------------------------------------------------- the end

    /// the window is to close: true keeps it open (a question is on the screen)
    pub fn close_asked(&mut self) -> bool {
        let running = self.engine.as_ref().map_or(0, |e| e.w.sched.lock().running.len());
        if running > 0 && !self.close_ok {
            self.ask_close.set(1);
            return true;
        }
        false
    }

    pub fn close_anyway(&mut self, ui: &mut Ui) {
        self.close_ok = true;
        ui.quit();
    }

    pub fn shutdown(&mut self) {
        self.end_terms();
        self.notify_end();
        if let Some(e) = self.engine.take() {
            e.stop();
        }
        // (the worker would end the live view by itself a few seconds later)
        if let Some(r) = self.remote.take() {
            r.end_now();
        }
    }
}

/// the demo's picture of a worker's screen: a desktop with a terminal and a window, drawn
/// here (nothing of the machine the README's pictures are taken on)
pub fn demo_screen() -> gfx::Surface {
    let (w, h) = (1600, 900);
    let mut sf = gfx::Surface::new(w, h, gfx::FMT_PARGB);
    for y in 0..h {
        let k = (y * 64 / h) as u32;
        fill(&mut sf, [0, y, w, y + 1], (0x1d + k / 2) << 16 | (0x3b + k / 2) << 8 | (0x5e + k));
    }
    // a terminal with a build in it
    fill(&mut sf, [110, 100, 900, 640], 0x0c0c0c);
    fill(&mut sf, [110, 100, 900, 134], 0x2b2b2b);
    let lines: [(i32, u32); 14] = [
        (420, 0xcccccc), (300, 0x6a9955), (340, 0x6a9955), (280, 0x6a9955), (360, 0x6a9955), (310, 0x6a9955), (390, 0x6a9955),
        (260, 0x6a9955), (330, 0x6a9955), (300, 0x6a9955), (520, 0x4ec9b0), (0, 0), (200, 0xcccccc), (16, 0xcccccc),
    ];
    for (i, (len, rgb)) in lines.iter().enumerate() {
        let y = 156 + i as i32 * 24;
        fill(&mut sf, [132, y, 132 + len, y + 9], *rgb);
    }
    // a window over it
    fill(&mut sf, [760, 250, 1470, 770], 0xf6f6f6);
    fill(&mut sf, [760, 250, 1470, 286], 0xe3e3e3);
    fill(&mut sf, [790, 316, 1080, 336], 0x3a3a3a);
    for i in 0..6 {
        let y = 366 + i * 40;
        fill(&mut sf, [790, y, 1440 - i * 60, y + 10], 0xb8b8b8);
    }
    fill(&mut sf, [1290, 700, 1440, 740], 0x2f6fd0);
    // the task bar
    fill(&mut sf, [0, h - 48, w, h], 0x1f1f1f);
    for i in 0..5 {
        let x = 700 + i * 44;
        fill(&mut sf, [x, h - 38, x + 30, h - 10], if i == 2 { 0x4d8ee6 } else { 0x6b6b6b });
    }
    sf
}

/// an opaque rectangle (x0, y0, x1, y1) of 0xRRGGBB into a FMT_PARGB surface
fn fill(sf: &mut gfx::Surface, r: [i32; 4], rgb: u32) {
    let px = (0xFF00_0000 | rgb).to_le_bytes();
    for y in r[1].max(0)..r[3].min(sf.h) {
        let row = y as usize * sf.stride as usize;
        for x in r[0].max(0)..r[2].min(sf.w) {
            let at = row + x as usize * 4;
            sf.px[at..at + 4].copy_from_slice(&px);
        }
    }
}

/// the result of a task that finished (the slot is free again)
pub(crate) fn done<T>(slot: &mut Outcome<T>) -> Option<Result<T, String>> {
    if !slot.as_ref().is_some_and(|t| t.is_done()) {
        return None;
    }
    slot.take().and_then(|t| t.take())
}

// what the demo and the pages build records from
pub fn offer(cpu: u32, ram_gib: u64, disk_gib: u64) -> Offer {
    Offer { cpu, ram: ram_gib << 30, disk: disk_gib << 30, jobs: 4 }
}

pub fn brief(id: &str, project: &str, state: &str, cpu: u32, command: &str) -> JobBrief {
    JobBrief { id: String::from(id), project: String::from(project), slot: String::from("main"), state: String::from(state), cpu, ram: 0, started: now() - 95, command: String::from(command), ..JobBrief::default() }
}

/// a program of the demo's task lists: processes, tenths of a percent of the processors, MiB, percent of the graphics processor
pub fn task(name: &str, count: u32, cpu: u32, ram_mib: u64, gpu: u32, job: bool) -> proto::TaskBrief {
    proto::TaskBrief { name: String::from(name), count, cpu, ram: ram_mib << 20, gpu, job }
}

pub fn tools(names: &[&str]) -> Vec<Tool> {
    names.iter().map(|n| Tool { name: String::from(*n), version: String::new(), path: String::new() }).collect()
}

pub fn workspace(id: &str, name: &str, gib10: u64, days: i64) -> Workspace {
    Workspace { project_id: String::from(id), project: String::from(name), slot: String::from("main"), bytes: (gib10 << 30) / 10, used: now() - days * 86_400 - 3600 }
}
