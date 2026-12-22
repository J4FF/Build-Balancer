// pages -- what the window shows: one function per page, the questions it asks, and the
// made-up data of --demo

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::proto::{self, WorkerStatus};
use bb_core::util::{ago_text, dur_text, now, size_text};
use bb_main::conf::{JobRec, MainConfig, PairedWorker, Project, Task};
use bb_main::direct::{Help, Way};
use bb_main::fleet::{self, WorkerView};
use bb_main::ops::{self, Pairing};
use bb_worker::cleanup;
use bb_worker::config::{self, Config, Store};
use ui::*;

use crate::each;
use crate::id;
use crate::state::{self, Gui, Page};
use crate::tr::{t, tf};

pub fn card_begin(ui: &mut Ui, title: &str) {
    ui.box_begin(0, BOX_V | BOX_CARD | PAD_16, 10);
    if !title.is_empty() {
        ui.heading(2, TS_BODY_STRONG, title);
    }
}

pub fn card_end(ui: &mut Ui) {
    ui.box_end();
    ui.spacer(12);
}

fn busy_row(ui: &mut Ui, id: u32, text: &str) {
    ui.box_begin(0, BOX_H | BOX_XCENTER, 8);
    ui.spinner(id, 16);
    ui.text(TS_BODY | TX_SECONDARY, text);
    ui.box_end();
}

/// The picture of a worker's screen in its card: the wheel scrolls it, Ctrl + wheel zooms, a
/// double click switches between 100 % and the whole picture.
fn shot_section(g: &mut Gui, ui: &mut Ui, base: u32) {
    let busy = g.shot_busy();
    if let Some(s) = &g.shot {
        // as wide as the card, as high as the picture is then -- at most what the window has
        let (_, ch) = ui.client_size();
        ui.next_size(-1, 0);
        let w = ui.px2dip(ui.avail_width(1 << 20).0);
        let h = if w > 0 && s.surface.w > 0 { w * s.surface.h / s.surface.w } else { 420 };
        ui.next_size(-1, h.clamp(160, (ch - 260).max(240)));
        ui.image_view(base + 28, &mut g.shot_view, ViewImage::Bitmap(&s.surface, s.ver), IV_WHEEL_SCROLL);
        let what = tf("{} × {} Pixel, aufgenommen {}", &[&format!("{}", s.surface.w), &format!("{}", s.surface.h), &ago(s.time)]);
        ui.box_begin(0, BOX_H | BOX_XCENTER, 8);
        ui.next_size(-1, 0);
        ui.text(TS_CAPTION | TX_SECONDARY, &what);
        ui.next_flags(ST_COMPACT | if busy { ST_DISABLED } else { 0 });
        if ui.button(base + 29, t("Neu aufnehmen")) & EV_ACT != 0 && !busy {
            if let Some(w) = g.shot_worker.clone() {
                g.take_shot(ui, &w);
            }
        }
        ui.next_flags(ST_COMPACT);
        ui.next_icon(IC_SAVE);
        if ui.button(base + 31, t("Speichern unter …")) & EV_ACT != 0 {
            g.ask_save_shot();
        }
        ui.box_end();
    }
    if busy {
        busy_row(ui, base + 32, if g.shot.is_some() { t("Ein neues Bild kommt …") } else { t("Das Gerät nimmt seinen Bildschirm auf …") });
    }
    if !g.shot_error.is_empty() {
        ui.infobar(base + 33, IB_ERROR, t("Kein Bild"), &g.shot_error.clone());
        if g.shot.is_none() && !busy {
            ui.next_flags(ST_COMPACT);
            if ui.button(base + 29, t("Noch einmal versuchen")) & EV_ACT != 0 {
                if let Some(w) = g.shot_worker.clone() {
                    g.take_shot(ui, &w);
                }
            }
        }
    }
}

/// "vor 3 Tagen" for a time in the past
pub fn ago(time: i64) -> String {
    if time <= 0 {
        return String::from(t("noch nie"));
    }
    let d = (now() - time).max(0);
    let n = |v: i64| format!("{}", v);
    match d {
        0..=119 => String::from(t("gerade eben")),
        120..=7199 => tf("vor {} Minuten", &[&n(d / 60)]),
        7200..=172_799 => tf("vor {} Stunden", &[&n(d / 3600)]),
        _ => tf("vor {} Tagen", &[&n(d / 86_400)]),
    }
}

pub fn state_badge(state: &str) -> (u32, &'static str) {
    match state {
        proto::ST_DONE => (BADGE_OK, t("fertig")),
        proto::ST_FAILED => (BADGE_CRIT, t("fehlgeschlagen")),
        proto::ST_ERROR => (BADGE_CRIT, t("Fehler")),
        proto::ST_KILLED => (BADGE_WARN, t("beendet (Limit)")),
        proto::ST_CANCELLED => (BADGE_NEUTRAL, t("abgebrochen")),
        proto::ST_RUNNING => (BADGE_ACCENT, t("läuft")),
        proto::ST_SYNCING => (BADGE_INFO, t("Dateien kommen an")),
        proto::ST_SETUP => (BADGE_INFO, t("wird eingerichtet")),
        proto::ST_COLLECTING => (BADGE_INFO, t("Ergebnisse gehen zurück")),
        proto::ST_QUEUED => (BADGE_NEUTRAL, t("wartet")),
        _ => (BADGE_NEUTRAL, t("abgeschickt")),
    }
}

// ------------------------------------------------------------------------- connect

pub fn connect(g: &mut Gui, ui: &mut Ui) {
    ui.page_header(t("Verbinden"), t("Dieses Gerät mit dem Relay und den anderen Geräten zusammenbringen."));
    ui.spacer(12);
    ui.next_size(520, 0);
    ui.segmented(id::START, &mut g.role, &[t("Dieses Gerät verleiht Leistung"), t("Das ist mein Hauptgerät")]);
    ui.spacer(12);
    let worker = g.role == 0;
    card_begin(ui, if worker { t("Mit einem Hauptgerät koppeln") } else { t("Hauptgerät einrichten") });
    ui.text(
        TS_BODY | TX_SECONDARY | TX_WRAP,
        if worker {
            t("Auf dem Hauptgerät unter „Geräte“ auf „Gerät hinzufügen“ klicken (oder `bb pair` ausführen). Dort stehen die Adresse des Relays und ein Code, der einmal gilt.")
        } else {
            t("Das Relay (bb-relay) zeigt beim Start die Zeile `bb setup ADRESSE SCHLÜSSEL`. Adresse und Schlüssel hier eintragen – oder die ganze Zeile in das erste Feld einfügen.")
        },
    );
    ui.gridbox_begin(id::START + 10, &[170, -1], 0, 8);
    ui.text(TS_BODY, t("Adresse des Relays"));
    ui.textbox(id::START + 11, Some("relay.example.org:7700"), &mut g.f_addr, 400);
    ui.text(TS_BODY, if worker { t("Code") } else { t("Einrichtungsschlüssel") });
    ui.textbox(id::START + 12, Some(if worker { "K7QF-2M9X-PD4T" } else { "" }), &mut g.f_secret, 400);
    ui.text(TS_BODY, t("Name dieses Geräts"));
    ui.textbox(id::START + 13, None, &mut g.f_name, 60);
    ui.gridbox_end();
    ui.box_begin(0, BOX_H | BOX_XCENTER, 12);
    let busy = g.connect_task.is_some();
    if busy {
        ui.next_flags(ST_DISABLED);
    }
    if ui.accent_button(id::START + 14, if worker { t("Koppeln") } else { t("Einrichten") }) & EV_ACT != 0 {
        g.connect(ui);
    }
    if busy {
        busy_row(ui, id::START + 15, if worker { t("Wartet auf das Hauptgerät …") } else { t("Verbindet …") });
    }
    ui.box_end();
    card_end(ui);

    card_begin(ui, t("Dieses Gerät ist"));
    match &g.wcfg {
        Some(c) => ui.key_value(t("Leihgerät"), &tf("„{}“, gekoppelt mit {}", &[&c.name, &c.main_name]), 130),
        None => ui.key_value(t("Leihgerät"), t("nein"), 130),
    }
    match &g.main {
        Some(m) => ui.key_value(t("Hauptgerät"), &tf("„{}“ am Relay {}", &[&m.name, &m.relay]), 130),
        None => ui.key_value(t("Hauptgerät"), t("nein"), 130),
    }
    card_end(ui);
}

// ------------------------------------------------------------------------- this machine

/// a place projects can be kept in, as the drives section shows it
struct DriveRow {
    /// what the setting names: "" the data folder, else a drive or a folder (Store::path)
    path: String,
    label: String,
    free: u64,
    total: u64,
    there: bool,
}

/// "C:" for "C:/", the last part of a mount point, a folder as it is
fn drive_label(path: &str) -> String {
    if let Some(letter) = path.strip_suffix(":/") {
        return format!("{}:", letter);
    }
    if path == "/" {
        return String::from(t("Systemlaufwerk"));
    }
    let last = path.rsplit('/').next().unwrap_or(path);
    if path.starts_with("/media/") || path.starts_with("/run/media/") || path.starts_with("/mnt/") || path.starts_with("/Volumes/") { String::from(last) } else { String::from(path) }
}

/// The drives projects may be kept on, one row each: a switch, how much, what is free.  The
/// drive of the data folder is Config::disk, every other one a Store.  -> the events of its
/// widgets, as the card's sliders give them.
fn drives(g: &Gui, ui: &mut Ui, c: &mut Config) -> u32 {
    let mut rows: Vec<DriveRow> = Vec::new();
    let data = g.data_volume();
    let (dfree, dtotal) = match data.and_then(|i| g.volumes.get(i)) {
        Some(v) => (v.free, v.total),
        None => plat::fs::free_space(&g.worker_dir).unwrap_or((0, 0)),
    };
    let data_label = data.and_then(|i| g.volumes.get(i)).map(|v| drive_label(&v.path)).unwrap_or_default();
    rows.push(DriveRow { path: String::new(), label: if data_label.is_empty() { String::from(t("Datenordner")) } else { tf("{} (Datenordner)", &[&data_label]) }, free: dfree, total: dtotal, there: true });
    for (i, v) in g.volumes.iter().enumerate() {
        if Some(i) != data {
            rows.push(DriveRow { path: v.path.clone(), label: drive_label(&v.path), free: v.free, total: v.total, there: true });
        }
    }
    // drives named before that are not there now, and folders named on the command line
    for st in &c.stores {
        if !rows.iter().any(|r| !r.path.is_empty() && config::same_path(&r.path, &st.path)) {
            let (free, total) = plat::fs::free_space(&st.path).unwrap_or((0, 0));
            let there = g.demo || config::store_there(st);
            // (one that was switched off and is not there: nothing to show or to do)
            if there || st.disk > 0 {
                rows.push(DriveRow { path: st.path.clone(), label: drive_label(&st.path), free, total, there });
            }
        }
    }
    // (ids WORKER+110 .. +199, below PROJECT_ROW)
    rows.truncate(40);

    ui.spacer(4);
    ui.text(TS_BODY_STRONG, t("Platz für Projekte"));
    let mut changed = 0u32;
    ui.gridbox_begin(id::WORKER + 100, &[230, -1, 250], 0, 10);
    for (i, r) in rows.iter().enumerate() {
        let lent = if r.path.is_empty() { c.disk } else { c.stores.iter().find(|s| config::same_path(&s.path, &r.path)).map_or(0, |s| s.disk) };
        let used = g.place_used.iter().find(|(p, _)| p == &r.path || (!p.is_empty() && !r.path.is_empty() && config::same_path(p, &r.path))).map_or(0, |x| x.1);
        // anything else lent that is there: a place may only be switched off beside it
        let others = (!r.path.is_empty() && c.disk > 0) || c.stores.iter().any(|s| s.disk > 0 && !config::same_path(&s.path, &r.path) && (g.demo || config::store_there(s)));
        // (a switch and a slider each, in ranges of their own: ids next to each other clash)
        let (id_on, id_amount) = (id::WORKER + 110 + i as u32, id::WORKER + 155 + i as u32);
        let mut on = (lent > 0) as i32;
        if !r.there {
            ui.disabled_push();
        }
        let ev = ui.switch(id_on, &r.label, &mut on);
        if !r.there {
            ui.disabled_pop();
        }
        if ev & EV_ACT != 0 {
            changed |= EV_ACT << 1;
            // (the list is a few seconds old: a drive taken out meanwhile leaves an empty mount
            // point, which is a folder on another drive -- a folder named as one is fine)
            let folder = c.stores.iter().any(|s| !s.mount && config::same_path(&s.path, &r.path));
            if on == 0 && !others {
                ui.toast(IB_WARNING, t("Nicht möglich"), t("Mindestens ein Laufwerk muss Platz für Projekte hergeben."), 0);
            } else if on != 0 && !g.demo && !r.path.is_empty() && !folder && !config::mount_point(&r.path) {
                ui.toast(IB_WARNING, t("Nicht angeschlossen"), t("Dieses Laufwerk ist gerade nicht eingehängt."), 0);
            } else {
                // switched on: half of what is free, at most 50 GiB in the data folder and 200 GiB on a drive of its own
                let first = if on == 0 { 0 } else { (r.free / 2).min(if r.path.is_empty() { 50 << 30 } else { 200 << 30 }).max(1 << 30) };
                set_lent(c, &r.path, first);
            }
        }
        let lent = if r.path.is_empty() { c.disk } else { c.stores.iter().find(|s| config::same_path(&s.path, &r.path)).map_or(0, |s| s.disk) };
        // How much: in GiB, up to what is free plus what the projects there take already.
        // (Never below the slider's 1: a value outside its range is set right by the slider,
        // and the frame would be built again and again -- a drive that is off shows 1.)
        let mut gib = ((lent >> 30) as i32).max(1);
        let gib0 = gib;
        let max = (((r.free + used) >> 30) as i32).max(gib).max(2);
        if lent == 0 || !r.there {
            ui.disabled_push();
        }
        changed |= ui.slider(id_amount, &mut gib, &Range::new(1, max, 1, 0));
        if lent == 0 || !r.there {
            ui.disabled_pop();
        }
        if gib != gib0 && lent > 0 {
            set_lent(c, &r.path, (gib as u64) << 30);
        }
        let shown = if gib != gib0 { (gib as u64) << 30 } else { lent };
        let text = if !r.there {
            String::from(t("nicht angeschlossen"))
        } else if lent == 0 && used > 0 {
            String::from(t("wird geleert …"))
        } else if lent > 0 {
            tf("{} für Projekte · {} frei", &[&size_text(shown), &size_text(r.free)])
        } else {
            tf("{} von {} verfügbar", &[&size_text(r.free), &size_text(r.total)])
        };
        ui.text(TS_BODY | TX_SECONDARY, &text);
    }
    ui.gridbox_end();
    ui.next_size(-1, 0);
    ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, t("Ein Laufwerk zählt nur, solange es angeschlossen ist. Wird eines ausgeschaltet, wird geleert, was dort liegt – ein Projekt wird beim nächsten Auftrag einfach neu übertragen."));
    changed
}

