// notify -- the window's side of what is told (background.rs shows the symbol, watch.rs watches)
//
//   card              the settings page: go on in the background and tell, what of, and the
//                     address of the phone
//   open, open_asked  a click on a message or on the symbol's menu: the window at that page
//   notify_tick       once a second: the settings as others changed them, the process in the
//                     background there while it is wanted, "quit" and "stop lending" from the
//                     symbol's menu
//   say_window        which job the person looks at right now (window.json): that job's end
//                     needs no message
//
// The address is a secret: once it is saved, only the service it belongs to shows here.

use alloc::string::String;

use bb_core::util::tick_ms;
use bb_main::notify::{self as told, Settings};
use plat::task::spawn_blocking;
use ui::*;

use crate::state::{done, Gui, Outcome, Page};
use crate::tr::{t, tf};
use crate::{background, id};

#[derive(Default)]
pub struct State {
    pub set: Settings,
    /// notify.json's time as it was read last
    time: i64,
    /// --open: where the window starts
    pub open: String,
    /// this window runs from a script: a background process it starts shows nothing real either
    pub dry: bool,
    /// one of the app's windows has the keyboard
    pub active: bool,
    /// the address being entered, the service chosen for it (0: by the address), what is wrong
    url: String,
    kind: i32,
    error: String,
    test: Outcome<String>,
    /// why the last message did not reach the phone
    phone_error: String,
    /// what window.json says, and since when
    said: (String, u64),
    launched: u64,
}

impl Gui {
    /// the words of a later start of the app: a click on a message, or just "open"
    pub fn open_asked(&mut self, ui: &mut Ui) {
        for r in ui.open_take() {
            // (Args begins with the program)
            let args = base::Args(core::iter::once(String::new()).chain(r.args).collect());
            // one on other folders means another main machine's jobs
            if bb_main::conf::config_dir(args.value("--config")) == self.main_dir
                && let Some(what) = args.value("--open")
            {
                self.open(ui, what);
            }
        }
    }

    /// "jobs", "jobs:<id>", "fleet", "settings"
    pub fn open(&mut self, ui: &mut Ui, what: &str) {
        match what.split_once(':').unwrap_or((what, "")) {
            ("jobs", id) if self.is_main() => {
                self.go(Page::Jobs);
                if bb_core::util::id_ok(id) {
                    self.select_job(ui, id);
                }
            }
            ("fleet", _) if self.is_main() => self.go(Page::Fleet),
            ("settings", _) => self.go(Page::Settings),
            _ => {}
        }
    }

    /// before the first frame: the settings, and the process in the background
    pub fn notify_start(&mut self, ui: &mut Ui) {
        plat::delete(&background::quit_request(&self.main_dir));
        self.read_notify();
        if self.keeps_running() && !self.is_worker() {
            // (a machine that lends has seen to its entry already)
            self.ensure_autostart(ui);
        }
        self.keep_background();
        let what = core::mem::take(&mut self.notify.open);
        self.open(ui, &what);
    }

    /// whether the app goes on without its window to tell what happens
    pub fn keeps_running(&self) -> bool {
        self.is_main() && self.notify.set.background
    }

    fn read_notify(&mut self) {
        let time = plat::fs::stat(&told::file(&self.main_dir)).map_or(0, |m| m.mtime_ns);
        if time != self.notify.time {
            self.notify.time = time;
            self.notify.set = told::load(&self.main_dir);
        }
    }

    /// start the process in the background where it is wanted and not there
    fn keep_background(&mut self) {
        if self.keeps_running() && tick_ms() >= self.notify.launched && !background::there(&self.main_dir) {
            // (it takes a moment to be there; one that cannot start is not tried every second)
            self.notify.launched = tick_ms() + 20_000;
            self.launch_background();
        }
    }

    /// Which job the person looks at: written when that changes, and again while it lasts --
    /// a window that ended without a word is believed for half a minute only.
    pub fn say_window(&mut self) {
        if self.demo || !self.keeps_running() {
            return;
        }
        let job = if self.notify.active && self.page == Page::Jobs { self.job_sel.as_str() } else { "" };
        let (said, at) = &self.notify.said;
        if said == job && (job.is_empty() || tick_ms() < at + 10_000) {
            return;
        }
        let w = told::Window { pid: bb_exec::sys::own_pid(), time: bb_core::util::now(), job: String::from(job) };
        bb_core::j::save(&told::window_file(&self.main_dir), &w);
        self.notify.said = (w.job, tick_ms());
    }

