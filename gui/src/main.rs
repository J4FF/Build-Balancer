// BuildBalancer -- the desktop app: one window for a machine that lends its power, for the
// main machine, or both.  It is a window around the same code the command-line programs use
// (bb_worker's engine runs inside it, bb_main does the main machine's work).
//
//   BuildBalancer                       the window
//   BuildBalancer --demo                with made-up machines and jobs, nothing is contacted
//   BuildBalancer --config DIR          the main machine's config folder (as `bb --config`)
//   BuildBalancer --data DIR            the worker's data folder (as `bb-worker --data`)
//   BuildBalancer --shot FILE.png, --script FILE.uis ...   JFLib's test options (headless)
//
// Pages: "This machine" (what it lends, what runs, the projects kept here with one click to
// remove them), "Machines" (the workers of the main machine, adding one with a code), "Jobs",
// "Project" (run a project's tasks, on one machine or on one of every system), "Connect" (pair this machine or make it the main machine),
// "Settings" (look for a newer version, install it with one click: the app starts again by
// itself and the worker in it reconnects).
// Texts are German in the source and English through locales/ui.tsv, as JFLib's apps do it.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

mod clip;
mod each;
mod files;
mod keep;
mod pages;
mod remote;
mod rename;
mod state;
mod term;
mod tr;
mod vt;

use ui::*;

use crate::state::{Gui, Page};
use crate::tr::t;

const DESC: AppDesc = AppDesc { title: "Build Balancer", flags: AF_RESIZABLE | AF_SAVE_STATE | AF_SINGLE_INSTANCE, w: 1040, h: 720, min_w: 760, min_h: 520, ..AppDesc::NONE };

/// widget ids (repeated items take the ids after their base)
pub mod id {
    pub const NAV: u32 = 10;
    pub const NAV_ITEM: u32 = 20;
    pub const PAGE_SCROLL: u32 = 40;
    pub const START: u32 = 100;
    pub const WORKER: u32 = 200;
    pub const PROJECT_ROW: u32 = 400; // + 4 per project
    pub const FLEET: u32 = 1000;
    pub const FLEET_ROW: u32 = 1100; // + 64 per worker
    pub const JOBS: u32 = 4000;
    pub const JOB_ROW: u32 = 4100; // one per job
    /// "Vorziehen": a job that waits goes before the others
    pub const JOB_URGENT: u32 = 0x32000;
    pub const PROJECT: u32 = 6000;
    pub const TASK_ROW: u32 = 6100; // + 2 per task
    /// the last run on all systems: "Ergebnisse holen", + 1 per job
    pub const EACH: u32 = 0x35000;
    pub const DIALOG: u32 = 7000;
    pub const SETTINGS: u32 = 8000;
    /// the window of the live view of a worker's screen ("Fernsteuern")
    pub const REMOTE: u32 = 9000;
    /// the window of a device's folder ("Dateien"), its list and its "Hochladen …"
    pub const FILES: u32 = 9200;
    pub const FILES_FILEDLG: u32 = 0x18000;
    pub const FILES_LIST: u32 = 0x20000;
    /// which devices get the files that were dropped: the list, + 1 per device
    pub const FILES_TO: u32 = 0x24000;
    /// the transfers on their way, + 4 each: in the window of a device, and 0x2000 on in the
    /// card of all of them
    pub const FILES_MOVE: u32 = 0x28000;
    /// why they failed, + 2 each: in the window, and 0x1000 on on the page of the devices
    pub const FILES_FAILED: u32 = 0x2C000;
    /// another folder for the main machine's files ("Dieses Gerät")
    pub const SHARE_FILEDLG: u32 = 0x1C000;
    /// another name for a device: the pencil in its card, and 0x800 on the field, + 1 per device
    pub const RENAME: u32 = 0x37000;
    /// the terminals: the buttons in the cards, + 1 per device, the switch on "Dieses Gerät",
    /// and the windows (term.rs)
    pub const TERM: u32 = 0x33000;
    pub const TERM_SWITCH: u32 = 0x337FF;
    pub const TERM_WINDOW: u32 = 0x33800;
    pub const FILEDLG: u32 = 0x10000;
    /// after how many days finished jobs go: a card of the settings
    pub const KEEP: u32 = 0x30000;
    /// text pasted and copied in the live view (clip.rs)
    pub const CLIP: u32 = 0x36000;
    /// "Speichern unter …" of a picture of a worker's screen
    pub const SHOT_FILEDLG: u32 = 0x14000;
    /// the tick that refreshes what the pages show
    pub const TIMER: u32 = 1;
}

impl App for Gui {
    fn init(&mut self, ui: &mut Ui) -> bool {
        self.start(ui);
        ui.timer(id::TIMER, 1000);
        true
    }

    fn frame(&mut self, ui: &mut Ui) {
        self.poll_tasks(ui);
        ui.next_size(-1, -1);
        ui.box_begin(0, BOX_H, 0);
        nav(self, ui);
        ui.next_size(-1, -1);
        ui.scroll_begin(id::PAGE_SCROLL, SC_V | BOX_V | pad(24));
        match self.page {
            Page::Connect => pages::connect(self, ui),
            Page::Worker => pages::worker(self, ui),
            Page::Fleet => pages::fleet(self, ui),
            Page::Jobs => pages::jobs(self, ui),
            Page::Project => pages::project(self, ui),
            Page::Settings => pages::settings(self, ui),
        }
        ui.scroll_end();
        ui.box_end();
        pages::dialogs(self, ui);
        ui.toast_host();
        files::dialogs(self, ui);
        remote::window(self, ui);
        files::window(self, ui);
        term::windows(self, ui);
    }

