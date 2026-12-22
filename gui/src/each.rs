// each -- a project's command on all systems at once (bb_main::each), on the project page: the
// choice "Auf allen Systemen", and the last such run with a line per system
//
//   Runs          what the app keeps of it (Gui::each)
//   mode(g, ..)   whether what is started now goes to several machines
//   start(g, ..)  send it; the page stays, and shows how it goes
//   card(g, ui)   the last run of the open project -- also one that a terminal or an agent
//                 started: its jobs carry the run's id (JobRec::batch)
//
// A failure is told where it is seen: the end of its output stands under the line of its
// system.  The whole of it is on the page of the jobs, one click away.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::proto;
use bb_core::util::{dur_text, now};
use bb_main::conf::{Absent, Ctx, JobRec, Project};
use bb_main::each;
use bb_main::jobs::{self, Request};
use plat::task::spawn_blocking;
use ui::*;

use crate::id;
use crate::pages::{ago, card_begin, card_end, state_badge};
use crate::state::{done, Gui, Outcome, Page};
use crate::tr::{t, tf};

/// the entry "Auf allen Systemen" of "Ausführen auf" (0: the program picks a machine; the
/// machines themselves come after it)
pub const ALL: i32 = 1;
pub const FIRST_MACHINE: i32 = 2;

/// the lines of a failed job's output the card shows
const TAIL: usize = 8;

#[derive(Default)]
pub struct Runs {
    sending: Outcome<Vec<JobRec>>,
    /// the end of the output of jobs that went wrong, by the job's id
    tails: Vec<(String, String)>,
    reading: Outcome<Vec<(String, String)>>,
}

impl Runs {
    pub fn busy(&self) -> bool {
        self.sending.is_some()
    }

    /// for the demo
    pub fn with_tail(job: &str, tail: &str) -> Runs {
        Runs { tails: alloc::vec![(String::from(job), String::from(tail))], ..Runs::default() }
    }
}

/// how a system is called
pub fn system_name(os: &str) -> &str {
    match os {
        "windows" => "Windows",
        "linux" => "Linux",
        "macos" => "macOS",
        other => other,
    }
}

/// the systems a project sets itself up on, in words (None: it has no setup)
pub fn setup_systems(p: &Project) -> Option<String> {
    (!p.setup.is_empty()).then(|| p.setup.iter().map(|(os, _)| system_name(os)).collect::<Vec<_>>().join(", "))
}