/// what is lent in a place: the data folder ("") or a drive -- 0 switches it off
fn set_lent(c: &mut Config, path: &str, bytes: u64) {
    if path.is_empty() {
        c.disk = bytes;
    } else if let Some(s) = c.stores.iter_mut().find(|s| config::same_path(&s.path, path)) {
        s.disk = bytes;
    } else if bytes > 0 {
        // (a drive of the list is a mount point -- or the root of a drive letter)
        c.stores.push(Store { path: String::from(path), disk: bytes, mount: config::mount_point(path) });
    }
}

pub fn worker(g: &mut Gui, ui: &mut Ui) {
    let Some(cfg) = g.wcfg.clone() else {
        ui.empty_state(IC_POWER, t("Dieses Gerät verleiht noch nichts"), t("Mit einem Hauptgerät koppeln, dann kann es Builds hierher schicken. Wie viel dieser Rechner hergibt, bestimmst du."));
        ui.box_begin(0, BOX_H | BOX_CENTER, 0);
        if ui.accent_button(id::WORKER, t("Koppeln …")) & EV_ACT != 0 {
            g.role = 0;
            g.go(Page::Connect);
        }
        ui.box_end();
        return;
    };
    let status = g.wstatus.clone();
    let online = g.demo || g.worker_online();

    ui.box_begin(0, BOX_H | BOX_XCENTER, 12);
    ui.next_size(-1, 0);
    ui.box_begin(0, BOX_V, 0);
    ui.page_header(&cfg.name, &tf("verleiht Leistung an „{}“", &[&cfg.main_name]));
    ui.box_end();
    let unpaired = !g.demo && g.worker_unpaired();
    // (a worker in the background that has not written its status yet: it is starting)
    let starting = g.engine_busy && g.bg.is_none() && !g.demo;
    let (kind, label) = if g.lend == 0 {
        (BADGE_NEUTRAL, t("angehalten"))
    } else if unpaired {
        (BADGE_CRIT, t("nicht mehr gekoppelt"))
    } else if online {
        (BADGE_OK, t("verbunden"))
    } else if starting {
        (BADGE_INFO, t("startet …"))
    } else {
        (BADGE_WARN, t("Relay nicht erreichbar"))
    };
    ui.badge(kind, label);
    let mut lend = g.lend;
    if ui.switch(id::WORKER + 1, t("Leistung verleihen"), &mut lend) & EV_ACT != 0 {
        g.set_lending(lend != 0);
    }
    ui.box_end();
    ui.spacer(12);
    if !g.engine_error.is_empty() && ui.infobar(id::WORKER + 2, IB_ERROR, t("Der Worker läuft nicht"), &g.engine_error.clone()) & EV_ACT != 0 {
        g.engine_error.clear();
    }
    // lending in the background (this app's, bb-worker run, the service): the window is only a look at it
    if g.engine_busy && g.lend != 0 {
        ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, t("Verleiht im Hintergrund – auch wenn dieses Fenster geschlossen ist."));
    }
    let mut auto = g.autostart;
    if ui.switch(id::WORKER + 6, t("Beim Anmelden im Hintergrund starten (ohne Fenster)"), &mut auto) & EV_ACT != 0 {
        g.set_autostart(ui, auto != 0);
    }
    ui.spacer(6);
    if unpaired {
        ui.infobar(
            id::WORKER + 4,
            IB_ERROR,
            t("Nicht mehr gekoppelt"),
            t("Das Relay lässt dieses Gerät nicht mehr zu: Es wurde am Hauptgerät entfernt oder anderswo neu gekoppelt. Am Hauptgerät mit „Gerät hinzufügen“ einen neuen Code holen und hier neu koppeln."),
        );
        ui.box_begin(0, BOX_H, 0);
        if ui.accent_button(id::WORKER + 5, t("Neu koppeln …")) & EV_ACT != 0 {
            g.set_lending(false);
            g.role = 0;
            g.go(Page::Connect);
        }
        ui.box_end();
    } else if g.lend != 0 && !online && !g.demo {
        // why the relay is not there, as the worker sees it
        let why = g.worker_relay_error();
        if !why.is_empty() {
            ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, &why);
        }
    }

    if let Some(s) = g.wstatus.as_ref().filter(|s| g.lend != 0 && !s.stuck.is_empty()) {
        let text = tf("Seit {} startet hier kein Auftrag. Es hängt hier: {}. Antwortet ein Laufwerk nicht, oder wartet eine Frage des Systems auf dem Bildschirm? Danach Build Balancer beenden und neu starten.", &[&dur_text(s.stuck_secs * 1000), &stuck_at(&s.stuck)]);
        ui.infobar(id::WORKER + 7, IB_WARNING, t("Dieses Gerät kommt nicht weiter"), &text);
    }

    // what is lent
    card_begin(ui, t("Was dieses Gerät verleiht"));
    let cpus = plat::cpu_count().max(1) as i32;
    let ram_total = plat::mem_total().max(1 << 30);
    let half_gib = 1u64 << 29;
    let mut c = cfg.clone();
    let (mut cpu, mut ram) = (c.cpu as i32, (c.ram / half_gib) as i32);
    // The sliders count in steps (half a GiB, a GiB).  Only a value its widget changed is
    // taken over: one set elsewhere to something in between (bb-worker config --disk 50%) must
    // not be rounded, and marked as changed here, by merely being shown.
    let (cpu0, ram0) = (cpu, ram);
    let mut changed = 0u32;
    // by itself: what the machine has free right now -- the two sliders rest, and show
    // what the worker in this window lends at the moment
    let auto0 = c.auto as i32;
    let mut auto = auto0;
    changed |= ui.switch(id::WORKER + 19, t("Automatik: verleiht von selbst, was gerade frei ist – ohne dich zu stören"), &mut auto) << 1;
    let by_itself = auto != 0;
    if by_itself {
        ui.next_size(-1, 0);
        ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, t("Misst laufend, was deine Programme brauchen, lässt eine Reserve frei und gibt Leistung sofort zurück, wenn du sie brauchst. Aufträge laufen dabei mit niedriger Priorität."));
    }
    let lent_now = status.as_ref().filter(|s| s.auto && by_itself).map(|s| (s.offer.cpu, s.offer.ram));
    let now_text = |amount: Option<String>, of: String| match amount {
        Some(a) => tf("automatisch · gerade {} von {}", &[&a, &of]),
        None => String::from(t("automatisch")),
    };
    ui.gridbox_begin(id::WORKER + 10, &[150, -1, 190], 0, 10);
    if by_itself {
        ui.disabled_push();
    }
    ui.text(TS_BODY, t("Prozessoren"));
    changed |= ui.slider(id::WORKER + 11, &mut cpu, &Range::new(1, cpus, 1, RG_TIP));
    ui.text(TS_BODY | TX_SECONDARY, &if by_itself { now_text(lent_now.map(|l| format!("{}", l.0)), format!("{}", cpus)) } else { tf("{} von {}", &[&format!("{}", cpu), &format!("{}", cpus)]) });
    ui.text(TS_BODY, t("Arbeitsspeicher"));
    changed |= ui.slider(id::WORKER + 12, &mut ram, &Range::new(1, (ram_total / half_gib) as i32, 1, 0));
    ui.text(TS_BODY | TX_SECONDARY, &if by_itself { now_text(lent_now.map(|l| size_text(l.1)), size_text(ram_total)) } else { tf("{} von {}", &[&size_text(if ram == ram0 { c.ram } else { ram as u64 * half_gib }), &size_text(ram_total)]) });
    if by_itself {
        ui.disabled_pop();
    }
    ui.gridbox_end();
    changed |= drives(g, ui, &mut c);
    let low0 = (c.priority != "normal") as i32;
    let mut low = low0;
    if by_itself {
        // (by itself, jobs always run low: shown, not asked)
        let mut on = 1;
        ui.disabled_push();
        ui.switch(id::WORKER + 14, t("Rücksicht nehmen: Aufträge laufen mit niedriger Priorität"), &mut on);
        ui.disabled_pop();
    } else {
        changed |= ui.switch(id::WORKER + 14, t("Rücksicht nehmen: Aufträge laufen mit niedriger Priorität"), &mut low) << 1;
    }
    let leave0 = c.leave_running as i32;
    let mut leave = leave0;
    changed |= ui.switch(id::WORKER + 17, t("Aufträge dürfen Programme starten, die nach ihnen weiterlaufen (bb run --leave-running)"), &mut leave) << 1;
    // whether the main machine may move these sliders from there (bb limits, its machines page)
    let main0 = (!c.offer_locked) as i32;
    let mut main_sets = main0;
    changed |= ui.switch(id::WORKER + 18, &tf("„{}“ darf von dort aus einstellen, was dieses Gerät verleiht", &[&c.main_name]), &mut main_sets) << 1;
    // whether it may take a picture of this screen (bb screenshot, its machines page)
    let shots0 = (!c.no_screenshots) as i32;
    let mut shots = shots0;
    changed |= ui.switch(id::WORKER + 22, &tf("„{}“ darf Bilder von diesem Bildschirm holen (das Protokoll vermerkt jedes)", &[&c.main_name]), &mut shots) << 1;
    // whether it may use the mouse and keyboard in its live view ("Fernsteuern", bb input)
    let control0 = (!c.no_control) as i32;
    let mut control = control0;
    if shots == 0 {
        ui.disabled_push();
    }
    changed |= ui.switch(id::WORKER + 23, &tf("„{}“ darf diesen Bildschirm fernsteuern: Maus und Tastatur benutzen", &[&c.main_name]), &mut control) << 1;
    if shots == 0 {
        ui.disabled_pop();
    }
    // whether it may open a shell here ("Terminal", bb shell): off until somebody here wants it
    let mut terminal = c.terminal as i32;
    changed |= ui.switch(id::TERM_SWITCH, &tf("„{}“ darf hier ein Terminal öffnen: Befehle ausführen, die alles dürfen, was du darfst", &[&c.main_name]), &mut terminal) << 1;
    c.terminal = terminal != 0;
    // whether it may bring files to a folder here and take them from it ("Dateien", bb files)
    let files0 = (c.files != "no") as i32;
    let mut files = files0;
    changed |= ui.switch(id::WORKER + 24, &tf("„{}“ darf Dateien in einen Ordner hier legen und von dort holen", &[&c.main_name]), &mut files) << 1;
    if files != files0 {
        c.files = String::from(if files != 0 { "" } else { "no" });
    }
    if files != 0 {
        ui.box_begin(0, BOX_H | BOX_XCENTER, 8);
        let place = match c.files.as_str() {
            "" => String::from(t("„Build Balancer“ in deinen Downloads")),
            "all" => String::from(t("alle Laufwerke")),
            p => String::from(p),
        };
        ui.next_size(-1, 0);
        ui.text(TS_CAPTION | TX_SECONDARY | TX_ELLIPSIS, &tf("Ordner: {}", &[&place]));
        ui.next_flags(ST_COMPACT);
        if ui.button(id::WORKER + 25, t("Anderer Ordner …")) & EV_ACT != 0 {
            g.share_pick.set(1);
        }
        if !c.files.is_empty() {
            ui.next_flags(ST_COMPACT);
            if ui.button(id::WORKER + 26, t("Wieder die Downloads")) & EV_ACT != 0 {
                c.files = String::new();
                changed |= EV_ACT << 1;
            }
        }
        ui.box_end();
        let (open, mut path) = (g.share_pick.clone(), String::new());
        if ui.filedlg(id::SHARE_FILEDLG, FD_FOLDER, &open, &mut path, 1024, &[]) & EV_ACT != 0 && !path.is_empty() {
            match config::files_folder(&path) {
                Ok(p) => {
                    c.files = p;
                    changed |= EV_ACT << 1;
                }
                Err(e) => {
                    ui.toast(IB_WARNING, t("Dieser Ordner geht nicht"), &e, 0);
                }
            }
        }
    }
    // whether it may connect to this machine where both are in one network (bb-worker config
    // --direct): this one listens on a port then, so only its owner says so, here
    let direct0 = c.direct as i32;
    let mut direct = direct0;
    changed |= ui.switch(id::DIRECT, &tf("„{}“ darf sich im selben Netzwerk direkt verbinden: Dateien gehen dann nicht über das Relay", &[&c.main_name]), &mut direct) << 1;
    if direct != direct0 {
        c.direct = direct != 0;
    }
    if direct != 0 {
        let port = if c.direct_port != 0 { c.direct_port } else { bb_core::near::PORT as u32 };
        ui.next_size(-1, 0);
        ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, &tf("Dafür wartet dieses Gerät an seinen privaten Adressen auf Port {} (TCP), nur auf „{}“. Die Firewall des Systems fragt vielleicht einmal danach: für private Netzwerke zulassen.", &[&format!("{}", port), &c.main_name]));
    }
    ui.box_begin(0, BOX_H | BOX_XCENTER, 8);
    let (mut jobs, mut keep) = (c.jobs.max(1) as i32, c.keep_days as i32);
    let (jobs0, keep0) = (jobs, keep);
    ui.text(TS_BODY, t("Aufträge gleichzeitig"));
    ui.next_size(110, 0);
    changed |= ui.number_box(id::WORKER + 15, &mut jobs, &Range::new(1, 16, 1, 0));
    ui.spacer(16);
    ui.text(TS_BODY, t("Unbenutzte Projekte entfernen nach Tagen (0 = nie)"));
    ui.next_size(110, 0);
    changed |= ui.number_box(id::WORKER + 16, &mut keep, &Range::new(0, 365, 1, 0));
    ui.box_end();
    if cpu != cpu0 {
        c.cpu = cpu as u32;
    }
    if ram != ram0 {
        c.ram = ram as u64 * half_gib;
    }
    if low != low0 {
        c.priority = String::from(if low != 0 { "low" } else { "normal" });
    }
    if auto != auto0 {
        c.auto = auto != 0;
    }
    if leave != leave0 {
        c.leave_running = leave != 0;
    }
    if main_sets != main0 {
        c.offer_locked = main_sets == 0;
    }
    if shots != shots0 {
        c.no_screenshots = shots == 0;
    }
    if control != control0 {
        c.no_control = control == 0;
    }
    if jobs != jobs0 {
        c.jobs = jobs as u32;
    }
    if keep != keep0 {
        c.keep_days = keep as u32;
    }
    if c != cfg {
        g.wcfg = Some(c);
        g.offer_dirty = true;
    }
    // written when a slider is let go (or a switch flipped), not on every step of a drag
    if g.offer_dirty && changed & (EV_COMMIT | EV_ACT << 1) != 0 {
        g.offer_dirty = false;
        g.save_offer(ui);
    }
    card_end(ui);

    // what runs
    card_begin(ui, t("Gerade"));
    match status.as_ref().filter(|s| !s.running.is_empty() || !s.queued.is_empty()) {
        Some(s) => {
            for (i, b) in s.running.iter().chain(s.queued.iter()).enumerate() {
                ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
                let (kind, label) = state_badge(&b.state);
                ui.badge(kind, label);
                ui.next_size(-1, 0);
                ui.text(TS_BODY | TX_ELLIPSIS, &format!("{} · {}", b.project, b.command));
                // (a light job holds none: it runs beside the others)
                ui.text(TS_CAPTION | TX_SECONDARY, &if b.cpu == 0 { String::from(t("leicht, neben den anderen")) } else { tf("{} Prozessoren", &[&format!("{}", b.cpu)]) });
                ui.box_end();
                let _ = i;
            }
        }
        None => ui.text(TS_BODY | TX_SECONDARY, if g.lend != 0 { t("Nichts läuft. Aufträge des Hauptgeräts starten von selbst.") } else { t("Angehalten: es kommen keine Aufträge an.") }),
    }
    card_end(ui);

    // the projects kept here: one click and one is gone
    ui.box_begin(0, BOX_V | BOX_CARD | PAD_16, 10);
    ui.box_begin(0, BOX_H | BOX_XCENTER, 8);
    ui.next_size(-1, 0);
    ui.heading(2, TS_BODY_STRONG, t("Projekte auf diesem Gerät"));
    let total: u64 = g.projects.iter().map(|p| p.bytes).sum();
    // (what is lent on every drive that is there)
    let lent = cfg.disk + cfg.stores.iter().filter(|s| g.demo || config::store_there(s)).map(|s| s.disk).sum::<u64>();
    ui.text(TS_CAPTION | TX_SECONDARY, &tf("{} von {} belegt", &[&size_text(total), &size_text(lent)]));
    let cleaning = g.clean_task.is_some();
    if g.projects.is_empty() || cleaning {
        ui.next_flags(ST_DISABLED);
    }
    ui.next_icon(IC_DELETE);
    if ui.button(id::WORKER + 20, t("Alles entfernen")) & EV_ACT != 0 {
        g.remove_project(ui, "");
    }
    ui.box_end();
    if g.projects.is_empty() {
        ui.text(TS_BODY | TX_SECONDARY | TX_WRAP, t("Hier liegt nichts. Ein Projekt kommt mit seinem ersten Auftrag und bleibt für die nächsten – entfernen lässt es sich jederzeit mit einem Klick."));
    }
    let mut remove: Option<String> = None;
    for (i, p) in g.projects.iter().enumerate() {
        let busy = status.as_ref().is_some_and(|s| s.running.iter().any(|b| b.project == p.name));
        ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
        ui.icon(IC_FOLDER, 16);
        ui.next_size(-1, 0);
        ui.text(TS_BODY | TX_ELLIPSIS, &p.name);
        ui.text(TS_CAPTION | TX_SECONDARY, &tf("{} · zuletzt benutzt {}", &[&size_text(p.bytes), &ago(p.used)]));
        if busy || cleaning {
            ui.next_flags(ST_DISABLED);
        }
        if ui.button(id::PROJECT_ROW + i as u32 * 4, t("Entfernen")) & EV_ACT != 0 {
            remove = Some(p.id.clone());
        }
        if busy {
            ui.tooltip(t("Hier läuft gerade ein Auftrag."));
        }
        ui.box_end();
    }
    if let Some(id) = remove {
        g.remove_project(ui, &id);
    }
    if cleaning {
        busy_row(ui, id::WORKER + 21, t("Wird entfernt …"));
    }
    ui.box_end();
    ui.spacer(12);

    // the tools jobs can use
    card_begin(ui, t("Werkzeuge für Aufträge"));
    match status.as_ref().filter(|s| !s.tools.is_empty()) {
        Some(s) => {
            ui.box_begin(0, BOX_H | BOX_XCENTER | BOX_WRAP, 6);
            for tool in &s.tools {
                ui.badge(BADGE_NEUTRAL, &tool.name);
            }
            ui.box_end();
        }
        None => ui.text(TS_BODY | TX_SECONDARY, if g.lend != 0 { t("Wird gesucht …") } else { t("Werden gesucht, sobald das Gerät Leistung verleiht.") }),
    }
    card_end(ui);

    ui.box_begin(0, BOX_H | BOX_END, 0);
    ui.next_flags(ST_SUBTLE);
    if ui.button(id::WORKER + 30, t("Kopplung aufheben und alles entfernen …")) & EV_ACT != 0 {
        g.ask_leave.set(1);
    }
    ui.box_end();
}

