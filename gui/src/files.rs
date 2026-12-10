// files -- "Dateien": the folder a worker shares, in a window of its own, and files that are
// dropped onto a device (bb_main::files)
//
// The window lists the folder; files and folders dropped onto it go there, those picked in it
// come into this person's downloads.  A device's card and the window of its screen take drops,
// too (into the folder it shares), and a drop anywhere else asks which devices get it.  Every
// transfer runs on JFLib's blocking pool and shows as a row with its bar and a way to stop it,
// in the window and on the devices page.  What is there already with other content is not
// written over: the window asks first (Asked), and the same transfer goes again if it may.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

use bb_core::proto::FileItem;
use bb_core::util::{now, size_text};
use bb_main::conf::{Ctx, PairedWorker};
use bb_main::files::{self, Broken, Moved, Replace, Stage};
use bb_main::fleet::WorkerView;
use plat::task::{spawn_blocking, Task};
use ui::*;

use crate::id;
use crate::state::{done, Gui, Outcome};
use crate::tr::{t, tf};

/// the most rows of a folder the window shows (what a worker tells of one)
const ROWS_MAX: usize = 4000;
/// "transferred" stays in the window for this long (ms)
const DONE_MS: u64 = 60_000;

/// how far a transfer is, told by its thread; `stop`: it is to end
#[derive(Default)]
struct Progress {
    stage: AtomicU32,
    done: AtomicU64,
    total: AtomicU64,
    stop: AtomicBool,
}

/// what is to be moved: files of this machine into a device's folder, or files of it (`names`
/// in `folder`) into `to` here
#[derive(Clone)]
struct Job {
    worker: PairedWorker,
    up: bool,
    folder: String,
    names: Vec<String>,
    to: String,
    replace: Replace,
}

impl Job {
    /// what is moved, for people
    fn what(&self) -> String {
        let name = |p: &String| String::from(p.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(p));
        match self.names.as_slice() {
            [one] => name(one),
            all => tf("{} Dateien und Ordner", &[&format!("{}", all.len())]),
        }
    }
}

struct Failed {
    worker: String,
    title: String,
    text: String,
}

struct Transfer {
    job: Job,
    far: Arc<Progress>,
    task: Task<Result<Moved, Broken>>,
}

/// a transfer that did nothing, as files were there with other content
struct Asked {
    job: Job,
    /// some of them, how many there are, and what stands for them as they were then
    there: Vec<String>,
    count: u64,
    what: String,
}

/// the window of a device's folder
pub struct Window {
    pub worker: PairedWorker,
    open: Shared<i32>,
    rect: Shared<WinRect>,
    /// what it shares, the folder below that the window shows, and what is in it
    root: String,
    path: String,
    items: Vec<FileItem>,
    more: bool,
    picked: Vec<String>,
    sel: i32,
    error: String,
    /// the folder that is being listed
    asked: String,
    list: Outcome<bb_core::proto::FilesReply>,
    /// the last files that came from there: where they are now, and until when that is said
    came: Option<(String, String, u64)>,
    pick: Shared<i32>,
    ask_new: Shared<i32>,
    new_name: String,
    mkdir: Outcome<()>,
}

#[derive(Default)]
pub struct State {
    pub win: Option<Window>,
    moving: Vec<Transfer>,
    /// the last one with each device, where it failed
    failed: Vec<Failed>,
    asked: Vec<Asked>,
    ask: Option<Shared<i32>>,
    /// dropped files that wait for an answer to "which devices"
    dropped: Vec<String>,
    ask_where: Option<Shared<i32>>,
    /// the devices and whether they get them
    wanted: Vec<(PairedWorker, i32)>,
}

impl State {
    /// files are on their way
    pub fn moving(&self) -> bool {
        !self.moving.is_empty()
    }
}

/// whether a device takes files now -- or why not
pub fn takes(v: &WorkerView) -> Result<(), &'static str> {
    match &v.status {
        Some(s) if v.online && v.admitted => {
            if !s.knows_files() {
                Err(t("Erst ab Version 0.1.14: vorher dort das Update einspielen."))
            } else if s.files.is_empty() {
                Err(t("Wer an diesem Gerät sitzt, hat den Dateiaustausch ausgeschaltet."))
            } else {
                Ok(())
            }
        }
        _ => Err(t("Das Gerät ist gerade nicht erreichbar.")),
    }
}

