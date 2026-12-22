// background -- Build Balancer without its window (`BuildBalancer --background`): the one
// process of a person that lends (where this machine is a worker), shows the symbol in the
// notification area, and tells what happened (where it is the main machine and its owner
// switched that on)
//
//   run(args) -> exit code     at login (autostart), or started by the window
//   there(main_dir)            whether one runs
//   quit_request(main_dir)     the file that closes the window: "quit" in the symbol's menu
//
// The symbol is always this process's and never the window's, so there is one, whatever else
// is open: whoever holds background.lock in the config folder is the one, a second start ends.
// It follows the settings files -- lending switched on or off, telling switched on or off --
// and ends when there is nothing left to do for it.
//
// The symbol belongs to the main thread, which waits for the desktop's messages and looks at
// the files every two seconds.  The worker's engine and the watching (watch.rs) have threads
// of their own.  A desktop without a notification area shows no symbol; nothing else changes.
//
// For tests: with jfgui_TRAY_DRYRUN=1 (or --tray-dry-run, which a window of a script passes
// on) JFLib prints what it would show, a line in the file tray.click of the config folder is a
// click ("menu 5", "note 1", "symbol"), and what would open a window is printed instead.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use bb_core::util::{now, tick_ms};
use bb_main::notify::{self, Settings};
use bb_worker::engine::{self, LocalStatus};
use plat::sync::Mutex;
use plat::tray::{Note, Tray, TrayEvent, TrayIcon, TrayItem, TI_CHECKED, TI_DISABLED, TI_SEPARATOR};

use crate::tr::{t, tf};
use crate::watch;

/// the rows of the symbol's menu
const OPEN: u32 = 1;
const PAUSE: u32 = 2;
const PAUSE_LATER: u32 = 3;
const RESUME: u32 = 4;
const TELL: u32 = 5;
const QUIT: u32 = 6;
const QUIT_LATER: u32 = 7;

/// what follows once the engine ended
#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    Nothing,
    Pause,
    Quit,
}

fn lock_file(main_dir: &str) -> String {
    plat::fs::join(main_dir, "background.lock")
}

pub fn quit_request(main_dir: &str) -> String {
    plat::fs::join(main_dir, "quit.request")
}

/// whether this app runs without a window on these settings
pub fn there(main_dir: &str) -> bool {
    let path = lock_file(main_dir);
    plat::file_exists(&path) != 0 && plat::FileLock::acquire(&path).is_none()
}

/// Become the one -> its lock.  None: another one is there.  (Some(None): the folder takes no
/// lock, a disk that is full or read-only -- no reason not to lend.)
fn claim(main_dir: &str) -> Option<Option<plat::FileLock>> {
    let path = lock_file(main_dir);
    plat::mkdir(main_dir);
    // (one that ends or starts again lets go in a moment, and a look holds it for an instant)
    for _ in 0..25 {
        if let Some(l) = plat::FileLock::acquire(&path) {
            return Some(Some(l));
        }
        if plat::file_exists(&path) == 0 {
            return Some(None);
        }
        plat::sleep_ms(200);
    }
    None
}

/// what the settings files ask of this process
struct Wants {
    /// this machine is paired as a worker
    worker: bool,
    lend: bool,
    /// lending was stopped from the symbol's menu: the symbol stays, to go on with it
    paused: bool,
    /// this is the main machine
    main: bool,
    /// ... and tells what happened
    tell: bool,
}

struct Background {
    /// the worker's data folder, the main machine's config folder and its app.ini
    dir: String,
    main_dir: String,
    app_ini: String,
    /// this program's arguments, and those of them that name folders
    again: Vec<String>,
    folders: Vec<String>,
    dry: bool,
    lock: Option<plat::FileLock>,
    set: Settings,
    /// the engine's thread puts its exit code here
    engine: Option<Arc<Mutex<Option<i32>>>>,
    /// how the engine ended last: its code, when, and app.ini's time then
    ended: Option<(i32, u64, i64)>,
    after: After,
    /// it ends without waiting for the jobs that run
    at_once: bool,
    status: Option<LocalStatus>,
    status_time: i64,
    watch: Option<Arc<watch::Out>>,
    shown: Option<Tray>,
    shown_at: u64,
    /// the notifications on the screen, and what a click on each opens
    notes: Vec<(u32, String)>,
    icon: Option<TrayIcon>,
    look_at_program: u64,
    /// looks in a row at which the files asked for no watching, and for nothing at all
    unasked: (u32, u32),
    over: Option<i32>,
}