// ------------------------------------------------------------------------- machines

fn need_main(g: &mut Gui, ui: &mut Ui, base: u32) -> bool {
    if g.is_main() {
        return false;
    }
    ui.empty_state(IC_GRID, t("Das ist kein Hauptgerät"), t("Ein Hauptgerät verteilt Builds auf die Geräte, die Leistung verleihen. Dazu braucht es ein Relay (bb-relay) und dessen Einrichtungsschlüssel."));
    ui.box_begin(0, BOX_H | BOX_CENTER, 0);
    if ui.accent_button(base, t("Als Hauptgerät einrichten …")) & EV_ACT != 0 {
        g.role = 1;
        g.go(Page::Connect);
    }
    ui.box_end();
    true
}

fn meter_cell(ui: &mut Ui, id: u32, caption: &str, value: &str, used: u64, max: u64) {
    ui.box_begin(0, BOX_V, 4);
    ui.text(TS_CAPTION | TX_SECONDARY, caption);
    ui.text(TS_BODY, value);
    let kind = if max > 0 && used * 10 >= max * 9 { BADGE_WARN } else { BADGE_ACCENT };
    ui.next_size(-1, 6);
    ui.meter(id, used.min(max) as i64, max.max(1) as i64, kind);
    ui.box_end();
}