impl Gui {
    /// Open the window of a device's folder (the one it has already comes to the front).
    pub fn open_files(&mut self, ui: &mut Ui, worker: &PairedWorker) {
        if let Some(w) = self.files.win.as_ref().filter(|w| w.worker.id == worker.id) {
            w.open.set(1);
            ui.window_activate(id::FILES);
            return;
        }
        let rect = self.files.win.as_ref().map_or(WinRect::new(0, 0, 760, 620, 0), |w| w.rect.get());
        self.files.win = Some(Window {
            worker: worker.clone(),
            open: Shared::new(1),
            rect: Shared::new(rect),
            root: String::new(),
            path: String::new(),
            items: Vec::new(),
            more: false,
            picked: Vec::new(),
            sel: -1,
            error: String::new(),
            asked: String::new(),
            list: None,
            came: None,
            pick: Shared::new(0),
            ask_new: Shared::new(0),
            new_name: String::new(),
            mkdir: None,
        });
        self.list_files(ui, "");
    }

    /// what is in a folder of the window's device
    fn list_files(&mut self, ui: &mut Ui, folder: &str) {
        let demo = self.demo;
        let dir = self.main_dir.clone();
        let Some(w) = self.files.win.as_mut() else { return };
        w.asked = String::from(folder);
        if demo {
            demo_list(w);
            return;
        }
        let (worker, folder, first) = (w.worker.clone(), String::from(folder), w.root.is_empty());
        w.list = Some(ui.spawn(spawn_blocking(move || {
            let ctx = Ctx::load(&dir)?;
            if first {
                files::ready(&ctx, &worker)?;
            }
            files::list(&ctx, &worker, &folder)
        })));
    }

    /// Bring files of this machine into a folder of a device.
    pub fn send_files(&mut self, ui: &mut Ui, worker: &PairedWorker, paths: Vec<String>, folder: &str) {
        self.move_files(ui, Job { worker: worker.clone(), up: true, folder: String::from(folder), names: paths, to: String::new(), replace: Replace::Nothing });
    }

    fn move_files(&mut self, ui: &mut Ui, job: Job) {
        if job.names.is_empty() {
            return;
        }
        if self.demo {
            self.demo_move(ui, &job);
            return;
        }
        self.files.failed.retain(|f| f.worker != job.worker.id);
        let far = Arc::new(Progress::default());
        let (dir, j, f) = (self.main_dir.clone(), job.clone(), far.clone());
        let task = ui.spawn(spawn_blocking(move || {
            let ctx = Ctx::load(&dir)?;
            let mut on = |stage: Stage, done: u64, total: u64| {
                f.stage.store(stage as u32, Relaxed);
                f.done.store(done, Relaxed);
                f.total.store(total, Relaxed);
                !f.stop.load(Relaxed)
            };
            if j.up {
                files::ready(&ctx, &j.worker)?;
                files::put(&ctx, &j.worker, &j.names, &j.folder, &j.replace, &mut on)
            } else {
                files::get(&ctx, &j.worker, &j.folder, &j.names, &j.to, &j.replace, &mut on)
            }
        }));
        self.files.moving.push(Transfer { job, far, task });
    }