/// So many looks have to agree that something is not wanted any more: a settings file that is
/// replaced at this moment does not open, and reads like one that is not there.
const SURE: u32 = 3;

pub fn run(args: &base::Args) -> i32 {
    bb_update::at_start();
    let dir = bb_core::util::abs_path(&args.value("--data").map(String::from).unwrap_or_else(bb_worker::config::default_dir));
    let main_dir = bb_main::conf::config_dir(args.value("--config"));
    let mut folders = Vec::new();
    for name in ["--config", "--data"] {
        if let Some(v) = args.value(name) {
            folders.extend([String::from(name), String::from(v)]);
        }
    }
    let dry = args.flag("--tray-dry-run") || plat::env("jfgui_TRAY_DRYRUN").is_some_and(|v| v.starts_with('1'));
    plat::tray::set_dry_run(dry);
    let mut b = Background {
        app_ini: plat::fs::join(&main_dir, "app.ini"),
        again: plat::args().iter().skip(1).cloned().collect(),
        dir,
        main_dir,
        folders,
        dry,
        lock: None,
        set: Settings::default(),
        engine: None,
        ended: None,
        after: After::Nothing,
        at_once: false,
        status: None,
        status_time: 0,
        watch: None,
        shown: None,
        shown_at: 0,
        notes: Vec::new(),
        icon: icon(),
        look_at_program: 0,
        unasked: (0, 0),
        over: None,
    };
    // (the window's switches were turned off, or this machine has no role: nothing to do)
    let w = b.wants();
    if !w.lend && !w.paused && !w.tell {
        return 0;
    }
    // one that is there already follows the settings by itself, also a switch turned just now
    match claim(&b.main_dir) {
        Some(l) => b.lock = l,
        None => return 0,
    }
    plat::log_levels(plat::LOG_INFO, plat::LOG_INFO);
    // It starts at login from now on -- unless the owner switched that off in the window (or
    // this runs on other folders than the machine's own: a test).
    let own_folders = b.folders.is_empty();
    let wanted = base::Ini::load(&b.app_ini).get("worker", "autostart") != Some("0");
    let exe = plat::current_exe().unwrap_or_default();
    let entry_right = plat::autostart::autostart_get() && plat::autostart::autostart_entry().is_some_and(|e| e.contains(&exe) && e.contains("--background"));
    if own_folders
        && wanted
        && !entry_right
        && let Err(e) = plat::autostart::autostart_set(true, &["--background"])
    {
        plat::log_warn("worker", &format!("the start at login could not be set up: {}", e));
    }
    engine::follow_switch(&b.app_ini);
    ui::i18n::use_system();
    loop {
        // (nothing here has a window: the queue holds wake-ups, and the word to end)
        while let Some(e) = plat::evq_pop() {
            if matches!(e.typ, plat::E_SESSION_END | plat::E_CLOSE) {
                b.end(false);
            }
        }
        // (the same word, where the system sends it as a signal)
        if plat::service::stop_requested() && b.after != After::Quit {
            b.end(false);
        }
        for e in plat::tray::tray_take() {
            b.event(e);
        }
        b.test_clicks();
        b.turn();
        if let Some(code) = b.over {
            b.let_go();
            return code;
        }
        plat::wait(plat::time_us() + if dry { 300_000 } else { 2_000_000 });
    }
}