    pub fn notify_tick(&mut self, ui: &mut Ui, ticks: u32) {
        // "quit" in the symbol's menu
        let quit = background::quit_request(&self.main_dir);
        if plat::file_exists(&quit) == 1 {
            plat::delete(&quit);
            // (and none is started again on the way out)
            self.notify.launched = u64::MAX;
            self.close_anyway(ui);
            return;
        }
        if ticks % 2 == 0 {
            self.read_notify();
        }
        if ticks % 3 == 0 {
            self.follow_lending();
        }
        if ticks % 5 == 0 {
            self.keep_background();
        }
        if self.page == Page::Settings && self.is_main() && ticks % 3 == 1 {
            self.notify.phone_error = bb_core::j::load::<told::Memory>(&told::memory_file(&self.main_dir)).map(|m| m.phone_error).unwrap_or_default();
        }
        self.say_window();
    }

    pub fn notify_poll(&mut self, ui: &mut Ui) {
        if let Some(r) = done(&mut self.notify.test) {
            match r {
                Ok(to) => ui.toast(IB_SUCCESS, t("Geschickt"), &tf("Die Nachricht ging an {}.", &[&to]), 0),
                Err(e) => ui.toast(IB_ERROR, t("Nicht geschickt"), &e, 12_000),
            };
        }
    }

    /// the window ends: nobody looks at a job any more
    pub fn notify_end(&mut self) {
        if !self.notify.said.0.is_empty() {
            plat::delete(&told::window_file(&self.main_dir));
        }
    }

    fn set_notify(&mut self, ui: &mut Ui, mut f: impl FnMut(&mut Settings)) {
        if self.demo {
            f(&mut self.notify.set);
            return;
        }
        match told::change(&self.main_dir, &mut f) {
            Ok(s) => self.notify.set = s,
            Err(e) => {
                ui.toast(IB_ERROR, t("Nicht gespeichert"), &e, 12_000);
            }
        }
    }

    /// The switch "go on in the background and tell".  On a machine that does not lend it
    /// also decides whether the app starts at login; on one that lends its own switch does.
    fn set_background(&mut self, ui: &mut Ui, on: bool) {
        self.set_notify(ui, |s| {
            s.background = on;
            s.muted = false;
        });
        if self.demo {
            return;
        }
        if !self.is_worker() {
            self.set_autostart(ui, on);
            if !on {
                // ("not at login" was said of telling: a machine that lends one day is asked anew)
                self.save_pref("worker", "autostart", "1");
            }
        }
        self.notify.launched = 0;
        self.keep_background();
    }

    fn save_url(&mut self, ui: &mut Ui) {
        let url = String::from(self.notify.url.trim());
        let kind = ["", "ntfy", "discord"][self.notify.kind.clamp(0, 2) as usize];
        if let Err(e) = told::target(&url, kind) {
            self.notify.error = e;
            return;
        }
        self.notify.error.clear();
        self.notify.url.clear();
        self.set_notify(ui, |s| {
            s.url = url.clone();
            s.kind = String::from(kind);
        });
    }

    fn test_url(&mut self, ui: &mut Ui) {
        if self.demo {
            ui.toast(IB_INFO, t("Demo"), t("In der Demo wird nichts geschickt."), 0);
            return;
        }
        if self.notify.test.is_some() {
            return;
        }
        let (s, text) = (self.notify.set.clone(), t("So sieht eine Nachricht aus."));
        self.notify.test = Some(ui.spawn(spawn_blocking(move || {
            let to = told::target(&s.url, &s.kind)?;
            told::send(&to, "Build Balancer", text).map_err(|e| e.why)?;
            Ok(to.shown())
        })));
    }
}

/// the settings page: what the app tells, and where
pub fn card(g: &mut Gui, ui: &mut Ui) {
    const ID: u32 = id::NOTIFY;
    crate::pages::card_begin(ui, t("Benachrichtigungen"));
    let set = g.notify.set.clone();
    let mut on = set.background as i32;
    if ui.switch(ID, t("Im Hintergrund weiterlaufen und benachrichtigen"), &mut on) & EV_ACT != 0 {
        g.set_background(ui, on != 0);
    }
    let how = if g.is_worker() {
        t("Build Balancer bleibt als Symbol im Infobereich, auch wenn dieses Fenster zu ist, und sagt Bescheid, wenn etwas passiert.")
    } else {
        t("Build Balancer bleibt als Symbol im Infobereich, auch wenn dieses Fenster zu ist, startet beim Anmelden ohne Fenster und sagt Bescheid, wenn etwas passiert.")
    };
    ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, how);
    if set.background {
        if set.muted {
            ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
            ui.badge(BADGE_WARN, t("stumm"));
            ui.text(TS_BODY, t("Über das Symbol stumm geschaltet."));
            ui.next_flags(ST_COMPACT);
            if ui.button(ID + 1, t("Wieder benachrichtigen")) & EV_ACT != 0 {
                g.set_notify(ui, |s| s.muted = false);
            }
            ui.box_end();
        }
        what(g, ui, &set);
    }
    ui.spacer(4);
    phone(g, ui, &set);
    crate::pages::card_end(ui);
}