    /// what the transfers and the window's tasks brought; called with the other tasks
    pub fn poll_files(&mut self, ui: &mut Ui) {
        let mut i = 0;
        while i < self.files.moving.len() {
            if !self.files.moving[i].task.is_done() {
                i += 1;
                continue;
            }
            let tr = self.files.moving.remove(i);
            let (what, job) = (tr.job.what(), tr.job);
            match tr.task.take() {
                Some(Ok(m)) if !m.there.is_empty() => self.files.asked.push(Asked { job, there: m.there, count: m.count, what: m.what }),
                Some(Ok(m)) => self.moved(ui, &job, &m),
                Some(Err(e)) => {
                    // (what is there by then stays, and is said)
                    let came = match e.written {
                        0 if e.unsure => String::from(t("Was schon ankam, ist nicht bekannt")),
                        0 => String::new(),
                        1 => tf("Eine Datei ({}) kam noch an und bleibt", &[&size_text(e.bytes)]),
                        n => tf("{} Dateien ({}) kamen noch an und bleiben", &[&format!("{}", n), &size_text(e.bytes)]),
                    };
                    let short = if came.is_empty() { what.clone() } else { came.clone() };
                    if e.stopped() {
                        ui.toast(IB_INFO, t("Übertragung abgebrochen"), &short, if came.is_empty() { 0 } else { 8000 });
                    } else {
                        // (a toast has one line: why it was is told where there is room)
                        ui.toast(IB_ERROR, t("Nicht übertragen"), &short, 8000);
                        let text = if came.is_empty() { e.why } else { format!("{}. {}.", e.why, came) };
                        self.files.failed.retain(|f| f.worker != job.worker.id);
                        self.files.failed.push(Failed { worker: job.worker.id.clone(), title: tf("„{}“ wurde nicht übertragen", &[&what]), text });
                    }
                    let path = self.files.win.as_ref().filter(|w| (e.written > 0 || e.unsure) && job.up && w.worker.id == job.worker.id).map(|w| w.path.clone());
                    if let Some(p) = path {
                        self.list_files(ui, &p);
                    }
                }
                None => {}
            }
        }
        if self.files.win.as_ref().is_some_and(|w| w.open.get() == 0) {
            self.files.win = None;
        }
        let Some(w) = self.files.win.as_mut() else { return };
        if let Some(r) = done(&mut w.list) {
            match r {
                Ok(r) => {
                    if r.path != w.path {
                        w.picked.clear();
                        w.sel = -1;
                    }
                    w.picked.retain(|p| r.items.iter().any(|i| i.name == *p));
                    (w.root, w.path, w.items, w.more) = (r.root, r.path, r.items, r.more);
                    w.error.clear();
                }
                Err(e) => w.error = e,
            }
        }
        if let Some(r) = done(&mut w.mkdir) {
            match r {
                Ok(()) => {
                    let p = w.path.clone();
                    self.list_files(ui, &p);
                }
                Err(e) => w.error = e,
            }
        }
    }

    /// a transfer is through
    fn moved(&mut self, ui: &mut Ui, job: &Job, m: &Moved) {
        let count = if m.files == 1 { job.what() } else { tf("{} Dateien", &[&format!("{}", m.files)]) };
        let mut text = tf("{} ({}) liegen jetzt in {}", &[&count, &size_text(m.bytes), &m.to]);
        if m.files == 1 {
            text = tf("{} ({}) liegt jetzt in {}", &[&count, &size_text(m.bytes), &m.to]);
        }
        if m.skipped > 0 {
            let n = format!("{}", m.skipped);
            text = format!("{} · {}", text, if job.up { tf("{} Verknüpfungen und Namen, die nicht jedes System kann, blieben hier", &[&n]) } else { tf("{} Verknüpfungen und Namen, die nicht jedes System kann, blieben dort", &[&n]) });
        }
        ui.toast(IB_SUCCESS, &if job.up { tf("Übertragen an „{}“", &[&job.worker.name]) } else { tf("Geholt von „{}“", &[&job.worker.name]) }, &text, 6000);
        let Some(w) = self.files.win.as_mut().filter(|w| w.worker.id == job.worker.id) else { return };
        if job.up {
            let p = w.path.clone();
            self.list_files(ui, &p);
        } else {
            w.came = Some((text, m.to.clone(), bb_core::util::tick_ms() + DONE_MS));
            w.picked.clear();
        }
    }