pub fn fleet(g: &mut Gui, ui: &mut Ui) {
    if need_main(g, ui, id::FLEET) {
        return;
    }
    let relay = g.main.as_ref().map(|m| m.relay.clone()).unwrap_or_default();
    ui.box_begin(0, BOX_H | BOX_XCENTER, 8);
    ui.next_size(-1, 0);
    ui.box_begin(0, BOX_V, 0);
    ui.page_header(t("Geräte"), &tf("Relay {}", &[&relay]));
    ui.box_end();
    ui.next_icon(IC_REFRESH);
    if ui.button(id::FLEET + 1, t("Aktualisieren")) & EV_ACT != 0 {
        g.refresh_fleet(ui);
    }
    if g.pairing.is_some() || g.pair_begin.is_some() {
        ui.next_flags(ST_DISABLED);
    }
    ui.next_icon(IC_ADD);
    if ui.accent_button(id::FLEET + 2, t("Gerät hinzufügen")) & EV_ACT != 0 {
        g.pair(ui);
    }
    ui.box_end();
    ui.spacer(12);

    if g.pair_begin.is_some() {
        busy_row(ui, id::FLEET + 3, t("Der Code wird vorbereitet …"));
        ui.spacer(12);
    }
    if let Some(p) = g.pairing.clone() {
        ui.box_begin(0, BOX_V | BOX_CARD | PAD_16, 10);
        ui.heading(2, TS_BODY_STRONG, t("Neues Gerät koppeln"));
        ui.text(TS_BODY | TX_WRAP, t("Auf dem anderen Gerät Build Balancer starten, „Dieses Gerät verleiht Leistung“ wählen und eintragen:"));
        ui.gridbox_begin(id::FLEET + 10, &[170, -1], 0, 6);
        ui.text(TS_BODY | TX_SECONDARY, t("Adresse des Relays"));
        ui.text(TS_SUBTITLE, &p.relay);
        ui.text(TS_BODY | TX_SECONDARY, t("Code"));
        ui.text(TS_TITLE, &p.code);
        ui.gridbox_end();
        ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, &tf("Ohne Fenster geht es mit einer Zeile im Terminal: {}", &[&p.command]));
        ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
        ui.next_icon(IC_COPY);
        if ui.button(id::FLEET + 11, t("Zeile kopieren")) & EV_ACT != 0 {
            ui.clip_set(CLIP_TEXT, p.command.as_bytes());
            ui.toast(IB_INFO, t("Kopiert"), &p.command, 3000);
        }
        if ui.button(id::FLEET + 12, t("Abbrechen")) & EV_ACT != 0 {
            g.pair_cancel();
        }
        ui.spinner(id::FLEET + 13, 16);
        let left = p.deadline.saturating_sub(bb_core::util::tick_ms()) / 60_000 + 1;
        ui.text(TS_BODY | TX_SECONDARY, &tf("Wartet auf das Gerät … der Code gilt noch {} Minuten, einmal.", &[&format!("{}", left.min(p.minutes as u64))]));
        ui.box_end();
        // a machine that has no Build Balancer yet: one line fetches it, pairs and starts lending
        ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, t("Noch kein Build Balancer auf dem Gerät? Eine Zeile lädt es herunter und koppelt gleich:"));
        ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
        for (k, label, line) in [(14, t("Für Linux und macOS kopieren"), p.install_line_sh()), (15, t("Für Windows kopieren"), p.install_line_powershell())] {
            if ui.button(id::FLEET + k, label) & EV_ACT != 0 {
                ui.clip_set(CLIP_TEXT, line.as_bytes());
                ui.toast(IB_INFO, t("Kopiert"), &line, 4000);
            }
        }
        ui.box_end();
        ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, t("Auf einem Linux-Server die Zeile als root ausführen: Das Gerät verleiht dann als Dienst, auch wenn das Terminal geschlossen wird, und die Aufträge laufen nicht als root."));
        ui.box_end();
        ui.spacer(12);
    }
    if !g.fleet_error.is_empty() {
        ui.infobar(id::FLEET + 4, IB_WARNING, t("Das Relay antwortet nicht"), &g.fleet_error.clone());
        ui.spacer(12);
    }
    if g.fleet.is_empty() {
        if g.fleet_loaded || g.demo {
            ui.empty_state(IC_ADD_CIRCLE, t("Noch kein Gerät"), t("„Gerät hinzufügen“ zeigt einen Code. Auf dem anderen Rechner Build Balancer starten und ihn eintragen – mehr ist nicht nötig."));
        } else {
            busy_row(ui, id::FLEET + 5, t("Geräte werden geladen …"));
        }
        return;
    }
    g.failed_rows(ui, id::FILES_FAILED + 0x1000, None);
    if g.files.moving() {
        card_begin(ui, t("Dateien unterwegs"));
        g.transfer_rows(ui, id::FILES_MOVE + 0x2000, None);
        card_end(ui);
    }
    let views: Vec<WorkerView> = core::mem::take(&mut g.fleet);
    for (i, v) in views.iter().enumerate() {
        worker_card(g, ui, id::FLEET_ROW + i as u32 * 64, v);
    }
    g.fleet = views;
    g.rename_taken(ui);
}

/// which way files go to a machine and back, and what could be done about it
fn way_text(ui: &mut Ui, v: &WorkerView, s: &WorkerStatus) {
    if !v.online || !s.knows_direct() {
        return;
    }
    let direct = !v.way.at.is_empty();
    ui.badge(if direct { BADGE_OK } else { BADGE_NEUTRAL }, if direct { t("direkt") } else { t("über das Relay") });
    let more = match &v.way.help {
        _ if direct => tf("Dateien gehen ohne Umweg hin und zurück ({})", &[&v.way.at]),
        Some(Help::Allow) => String::from(t("im selben Netzwerk: direkt geht es, wenn du es dort unter „Dieses Gerät“ erlaubst")),
        Some(Help::Blocked(at)) => tf("erlaubt es direkt, antwortet aber nicht an {}: Lässt die Firewall dort Verbindungen zu?", &[at]),
        None => return,
    };
    ui.next_size(-1, 0);
    ui.text(TS_CAPTION | TX_SECONDARY | TX_ELLIPSIS, &more);
}

/// what a worker says it is stuck at (its log's words: worker/src/engine.rs), in the window's language
fn stuck_at(what: &str) -> String {
    if let Some(place) = what.strip_prefix("looking at the projects in ") {
        return tf("die Projekte in {} ansehen", &[&place]);
    }
    String::from(match what {
        "looking for the drives it keeps projects on" => t("Laufwerke mit Projekten suchen"),
        "asking the system how the machine is" => t("den Zustand des Geräts beim System erfragen"),
        "sending its status to the relay" => t("den Status an das Relay senden"),
        "removing projects it was asked to remove" => t("Projekte entfernen, wie verlangt"),
        "removing a project from a drive that was given up" => t("ein Projekt von einem abgewählten Laufwerk entfernen"),
        "removing a project that was not used for long" => t("ein lange nicht benutztes Projekt entfernen"),
        "removing the records of old jobs" => t("Aufzeichnungen alter Aufträge entfernen"),
        "reading its settings" => t("die Einstellungen lesen"),
        "looking for drives it is to use no more" => t("abgewählte Laufwerke suchen"),
        "looking whether its programs were replaced" => t("nach neuen Programmen sehen"),
        "looking for projects that were not used for long" => t("lange nicht benutzte Projekte suchen"),
        "telling the main machine how earlier jobs ended" => t("das Ende früherer Aufträge melden"),
        "choosing the next job" => t("den nächsten Auftrag wählen"),
        other => other,
    })
}

fn worker_card(g: &mut Gui, ui: &mut Ui, base: u32, v: &WorkerView) {
    ui.box_begin(0, BOX_V | BOX_CARD | PAD_16, 10);
    let card = ui.box_rect();
    ui.box_begin(0, BOX_H | BOX_XCENTER, 8);
    let stuck = v.stuck();
    let (kind, label): (u32, String) = if !v.admitted {
        (BADGE_CRIT, String::from(t("am Relay entfernt")))
    } else if let Some(s) = &stuck {
        (BADGE_WARN, tf("hängt seit {}", &[&dur_text(s.secs as u64 * 1000)]))
    } else if v.online {
        (BADGE_OK, String::from(t("online")))
    } else if v.idle_secs < 0 {
        (BADGE_NEUTRAL, String::from(t("noch nie gesehen")))
    } else {
        (BADGE_NEUTRAL, tf("offline seit {}", &[&dur_text(v.idle_secs as u64 * 1000)]))
    };
    ui.status_dot(kind);
    crate::rename::name(g, ui, (base - id::FLEET_ROW) / 64, &v.paired);
    ui.badge(kind, &label);
    ui.spacer(-1);
    let model = v.status.as_ref().map(|s| s.cpu_model.as_str()).filter(|m| !m.is_empty()).unwrap_or("");
    ui.text(TS_CAPTION | TX_SECONDARY | TX_ELLIPSIS, &format!("{} · {}{}{}", v.paired.os, v.paired.arch, if model.is_empty() { "" } else { " · " }, model));
    ui.box_end();

    // it answers, but no job starts there: what it is at, and what helps
    if let Some(s) = &stuck {
        ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
        ui.next_size(-1, 0);
        let text = if s.what.is_empty() {
            String::from(t("Das Gerät antwortet, meldet aber nichts Neues und startet keinen Auftrag. Build Balancer dort neu starten. Passiert es wieder: Antwortet dort ein Laufwerk nicht, oder wartet eine Frage des Systems auf dem Bildschirm?"))
        } else {
            tf("Das Gerät antwortet, kommt aber nicht weiter und startet keinen Auftrag. Es hängt hier: {}. Hängt es nach einem Neustart wieder: Antwortet dort ein Laufwerk nicht, oder wartet eine Frage des Systems auf dem Bildschirm?", &[&stuck_at(&s.what)])
        };
        ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, &text);
        if v.status.as_ref().is_some_and(|s| s.knows_stuck()) {
            ui.next_flags(ST_COMPACT);
            ui.next_icon(IC_REFRESH);
            if ui.button(base + 5, t("Neu starten")) & EV_ACT != 0 {
                let worker = v.paired.clone();
                g.act(ui, move |ctx| {
                    ops::ask_update(ctx, &worker)?;
                    Ok(tf("{} startet Build Balancer neu und meldet sich danach wieder. Laufende Aufträge laufen weiter.", &[&worker.name]))
                });
            }
        }
        ui.box_end();
    }

    // its version, and one click to bring an older one up to this machine's
    if let Some(s) = v.status.as_ref().filter(|s| !s.version.is_empty()) {
        ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
        ui.text(TS_CAPTION | TX_SECONDARY, &tf("Version {}", &[&s.version]));
        way_text(ui, v, s);
        if bb_update::newer(bb_core::VERSION, &s.version) && !bb_update::can_update_itself(&s.version) {
            // it would take the word and do nothing: only from 0.1.2 on a program knows it
            ui.text(TS_CAPTION | TX_SECONDARY, t("kann sich noch nicht selbst aktualisieren – dort einmal die Installationszeile ausführen"));
        } else if bb_update::newer(bb_core::VERSION, &s.version) {
            ui.next_flags(ST_COMPACT);
            ui.next_icon(IC_DOWNLOAD);
            if ui.button(base + 41, t("Update einspielen")) & EV_ACT != 0 {
                let worker = v.paired.clone();
                g.act(ui, move |ctx| {
                    ops::ask_update(ctx, &worker)?;
                    Ok(tf("{} holt die neue Version, sobald das dort keinen Auftrag unterbricht, und meldet sich danach wieder.", &[&worker.name]))
                });
            }
        }
        ui.box_end();
        // (it was asked to, and says why it could not: often something to do on that machine)
        if !s.update_error.is_empty() {
            ui.box_begin(0, BOX_H, 10);
            ui.badge(BADGE_WARN, t("Update ging nicht"));
            ui.next_size(-1, 0);
            ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, &s.update_error);
            ui.box_end();
        }
    }

    if let Some(s) = &v.status {
        let n = |x: u32| format!("{}", x);
        ui.gridbox_begin(base + 1, &[-1, -1, -1], 0, 16);
        meter_cell(ui, base + 2, t("Prozessoren"), &tf("{} von {} frei · {} im Gerät", &[&n(s.cpu_idle()), &n(s.offer.cpu), &n(s.cpu_total)]), s.cpu_reserved as u64, s.offer.cpu as u64);
        meter_cell(ui, base + 3, t("Arbeitsspeicher"), &tf("{} von {} frei", &[&size_text(s.ram_idle()), &size_text(s.offer.ram)]), s.offer.ram - s.ram_idle().min(s.offer.ram), s.offer.ram);
        meter_cell(ui, base + 4, t("Festplatte für Projekte"), &tf("{} von {} belegt", &[&size_text(s.disk_used), &size_text(s.offer.disk)]), s.disk_used, s.offer.disk);
        ui.gridbox_end();
        if !s.tools.is_empty() {
            ui.box_begin(0, BOX_H | BOX_XCENTER | BOX_WRAP, 6);
            ui.text(TS_CAPTION | TX_SECONDARY, t("Werkzeuge"));
            for tool in &s.tools {
                ui.badge(BADGE_NEUTRAL, &tool.name);
            }
            for tag in &s.tags {
                ui.badge(BADGE_INFO, tag);
            }
            ui.box_end();
        }
        for b in s.running.iter().chain(s.queued.iter()) {
            ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
            let (kind, label) = state_badge(&b.state);
            ui.badge(kind, label);
            ui.next_size(-1, 0);
            ui.text(TS_BODY | TX_ELLIPSIS, &format!("{} · {}", b.project, b.command));
            ui.box_end();
        }
        // what it keeps of which project, each with its one click
        for (k, p) in cleanup::group(&s.workspaces).iter().enumerate().take(12) {
            ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
            ui.icon(IC_FOLDER, 16);
            ui.next_size(-1, 0);
            ui.text(TS_BODY | TX_ELLIPSIS, &p.name);
            ui.text(TS_CAPTION | TX_SECONDARY, &tf("{} · zuletzt benutzt {}", &[&size_text(p.bytes), &ago(p.used)]));
            ui.next_flags(ST_COMPACT);
            if ui.button(base + 10 + k as u32, t("Entfernen")) & EV_ACT != 0 {
                let (worker, project, name) = (v.paired.clone(), p.id.clone(), p.name.clone());
                g.act(ui, move |ctx| {
                    ops::clean(ctx, &worker, &project, "")?;
                    Ok(tf("{} räumt „{}“ weg.", &[&worker.name, &name]))
                });
            }
            ui.box_end();
        }
    } else if v.admitted {
        ui.text(TS_BODY | TX_SECONDARY, t("Hat sich noch nicht gemeldet: läuft Build Balancer dort, und ist „Leistung verleihen“ eingeschaltet?"));
    }
    // its machine as a task manager shows it
    let load_open = g.load_worker.as_ref().is_some_and(|w| w.id == v.paired.id);
    if load_open {
        match v.status.as_ref().filter(|s| s.has_load()) {
            Some(s) => load_section(ui, base, v, s),
            // (open, and nothing to show: said, so the button below still fits what is seen)
            None => ui.text(TS_BODY | TX_SECONDARY, t("Dieses Gerät meldet gerade keine Auslastung.")),
        }
    }
    // a picture of its screen, taken when asked for
    let shot_open = g.shot_worker.as_ref().is_some_and(|w| w.id == v.paired.id);
    if shot_open {
        shot_section(g, ui, base);
    }
    // what it lends, set from here
    let editing = g.offer_edit.as_ref().is_some_and(|e| e.worker == v.paired.id);
    if let (true, Some(s)) = (editing, &v.status) {
        offer_editor(g, ui, base, v, s);
    }
    ui.next_size(-1, 0);
    ui.box_begin(base + 37, BOX_H | BOX_END | BOX_XCENTER | BOX_WRAP, 8);
    // Its load: to open where the machine tells one -- and always to put away again, also
    // when it tells none any more (it went offline, was removed at the relay).
    let told = v.status.as_ref().filter(|_| v.admitted);
    if load_open || told.is_some() {
        let can = load_open || told.is_some_and(|s| s.has_load());
        ui.next_flags(ST_COMPACT | if can { 0 } else { ST_DISABLED });
        ui.next_icon(IC_OFFICE_CHART);
        if ui.button(base + 22, if load_open { t("Auslastung ausblenden") } else { t("Auslastung …") }) & EV_ACT != 0 && can {
            g.toggle_load(ui, &v.paired);
        }
        if !can && told.is_some_and(|s| !s.knows_load()) {
            ui.tooltip(t("Erst ab Version 0.1.8: vorher dort das Update einspielen."));
        } else if !can {
            ui.tooltip(t("Das Gerät misst gerade zum ersten Mal – gleich ist die Auslastung da."));
        }
    }
    // a picture of its screen, where its owner lets it take one -- and always to put away again
    if let Some(s) = told.filter(|_| !shot_open) {
        let can = v.online && s.knows_shots() && s.shots && !g.shot_busy();
        ui.next_flags(ST_COMPACT | if can { 0 } else { ST_DISABLED });
        ui.next_icon(IC_PHOTO);
        if ui.button(base + 27, t("Bildschirm …")) & EV_ACT != 0 && can {
            g.toggle_shot(ui, &v.paired);
        }
        ui.tooltip(if !v.online {
            t("Das Gerät ist gerade nicht erreichbar.")
        } else if !s.knows_shots() {
            t("Erst ab Version 0.1.10: vorher dort das Update einspielen.")
        } else if !s.shots {
            t("Wer an diesem Gerät sitzt, hat Bilder vom Bildschirm ausgeschaltet.")
        } else if g.shot_busy() {
            t("Ein Bild ist gerade unterwegs.")
        } else {
            t("Ein Bild von dem, was dort gerade auf dem Bildschirm ist. Das Gerät vermerkt es in seinem Protokoll.")
        });
    } else if shot_open {
        ui.next_flags(ST_COMPACT);
        ui.next_icon(IC_PHOTO);
        if ui.button(base + 27, t("Bildschirm ausblenden")) & EV_ACT != 0 {
            g.toggle_shot(ui, &v.paired);
        }
    }
    // its screen live in a window of its own, with the mouse and keyboard where its owner lets them
    if let Some(s) = told {
        let can = v.online && s.knows_live() && s.shots;
        ui.next_flags(ST_COMPACT | if can { 0 } else { ST_DISABLED });
        ui.next_icon(IC_POINTER);
        if ui.button(base + 34, t("Fernsteuern")) & EV_ACT != 0 && can {
            g.open_remote(ui, &v.paired);
        }
        ui.tooltip(if !v.online {
            t("Das Gerät ist gerade nicht erreichbar.")
        } else if !s.knows_live() {
            t("Erst ab Version 0.1.11: vorher dort das Update einspielen.")
        } else if !s.shots {
            t("Wer an diesem Gerät sitzt, hat Bilder vom Bildschirm ausgeschaltet.")
        } else if !s.control {
            t("Den Bildschirm live ansehen. Maus und Tastatur hat, wer dort sitzt, für das Hauptgerät ausgeschaltet.")
        } else {
            t("Den Bildschirm live ansehen und mit Maus und Tastatur bedienen – in einem eigenen Fenster. Das Gerät vermerkt es in seinem Protokoll.")
        });
    }
    // the folder it shares in a window of its own (files dropped on the card go there, too)
    if told.is_some() {
        let can = crate::files::takes(v);
        ui.next_flags(ST_COMPACT | if can.is_ok() { 0 } else { ST_DISABLED });
        ui.next_icon(IC_FOLDER);
        if ui.button(base + 35, t("Dateien …")) & EV_ACT != 0 && can.is_ok() {
            g.open_files(ui, &v.paired);
        }
        ui.tooltip(can.err().unwrap_or(t("Den Ordner öffnen, den das Gerät freigibt: Dateien hinschicken und holen. Auch auf diese Karte gezogene Dateien landen dort.")));
    }
    // a shell there in a window of its own
    if told.is_some() {
        let can = crate::term::takes(v);
        ui.next_flags(ST_COMPACT | if can.is_ok() { 0 } else { ST_DISABLED });
        ui.next_icon(IC_DEV_TOOLS);
        if ui.button(id::TERM + (base - id::FLEET_ROW) / 64, t("Terminal …")) & EV_ACT != 0 && can.is_ok() {
            g.open_terminal(ui, &v.paired);
        }
        ui.tooltip(can.err().unwrap_or(t("Eine Kommandozeile auf dem Gerät in einem eigenen Fenster öffnen, mit den Rechten des Benutzers dort. Das Gerät vermerkt es in seinem Protokoll.")));
    }
    if g.offer_waits(&v.paired.id) {
        busy_row(ui, base + 60, t("Wird übernommen …"));
    } else if let (false, Some(s)) = (editing, v.status.as_ref().filter(|_| v.admitted)) {
        let settable = s.offer_settable();
        ui.next_flags(ST_COMPACT | if settable { 0 } else { ST_DISABLED });
        ui.next_icon(if s.offer_locked { IC_LOCK } else { IC_EDIT });
        if ui.button(base + 58, t("Freigabe …")) & EV_ACT != 0 && settable {
            g.offer_edit = Some(state::OfferEdit::new(&v.paired.id, s));
        }
        if s.drives.is_empty() {
            ui.tooltip(t("Erst ab Version 0.1.7: vorher dort das Update einspielen."));
        } else if s.offer_locked {
            ui.tooltip(t("Was dieses Gerät verleiht, stellt sein Besitzer dort selbst ein."));
        } else if !v.online {
            ui.tooltip(t("Das Gerät ist offline: es übernimmt die Änderung, sobald es wieder da ist."));
        }
    }
    ui.next_flags(ST_SUBTLE | ST_COMPACT);
    if ui.button(base + 40, t("Entkoppeln …")) & EV_ACT != 0 {
        g.unpair_name = v.paired.name.clone();
        g.ask_unpair.set(1);
    }
    ui.box_end();
    ui.box_end();
    if crate::files::takes(v).is_ok() {
        let paths = crate::files::dropped_on(ui, base + 36, card);
        g.send_files(ui, &v.paired, paths, "");
    }
    ui.spacer(12);
}