    fn command(&mut self, ui: &mut Ui, id: u32, arg: u32) -> bool {
        match id {
            UIC_TIMER if arg == id::TIMER => {
                self.tick(ui);
                ui.timer(id::TIMER, 1000);
                true
            }
            UIC_DROP => {
                self.files_dropped(ui);
                true
            }
            // (another program has the keyboard: something may be copied there)
            UIC_ACTIVE if arg == 0 => {
                if let Some(r) = self.remote.as_mut() {
                    r.clip_here(false);
                }
                true
            }
            // a worker with running jobs is not closed by a slip of the hand
            UIC_CLOSE => self.close_asked(),
            UIC_EXIT => {
                self.shutdown();
                false
            }
            _ => false,
        }
    }
}

fn nav(g: &mut Gui, ui: &mut Ui) {
    ui.next_size(if g.nav.compact { 56 } else { 212 }, -1);
    ui.nav_begin(id::NAV, &mut g.nav);
    let mut nav = g.nav;
    ui.box_begin(0, BOX_H | BOX_XCENTER | pad(4), 6);
    if ui.nav_toggle(id::NAV + 1, t("Navigation umschalten"), &mut nav) & EV_ACT != 0 {
        g.nav = nav;
    }
    ui.box_end();
    let running = g.wstatus.as_ref().map_or(0, |s| s.running.len());
    let open_jobs = g.jobs.iter().filter(|j| !bb_core::proto::is_final(&j.state)).count();
    let badge = |n: usize| if n > 0 { Some(alloc::format!("{}", n)) } else { None };
    // a newer version shows at the settings, wherever the person is
    let news = g.upd_found.as_ref().filter(|c| c.newer).map(|_| alloc::string::String::from("1"));
    let items: [(Option<&str>, Page, u32, &str, Option<alloc::string::String>); 6] = [
        (None, Page::Worker, IC_POWER, t("Dieses Gerät"), badge(running)),
        (Some(t("Hauptgerät")), Page::Fleet, IC_GRID, t("Geräte"), None),
        (None, Page::Jobs, IC_HISTORY, t("Aufträge"), badge(open_jobs)),
        (None, Page::Project, IC_FOLDER, t("Projekt"), None),
        (None, Page::Connect, IC_LINK, t("Verbinden"), None),
        (None, Page::Settings, IC_SETTINGS, t("Einstellungen"), news),
    ];
    for (i, (section, page, icon, label, badge)) in items.iter().enumerate() {
        if *page == Page::Connect {
            ui.nav_footer();
        } else if let Some(s) = section {
            ui.nav_section(s);
        }
        if ui.nav_item(id::NAV_ITEM + i as u32, *icon, label, g.page == *page, badge.as_deref()) & EV_ACT != 0 {
            g.go(*page);
        }
    }
    ui.nav_end();
}

fn run() -> i32 {
    // a job's own process (bb_worker::host): started by the worker in this window, never by hand
    let all = plat::args();
    if all.get(1).is_some_and(|a| a == "--job-host") {
        return bb_worker::host::run(all.get(2).map_or("", |d| d.as_str()));
    }
    tr::install();
    let args = base::Args(plat::args());
    // Lending without a window: at login (autostart), or started by a window -- the worker of
    // this machine, which goes on when the window closes.  After an update it starts itself
    // again with the new version and takes its running jobs over.
    if args.flag("--background") {
        bb_update::at_start();
        let dir = bb_core::util::abs_path(&args.value("--data").map(alloc::string::String::from).unwrap_or_else(bb_worker::config::default_dir));
        let main_dir = bb_main::conf::config_dir(args.value("--config"));
        // (the window's switch was turned off, or this machine lends nothing: nothing to do)
        if base::Ini::load(&plat::fs::join(&main_dir, "app.ini")).get("worker", "lend") == Some("0") || bb_worker::config::load(&dir).is_none() {
            return 0;
        }
        plat::log_levels(plat::LOG_INFO, plat::LOG_INFO);
        // Lending starts at login from now on -- unless the owner switched that off in the
        // window (or this runs on other folders than the machine's own: a test).
        let own_folders = args.value("--data").is_none() && args.value("--config").is_none();
        let wanted = base::Ini::load(&plat::fs::join(&main_dir, "app.ini")).get("worker", "autostart") != Some("0");
        let exe = plat::current_exe().unwrap_or_default();
        let entry_right = plat::autostart::autostart_get() && plat::autostart::autostart_entry().is_some_and(|e| e.contains(&exe) && e.contains("--background"));
        if own_folders && wanted && !entry_right
            && let Err(e) = plat::autostart::autostart_set(true, &["--background"])
        {
            plat::log_warn("worker", &alloc::format!("lending at login could not be set up: {}", e));
        }
        let again: alloc::vec::Vec<alloc::string::String> = plat::args().iter().skip(1).cloned().collect();
        bb_worker::engine::follow_switch(&plat::fs::join(&main_dir, "app.ini"));
        return bb_worker::engine::run_again(&dir, &again);
    }
    // Started by the app itself after an update: the window that started this one is closing.
    // It holds the worker's data folder (and the claim to be the only window) until it is gone.
    let updated = args.value("--after-update").and_then(|p| p.parse::<u32>().ok());
    if let Some(pid) = updated {
        let end = bb_core::util::tick_ms() + 20_000;
        while bb_core::util::tick_ms() < end && bb_exec::sys::processes().iter().any(|p| p.pid == pid) {
            plat::sleep_ms(100);
        }
    }
    // what an update left behind: the files it replaced
    bb_update::at_start();
    let mut g = Gui::new(args.value("--config"), args.value("--data"), args.flag("--demo"));
    g.updated = updated.is_some();
    ui::launch(&DESC.translated(), g, &style::STYLE)
}

ui::main!(run());