    /// Files were dropped somewhere that is no device's place: into the folder a window shows,
    /// or it is asked which devices get them.
    pub fn files_dropped(&mut self, ui: &mut Ui) {
        let paths = ui.drop_list().to_vec();
        let win = ui.drop_window();
        if paths.is_empty() || !self.is_main() {
            return;
        }
        if win == id::FILES
            && let Some((w, p)) = self.files.win.as_ref().map(|w| (w.worker.clone(), w.path.clone()))
        {
            return self.send_files(ui, &w, paths, &p);
        }
        if win == id::REMOTE
            && let Some(w) = self.remote.as_ref().map(|r| r.worker.clone())
        {
            return self.send_files(ui, &w, paths, "");
        }
        self.files.wanted = self.fleet.iter().filter(|v| takes(v).is_ok()).map(|v| (v.paired.clone(), 1)).collect();
        if self.files.wanted.is_empty() {
            ui.toast(IB_WARNING, t("Kein Gerät nimmt gerade Dateien an"), t("Es muss online sein, Version 0.1.14 oder neuer haben und den Dateiaustausch erlauben."), 8000);
            return;
        }
        self.files.dropped = paths;
        self.files.ask_where.get_or_insert_with(|| Shared::new(0)).set(1);
    }

    /// Why the last transfer with a device failed, until it is closed or the next one begins.
    /// `only`: with this device; else with those whose window is not open.
    pub fn failed_rows(&mut self, ui: &mut Ui, base: u32, only: Option<&str>) {
        let open = self.files.win.as_ref().map(|w| w.worker.id.clone());
        let mut closed = None;
        for (i, f) in self.files.failed.iter().enumerate() {
            let here = match only {
                Some(w) => w == f.worker,
                None => open.as_ref() != Some(&f.worker),
            };
            if !here {
                continue;
            }
            if ui.infobar(base + i as u32 * 2, IB_ERROR, &f.title, "") & EV_ACT != 0 {
                closed = Some(i);
            }
            // (the bar has one line only)
            ui.next_size(-1, 0);
            ui.text(TS_BODY | TX_WRAP, &f.text);
        }
        if let Some(i) = closed {
            self.files.failed.remove(i);
        }
    }

    /// The transfers on their way, each with its button to stop it.  `only`: those of this
    /// device, in a window that does not scroll by itself.
    pub fn transfer_rows(&mut self, ui: &mut Ui, base: u32, only: Option<&str>) {
        let of = |tr: &Transfer| only.is_none_or(|w| w == tr.job.worker.id);
        let scrolls = only.is_some() && self.files.moving.iter().filter(|tr| of(tr)).count() > 3;
        if scrolls {
            ui.next_size(-1, 190);
            ui.scroll_begin(base, SC_V | BOX_V);
        }
        for (i, tr) in self.files.moving.iter().enumerate().filter(|(_, tr)| of(tr)) {
            let base = base + 4 + i as u32 * 4;
            let (done, total) = (tr.far.done.load(Relaxed), tr.far.total.load(Relaxed));
            let stage = tr.far.stage.load(Relaxed);
            ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
            ui.spinner(base, 16);
            ui.next_size(-1, 0);
            ui.box_begin(0, BOX_V, 4);
            let name = &tr.job.worker.name;
            ui.next_size(-1, 0);
            ui.text(TS_BODY | TX_ELLIPSIS, &if tr.job.up { tf("{} → {}", &[&tr.job.what(), name]) } else { tf("{} ← {}", &[&tr.job.what(), name]) });
            // (two ways: to the relay, and from there; each has the bar once)
            let step = match (stage, tr.job.up) {
                _ if tr.far.stop.load(Relaxed) => String::from(t("wird abgebrochen …")),
                (s, _) if s == Stage::Reading as u32 => {
                    if done > 0 { tf("wird gelesen: {}", &[&size_text(done)]) } else { String::from(t("wird vorbereitet …")) }
                }
                (s, _) if s == Stage::Comparing as u32 => {
                    if done > 0 { tf("wird mit dem verglichen, was schon da ist: {}", &[&size_text(done)]) } else { String::from(t("wird vorbereitet …")) }
                }
                (s, true) if s == Stage::Up as u32 => tf("1 von 2 · wird gesendet: {} von {}", &[&size_text(done), &size_text(total)]),
                (_, true) => tf("2 von 2 · das Gerät holt sie: {} von {}", &[&size_text(done), &size_text(total)]),
                (s, false) if s == Stage::Up as u32 => tf("1 von 2 · das Gerät sendet: {} von {}", &[&size_text(done), &size_text(total)]),
                (_, false) => tf("2 von 2 · wird geholt: {} von {}", &[&size_text(done), &size_text(total)]),
            };
            ui.next_size(-1, 6);
            ui.meter(base + 1, done.min(total) as i64, total.max(1) as i64, BADGE_ACCENT);
            ui.text(TS_CAPTION | TX_SECONDARY, &step);
            ui.box_end();
            ui.next_flags(ST_COMPACT);
            if ui.button(base + 2, t("Abbrechen")) & EV_ACT != 0 {
                tr.far.stop.store(true, Relaxed);
            }
            ui.box_end();
        }
        if scrolls {
            ui.scroll_end();
        }
    }