/// A machine as a task manager shows it, in its card on the main machine: how busy its
/// processors, its memory and its graphics processors are, and the programs that take the
/// most -- a job's told apart from everything else that runs there.  (ids: base + 23 .. 30)
fn load_section(ui: &mut Ui, base: u32, v: &WorkerView, s: &WorkerStatus) {
    let pct = |tenths: u32| format!("{}.{}", tenths / 10, tenths % 10);
    let n = |x: u32| format!("{}", x);
    ui.spacer(4);
    ui.box_begin(0, BOX_H | BOX_XCENTER, 8);
    ui.next_size(-1, 0);
    ui.text(TS_BODY_STRONG, t("Auslastung dieses Geräts"));
    let age = (now() - s.load_time).max(0);
    let when = if !v.online {
        tf("offline – Stand {}", &[&ago(s.load_time)])
    } else if v.stuck().is_some() {
        tf("Stand {}", &[&ago(s.load_time)])
    } else if age < 6 {
        String::from(t("gerade gemessen"))
    } else {
        tf("gemessen vor {} Sekunden", &[&format!("{}", age)])
    };
    ui.text(TS_CAPTION | TX_SECONDARY, &when);
    ui.box_end();
    let used = s.ram_total.saturating_sub(s.ram_free);
    let gpu_text = |g: &proto::GpuLoad| if g.mem_total > 0 { tf("{} % · {} von {} Speicher", &[&n(g.busy), &size_text(g.mem_used), &size_text(g.mem_total)]) } else { tf("{} % ausgelastet", &[&n(g.busy)]) };
    ui.gridbox_begin(base + 23, &[-1, -1, -1], 0, 16);
    meter_cell(ui, base + 24, t("Prozessoren"), &tf("{} % ausgelastet", &[&pct(s.load_cpu)]), s.load_cpu as u64, 1000);
    meter_cell(ui, base + 25, t("Arbeitsspeicher"), &tf("{} von {} belegt", &[&size_text(used), &size_text(s.ram_total)]), used, s.ram_total);
    if s.gpus.is_empty() {
        ui.box_begin(0, BOX_V, 4);
        ui.text(TS_CAPTION | TX_SECONDARY, t("Grafikkarte"));
        ui.text(TS_BODY | TX_SECONDARY, t("keine Angabe von diesem Gerät"));
        ui.box_end();
    }
    // (more than one: the next cells of the grid)
    for (i, g) in s.gpus.iter().enumerate().take(4) {
        meter_cell(ui, base + 26 + i as u32, &g.name, &gpu_text(g), g.busy as u64, 100);
    }
    ui.gridbox_end();

    let any_gpu = s.tasks.iter().any(|b| b.gpu > 0);
    ui.gridbox_begin(base + 30, &[-1, 90, 130, 70], 0, 6);
    for head in [t("Programm"), t("CPU"), t("Arbeitsspeicher"), if any_gpu { t("GPU") } else { "" }] {
        ui.text(TS_CAPTION | TX_SECONDARY, head);
    }
    for b in &s.tasks {
        ui.box_begin(0, BOX_H | BOX_XCENTER, 6);
        ui.text(TS_BODY | TX_ELLIPSIS, &if b.count > 1 { format!("{} ×{}", b.name, b.count) } else { b.name.clone() });
        if b.job {
            ui.badge(BADGE_ACCENT, t("Auftrag"));
        }
        ui.box_end();
        ui.text(TS_BODY, &format!("{} %", pct(b.cpu)));
        ui.text(TS_BODY, &size_text(b.ram));
        ui.text(TS_BODY | TX_SECONDARY, &if b.gpu > 0 { format!("{} %", b.gpu) } else { String::new() });
    }
    ui.gridbox_end();
    // what that means for what it lends
    let others_cpu = s.load_cpu.saturating_sub(s.jobs_cpu);
    let others_ram = used.saturating_sub(s.jobs_ram);
    let lent = if s.auto {
        tf("Automatik: Das Gerät verleiht gerade {} von {} Prozessoren und {} Arbeitsspeicher – was andere Programme dort frei lassen.", &[&n(s.offer.cpu), &n(s.cpu_total), &size_text(s.offer.ram)])
    } else {
        tf("Eingestellt: Das Gerät verleiht {} von {} Prozessoren und {} Arbeitsspeicher.", &[&n(s.offer.cpu), &n(s.cpu_total), &size_text(s.offer.ram)])
    };
    let who = tf("Aufträge von hier nutzen gerade {} % der Prozessoren und {}, alle anderen Programme {} % und {}.", &[&pct(s.jobs_cpu), &size_text(s.jobs_ram), &pct(others_cpu), &size_text(others_ram)]);
    ui.next_size(-1, 0);
    ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, &format!("{} {}", lent, who));
    ui.next_size(-1, 0);
    ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, &tf("Zu sehen sind die {} Programme mit dem meisten Verbrauch, von {} Prozessen.", &[&format!("{}", s.tasks.len()), &n(s.procs)]));
}

