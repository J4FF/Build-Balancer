// rename -- another name for a device, in its card on the main machine
//
// A pencil beside the name turns it into a text field: Enter takes the new name, Esc (or a click
// elsewhere) leaves the old one.  The name counts here at once, also for a device that is
// offline; the device is told (bb_main::rename).

use alloc::string::String;

use bb_core::names;
use bb_main::conf::PairedWorker;
use bb_main::rename::{self, Told};
use ui::*;

use crate::id;
use crate::state::Gui;
use crate::tr::{t, tf};

/// a name being typed
pub struct Edit {
    /// whose (the worker's id)
    worker: String,
    text: String,
    /// Enter was pressed
    taken: bool,
}

/// The name in a device's card, with its pencil -- or the field it is typed in.  `i`: the
/// device's place in the list.
pub fn name(g: &mut Gui, ui: &mut Ui, i: u32, w: &PairedWorker) {
    let field = id::RENAME + 0x800 + i;
    if let Some(e) = g.rename.as_mut().filter(|e| e.worker == w.id) {
        ui.next_size(280, 0);
        let ev = ui.textbox(field, Some(&w.name), &mut e.text, (names::MAX * 4 + 1) as u32);
        ui.text(TS_CAPTION | TX_SECONDARY, t("Enter übernimmt, Esc lässt es"));
        // (Enter keeps the keyboard in the field, Esc and a click elsewhere take it away)
        if ui.focused() != field {
            g.rename = None;
            ui.repass();
        } else if ev & EV_COMMIT != 0 {
            e.taken = true;
        }
        return;
    }
    ui.text(TS_SUBTITLE, &w.name);
    if ui.icon_button(id::RENAME + i, IC_EDIT, t("Umbenennen")) & EV_ACT != 0 {
        g.rename = Some(Edit { worker: w.id.clone(), text: w.name.clone(), taken: false });
        ui.focus(field);
    }
    ui.tooltip(t("Das Gerät anders nennen – hier und, sobald es erreichbar ist, auch dort."));
}

impl Gui {
    /// Enter was pressed in the field: check the name, and call the device so.  (After the
    /// cards: while they are drawn, they hold the list.)
    pub fn rename_taken(&mut self, ui: &mut Ui) {
        // (one thing at a time goes to the devices: until that is through, the field waits)
        if self.act_task.is_some() {
            return;
        }
        let Some(e) = self.rename.as_mut().filter(|e| e.taken) else { return };
        e.taken = false;
        let (worker, text) = (e.worker.clone(), e.text.clone());
        let checked = names::check(&text).and_then(|n| rename::free(self.fleet.iter().map(|v| &v.paired), &worker, &n).map(|_| n));
        let new = match checked {
            Ok(n) => n,
            // (the field stays, with what was typed)
            Err(e) => {
                ui.toast(IB_WARNING, t("So kann das Gerät nicht heißen"), &e, 8000);
                return;
            }
        };
        self.rename = None;
        // (the cards are drawn already, with the field in one: once more, with the name)
        ui.repass();
        let Some(v) = self.fleet.iter_mut().find(|v| v.paired.id == worker).filter(|v| v.paired.name != new) else { return };
        // it shows at once; the list that is loaded afterwards says it from the file
        v.paired.name = new.clone();
        for r in self.jobs.iter_mut().filter(|r| r.worker_id == worker) {
            r.worker = new.clone();
        }
        if self.demo {
            return;
        }
        self.act(ui, move |ctx| {
            let r = rename::rename(ctx, &worker, &new)?;
            // (a notification has one line, and the card shows the name already: only what is
            // different from usual)
            Ok(match &r.told {
                Told::Now => tf("„{}“ heißt jetzt „{}“.", &[&r.before, &r.worker.name]),
                Told::Later => String::from(t("Das Gerät erfährt es, sobald es online ist.")),
                Told::TooOld(v) => tf("Gilt nur hier: Version {} kennt das noch nicht.", &[v]),
                Told::Locked => String::from(t("Gilt nur hier: Dort bestimmt sein Besitzer.")),
                Told::Not(e) => tf("Gilt nur hier, das Gerät weiß es nicht: {}", &[e]),
            })
        });
    }
}