    /// nothing is contacted: what is sent appears in the window's list
    fn demo_move(&mut self, ui: &mut Ui, job: &Job) {
        if let Some(w) = self.files.win.as_mut().filter(|w| job.up && w.worker.id == job.worker.id) {
            for p in &job.names {
                let name = String::from(p.rsplit(['/', '\\']).next().unwrap_or(p));
                w.items.retain(|i| i.name != name);
                w.items.push(FileItem { name, dir: false, size: 48_120, time: now() });
            }
        }
        let m = Moved { files: job.names.len() as u64, bytes: 48_120, to: String::from("Downloads/Build Balancer"), ..Moved::default() };
        self.moved(ui, job, &m);
    }
}

fn demo_list(w: &mut Window) {
    let item = |name: &str, dir: bool, size: u64, ago: i64| FileItem { name: String::from(name), dir, size, time: now() - ago };
    if w.root.is_empty() || w.path != w.asked {
        (w.root, w.path) = (String::from("/home/me/Downloads/Build Balancer"), w.asked.clone());
        w.items = if w.path.is_empty() {
            alloc::vec![item("Fonts", true, 0, 86_400 * 3), item("Samples", true, 0, 7200), item("settings.ini", false, 1_840, 5400), item("manual.pdf", false, 2_480_000, 86_400), item("kritzel-setup.exe", false, 18_900_000, 600)]
        } else {
            alloc::vec![item("sample-01.csv", false, 88_000, 7200), item("sample-02.csv", false, 91_000, 7200)]
        };
        w.picked.clear();
    }
}

/// Files dropped on the rectangle `r` (box_rect() of a box, asked for while it was open).
pub fn dropped_on(ui: &mut Ui, id: u32, r: [i32; 4]) -> Vec<String> {
    ui.last_set(r, 0);
    if ui.drop_target(id, DT_FILES) & DS_DROP != 0 { ui.drop_list().to_vec() } else { Vec::new() }
}