/// The sliders of what another machine lends, in its card: processors, memory, each place for
/// projects, jobs at once, priority.  Only what is moved is sent; the machine checks it as its
/// own settings and says whether it took it.  (ids: base + 42 .. 57, 59, 61, 62)
fn offer_editor(g: &mut Gui, ui: &mut Ui, base: u32, v: &WorkerView, s: &WorkerStatus) {
    let Some(mut e) = g.offer_edit.take() else { return };
    let n = |x: i32| format!("{}", x);
    ui.spacer(4);
    ui.text(TS_BODY_STRONG, t("Was dieses Gerät verleiht"));
    // by itself: what the machine has free of processors and memory -- the two sliders rest
    if !s.knows_load() {
        ui.disabled_push();
    }
    ui.switch(base + 63, t("Automatik: verleiht von selbst, was dort gerade frei ist – ohne den Nutzer zu stören"), &mut e.now.auto);
    if !s.knows_load() {
        ui.disabled_pop();
        ui.tooltip(t("Erst ab Version 0.1.8: vorher dort das Update einspielen."));
    }
    let by_itself = e.now.auto != 0;
    // (what it lends right now by itself, where it does already)
    let now_text = |amount: String, of: String| if s.auto { tf("automatisch · gerade {} von {}", &[&amount, &of]) } else { String::from(t("automatisch")) };
    ui.gridbox_begin(base + 42, &[190, -1, 230], 0, 10);
    if by_itself {
        ui.disabled_push();
    }
    ui.text(TS_BODY, t("Prozessoren"));
    ui.slider(base + 43, &mut e.now.cpu, &Range::new(1, s.cpu_total.max(1) as i32, 1, RG_TIP));
    ui.text(TS_BODY | TX_SECONDARY, &if by_itself { now_text(format!("{}", s.offer.cpu), format!("{}", s.cpu_total)) } else { tf("{} von {}", &[&n(e.now.cpu), &n(s.cpu_total as i32)]) });
    ui.text(TS_BODY, t("Arbeitsspeicher"));
    ui.slider(base + 44, &mut e.now.ram, &Range::new(1, ((s.ram_total / state::HALF_GIB) as i32).max(1), 1, 0));
    // (unmoved, it shows what is lent exactly: a value set elsewhere need not be a step of the slider)
    let ram = if e.now.ram == e.start.ram { e.ram_set } else { e.now.ram as u64 * state::HALF_GIB };
    ui.text(TS_BODY | TX_SECONDARY, &if by_itself { now_text(size_text(s.offer.ram), size_text(s.ram_total)) } else { tf("{} von {}", &[&size_text(ram), &size_text(s.ram_total)]) });
    if by_itself {
        ui.disabled_pop();
    }
    for (i, path) in e.paths.iter().enumerate().take(12) {
        let label = if path.is_empty() { String::from(t("Im Datenordner")) } else { drive_label(path) };
        ui.text(TS_BODY | TX_ELLIPSIS, &label);
        ui.slider(base + 45 + i as u32, &mut e.now.disk[i], &Range::new(0, e.max[i], 1, 0));
        let gib = e.now.disk[i];
        let text = if gib == 0 && e.start.disk[i] > 0 && e.used[i] > 0 {
            String::from(t("aus – was dort liegt, wird entfernt"))
        } else if gib == 0 {
            String::from(t("nichts"))
        } else {
            tf("{} für Projekte · {} frei", &[&size_text((gib as u64) << 30), &size_text(e.free[i])])
        };
        ui.text(TS_BODY | TX_SECONDARY, &text);
    }
    ui.gridbox_end();
    ui.box_begin(0, BOX_H | BOX_XCENTER, 8);
    ui.text(TS_BODY, t("Aufträge gleichzeitig"));
    ui.next_size(110, 0);
    ui.number_box(base + 57, &mut e.now.jobs, &Range::new(1, 16, 1, 0));
    ui.spacer(16);
    // (by itself, jobs always run low: whoever sits at the machine comes first)
    if by_itself {
        let mut on = 1;
        ui.disabled_push();
        ui.switch(base + 59, t("Rücksicht nehmen: niedrige Priorität"), &mut on);
        ui.disabled_pop();
    } else {
        ui.switch(base + 59, t("Rücksicht nehmen: niedrige Priorität"), &mut e.now.low);
    }
    ui.box_end();
    ui.box_begin(0, BOX_H | BOX_END | BOX_XCENTER, 8);
    let (mut send, mut close) = (false, false);
    if ui.button(base + 62, t("Abbrechen")) & EV_ACT != 0 {
        close = true;
    }
    if e.now == e.start {
        ui.next_flags(ST_DISABLED);
    }
    if ui.accent_button(base + 61, t("Übernehmen")) & EV_ACT != 0 && e.now != e.start {
        send = true;
    }
    ui.box_end();
    if !close {
        g.offer_edit = Some(e);
    }
    if send {
        g.send_offer(ui, v.paired.clone());
    }
}

// ------------------------------------------------------------------------- jobs

pub fn jobs(g: &mut Gui, ui: &mut Ui) {
    if need_main(g, ui, id::JOBS) {
        return;
    }
    ui.page_header(t("Aufträge"), t("Was dieses Hauptgerät an die Geräte geschickt hat."));
    ui.spacer(12);
    if g.jobs.is_empty() {
        ui.empty_state(IC_HISTORY, t("Noch kein Auftrag"), t("Unter „Projekt“ eine Aufgabe starten – oder im Terminal `bb run -- BEFEHL`. Auch was ein KI-Agent über `bb` startet, erscheint hier."));
        return;
    }
    let mut pick: Option<String> = None;
    ui.box_begin(0, BOX_V | BOX_CARD | PAD_8, 2);
    for (i, r) in g.jobs.iter().enumerate().take(40) {
        let (kind, label) = state_badge(&r.state);
        let what = if r.label.is_empty() { r.command.clone() } else { format!("{} · {}", r.label, r.command) };
        let aside = if proto::is_final(&r.state) { dur_text(r.duration_ms) } else if r.urgent && r.waits() { String::from(t("vorgezogen")) } else if r.open() { String::new() } else { r.detail.chars().take(30).collect() };
        let d = CardDesc { title: &what, text: &tf("{} · {} · {}", &[&job_place(r), &r.project, &ago(r.created)]), one_line: true, badge: Some((kind, label)), aside: &aside, ..Default::default() };
        ui.next_flags(ST_SUBTLE | if r.id == g.job_sel { ST_CHECKED } else { 0 });
        ui.next_size(-1, 0);
        if ui.action_card(id::JOB_ROW + i as u32, &r.id, &d) & EV_ACT != 0 {
            pick = Some(r.id.clone());
        }
    }
    ui.box_end();
    ui.spacer(12);
    if let Some(id) = pick {
        g.select_job(ui, &id);
    }
    let Some(r) = g.jobs.iter().find(|r| r.id == g.job_sel).cloned() else { return };
    job_detail(g, ui, &r);
}

/// where a job runs, or which devices it waits for
fn job_place(r: &JobRec) -> String {
    if r.open() {
        tf("wartet auf das erste freie von: {}", &[&r.offered_names.join(", ")])
    } else if r.worker.is_empty() {
        String::from(t("kein Gerät"))
    } else {
        r.worker.clone()
    }
}

fn job_detail(g: &mut Gui, ui: &mut Ui, r: &JobRec) {
    card_begin(ui, &format!("{} · {}", r.id, r.command));
    let fin = proto::is_final(&r.state);
    if !r.error.is_empty() {
        ui.infobar(id::JOBS + 1, if r.state == proto::ST_KILLED { IB_WARNING } else { IB_ERROR }, state_badge(&r.state).1, &r.error);
    }
    ui.key_value(t("Gerät"), &job_place(r), 130);
    ui.key_value(t("Projekt"), &format!("{} ({})", r.project, r.slot), 130);
    if fin {
        ui.key_value(t("Ergebnis"), &tf("Exit-Code {} nach {}", &[&format!("{}", r.exit), &dur_text(r.duration_ms)]), 130);
        if r.peak_ram > 0 {
            ui.key_value(t("Speicher"), &tf("höchstens {}", &[&size_text(r.peak_ram)]), 130);
        }
        if !r.outputs.is_empty() {
            let out = if r.artifacts.files == 0 {
                String::from(t("keine Datei passte zu den Mustern"))
            } else if r.fetched_to.is_empty() {
                let (n, bytes) = (format!("{}", r.artifacts.files), size_text(r.artifacts.bytes));
                if r.near { tf("{} Dateien, {} liegen auf dem Gerät", &[&n, &bytes]) } else { tf("{} Dateien, {} liegen am Relay", &[&n, &bytes]) }
            } else {
                tf("{} Dateien, {} in {}", &[&format!("{}", r.artifacts.files), &size_text(r.artifacts.bytes), &r.fetched_to])
            };
            ui.key_value(t("Ergebnisdateien"), &out, 130);
        }
    } else if r.urgent && r.waits() {
        ui.key_value(t("Stand"), t("vorgezogen: kommt vor allen wartenden Aufträgen, die nicht eilig sind"), 130);
    } else if !r.detail.is_empty() && !r.open() {
        ui.key_value(t("Stand"), &r.detail, 130);
    }
    ui.box_begin(0, BOX_H | BOX_XCENTER, 8);
    let id_s = r.id.clone();
    if !fin {
        ui.next_icon(IC_STOP);
        if ui.button(id::JOBS + 2, t("Abbrechen")) & EV_ACT != 0 {
            g.act(ui, move |ctx| {
                let rec = ctx.find_job(&id_s)?;
                bb_main::jobs::cancel(ctx, &rec)?;
                Ok(tf("{} wird abgebrochen.", &[&rec.id]))
            });
        }
        // (one that waits; agents fill the queue, and a person should not have to wait behind them)
        if r.waits() && !r.urgent {
            let id2 = r.id.clone();
            ui.next_flags(ST_SUBTLE);
            if ui.button(id::JOB_URGENT, t("Vorziehen")) & EV_ACT != 0 {
                g.act(ui, move |ctx| {
                    let rec = ctx.find_job(&id2)?;
                    bb_main::shared::hurry(ctx, &rec)?;
                    Ok(tf("{} kommt jetzt vor allen wartenden Aufträgen, die nicht eilig sind.", &[&rec.id]))
                });
            }
        }
    } else {
        if !r.artifacts.is_empty() && r.fetched_to.is_empty() {
            let id2 = r.id.clone();
            ui.next_icon(IC_DOWNLOAD);
            if ui.button(id::JOBS + 3, t("Ergebnisse holen")) & EV_ACT != 0 {
                g.act(ui, move |ctx| {
                    let mut rec = ctx.find_job(&id2)?;
                    let files = bb_main::jobs::fetch(ctx, &mut rec, None)?;
                    Ok(tf("{} Dateien in {}", &[&format!("{}", files.len()), &rec.fetched_to]))
                });
            }
        }
        ui.next_flags(ST_SUBTLE);
        if ui.button(id::JOBS + 4, t("Aus der Liste nehmen")) & EV_ACT != 0 {
            g.job_sel.clear();
            g.act(ui, move |ctx| {
                ctx.forget_job(&id_s);
                Ok(String::from(t("Der Auftrag ist aus der Liste.")))
            });
        }
    }
    ui.box_end();
    ui.text(TS_CAPTION | TX_SECONDARY, t("Ausgabe (das Ende)"));
    ui.next_size(-1, 280);
    let mut log = if g.job_log.is_empty() { String::from(t("(noch keine Ausgabe)")) } else { g.job_log.clone() };
    ui.textbox(id::JOBS + 5, None, &mut log, (1 << 20) | TB_MULTI | TB_READONLY);
    card_end(ui);
}

// ------------------------------------------------------------------------- project