impl Background {
    fn wants(&mut self) -> Wants {
        self.set = notify::load(&self.main_dir);
        let prefs = base::Ini::load(&self.app_ini);
        let worker = bb_worker::config::load(&self.dir).is_some();
        let lend = worker && prefs.get("worker", "lend") != Some("0");
        let main = bb_main::ops::main_config(&self.main_dir).is_some();
        Wants { worker, lend, paused: worker && !lend && prefs.get("worker", "paused") == Some("1"), main, tell: main && self.set.background }
    }

    fn set_prefs(&self, values: &[(&str, &str)]) {
        let mut prefs = base::Ini::load(&self.app_ini);
        for (key, value) in values {
            prefs.set("worker", key, value);
        }
        prefs.save(&self.app_ini);
    }

    /// one look at everything: what the settings ask for, what the threads say, the symbol
    fn turn(&mut self) {
        let done = self.engine.as_ref().and_then(|e| e.lock().take());
        if let Some(code) = done {
            self.engine = None;
            if code == engine::EXIT_RESTART && self.after != After::Nothing {
                // Newer programs are there, but this one was asked to end or to pause meanwhile.
                // The jobs that run need an engine for that: once more this one, which hears the
                // same word.  The newer one comes with the next start.
                engine::defer_restarts(600_000);
                self.start_engine();
            } else if code == engine::EXIT_RESTART {
                // newer programs: the new one takes the worker's place and this one's, so the
                // symbol and the lock have to be free
                self.let_go();
                if engine::start_again(&self.dir, &self.again) {
                    self.over = Some(0);
                    return;
                }
                self.lock = claim(&self.main_dir).flatten();
            } else {
                self.engine_ended(code);
            }
        }
        // (an engine that starts takes away a request to stop: it is asked again)
        if self.at_once && self.engine.is_some() && plat::file_exists(&engine::stop_request(&self.dir)) == 0 {
            bb_core::util::put_file(&engine::stop_request(&self.dir), b"1");
        }
        let w = self.wants();
        self.unasked.0 = if w.tell { 0 } else { self.unasked.0 + 1 };
        self.unasked.1 = if w.tell || w.paused || w.lend { 0 } else { self.unasked.1 + 1 };
        let t = tick_ms();
        if w.lend && self.engine.is_none() && self.after != After::Quit && self.may_start(t) {
            self.start_engine();
        }
        match &self.watch {
            None if w.tell && self.after != After::Quit => self.watch = Some(watch::start(&self.main_dir)),
            Some(o) if self.unasked.0 >= SURE => {
                o.stop(0);
                self.watch = None;
            }
            _ => {}
        }
        if self.engine.is_none() {
            // (an engine that could not start is not waited for where nothing else is to do)
            let failed = self.ended.filter(|e| e.0 != 0 && !w.paused && !w.tell);
            if self.after == After::Quit || self.unasked.1 >= SURE || failed.is_some() {
                self.over = Some(if self.after == After::Quit { 0 } else { failed.map_or(0, |e| e.0) });
                return;
            }
            // (an engine sees to it by itself that newer programs are started)
            if t >= self.look_at_program {
                self.look_at_program = t + 30_000;
                if bb_update::replaced() && self.start_again() {
                    self.over = Some(0);
                    return;
                }
            }
        }
        self.read_status();
        self.show(&w, t);
        if let Some(o) = &self.watch {
            for m in o.take() {
                // (Linux desktops read the text, not the title, as a little HTML: a machine's name
                // in it becomes no link)
                let body = if cfg!(target_os = "linux") { m.text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;") } else { m.text };
                let id = plat::tray::notify(&Note { title: m.title, body, icon: self.icon.clone() });
                if id != 0 {
                    self.notes.push((id, m.open));
                }
            }
            let over = self.notes.len().saturating_sub(50);
            self.notes.drain(..over);
        }
    }

    // ---------------------------------------------------------------- lending

    /// Whether the engine may be started: the first time, and after it ended when the settings
    /// changed since.  Else soon after it was asked to stop, where they say to lend all the same
    /// (switched off and on again within a moment), and a minute after it could not start
    /// (another worker held the data folder) once nobody lends there.
    fn may_start(&self, t: u64) -> bool {
        match self.ended {
            None => true,
            Some((0, at, ini)) => self.ini_time() != ini || t >= at + 4000,
            Some((_, at, ini)) => self.ini_time() != ini || (t >= at + 60_000 && !engine::lends(&self.dir)),
        }
    }

    fn ini_time(&self) -> i64 {
        plat::fs::stat(&self.app_ini).map_or(0, |m| m.mtime_ns)
    }

    fn start_engine(&mut self) {
        let slot = Arc::new(Mutex::new(None));
        let (dir, s) = (self.dir.clone(), slot.clone());
        let thread = plat::thread_spawn(
            0,
            Box::new(move || {
                let code = engine::run(&dir);
                *s.lock() = Some(code);
                plat::wake();
            }),
        );
        if thread.is_none() {
            plat::log_error("worker", "the worker's thread could not be started (the system is out of threads or memory)");
            self.ended = Some((1, tick_ms(), self.ini_time()));
            return;
        }
        self.engine = Some(slot);
    }

    fn engine_ended(&mut self, code: i32) {
        engine::drain(false);
        if self.after == After::Pause {
            self.after = After::Nothing;
            self.set_prefs(&[("lend", "0"), ("paused", "1")]);
        }
        self.ended = Some((code, tick_ms(), self.ini_time()));
    }

    fn read_status(&mut self) {
        let path = engine::status_file(&self.dir);
        let time = plat::fs::stat(&path).map_or(0, |m| m.mtime_ns);
        if time != self.status_time {
            self.status_time = time;
            self.status = bb_core::j::load(&path);
        }
    }

    /// the worker's status while it is one of now
    fn worker_status(&self) -> Option<&LocalStatus> {
        self.status.as_ref().filter(|s| (now() - s.time).abs() < 30)
    }

    // ---------------------------------------------------------------- an end

    /// the symbol goes, the watching ends, another may be the one
    fn let_go(&mut self) {
        if let Some(o) = self.watch.take() {
            o.stop(3000);
        }
        if self.shown.take().is_some() {
            plat::tray::tray_remove();
        }
        self.lock = None;
    }

    /// Without an engine: newer programs are there, start again with them -> whether the new
    /// one is there (else this one goes on, and tries again in ten minutes).
    fn start_again(&mut self) -> bool {
        self.let_go();
        if bb_update::restart(&self.again) {
            let end = tick_ms() + 15_000;
            while tick_ms() < end {
                plat::sleep_ms(250);
                if there(&self.main_dir) {
                    return true;
                }
            }
        }
        self.lock = claim(&self.main_dir).flatten();
        self.look_at_program = tick_ms() + 600_000;
        false
    }

    /// End everything of the app: this process, and a window that is open.  `later`: once the
    /// jobs that run here are through.
    fn quit(&mut self, later: bool) {
        bb_core::util::put_file(&quit_request(&self.main_dir), b"1");
        self.end(later);
    }

    fn end(&mut self, later: bool) {
        self.after = After::Quit;
        self.at_once = !later;
        if self.engine.is_some() {
            if later {
                engine::drain(true);
            } else {
                bb_core::util::put_file(&engine::stop_request(&self.dir), b"1");
            }
        }
    }

    // ---------------------------------------------------------------- the symbol

    fn show(&mut self, w: &Wants, t: u64) {
        let tray = self.tray(w);
        // Windows: not taken before the task bar is there (login), and lost when it starts
        // anew, which nobody tells a process without a window
        let again = cfg!(windows) && !self.dry && t >= self.shown_at + 60_000;
        if self.shown.as_ref() == Some(&tray) && !again {
            return;
        }
        let ok = plat::tray::tray_set(&tray);
        if cfg!(target_os = "macos") && !self.dry && self.shown.is_none() {
            // (the symbol made this process an application: its place is the menu bar)
            bb_exec::sys::no_dock_icon();
        }
        // elsewhere "no" means there is no such area now: it comes by itself once there is
        if ok || !cfg!(windows) {
            self.shown = Some(tray);
            self.shown_at = t;
        }
    }

    fn tray(&self, w: &Wants) -> Tray {
        let running = self.worker_status().map_or(0, |s| s.status.running.len());
        let mut lines = Vec::new();
        if w.worker {
            lines.push(self.lending(w));
        }
        if w.tell {
            lines.push(match self.watch.as_ref().and_then(|o| o.fleet()) {
                Some((0, 0)) => String::from(t("Keine Aufträge unterwegs")),
                Some((r, q)) => work(r as usize, q as usize),
                None => String::from(t("Aufträge: das Relay antwortet nicht")),
            });
        }
        let row = |id: u32, label: &str, flags: u32| TrayItem { id, label: String::from(label), flags, sub: Vec::new() };
        let line = || TrayItem { flags: TI_SEPARATOR, ..TrayItem::default() };
        let mut menu = alloc::vec![row(OPEN, t("Build Balancer öffnen"), 0), line()];
        menu.extend(lines.iter().map(|l| row(0, l, TI_DISABLED)));
        menu.push(line());
        let mine = self.engine.is_some();
        // with jobs at work: at once, or when they are through
        let choice = |now: u32, later: u32, label: &str| {
            let mut r = row(now, label, 0);
            if mine && running > 0 {
                r.id = 0;
                let n = format!("{}", running);
                let cut = if running == 1 { String::from(t("Sofort (1 Auftrag wird abgebrochen)")) } else { tf("Sofort ({} Aufträge werden abgebrochen)", &[&n]) };
                r.sub = alloc::vec![row(later, t("Wenn die laufenden Aufträge fertig sind"), 0), row(now, &cut, 0)];
            }
            r
        };
        if w.paused || self.after == After::Pause {
            menu.push(row(RESUME, t("Weiter verleihen"), 0));
        } else if mine && self.after == After::Nothing {
            menu.push(choice(PAUSE, PAUSE_LATER, t("Verleihen anhalten")));
        }
        // (a machine that only lends has nothing to tell its owner)
        if w.main {
            menu.push(row(TELL, t("Benachrichtigungen"), if self.set.tells() { TI_CHECKED } else { 0 }));
        }
        menu.push(line());
        menu.push(choice(QUIT, QUIT_LATER, t("Beenden")));
        Tray { icon: self.icon.clone(), tooltip: format!("Build Balancer – {}", lines.join(" · ")), menu }
    }

    /// what this machine does as a worker, in a line
    fn lending(&self, w: &Wants) -> String {
        if !w.lend {
            return String::from(t("Verleihen angehalten"));
        }
        let Some(s) = self.worker_status() else {
            return String::from(if self.engine.is_some() { t("Verleiht: startet …") } else { t("Verleiht gerade nicht") });
        };
        let (r, q) = (s.status.running.len(), s.status.queued.len());
        if self.after != After::Nothing {
            return if r == 1 { String::from(t("Hört auf, sobald 1 Auftrag fertig ist")) } else { tf("Hört auf, sobald {} Aufträge fertig sind", &[&format!("{}", r)]) };
        }
        if s.unpaired {
            String::from(t("Nicht mehr gekoppelt"))
        } else if !s.online {
            String::from(t("Verleiht: das Relay antwortet nicht"))
        } else if !s.status.stuck.is_empty() {
            String::from(t("Verleiht: kommt nicht weiter"))
        } else if r == 0 && q == 0 {
            String::from(t("Verleiht: gerade kein Auftrag"))
        } else {
            tf("Verleiht: {}", &[&work(r, q)])
        }
    }

    fn event(&mut self, e: TrayEvent) {
        match e {
            TrayEvent::Activate | TrayEvent::SecondaryActivate | TrayEvent::Menu(OPEN) => self.open(""),
            TrayEvent::NoteClicked(id) => {
                let what = self.notes.iter().find(|(n, _)| *n == id).map(|(_, o)| o.clone()).unwrap_or_default();
                self.notes.retain(|(n, _)| *n != id);
                self.open(&what);
            }
            TrayEvent::NoteClosed(id) => self.notes.retain(|(n, _)| *n != id),
            TrayEvent::Menu(PAUSE) => {
                // (the engine follows the setting; the request only saves it two seconds)
                self.set_prefs(&[("lend", "0"), ("paused", "1")]);
                bb_core::util::put_file(&engine::stop_request(&self.dir), b"1");
            }
            TrayEvent::Menu(PAUSE_LATER) => {
                self.after = After::Pause;
                engine::drain(true);
            }
            TrayEvent::Menu(RESUME) => {
                if self.after == After::Pause {
                    self.after = After::Nothing;
                    engine::drain(false);
                } else {
                    self.set_prefs(&[("lend", "1"), ("paused", "0")]);
                    self.ended = None;
                }
            }
            TrayEvent::Menu(TELL) => {
                let on = !self.set.tells();
                let r = notify::change(&self.main_dir, &mut |s| {
                    s.muted = !on;
                    s.background |= on;
                });
                if let Err(e) = r {
                    plat::log_warn("notify", &e);
                }
            }
            TrayEvent::Menu(QUIT) => self.quit(false),
            TrayEvent::Menu(QUIT_LATER) => self.quit(true),
            TrayEvent::Menu(_) => {}
        }
    }

    /// The window, at a page ("": where it was).  One that is open comes to the front: the
    /// program started here hands it its words (AF_SINGLE_INSTANCE).
    fn open(&self, what: &str) {
        let mut args = self.folders.clone();
        if !what.is_empty() {
            args.extend([String::from("--open"), String::from(what)]);
        }
        if self.dry {
            bb_core::util::out(&format!("tray: open {}\n", what));
            return;
        }
        if !bb_update::restart(&args) {
            plat::log_warn("notify", "the window could not be started");
        }
    }

    /// (dry runs) the clicks a test wrote down
    fn test_clicks(&mut self) {
        if !self.dry {
            return;
        }
        let path = plat::fs::join(&self.main_dir, "tray.click");
        let Some(b) = plat::read_file(&path) else { return };
        plat::delete(&path);
        for line in String::from_utf8_lossy(&b).lines() {
            let (what, n) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
            let n = n.parse().unwrap_or(0);
            match what {
                "menu" => self.event(TrayEvent::Menu(n)),
                "note" => self.event(TrayEvent::NoteClicked(n)),
                "symbol" => self.event(TrayEvent::Activate),
                _ => {}
            }
        }
    }
}

/// "1 Auftrag läuft", "3 Aufträge laufen, 2 warten"
fn work(running: usize, waiting: usize) -> String {
    let (r, q) = (format!("{}", running), format!("{}", waiting));
    let mut s = match running {
        1 => String::from(t("1 Auftrag läuft")),
        _ => tf("{} Aufträge laufen", &[&r]),
    };
    if waiting > 0 {
        s += &if waiting == 1 { String::from(t(", 1 wartet")) } else { tf(", {} warten", &[&q]) };
    }
    s
}

/// (Windows: the program file's own icon)
#[cfg(windows)]
fn icon() -> Option<TrayIcon> {
    None
}

/// The app's icon as pixels: the system finds one by the program's name only where a package
/// brought it.  The picture of 32 x 32 in app.ico, which mkicon.py writes as rows of BGRA from
/// the bottom up behind a header of 40 bytes.
#[cfg(not(windows))]
fn icon() -> Option<TrayIcon> {
    const ICO: &[u8] = include_bytes!("../res/app.ico");
    const N: usize = 32;
    let u32_at = |at: usize| ICO.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let count = *ICO.get(4)? as usize;
    let at = (0..count).map(|i| 6 + 16 * i).find(|e| ICO.get(*e) == Some(&(N as u8))).and_then(|e| u32_at(e + 12))?;
    let rows = ICO.get(at + 40..at + 40 + N * N * 4)?;
    let px = (0..N * N).map(|i| {
        let p = ((N - 1 - i / N) * N + i % N) * 4;
        u32::from_le_bytes([rows[p], rows[p + 1], rows[p + 2], rows[p + 3]])
    });
    Some(TrayIcon { w: N as u32, h: N as u32, px: px.collect() })
}