/// The window of a device's folder, when one is open.
pub fn window(g: &mut Gui, ui: &mut Ui) {
    let Some(w) = g.files.win.as_ref() else { return };
    let (worker, open, rect, pick, ask_new) = (w.worker.clone(), w.open.clone(), w.rect.clone(), w.pick.clone(), w.ask_new.clone());
    let title = tf("Dateien: {}", &[&worker.name]);
    let mut go: Option<String> = None;
    let mut fetch: Vec<String> = Vec::new();
    let mut send: Vec<String> = Vec::new();
    let mut new_folder: Option<String> = None;
    if ui.window_begin(id::FILES, &title, Some(&open), WF_APP | WF_RESIZABLE, Some(&rect)) {
        ui.titlebar_begin(&title, IC_FOLDER);
        ui.titlebar_end();
        ui.next_size(-1, -1);
        ui.box_begin(0, BOX_V | pad(12), 10);
        let Some(w) = g.files.win.as_mut() else { return };
        let loading = w.list.is_some();
        // where it is
        ui.box_begin(0, BOX_H | BOX_XCENTER, 6);
        let up = (!w.path.is_empty()).then(|| String::from(w.path.rsplit_once('/').map_or("", |p| p.0)));
        ui.next_flags(ST_COMPACT | if up.is_some() { 0 } else { ST_DISABLED });
        ui.next_icon(IC_UP);
        if ui.button(id::FILES + 1, "") & EV_ACT != 0 {
            go = up;
        }
        ui.tooltip(t("Einen Ordner nach oben"));
        ui.next_size(-1, 0);
        let shown = files::shown(&bb_core::proto::FilesReply { root: w.root.clone(), path: w.path.clone(), ..Default::default() });
        ui.text(TS_BODY | TX_ELLIPSIS, if w.root.is_empty() { t("Der Ordner wird geöffnet …") } else { &shown });
        if loading {
            ui.spinner(id::FILES + 2, 16);
        }
        ui.next_flags(ST_COMPACT);
        ui.next_icon(IC_REFRESH);
        if ui.button(id::FILES + 3, "") & EV_ACT != 0 {
            go = Some(w.path.clone());
        }
        ui.tooltip(t("Aktualisieren"));
        // (every drive shared: their list is no folder to put something in)
        let here = !w.root.is_empty() && !(w.root == "all" && w.path.is_empty());
        ui.next_flags(ST_COMPACT | if here { 0 } else { ST_DISABLED });
        ui.next_icon(IC_NEW_FOLDER);
        if ui.button(id::FILES + 4, t("Neuer Ordner")) & EV_ACT != 0 && here {
            w.new_name.clear();
            w.ask_new.set(1);
        }
        ui.next_flags(ST_COMPACT | if here { 0 } else { ST_DISABLED });
        ui.next_icon(IC_UPLOAD);
        if ui.button(id::FILES + 5, t("Hochladen …")) & EV_ACT != 0 && here {
            w.pick.set(1);
        }
        ui.box_end();
        if !w.error.is_empty() && ui.infobar(id::FILES + 6, IB_ERROR, t("Das ging nicht"), &w.error.clone()) & EV_ACT != 0 {
            w.error.clear();
        }
        // what is in it
        ui.next_size(-1, -1);
        ui.box_begin(0, BOX_V | BOX_CARD, 0);
        let card = ui.box_rect();
        if w.items.is_empty() && !loading && w.error.is_empty() {
            ui.next_size(-1, -1);
            ui.box_begin(0, BOX_V | BOX_CENTER | BOX_XCENTER, 8);
            ui.empty_state(IC_UPLOAD, t("Noch nichts hier"), t("Dateien und Ordner aus dem Dateimanager hierher ziehen – sie landen auf dem Gerät in diesem Ordner."));
            ui.box_end();
        } else {
            ui.next_size(-1, -1);
            let mut sel = w.sel;
            let (first, end) = ui.list_begin(id::FILES_LIST, &mut sel, w.items.len().min(ROWS_MAX) as i32, 36);
            for i in first..end {
                let Some(item) = w.items.get(i as usize) else { break };
                let ev = ui.list_item_begin(i);
                let was = w.picked.contains(&item.name) as i32;
                let mut on = was;
                ui.checkbox(id::FILES_LIST + 0x2000 + i as u32, "", &mut on);
                ui.tooltip(&tf("„{}“ auswählen", &[&item.name]));
                if on != was {
                    if on != 0 {
                        w.picked.push(item.name.clone());
                    } else {
                        w.picked.retain(|p| *p != item.name);
                    }
                }
                ui.icon(if item.dir { IC_FOLDER } else { IC_DOCUMENT }, 16);
                ui.next_size(-1, 0);
                ui.text(TS_BODY | TX_ELLIPSIS, &item.name);
                if !item.dir {
                    ui.text(TS_CAPTION | TX_SECONDARY, &size_text(item.size));
                }
                ui.next_size(110, 0);
                ui.text(TS_CAPTION | TX_SECONDARY | TX_RIGHT, &crate::pages::ago(item.time));
                ui.list_item_end();
                if ev & EV_DOUBLE != 0 {
                    if item.dir {
                        go = Some(if w.path.is_empty() { item.name.clone() } else { format!("{}/{}", w.path, item.name) });
                    } else {
                        fetch = alloc::vec![item.name.clone()];
                    }
                }
            }
            ui.list_end(&mut sel);
            w.sel = sel;
        }
        ui.box_end();
        // (the whole card takes a drop)
        if here {
            send = dropped_on(ui, id::FILES + 7, card);
        }
        if w.more {
            ui.text(TS_CAPTION | TX_SECONDARY, &tf("Nur die ersten {} Einträge.", &[&format!("{}", w.items.len())]));
        }
        // the files that came from there
        if w.came.as_ref().is_some_and(|c| bb_core::util::tick_ms() > c.2) {
            w.came = None;
        }
        if let Some((text, folder, _)) = w.came.clone() {
            ui.box_begin(0, BOX_H | BOX_XCENTER, 8);
            ui.next_size(-1, 0);
            ui.text(TS_BODY | TX_ELLIPSIS, &text);
            ui.next_flags(ST_COMPACT);
            ui.next_icon(IC_FOLDER_OPEN);
            if ui.button(id::FILES + 8, t("Ordner öffnen")) & EV_ACT != 0 {
                plat::open_folder(&folder);
            }
            ui.box_end();
        }
        ui.box_begin(0, BOX_H | BOX_XCENTER, 8);
        ui.next_size(-1, 0);
        ui.text(TS_CAPTION | TX_SECONDARY | TX_ELLIPSIS, t("Hierher ziehen schickt Dateien zum Gerät. Ein Doppelklick öffnet einen Ordner und holt eine Datei."));
        let chosen: Vec<String> = if !w.picked.is_empty() { w.picked.clone() } else { w.items.get(w.sel.max(0) as usize).filter(|_| w.sel >= 0).map(|i| i.name.clone()).into_iter().collect() };
        let can = here && !chosen.is_empty();
        ui.next_flags(if can { 0 } else { ST_DISABLED });
        ui.next_icon(IC_DOWNLOAD);
        let label = if chosen.len() > 1 { tf("{} herunterladen", &[&format!("{}", chosen.len())]) } else { String::from(t("Herunterladen")) };
        if ui.accent_button(id::FILES + 9, &label) & EV_ACT != 0 && can {
            fetch = chosen;
        }
        ui.tooltip(t("In deine Downloads, in den Ordner „Build Balancer“."));
        ui.box_end();
        g.transfer_rows(ui, id::FILES_MOVE, Some(&worker.id));
        g.failed_rows(ui, id::FILES_FAILED, Some(&worker.id));
        ui.box_end();
        // a new folder's name
        if ui.dialog_begin(id::FILES + 10, t("Neuer Ordner"), &ask_new) {
            ui.next_size(360, 0);
            if let Some(w) = g.files.win.as_mut() {
                let ev = ui.textbox(id::FILES + 11, Some(t("Name")), &mut w.new_name, 200);
                let name = String::from(w.new_name.trim());
                if ui.dialog_buttons(Some(t("Anlegen")), None, Some(t("Abbrechen"))) == DLG_PRIMARY || (ev & EV_COMMIT != 0 && ui.focused() == id::FILES + 11) {
                    ask_new.set(0);
                    new_folder = Some(name).filter(|n| !n.is_empty());
                }
            }
            ui.dialog_end();
        }
        let mut path = String::new();
        if ui.filedlg(id::FILES_FILEDLG, FD_OPEN | FD_MULTI, &pick, &mut path, 1024, &[]) & EV_ACT != 0 {
            send = ui.filedlg_paths();
        }
    }
    ui.window_end();
    let at = g.files.win.as_ref().map(|w| w.path.clone()).unwrap_or_default();
    if let Some(name) = new_folder {
        g.make_folder(ui, &name);
    }
    if !send.is_empty() {
        g.send_files(ui, &worker, send, &at);
    }
    if !fetch.is_empty() {
        let to = plat::user_dir(plat::DIR_DOWNLOADS).filter(|d| plat::file_exists(d) == 2).or_else(plat::home).map_or_else(|| String::from("Build Balancer"), |d| format!("{}/Build Balancer", d));
        g.move_files(ui, Job { worker: worker.clone(), up: false, folder: at, names: fetch, to, replace: Replace::Nothing });
    }
    if let Some(p) = go {
        g.list_files(ui, &p);
    }
}