pub fn project(g: &mut Gui, ui: &mut Ui) {
    if need_main(g, ui, id::PROJECT) {
        return;
    }
    ui.page_header(t("Projekt"), t("Einen Ordner an ein Gerät schicken und dort bauen lassen."));
    ui.spacer(12);
    ui.box_begin(0, BOX_H | BOX_XCENTER, 8);
    ui.next_size(-1, 0);
    let mut shown = if g.project_dir.is_empty() { String::from(t("Noch kein Ordner gewählt")) } else { g.project_dir.clone() };
    ui.textbox(id::PROJECT + 1, None, &mut shown, 1024 | TB_READONLY);
    ui.next_icon(IC_FOLDER_OPEN);
    if ui.button(id::PROJECT + 2, t("Ordner wählen …")) & EV_ACT != 0 {
        g.fd_open.set(1);
    }
    ui.box_end();
    ui.spacer(12);
    let mut path = g.project_dir.clone();
    let open = g.fd_open.clone();
    if ui.filedlg(id::FILEDLG, FD_FOLDER, &open, &mut path, 1024, &[]) & EV_ACT != 0 && !path.is_empty() {
        g.open_project(path);
    }
    if g.project_dir.is_empty() {
        ui.empty_state(IC_FOLDER, t("Welches Projekt?"), t("Den Ordner wählen, der gebaut werden soll. Geschickt wird alles darin außer dem, was .gitignore und .bbignore ausnehmen."));
        return;
    }
    if !g.project_error.is_empty() {
        ui.infobar(id::PROJECT + 3, IB_ERROR, t("buildbalancer.ini ist nicht lesbar"), &g.project_error.clone());
        return;
    }
    let Some(p) = g.project.clone() else {
        card_begin(ui, t("Dieser Ordner ist noch kein Projekt"));
        ui.text(TS_BODY | TX_SECONDARY | TX_WRAP, t("Einrichten schreibt eine Datei hinein, buildbalancer.ini – sonst nichts. Darin stehen der Name des Projekts und, wenn du magst, Aufgaben: Befehle mit dem, was sie brauchen und was zurückkommen soll."));
        if ui.accent_button(id::PROJECT + 4, t("Als Projekt einrichten")) & EV_ACT != 0 {
            match ops::init_project(&g.project_dir, None) {
                Ok((_, _)) => {
                    let dir = g.project_dir.clone();
                    g.open_project(dir);
                }
                Err(e) => {
                    ui.toast(IB_ERROR, t("Nicht eingerichtet"), &e, 10_000);
                }
            }
        }
        card_end(ui);
        return;
    };

    // where it runs
    let mut names: Vec<String> = alloc::vec![String::from(t("Automatisch")), String::from(t("Auf allen Systemen"))];
    names.extend(g.fleet.iter().map(|v| v.paired.name.clone()));
    let items: Vec<&str> = names.iter().map(String::as_str).collect();
    ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
    ui.text(TS_BODY, t("Ausführen auf"));
    if g.run_on as usize >= items.len() {
        g.run_on = 0;
    }
    ui.segmented(id::PROJECT + 10, &mut g.run_on, &items);
    ui.box_end();
    if g.run_on == each::ALL {
        ui.spacer(6);
        ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, &tf("Je ein passendes Gerät von jedem System, alle zugleich. Was zurückkommt, liegt danach je System in einem Ordner unter {}.", &[bb_main::each::OUT_DIR]));
    }
    ui.spacer(12);
    let busy = g.run_task.is_some() || g.each.busy();
    let fresh = each::fresh(g);
    if fresh {
        each::card(g, ui);
    }

    card_begin(ui, &tf("Aufgaben von „{}“", &[&p.name]));
    if p.tasks.is_empty() {
        ui.text(TS_BODY | TX_SECONDARY | TX_WRAP, t("Noch keine. In buildbalancer.ini einen Abschnitt [task.NAME] mit „run = BEFEHL“ anlegen – oder unten einen Befehl direkt ausführen."));
    }
    let mut start: Option<String> = None;
    for (i, task) in p.tasks.iter().enumerate() {
        task_row(ui, id::TASK_ROW + i as u32 * 2, task, task_warning(&p, task, &g.fleet), busy, &mut start);
    }
    if let Some(systems) = each::setup_systems(&p) {
        ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, &tf("Was das Projekt braucht, richtet jedes Gerät einmal selbst ein, bevor dort der erste Auftrag läuft ([setup] in buildbalancer.ini, für {}).", &[&systems]));
    }
    if busy {
        busy_row(ui, id::PROJECT + 11, t("Dateien werden verglichen und geschickt …"));
    }
    card_end(ui);
    if let Some(name) = start {
        g.run(ui, Some(name));
    }
    if !fresh {
        each::card(g, ui);
    }

    card_begin(ui, t("Einen Befehl ausführen"));
    ui.gridbox_begin(id::PROJECT + 20, &[170, -1], 0, 8);
    ui.text(TS_BODY, t("Befehl"));
    ui.textbox(id::PROJECT + 21, Some("cargo build --release"), &mut g.f_cmd, 2000);
    ui.text(TS_BODY, t("Zurückholen (Muster)"));
    ui.textbox(id::PROJECT + 22, Some("target/release/app ; build/**/*.exe"), &mut g.f_out, 1000);
    ui.gridbox_end();
    ui.box_begin(0, BOX_H, 0);
    if busy {
        ui.next_flags(ST_DISABLED);
    }
    ui.next_icon(IC_PLAY);
    if ui.accent_button(id::PROJECT + 23, t("Ausführen")) & EV_ACT != 0 {
        g.run(ui, None);
    }
    ui.box_end();
    card_end(ui);
}

/// What stands in a task's way before it is started: no machine can take it right now (None:
/// one can, or the machines are not known yet).  The usual reason gets its own words -- a tool
/// the task needs is on none of the machines.
fn task_warning(p: &Project, task: &Task, fleet: &[WorkerView]) -> Option<String> {
    let needs = bb_main::each::needs(Some(p), &task.needs, !task.argv.is_empty() || !task.script.is_empty(), &task.systems).ok()?;
    let named = |v: &&WorkerView| task.worker.is_empty() || task.worker == "auto" || v.paired.called(&task.worker);
    let asked: Vec<&WorkerView> = fleet.iter().filter(named).collect();
    if let (true, Some(v)) = (asked.is_empty(), fleet.iter().find(|v| v.paired.before.iter().any(|b| bb_core::names::same(b, &task.worker)))) {
        return Some(tf("„{}“ heißt jetzt „{}“ – in buildbalancer.ini so eintragen.", &[&task.worker, &v.paired.name]));
    }
    if asked.is_empty() || asked.iter().any(|v| fleet::why_not(v, &needs, task.cpu, task.ram).is_none()) {
        return None;
    }
    let known: Vec<&WorkerStatus> = asked.iter().filter_map(|v| v.status.as_ref()).collect();
    if needs.setup.is_empty()
        && let Some(tool) = needs.tools.iter().find(|tool| !known.is_empty() && !known.iter().any(|s| s.has_tool(tool))) {
        return Some(tf("Kein Gerät hat „{}“. Dort installieren – die Geräte finden es danach von selbst.", &[tool]));
    }
    Some(String::from(t("Gerade kann kein Gerät diese Aufgabe übernehmen – unter „Geräte“ steht, was fehlt.")))
}

fn task_row(ui: &mut Ui, base: u32, task: &Task, warning: Option<String>, busy: bool, start: &mut Option<String>) {
    ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
    ui.next_size(-1, 0);
    ui.box_begin(0, BOX_V, 2);
    ui.text(TS_BODY_STRONG, &task.name);
    let text = |argv: &[String], script: &str| if script.is_empty() { argv.join(" ") } else { String::from(script) };
    let mut line = text(&task.argv, &task.script);
    for c in &task.systems {
        // (what a system runs instead of it)
        line += &format!("{}{}: {}", if line.is_empty() { "" } else { "   ·   " }, each::system_name(&c.os), text(&c.argv, &c.script));
    }
    if !task.needs.is_empty() {
        line += &tf("   ·   braucht {}", &[&task.needs]);
    }
    if !task.outputs.is_empty() {
        line += &tf("   ·   bringt {} zurück", &[&task.outputs.join(" ")]);
    }
    ui.text(TS_CAPTION | TX_SECONDARY | TX_ELLIPSIS, &line);
    if let Some(w) = &warning {
        ui.box_begin(0, BOX_H | BOX_XCENTER, 6);
        ui.badge(BADGE_WARN, t("fehlt"));
        ui.text(TS_CAPTION | TX_WRAP, w);
        ui.box_end();
    }
    ui.box_end();
    if busy {
        ui.next_flags(ST_DISABLED);
    }
    ui.next_icon(IC_PLAY);
    if ui.button(base, t("Starten")) & EV_ACT != 0 {
        *start = Some(task.name.clone());
    }
    ui.box_end();
}

// ------------------------------------------------------------------------- settings

pub fn settings(g: &mut Gui, ui: &mut Ui) {
    ui.page_header(t("Einstellungen"), t("Die Version dieses Programms und neuere."));
    ui.spacer(12);
    card_begin(ui, t("Version und Updates"));
    ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
    ui.text(TS_BODY | TX_SECONDARY, t("Installierte Version"));
    ui.text(TS_BODY_STRONG, bb_core::VERSION);
    ui.box_end();

    let newer = g.upd_found.as_ref().filter(|c| c.newer).map(|c| c.latest.clone());
    if g.upd_install.is_some() {
        busy_row(ui, id::SETTINGS + 1, t("Die neue Version wird geholt, geprüft und eingespielt …"));
        ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, t("Build Balancer startet danach von selbst neu und verbindet sich wieder."));
    } else if g.upd_waiting {
        busy_row(ui, id::SETTINGS + 1, t("Das Update wartet, bis es hier nichts unterbricht: einen Auftrag, der gerade Dateien holt oder schickt, oder ein Terminal."));
    } else if g.upd_check.is_some() {
        busy_row(ui, id::SETTINGS + 1, t("Es wird nach einer neueren Version gesucht …"));
    } else if let Some(v) = &newer {
        ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
        ui.badge(BADGE_ACCENT, t("neu"));
        ui.text(TS_BODY, &tf("Version {} ist verfügbar.", &[v]));
        ui.box_end();
        ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, t("Ein Klick holt sie, prüft sie und spielt sie ein. Build Balancer startet danach von selbst neu und verbindet sich wieder."));
    } else if g.upd_found.is_some() {
        ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
        ui.badge(BADGE_OK, t("aktuell"));
        ui.text(TS_BODY, t("Das ist die neueste Version."));
        ui.box_end();
    }
    if !g.upd_error.is_empty() && ui.infobar(id::SETTINGS + 2, IB_WARNING, t("Die Suche hat nicht geklappt"), &g.upd_error.clone()) & EV_ACT != 0 {
        g.upd_error.clear();
    }

    let working = g.upd_install.is_some() || g.upd_check.is_some() || g.upd_waiting;
    ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
    if newer.is_some() {
        if working {
            ui.next_flags(ST_DISABLED);
        }
        ui.next_icon(IC_DOWNLOAD);
        if ui.accent_button(id::SETTINGS + 3, t("Jetzt aktualisieren")) & EV_ACT != 0 {
            g.update_now(ui);
        }
    }
    if working {
        ui.next_flags(ST_DISABLED);
    }
    ui.next_icon(IC_REFRESH);
    if ui.button(id::SETTINGS + 4, t("Nach Updates suchen")) & EV_ACT != 0 {
        g.upd_found = None;
        g.check_updates(ui);
    }
    ui.box_end();

    let mut auto = g.upd_auto;
    if ui.switch(id::SETTINGS + 5, t("Beim Start nach Updates suchen"), &mut auto) & EV_ACT != 0 {
        g.set_update_auto(auto != 0);
    }
    // (the demo makes the README's pictures: a made-up place, not the folder it was built in)
    let dir = if g.demo {
        String::from(if cfg!(windows) { "C:\\Users\\me\\AppData\\Local\\Programs\\BuildBalancer" } else { "/home/me/.local/bin" })
    } else {
        bb_update::own_dir().unwrap_or_default()
    };
    ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, &tf("Neue Versionen kommen von {} und werden vor dem Einspielen gegen ihre Prüfsumme geprüft. Die Programme liegen in {}.", &[&format!("{}/releases", bb_core::REPOSITORY), &dir]));
    card_end(ui);

    if g.is_main() {
        crate::keep::card(g, ui);
        crate::notify::card(g, ui);
        card_begin(ui, t("Die anderen Geräte"));
        ui.text(TS_BODY | TX_SECONDARY | TX_WRAP, t("Unter „Geräte“ steht bei jedem Gerät seine Version. „Update einspielen“ dort lässt es die neue Version selbst holen und neu starten – ohne dass jemand hingehen muss."));
        card_end(ui);
    }
}

// ------------------------------------------------------------------------- questions

