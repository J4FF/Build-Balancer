// clip -- text between the clipboard here and that of the machine in the remote control window
//
// Ctrl+V over its picture (Command+V on a Mac, Shift+Insert, Ctrl+Shift+V) sends the text that
// is in the clipboard here along with the keys: the worker puts it into its own clipboard and
// presses them then.  Ctrl+C and Ctrl+X (Ctrl+Insert, Ctrl+Shift+C) come back with the text they
// copied there, and it goes into the clipboard here.  Beside the keys of the keyboard row are
// two buttons for what is copied and pasted with the mouse.  Nothing goes at any other time:
// the clipboard here is read when a text is pasted, and changed only by the answer to a copy
// that was asked for -- a worker that sends a text by itself is passed over.
//
// What was copied last is pasted, here or there: the paste says for how long the picture had
// the keyboard without a break (State::here), as nothing can have been copied on this machine
// since.  Where something was copied on the other screen after that, it is pasted as it is,
// with its looks, or a picture.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::proto::{self, ClipReply, Input};
use bb_core::util::tick_ms;
use ui::*;

use crate::id;
use crate::remote::Remote;
use crate::tr::{t, tf};

/// how long an answer may take, and how long what went wrong is shown (ms)
const ANSWER_MS: u64 = 30_000;
const SHOWN_MS: u64 = 12_000;

#[derive(Default)]
pub struct State {
    /// the worker knows how to (from 0.1.16 on): before, the keys go there as any others
    pub known: bool,
    /// the pastes and copies that were not answered yet: Input::id, whether it is a copy, when
    /// it went (tick_ms), what was pressed
    asked: Vec<(u64, bool, u64, String)>,
    /// the last Input::id
    id: u64,
    /// since when the picture has the keyboard (tick_ms; 0: it has not)
    here: u64,
    /// what went wrong, and until when it is shown (tick_ms)
    error: (String, u64),
}

/// the keys that paste and copy
#[derive(Clone, Copy, PartialEq)]
enum What {
    Paste,
    Copy,
}

/// What the keys `vk` with `mods` do to a clipboard (None: nothing).  On a Mac JFLib tells
/// Command as MOD_CTRL: what copies there is what copies elsewhere.
fn what(vk: u32, mods: u32) -> Option<What> {
    const V: u32 = b'V' as u32;
    const C: u32 = b'C' as u32;
    const X: u32 = b'X' as u32;
    if mods & (MOD_ALT | MOD_SUPER | MOD_ALTGR) != 0 {
        return None;
    }
    match (vk, mods & MOD_CTRL != 0, mods & MOD_SHIFT != 0) {
        (V, true, _) | (VK_INSERT, false, true) => Some(What::Paste),
        (C, true, _) | (X, true, false) | (VK_INSERT, true, false) => Some(What::Copy),
        _ => None,
    }
}

impl Remote {
    /// Whether the picture has the keyboard just now: called in every pass of the window (and
    /// when the app loses the keyboard), so that a break is seen.
    pub fn clip_here(&mut self, here: bool) {
        if !here {
            self.clip.here = 0;
        } else if self.clip.here == 0 {
            self.clip.here = tick_ms().max(1);
        }
    }

    /// The keys of a paste or a copy over the picture (their names for the worker) -> false:
    /// they are none, or the worker does not know it, and go there as they are.
    pub fn clip_keys(&mut self, ui: &mut Ui, vk: u32, mods: u32, key: &str, names: &[String], said: &str) -> bool {
        let Some(what) = what(vk, mods).filter(|_| self.clip.known) else { return false };
        let e = Input { key: String::from(key), mods: names.to_vec(), ..Input::default() };
        // (0 would be "in any case": the picture has the keyboard only now)
        let age = tick_ms().saturating_sub(self.clip.here).max(1);
        match what {
            What::Paste => self.paste(ui, Input { age, ..e }, said),
            What::Copy => self.copy(e, said),
        }
        true
    }

    fn paste(&mut self, ui: &mut Ui, e: Input, said: &str) {
        let text = ui.clip_get(CLIP_TEXT).map(|b| String::from_utf8_lossy(&b).replace("\r\n", "\n")).unwrap_or_default();
        if !proto::clip_fits(&text) {
            let (have, most) = (bb_core::util::size_text(text.len() as u64), bb_core::util::size_text(proto::CLIP_MAX as u64));
            self.clip_failed(tf("Nicht eingefügt: Der Text hat {}, auf einmal gehen höchstens {}.", &[&have, &most]));
            // (its bar stands above the buttons: this frame is past it)
            return ui.repass();
        }
        if text.is_empty() && e.age == 0 {
            self.clip_failed(String::from(t("Nicht eingefügt: In der Zwischenablage hier ist kein Text.")));
            return ui.repass();
        }
        // (the keys held down on a slow line: what waits already is enough)
        if self.waiting_text() + text.len() > 4 * proto::CLIP_MAX {
            return;
        }
        self.ask(Input { kind: String::from("paste"), text, ..e }, said);
    }