/// Whether a task (its `each`), or the command of the text field (""), is to run on several
/// machines now: a machine that was picked goes before what the task says.
pub fn mode(run_on: i32, task: &'static str) -> &'static str {
    match run_on {
        ALL => each::OS,
        0 => task,
        _ => "",
    }
}

pub fn start(g: &mut Gui, ui: &mut Ui, project: Project, req: Request, mode: &'static str) {
    if g.each.busy() {
        return;
    }
    let dir = g.main_dir.clone();
    g.each.sending = Some(ui.spawn(spawn_blocking(move || {
        let ctx = Ctx::load(&dir)?;
        let mut views = bb_main::fleet::fleet(&ctx)?;
        each::send(&ctx, Some(&project), &req, mode, None, false, &mut views, &mut |_| {})
    })));
}

/// the last run on several machines of the open project, its jobs in the order they were sent
fn last(g: &Gui) -> Vec<&JobRec> {
    let Some(p) = &g.project else { return Vec::new() };
    let Some(newest) = g.jobs.iter().find(|r| r.project_id == p.id && !r.batch.is_empty()) else { return Vec::new() };
    let mut v: Vec<&JobRec> = g.jobs.iter().filter(|r| r.batch == newest.batch).collect();
    v.sort_by_key(|r| each::SYSTEMS.iter().position(|s| *s == r.system));
    v
}

/// whether the run on the page still goes on: its jobs are looked at more often then
pub fn open(g: &Gui) -> bool {
    last(g).iter().any(|r| !proto::is_final(&r.state))
}

/// Whether the run is what the page is about right now: it goes on, or was started not long
/// ago -- it stands above the tasks then, and below them later.
pub fn fresh(g: &Gui) -> bool {
    open(g) || last(g).first().is_some_and(|r| now() - r.created < 1800)
}

/// what came in since the last frame
pub fn poll(g: &mut Gui, ui: &mut Ui) {
    if let Some(r) = done(&mut g.each.sending) {
        match r {
            Ok(recs) => {
                ui.toast(IB_SUCCESS, t("Aufträge unterwegs"), &tf("Auf {} Geräten zugleich; wie es läuft, steht hier auf der Seite.", &[&format!("{}", recs.len())]), 0);
                // (shown at once, not only with the next look at the records)
                g.jobs.splice(0..0, recs);
                g.look_at_jobs(ui);
            }
            Err(e) => {
                ui.toast(IB_ERROR, t("Nicht gestartet"), &e, 15_000);
            }
        }
    }
    if let Some(Ok(new)) = done(&mut g.each.reading) {
        g.each.tails = new;
    }
    if g.demo || g.each.reading.is_some() || g.page != Page::Project {
        return;
    }
    let failed: Vec<JobRec> = last(g).into_iter().filter(|r| went_wrong(r)).cloned().collect();
    if failed.iter().any(|r| !g.each.tails.iter().any(|(id, _)| *id == r.id)) {
        let dir = g.main_dir.clone();
        g.each.reading = Some(ui.spawn(spawn_blocking(move || {
            let ctx = Ctx::load(&dir)?;
            Ok(failed.iter().map(|r| (r.id.clone(), jobs::log_tail(&ctx, r, TAIL))).collect())
        })));
    }
}

fn went_wrong(r: &JobRec) -> bool {
    proto::is_final(&r.state) && r.state != proto::ST_DONE
}

/// why a system, or a machine, has no part in the run
fn absent_text(a: &Absent) -> String {
    if a.why.starts_with("not sent") {
        a.why.clone()
    } else if !a.worker.is_empty() {
        String::from(t("passt gerade nicht oder ist nicht da"))
    } else if a.missing {
        String::from(t("Kein Gerät mit diesem System ist gerade online und geeignet."))
    } else {
        String::from(t("Die Aufgabe hat keinen Befehl für dieses System."))
    }
}

fn line(ui: &mut Ui, os: &str, machine: &str, badge: (u32, &str), text: &str) {
    ui.next_size(90, 0);
    ui.text(TS_BODY_STRONG, system_name(os));
    ui.next_size(150, 0);
    ui.text(TS_BODY | TX_ELLIPSIS, machine);
    ui.badge(badge.0, badge.1);
    ui.next_size(-1, 0);
    ui.text(TS_CAPTION | TX_SECONDARY | TX_ELLIPSIS, text);
}

/// The last run on several machines: how it went, system by system.
pub fn card(g: &mut Gui, ui: &mut Ui) {
    let recs: Vec<JobRec> = last(g).into_iter().cloned().collect();
    let Some(first) = recs.first() else { return };
    let what = if first.label.is_empty() { first.command.clone() } else { first.label.clone() };
    card_begin(ui, &if first.each == each::OS { tf("Auf allen Systemen: {}", &[&what]) } else { tf("Auf allen Geräten: {}", &[&what]) });
    let (over, ok) = each::verdict(&recs, &first.absent);
    let verdict = if !over {
        t("Es läuft noch.")
    } else if ok {
        t("Überall geschafft.")
    } else {
        t("Nicht überall geschafft.")
    };
    ui.text(TS_CAPTION | TX_SECONDARY, &format!("{} · {}", verdict, ago(first.created)));
    let mut look: Option<String> = None;
    for (i, r) in recs.iter().enumerate() {
        ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
        let aside = if proto::is_final(&r.state) {
            let mut s = dur_text(r.duration_ms);
            if !r.fetched_to.is_empty() {
                s += &tf("   ·   {} Dateien in {}", &[&format!("{}", r.fetched_files), &r.fetched_to]);
            } else if !r.artifacts.is_empty() {
                s += &tf("   ·   {} Dateien noch nicht geholt", &[&format!("{}", r.artifacts.files)]);
            }
            s
        } else {
            r.detail.clone()
        };
        line(ui, &r.system, &r.worker, state_badge(&r.state), &aside);
        ui.next_flags(ST_COMPACT);
        if ui.button(id::EACH + 1 + i as u32, t("Ausgabe")) & EV_ACT != 0 {
            look = Some(r.id.clone());
        }
        ui.box_end();
        if went_wrong(r) {
            let tail = g.each.tails.iter().find(|(id, _)| *id == r.id).map_or("", |(_, t)| t.as_str());
            let mut why = if r.error.is_empty() { tf("Exit-Code {}", &[&format!("{}", r.exit)]) } else { r.error.clone() };
            if !tail.trim().is_empty() {
                why += &format!("\n{}", tail.trim_end());
            }
            ui.text(TS_CAPTION | TX_WRAP, &why);
        }
    }
    for a in &first.absent {
        ui.box_begin(0, BOX_H | BOX_XCENTER, 10);
        line(ui, &a.system, if a.worker.is_empty() { "–" } else { &a.worker }, if a.missing { (BADGE_WARN, t("nicht gelaufen")) } else { (BADGE_NEUTRAL, t("ausgelassen")) }, &absent_text(a));
        ui.box_end();
    }
    // (in a terminal bb brings them by itself; here somebody asks for them)
    let waiting: Vec<String> = recs.iter().filter(|r| proto::is_final(&r.state) && !r.artifacts.is_empty() && r.fetched_to.is_empty()).map(|r| r.id.clone()).collect();
    if over && !waiting.is_empty() {
        ui.box_begin(0, BOX_H, 0);
        ui.next_icon(IC_DOWNLOAD);
        if ui.button(id::EACH, t("Ergebnisse holen")) & EV_ACT != 0 {
            g.act(ui, move |ctx| {
                let (mut n, mut wrong) = (0, Vec::new());
                for id in &waiting {
                    match ctx.find_job(id).and_then(|mut rec| jobs::fetch(ctx, &mut rec, None).map_err(|e| format!("{}: {}", rec.worker, e))) {
                        Ok(files) => n += files.len(),
                        Err(e) => wrong.push(e),
                    }
                }
                if !wrong.is_empty() {
                    return Err(tf("{} Dateien geholt, aber nicht alle. {}", &[&format!("{}", n), &wrong.join("; ")]));
                }
                Ok(tf("{} Dateien, je System in einem Ordner unter {}", &[&format!("{}", n), each::OUT_DIR]))
            });
        }
        ui.box_end();
    }
    card_end(ui);
    if let Some(job) = look {
        g.go(Page::Jobs);
        g.select_job(ui, &job);
    }
}