pub fn dialogs(g: &mut Gui, ui: &mut Ui) {
    let open = g.ask_leave.clone();
    if ui.dialog_begin(id::DIALOG, t("Kopplung aufheben?"), &open) {
        ui.next_size(420, 0);
        ui.text(TS_BODY | TX_WRAP, t("Dieses Gerät vergisst das Hauptgerät, und alles, was Build Balancer hier abgelegt hat, wird entfernt: Projekte, Protokolle, Einstellungen. Laufende Aufträge werden abgebrochen."));
        if ui.dialog_buttons(Some(t("Alles entfernen")), None, Some(t("Abbrechen"))) == DLG_PRIMARY {
            g.leave(ui);
        }
        ui.dialog_end();
    }
    let open = g.ask_unpair.clone();
    if ui.dialog_begin(id::DIALOG + 1, t("Gerät entkoppeln?"), &open) {
        ui.next_size(420, 0);
        ui.text(TS_BODY | TX_WRAP, &tf("„{}“ bekommt keine Aufträge mehr und wird am Relay entfernt. Was dort noch liegt, räumt das Gerät selbst weg (dort: „Kopplung aufheben“).", &[&g.unpair_name]));
        if ui.dialog_buttons(Some(t("Entkoppeln")), None, Some(t("Abbrechen"))) == DLG_PRIMARY {
            let name = g.unpair_name.clone();
            g.act(ui, move |ctx| ops::unpair(ctx, &name).map(|w| tf("„{}“ ist entkoppelt.", &[&w.name])));
        }
        ui.dialog_end();
    }
    let open = g.ask_close.clone();
    if ui.dialog_begin(id::DIALOG + 2, t("Beenden, obwohl Aufträge laufen?"), &open) {
        ui.next_size(420, 0);
        ui.text(TS_BODY | TX_WRAP, t("Auf diesem Gerät laufen gerade Aufträge. Beim Beenden werden sie abgebrochen; das Hauptgerät erfährt es."));
        if ui.dialog_buttons(Some(t("Beenden")), None, Some(t("Weiterlaufen lassen"))) == DLG_PRIMARY {
            g.close_anyway(ui);
        }
        ui.dialog_end();
    }
    // "Speichern unter …" of the picture of a worker's screen (its card: shot_section)
    let open = g.shot_save.clone();
    let mut path = g.shot_path.clone();
    if ui.filedlg(id::SHOT_FILEDLG, FD_SAVE, &open, &mut path, 1024, &[t("png=PNG-Bild")]) & EV_ACT != 0 && !path.is_empty() {
        g.save_shot(ui, &path);
    }
}

// ------------------------------------------------------------------------- demo

pub const DEMO_LOG: &str = "   Compiling kritzel v0.4.2\n   Compiling jflib-ui v0.2.1\n    Finished `release` profile [optimized] target(s) in 3m 41s\n";

pub fn demo_pairing() -> Pairing {
    ops::demo_pairing("relay.example.org:7700", "K7QF-2M9X-PD4T")
}

fn demo_status(name: &str, os: &str, cpu: (u32, u32, u32), ram_gib: (u64, u64), disk_gib: (u64, u64), tool_names: &[&str]) -> WorkerStatus {
    let mut s = WorkerStatus {
        time: now(),
        name: String::from(name),
        version: String::from(bb_core::VERSION),
        protocol: bb_core::PROTOCOL,
        os: String::from(os),
        arch: String::from("x86_64"),
        cpu_model: String::from(if os == "linux" { "AMD Ryzen 7 5800U" } else { "Intel Core i5-12400" }),
        cpu_total: cpu.2,
        ram_total: ram_gib.1 << 31,
        // (two fifths of it free: other programs run there, too)
        ram_free: (ram_gib.1 << 31) * 2 / 5,
        offer: state::offer(cpu.1, ram_gib.1, disk_gib.1),
        cpu_reserved: cpu.1 - cpu.0,
        disk_used: disk_gib.0 << 30,
        tools: state::tools(tool_names),
        priority: String::from("low"),
        // as a task manager shows it (the programs and the graphics processor are added per machine)
        load_time: now(),
        load_cpu: (cpu.1 - cpu.0) * 1000 / cpu.2 + 87,
        jobs_cpu: (cpu.1 - cpu.0) * 1000 / cpu.2,
        procs: 312,
        set_cpu: cpu.1,
        set_ram: ram_gib.1 << 30,
        // (the data folder only; a drive of its own is added where it has one)
        drives: alloc::vec![proto::DriveOffer { path: String::new(), lent: disk_gib.1 << 30, used: disk_gib.0 << 30, free: 182 << 30, total: 476 << 30, there: true }],
        shots: true,
        terminal: os == "linux",
        files: String::from("/home/me/Downloads/Build Balancer"),
        ..WorkerStatus::default()
    };
    s.ram_used = (ram_gib.1 - ram_gib.0) << 30;
    s
}

pub fn demo(g: &mut Gui) {
    g.page = Page::Worker;
    // (the pictures of the README come from here: nothing of the machine they are taken on)
    g.f_name = String::from("laptop");
    // a newer version, so the settings show what they are for
    g.upd_found = Some(bb_update::Check { current: String::from(bb_core::VERSION), latest: String::from("0.2.0"), newer: true });
    g.lend = 1;
    g.autostart = 1;
    g.wcfg = Some(Config {
        name: String::from("laptop"),
        id: String::from("w-demo000001"),
        main_name: String::from("werkbank"),
        cpu: 6,
        ram: 12 << 30,
        disk: 40 << 30,
        stores: alloc::vec![Store { path: String::from("/media/laptop/Extern"), disk: 200 << 30, mount: true }],
        jobs: 4,
        priority: String::from("low"),
        keep_days: 14,
        ..Config::default()
    });
    g.volumes = alloc::vec![
        bb_exec::sys::Volume { path: String::from("/"), free: 182 << 30, total: 476 << 30 },
        bb_exec::sys::Volume { path: String::from("/media/laptop/Extern"), free: 1700 << 30, total: 1863 << 30 },
        bb_exec::sys::Volume { path: String::from("/media/laptop/STICK"), free: 54 << 30, total: 58 << 30 },
    ];
    g.place_used = alloc::vec![(String::new(), 8 << 30), (String::from("/media/laptop/Extern"), 3 << 30)];
    let mut me = demo_status("laptop", "linux", (2, 6, 8), (8, 12), (11, 40), &["cargo", "rustc", "gcc", "g++", "clang", "cmake", "make", "python3", "git"]);
    me.running = alloc::vec![state::brief("j-k7m2x9pq4d", "kritzel", proto::ST_RUNNING, 4, "cargo build --release")];
    me.tasks = alloc::vec![
        state::task("rustc", 4, 441, 2310, 0, true),
        state::task("cargo", 1, 59, 96, 0, true),
        state::task("firefox", 14, 41, 2870, 0, false),
        state::task("gnome-shell", 1, 22, 412, 0, false),
        state::task("code", 11, 17, 1630, 0, false),
        state::task("Xwayland", 1, 7, 148, 0, false),
    ];
    me.jobs_ram = 2406 << 20;
    me.gpus = alloc::vec![proto::GpuLoad { name: String::from("AMD Radeon"), busy: 6, mem_used: 512 << 20, mem_total: 4 << 30 }];
    me.drives.push(proto::DriveOffer { path: String::from("/media/laptop/Extern"), lent: 200 << 30, used: 3 << 30, free: 1700 << 30, total: 1863 << 30, there: true });
    me.offer.disk += 200 << 30;
    g.wstatus = Some(me.clone());
    let ws = alloc::vec![state::workspace("p-kritzel0001", "kritzel", 68, 0), state::workspace("p-jfword00001", "jfWord", 31, 3), state::workspace("p-altesdemo01", "netzlabor-alt", 12, 12)];
    g.projects = cleanup::group(&ws);
    me.workspaces = ws;

    g.main = Some(MainConfig { id: String::from("m-demo000001"), name: String::from("werkbank"), relay: String::from("https://relay.example.org:7700"), ..MainConfig::default() });
    let paired = |name: &str, os: &str| PairedWorker { id: format!("w-{}", name), name: String::from(name), os: String::from(os), arch: String::from("x86_64"), host: String::from(name), ..PairedWorker::default() };
    let mut tower = demo_status("tower", "windows", (8, 8, 12), (16, 16), (3, 60), &["cargo", "rustc", "cl", "msbuild", "cmake", "python", "node", "npm", "git"]);
    tower.workspaces = alloc::vec![state::workspace("p-kritzel0001", "kritzel", 29, 1)];
    tower.ram_total = 32 << 30;
    tower.ram_free = 19 << 30;
    tower.load_cpu = 143;
    tower.procs = 248;
    tower.tasks = alloc::vec![
        state::task("chrome.exe", 23, 61, 3420, 4, false),
        state::task("Discord.exe", 6, 38, 1090, 9, false),
        state::task("MsMpEng.exe", 1, 21, 310, 0, false),
        state::task("dwm.exe", 1, 12, 133, 3, false),
        state::task("explorer.exe", 2, 6, 242, 0, false),
        state::task("svchost.exe", 84, 5, 1480, 0, false),
    ];
    tower.gpus = alloc::vec![proto::GpuLoad { name: String::from("NVIDIA GeForce RTX 3060"), busy: 14, mem_used: 1843 << 20, mem_total: 12 << 30 }];
    tower.drives.push(proto::DriveOffer { path: String::from("E:/"), lent: 100 << 30, used: 0, free: 812 << 30, total: 931 << 30, there: true });
    tower.offer.disk += 100 << 30;
    g.fleet = alloc::vec![
        WorkerView { paired: paired("laptop", "linux"), admitted: true, online: true, idle_secs: 2, status: Some(me), silent_secs: 3, way: Way { help: Some(Help::Allow), ..Way::default() } },
        WorkerView { paired: paired("tower", "windows"), admitted: true, online: true, idle_secs: 4, status: Some(tower), silent_secs: 5, way: Way { at: String::from("192.168.1.20:7701"), help: None } },
        WorkerView { paired: paired("mini", "linux"), admitted: true, online: false, idle_secs: 5400, status: None, silent_secs: 0, way: Way::default() },
    ];
    g.fleet_loaded = true;
    let job = |id: &str, worker: &str, state: &str, label: &str, cmd: &str, age: i64, ms: u64, exit: i64| JobRec {
        id: String::from(id),
        worker: String::from(worker),
        project: String::from("kritzel"),
        slot: String::from("main"),
        label: String::from(label),
        command: String::from(cmd),
        state: String::from(state),
        created: now() - age,
        duration_ms: ms,
        exit,
        ..JobRec::default()
    };
    // the tests on every system at once: Linux went well, Windows did not, and no Mac is there
    let of_run = |mut r: JobRec, system: &str| {
        (r.system, r.each, r.batch, r.project_id) = (String::from(system), String::from(bb_main::each::OS), String::from("b-demo000001"), String::from("p-kritzel0001"));
        r.absent = alloc::vec![bb_main::conf::Absent { system: String::from("macos"), worker: String::new(), why: String::from("no machine for it: mac offline for 3h"), missing: true }];
        r
    };
    g.each = each::Runs::with_tail("j-7wn4c8x2ks", "test canvas::undo_after_resize ... FAILED\n\nfailures:\n    canvas::undo_after_resize\n\ntest result: FAILED. 212 passed; 1 failed; 0 ignored");
    g.jobs = alloc::vec![
        job("j-k7m2x9pq4d", "laptop", proto::ST_RUNNING, "linux-release", "cargo build --release", 95, 0, -1),
        job("j-4tq8hw2mzc", "tower", proto::ST_DONE, "windows-release", "cargo build --release", 900, 221_000, 0),
        job("j-9dfx3k7vbn", "laptop", proto::ST_FAILED, "tests", "cargo test --workspace", 4200, 512_000, 101),
        of_run(job("j-7wn4c8x2ks", "tower", proto::ST_FAILED, "tests", "cargo test --workspace", 7500, 187_000, 101), "windows"),
        of_run(job("j-3fz9p6t5rb", "laptop", proto::ST_DONE, "tests", "cargo test --workspace", 7500, 96_000, 0), "linux"),
        job("j-2c5m8r6jpa", "tower", proto::ST_KILLED, "", "python tools/big_bake.py", 90_000, 61_000, 1),
    ];
    g.jobs[5].error = String::from("memory limit: the jobs held 17.2 GiB of the 16.0 GiB this worker lends");
    // one nobody has yet: the first of two devices with room for it will run it
    let names = alloc::vec![String::from("laptop"), String::from("tower")];
    g.jobs.insert(0, JobRec { offered: names.clone(), offered_names: names, ..job("j-7hn3v5xq2t", "", proto::ST_QUEUED, "tests", "cargo test --workspace", 20, 0, -1) });
    g.job_sel = String::from("j-4tq8hw2mzc");
    g.job_log = String::from(DEMO_LOG);
    g.project_dir = String::from("C:/Projekte/kritzel");
    let task = |name: &str, run: &str, needs: &str, out: &str| Task { name: String::from(name), argv: bb_main::conf::split_args(run), needs: String::from(needs), outputs: bb_main::conf::split_list(out), ..Task::default() };
    g.project = Some(Project {
        dir: g.project_dir.clone(),
        id: String::from("p-kritzel0001"),
        name: String::from("kritzel"),
        tasks: alloc::vec![
            task("linux-release", "cargo build --release", "os=linux tool=cargo", "target/release/kritzel"),
            task("windows-release", "cargo build --release", "os=windows tool=cargo", "target/release/kritzel.exe"),
            task("tests", "cargo test --workspace", "cpu>=4", "")
        ],
        setup: ["windows", "linux"].map(|os| (String::from(os), proto::Setup { script: String::from("sh tools/setup.sh"), ..Default::default() })).to_vec(),
        ..Project::default()
    });
    let _ = ago_text;
}
