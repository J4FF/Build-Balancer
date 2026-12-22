// keep -- how long the main machine keeps finished jobs: a card of the settings page
//
// (bb jobs --keep-days says the same; bb_main::records removes them)

use alloc::string::String;

use bb_main::records;
use ui::*;

use crate::id;
use crate::state::Gui;
use crate::tr::{t, tf};

/// days (0: never): what holds, and what the card shows
pub struct State {
    saved: i32,
    edit: i32,
}

impl Default for State {
    fn default() -> State {
        State { saved: records::KEEP_DAYS as i32, edit: records::KEEP_DAYS as i32 }
    }
}

impl State {
    /// what holds right now: `bb` may have changed it
    pub fn read(&mut self, config: &str) {
        self.saved = records::keep_days(config) as i32;
        self.edit = self.saved;
    }

    /// after a try to change it: what holds, and what the card shows stays
    pub fn tried(&mut self, config: &str) {
        self.saved = records::keep_days(config) as i32;
    }
}

pub fn card(g: &mut Gui, ui: &mut Ui) {
    ui.box_begin(0, BOX_V | BOX_CARD | PAD_16, 10);
    ui.heading(2, TS_BODY_STRONG, t("Fertige Aufträge"));
    ui.box_begin(0, BOX_H | BOX_XCENTER, 8);
    ui.text(TS_BODY, t("Fertige Aufträge entfernen nach Tagen (0 = nie)"));
    ui.next_size(110, 0);
    ui.number_box(id::KEEP, &mut g.keep.edit, &Range::new(0, 3650, 1, 0));
    // (with a button: on the way from 30 to 14 the box holds a 1, and jobs that went are gone)
    let same = g.keep.edit == g.keep.saved || g.act_task.is_some();
    if same {
        ui.next_flags(ST_DISABLED);
    }
    if ui.button(id::KEEP + 1, t("Übernehmen")) & EV_ACT != 0 && !same {
        let days = g.keep.edit.max(0) as u32;
        g.act(ui, move |ctx| {
            records::set_keep_days(&ctx.dir, days)?;
            Ok(if days == 0 { String::from(t("Fertige Aufträge bleiben, bis du sie aus der Liste nimmst.")) } else { tf("Fertige Aufträge gehen von jetzt an nach {} Tagen.", &[&alloc::format!("{}", days)]) })
        });
    }
    ui.box_end();
    ui.text(TS_CAPTION | TX_SECONDARY | TX_WRAP, t("Mit dem Auftrag gehen sein Eintrag und seine Ausgabe auf diesem Gerät. Was noch läuft oder am Relay darauf wartet, geholt zu werden, bleibt."));
    ui.box_end();
    ui.spacer(12);
}