fn what(g: &mut Gui, ui: &mut Ui, set: &Settings) {
    const ID: u32 = id::NOTIFY + 0x10;
    let mut on = !set.no_jobs as i32;
    if ui.switch(ID, t("Wenn ein Auftrag endet"), &mut on) & EV_ACT != 0 {
        g.set_notify(ui, |s| s.no_jobs = on == 0);
    }
    if !set.no_jobs {
        let kinds = ["", "failed", "all"];
        let mut sel = kinds.iter().position(|k| *k == set.which).unwrap_or(0) as i32;
        ui.next_size(520, 0);
        // (its items have the ids after it)
        if ui.segmented(ID + 8, &mut sel, &[t("Nur meine"), t("Auch alle fehlgeschlagenen"), t("Alle")]) & EV_ACT != 0 {
            g.set_notify(ui, |s| s.which = String::from(kinds[sel.clamp(0, 2) as usize]));
        }
        ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, t("Meine: hier in der App gestartet oder mit `bb run --notify` und `bb task --notify` geschickt. Enden viele kurz nacheinander, kommt eine Nachricht für alle."));
    }
    let mut on = !set.no_machines as i32;
    if ui.switch(ID + 2, t("Wenn ein Gerät länger als 10 Minuten weg ist, und wenn es wiederkommt"), &mut on) & EV_ACT != 0 {
        g.set_notify(ui, |s| s.no_machines = on == 0);
    }
    let mut on = !set.no_space as i32;
    if ui.switch(ID + 3, t("Wenn der Platz auf einem Gerät fast voll ist"), &mut on) & EV_ACT != 0 {
        g.set_notify(ui, |s| s.no_space = on == 0);
    }
}

fn phone(g: &mut Gui, ui: &mut Ui, set: &Settings) {
    const ID: u32 = id::NOTIFY + 0x20;
    ui.text(TS_BODY_STRONG, t("Auch aufs Handy"));
    if set.url.is_empty() {
        ui.gridbox_begin(ID, &[170, -1], 0, 8);
        ui.text(TS_BODY, t("Adresse"));
        let mut url = core::mem::take(&mut g.notify.url);
        ui.textbox(ID + 1, Some(t("https://ntfy.sh/THEMA oder die Adresse eines Discord-Webhooks")), &mut url, 1000);
        g.notify.url = url;
        ui.text(TS_BODY, t("Dienst"));
        ui.next_size(420, 0);
        ui.segmented(ID + 8, &mut g.notify.kind, &[t("An der Adresse erkennen"), "ntfy", "Discord"]);
        ui.gridbox_end();
        // (its button to close it has the id after it)
        if !g.notify.error.is_empty() && ui.infobar(ID + 12, IB_WARNING, t("Diese Adresse geht nicht"), &g.notify.error.clone()) & EV_ACT != 0 {
            g.notify.error.clear();
        }
        ui.box_begin(0, BOX_H, 0);
        if g.notify.url.trim().is_empty() {
            ui.next_flags(ST_DISABLED);
        }
        ui.next_icon(IC_SAVE);
        if ui.button(ID + 4, t("Adresse speichern")) & EV_ACT != 0 {
            g.save_url(ui);
        }
        ui.box_end();
    } else {
        let to = told::target(&set.url, &set.kind).map(|t| t.shown()).unwrap_or_default();
        ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
        ui.badge(BADGE_OK, t("eingerichtet"));
        ui.text(TS_BODY, &tf("Nachrichten gehen an {}.", &[&to]));
        ui.box_end();
        if !set.background {
            ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, t("Geschickt wird erst, wenn der Schalter oben an ist."));
        }
        if !g.notify.phone_error.is_empty() {
            ui.infobar(ID + 14, IB_WARNING, t("Die letzte Nachricht kam nicht an"), &g.notify.phone_error.clone());
        }
        ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
        if g.notify.test.is_some() {
            ui.next_flags(ST_DISABLED);
        }
        if ui.button(ID + 6, t("Testnachricht schicken")) & EV_ACT != 0 {
            g.test_url(ui);
        }
        if ui.button(ID + 7, t("Adresse vergessen")) & EV_ACT != 0 {
            g.set_notify(ui, |s| {
                s.url.clear();
                s.kind.clear();
            });
            g.notify.phone_error.clear();
        }
        ui.box_end();
    }
    ui.text(
        TS_CAPTION | TX_SECONDARY | TX_WRAP,
        t("Eine Nachricht verlässt deine Geräte. Darin steht nur: das Projekt, der Name der Aufgabe oder die Nummer des Auftrags, der Name des Geräts und wie es ausging – oder dass ein Gerät weg ist, nicht weiterkommt oder kaum noch Platz hat. Nie darin: Befehl, Ausgabe, Pfade, Umgebungsvariablen, die Adresse des Relays oder Schlüssel. Die Adresse ist geheim: Wer sie kennt, kann mitlesen oder selbst hineinschreiben."),
    );
}