impl Gui {
    fn make_folder(&mut self, ui: &mut Ui, name: &str) {
        let (demo, dir) = (self.demo, self.main_dir.clone());
        let Some(w) = self.files.win.as_mut() else { return };
        if demo {
            w.items.insert(0, FileItem { name: String::from(name), dir: true, size: 0, time: now() });
            return;
        }
        let (worker, path, name) = (w.worker.clone(), w.path.clone(), String::from(name));
        w.mkdir = Some(ui.spawn(spawn_blocking(move || files::mkdir(&Ctx::load(&dir)?, &worker, &path, &name))));
    }
}

/// The questions about files: which devices get what was dropped, and whether what is there is
/// written over.
pub fn dialogs(g: &mut Gui, ui: &mut Ui) {
    if let Some(open) = g.files.ask_where.clone()
        && ui.dialog_begin(id::DIALOG + 3, t("An welche Geräte?"), &open)
    {
        ui.next_size(420, 0);
        let n = g.files.dropped.len();
        let first = g.files.dropped.first().map_or("", |p| p.rsplit(['/', '\\']).next().unwrap_or(p));
        ui.text(TS_BODY | TX_WRAP, &if n == 1 { tf("„{}“ landet dort in dem Ordner, den das Gerät freigibt.", &[first]) } else { tf("{} Dateien und Ordner landen dort in dem Ordner, den das Gerät freigibt.", &[&format!("{}", n)]) });
        // (every one of them can be seen: what is ticked gets the files)
        let many = g.files.wanted.len() > 10;
        if many {
            ui.next_size(-1, 320);
            ui.scroll_begin(id::FILES_TO, SC_V | BOX_V);
        }
        for (i, (w, on)) in g.files.wanted.iter_mut().enumerate() {
            ui.checkbox(id::FILES_TO + 1 + i as u32, &w.name, on);
        }
        if many {
            ui.scroll_end();
        }
        if ui.dialog_buttons(Some(t("Verteilen")), None, Some(t("Abbrechen"))) == DLG_PRIMARY {
            let paths = core::mem::take(&mut g.files.dropped);
            for (w, _) in core::mem::take(&mut g.files.wanted).iter().filter(|w| w.1 != 0) {
                g.send_files(ui, w, paths.clone(), "");
            }
        }
        ui.dialog_end();
    }
    let Some(a) = g.files.asked.first() else { return };
    let open = g.files.ask.get_or_insert_with(|| Shared::new(1)).clone();
    let mut answer: Option<bool> = None;
    if ui.dialog_begin(id::DIALOG + 4, t("Schon vorhanden: ersetzen?"), &open) {
        ui.next_size(440, 0);
        let some: Vec<&str> = a.there.iter().take(6).map(String::as_str).collect();
        let names = format!("{}{}", some.join(", "), if a.count > 6 { " …" } else { "" });
        let place = if a.job.up { tf("auf „{}“", &[&a.job.worker.name]) } else { String::from(t("in deinen Downloads")) };
        let n = format!("{}", a.count);
        ui.text(TS_BODY | TX_WRAP, &if a.count == 1 { tf("Es gibt {} schon eine andere Datei mit diesem Namen: {}", &[&place, &names]) } else { tf("Es gibt {} schon {} andere Dateien mit diesen Namen: {}", &[&place, &n, &names]) });
        ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, t("Übertragen wurde noch nichts."));
        match ui.dialog_buttons(Some(t("Ersetzen")), None, Some(t("Nicht übertragen"))) {
            0 => {}
            DLG_PRIMARY => answer = Some(true),
            _ => answer = Some(false),
        }
        ui.dialog_end();
    }
    // (closed without a button: not transferred)
    if answer.is_none() && open.get() == 0 {
        answer = Some(false);
    }
    if let Some(yes) = answer {
        g.files.ask = None;
        let a = g.files.asked.remove(0);
        if yes {
            // (what was asked about, as it was then: should it have changed, it is asked again)
            g.move_files(ui, Job { replace: Replace::What(a.what), ..a.job });
        }
    }
}