    fn copy(&mut self, e: Input, said: &str) {
        self.ask(Input { kind: String::from("copy"), ..e }, said);
    }

    fn ask(&mut self, mut e: Input, said: &str) {
        self.clip.error.0.clear();
        self.clip.id += 1;
        e.id = self.clip.id;
        let asked = (e.id, e.kind == "copy", tick_ms(), String::from(said));
        if self.push(e, String::from(said)) {
            self.clip.asked.push(asked);
        }
    }

    fn clip_failed(&mut self, why: String) {
        self.clip.error = (why, tick_ms() + SHOWN_MS);
        self.pushed = true;
    }

    /// what became of the pastes and copies, as the worker says
    pub fn clip_answers(&mut self, ui: &mut Ui, answers: Vec<ClipReply>) {
        for r in answers {
            // (only what was asked for: a text nobody copied here changes nothing)
            let Some(i) = self.clip.asked.iter().position(|a| a.0 == r.id && a.1 == (r.kind == "copy")) else { continue };
            let (_, copy, _, said) = self.clip.asked.remove(i);
            let n = format!("{}", r.text.chars().count().max(r.chars as usize));
            if !r.error.is_empty() {
                let why = if copy { tf("Nicht geholt: {}", &[&r.error]) } else { tf("Nicht eingefügt: {}", &[&r.error]) };
                self.clip_failed(why);
            } else if copy && r.nothing {
                self.last = if said.is_empty() { String::from(t("dort ist kein Text in der Zwischenablage")) } else { tf("{} – kein Text kopiert", &[&said]) };
            } else if copy {
                if ui.clip_set(CLIP_TEXT, r.text.as_bytes()) == 0 {
                    self.last = tf("{} Zeichen geholt", &[&n]);
                } else {
                    self.clip_failed(String::from(t("Nicht geholt: Die Zwischenablage hier ist gerade belegt.")));
                }
            } else if r.nothing {
                self.clip_failed(String::from(t("Nicht eingefügt: In der Zwischenablage hier ist kein Text.")));
            } else if r.kept {
                self.last = String::from(t("eingefügt, was dort zuletzt kopiert wurde"));
            } else {
                self.last = tf("{} Zeichen eingefügt", &[&n]);
            }
            ui.repass();
        }
        let now = tick_ms();
        if self.clip.asked.iter().any(|a| now > a.2 + ANSWER_MS) {
            self.clip.asked.retain(|a| now <= a.2 + ANSWER_MS);
            self.clip_failed(String::from(t("Das Gerät hat nicht gesagt, was aus dem Text geworden ist.")));
        }
    }

    /// the demo's worker: what was pasted arrived, and every copy finds the same text
    pub fn clip_demo(&mut self, ui: &mut Ui, events: &[Input]) {
        let answers = events
            .iter()
            .filter(|e| matches!(e.kind.as_str(), "paste" | "copy"))
            .map(|e| {
                let text = if e.kind == "copy" { String::from(t("Text vom anderen Bildschirm")) } else { String::new() };
                ClipReply { id: e.id, kind: e.kind.clone(), chars: e.text.chars().count() as u64, text, nothing: e.kind == "paste" && e.text.is_empty(), ..ClipReply::default() }
            })
            .collect();
        self.clip_answers(ui, answers);
    }

    /// what went wrong with the last text, as long as it is to be read
    pub fn clip_bar(&mut self, ui: &mut Ui) {
        if !self.clip.error.0.is_empty() && tick_ms() < self.clip.error.1 {
            let why = self.clip.error.0.clone();
            if ui.infobar(id::CLIP, IB_WARNING, t("Zwischenablage"), &why) & EV_ACT != 0 {
                self.clip.error.0.clear();
                ui.repass();
            }
            // (a long one is cut in the bar)
            ui.tooltip(&why);
        }
    }

    /// the two buttons of the keyboard row
    pub fn clip_buttons(&mut self, ui: &mut Ui) {
        let off = if self.clip.known { 0 } else { ST_DISABLED };
        let old = t("Erst ab Version 0.1.16: vorher dort das Update einspielen.");
        ui.next_flags(ST_COMPACT | ST_SUBTLE | off);
        ui.next_icon(IC_PASTE);
        if ui.button(id::CLIP + 2, t("Text einfügen")) & EV_ACT != 0 {
            let said = String::from(t("Text einfügen"));
            self.paste(ui, Input::default(), &said);
        }
        ui.tooltip(if self.clip.known { t("Den Text aus der Zwischenablage hier dort einfügen, wie mit Strg+V. In einem Terminal: Strg+Umschalt+V über dem Bild.") } else { old });
        ui.next_flags(ST_COMPACT | ST_SUBTLE | off);
        ui.next_icon(IC_COPY);
        if ui.button(id::CLIP + 3, t("Text holen")) & EV_ACT != 0 {
            self.copy(Input::default(), "");
        }
        ui.tooltip(if self.clip.known { t("Den Text, der dort in der Zwischenablage ist, in die Zwischenablage hier holen – zum Beispiel, was dort mit der Maus kopiert wurde.") } else { old });
    }
}
