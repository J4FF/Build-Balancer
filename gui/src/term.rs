// term -- "Terminal": a shell on a device in a window of its own (bb_main::shell)
//
// The bytes the device sends go through the screen model (vt.rs) and are drawn with the
// monospace font; every key goes there, but for the few that are this window's:
//   Ctrl+Shift+C, Ctrl+Shift+V (Shift+Insert)   copy what is marked, paste
//   Shift+Page Up / Page Down, the wheel         look at what went up
//   Ctrl + wheel                                 larger or smaller
// The mouse marks text (twice: a word); where a program there takes the mouse, it gets it, and
// Shift marks.  Each device has one window, up to WINDOWS at once.  The shell starts when the
// window knows its size, and ends when the window is closed -- with all that runs in it.  No
// thread waits for output: the Shell wakes the window (Shell::arrived).

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::util::tick_ms;
use bb_main::conf::{Ctx, PairedWorker};
use bb_main::fleet::WorkerView;
use bb_main::shell::{Event, Shell, Size};
use plat::task::{spawn_blocking, Task};
use ui::*;

use crate::id;
use crate::state::{done, Gui, Outcome};
use crate::tr::{t, tf};
use crate::vt::{self, Cell, Key, Mouse, Vt};

/// windows at once, and the ids each takes
pub const WINDOWS: usize = 8;
const IDS: u32 = 0x40;
/// output taken in one pass of the window: the rest waits for the next
const PASS_MAX: usize = 512 << 10;
/// how long the app waits, when it closes, for the devices to be told (ms)
const END_MS: u64 = 2000;
/// the size of the text (points)
const SIZE_PT: f32 = 10.5;
/// lines a notch of the wheel moves
const NOTCH: usize = 3;

/// The colours: dark in both themes -- the programs of a terminal pick theirs for that.
const BACK: u32 = 0xFF0C_0C0C;
const FRONT: u32 = 0xFFCC_CCCC;
const MARKED: u32 = 0xFF26_4F78;
const COLOURS: [u32; 16] = [
    0x0C0C0C, 0xC50F1F, 0x13A10E, 0xC19C00, 0x3B78FF, 0x9A3BB0, 0x3A96DD, 0xCCCCCC, 0x767676, 0xE74856, 0x16C60C, 0xF9F1A5, 0x6CA0FF, 0xD670D6, 0x61D6D6, 0xF2F2F2,
];

/// a place in the text: line (counted from the first the terminal ever had), column
type Place = (u64, usize);

pub struct Terminal {
    pub worker: PairedWorker,
    /// its ids: id::TERM_WINDOW + n * IDS
    n: u32,
    open: Shared<i32>,
    rect: Shared<WinRect>,
    vt: Vt,
    shell: Option<Shell>,
    opening: Outcome<Shell>,
    arrived: Option<Task<()>>,
    /// a shell is to be started as soon as the size is known
    start: bool,
    error: String,
    ended: Option<i32>,
    /// the first line shown while somebody looks at what went up (None: the end is shown)
    top: Option<u64>,
    marked: Option<(Place, Place)>,
    marking: bool,
    press: Place,
    /// the button that went to a program there, and the cell the pointer was in
    held: Option<(u8, usize, usize)>,
    wheel: i32,
    size_pt: f32,
    focused: bool,
    /// changes with what the terminal shows; the drawing made of it, and how many there were
    ver: u32,
    drawn: Option<(Look, Rc<Picture>)>,
    draws: u32,
}

/// all a drawing depends on
#[derive(Clone, Copy, PartialEq)]
struct Look {
    ver: u32,
    top: u64,
    marked: Option<(Place, Place)>,
    focused: bool,
    font: Font,
}

#[derive(Clone, Copy, PartialEq)]
struct Font {
    id: u32,
    size: i32,
    /// a cell, and the baseline in it
    cw: i32,
    lh: i32,
    base: i32,
    /// no monospace font here: every character by itself
    single: bool,
}

struct Run {
    x: i32,
    y: i32,
    n: i32,
    colour: u32,
    bold: bool,
    text: String,
}

/// the visible lines, ready to draw: places in cells
struct Picture {
    font: Font,
    fills: Vec<(i32, i32, i32, u32)>,
    runs: Vec<Run>,
    /// under and through: column, row, cells, colour, through
    rules: Vec<(i32, i32, i32, u32, bool)>,
    /// column, row, cells of the cursor of a window that has not the keyboard
    frame: Option<(i32, i32, i32)>,
    /// the lines as text, for screen readers (and scripts)
    lines: Vec<String>,
}

impl Draw for Picture {
    fn draw(&self, g: &mut Gfx, r: [i32; 4]) {
        let f = self.font;
        g.dc.set_color(BACK);
        g.dc.fill(g.sf, r[0], r[1], r[2], r[3]);
        let pad = (f.cw / 2).max(2);
        let at = |x: i32, y: i32| (r[0] + pad + x * f.cw, r[1] + pad + y * f.lh);
        for &(x, y, n, colour) in &self.fills {
            let (px, py) = at(x, y);
            g.dc.set_color(colour);
            g.dc.fill(g.sf, px, py, n * f.cw, f.lh);
        }
        g.text.set_font(f.id, f.size);
        for run in &self.runs {
            let (px, py) = at(run.x, run.y);
            g.dc.set_color(run.colour);
            // (bold: drawn twice, a little apart -- the font has one weight)
            for dx in 0..=run.bold as i32 * (((f.size >> 8) + 15) / 16) {
                g.text.draw(&mut *g.dc, &mut *g.sf, px + dx, py + f.base, run.text.as_bytes());
            }
        }
        let thick = (f.lh / 16).max(1);
        for &(x, y, n, colour, through) in &self.rules {
            let (px, py) = at(x, y);
            g.dc.set_color(colour);
            g.dc.fill(g.sf, px, py + if through { f.base - f.base / 3 } else { (f.base + 2 * thick).min(f.lh - thick) }, n * f.cw, thick);
        }
        if let Some((x, y, n)) = self.frame {
            let ((px, py), w) = (at(x, y), n * f.cw);
            g.dc.set_color(FRONT);
            for (x, y, w, h) in [(px, py, w, 1), (px, py + f.lh - 1, w, 1), (px, py, 1, f.lh), (px + w - 1, py, 1, f.lh)] {
                g.dc.fill(g.sf, x, y, w, h);
            }
        }
    }
}

/// a colour of the terminal's as pixels are
fn colour(c: u32, default: u32) -> u32 {
    let n = c & 0xFF;
    0xFF00_0000
        | match c & 0xFF00_0000 {
            vt::RGB => c & 0xFF_FFFF,
            vt::INDEX if n < 16 => COLOURS[n as usize],
            vt::INDEX if n < 232 => {
                let part = |v: u32| if v == 0 { 0 } else { 55 + 40 * v };
                let n = n - 16;
                part(n / 36) << 16 | part(n / 6 % 6) << 8 | part(n % 6)
            }
            vt::INDEX => (8 + 10 * (n - 232)) * 0x1_0101,
            _ => default,
        }
}

/// front and back of a cell as they are drawn
fn colours(c: &Cell) -> (u32, u32) {
    // (bold text in one of the eight dark colours is meant to be the bright one)
    let fg = if c.flags & vt::BOLD != 0 && (vt::INDEX..vt::INDEX + 8).contains(&c.fg) { c.fg + 8 } else { c.fg };
    let (mut fg, mut bg) = (colour(fg, FRONT), colour(c.bg, BACK));
    if c.flags & vt::REVERSE != 0 {
        core::mem::swap(&mut fg, &mut bg);
    }
    if c.flags & vt::DIM != 0 {
        fg = color_mix(fg, bg, 100);
    }
    if c.flags & vt::HIDDEN != 0 {
        fg = bg;
    }
    (fg, bg)
}

/// the monospace font at a size, so that a cell is whole pixels wide
fn font(ui: &mut Ui, size_pt: f32) -> Font {
    let (id, cw) = ui.mono_font(size_pt);
    let single = id == FONT_REG;
    let before = ui.text.get_font();
    let mut size = ((size_pt * 4.0 / 3.0 * ui.dpi() as f32 / 96.0 * 256.0) as i32).max(256);
    ui.text.set_font(id, size);
    let ten = ui.text.measure("0000000000") as i64;
    if !single && ten > 0 {
        size = (size as i64 * (cw as i64 * 2560) / ten) as i32;
        ui.text.set_font(id, size);
    }
    let (up, down) = (ui.text.ascent(), ui.text.descent());
    let lh = ui.text.line_h().max(up + down).max(1);
    ui.text.set_font(before.0, before.1);
    Font { id, size, cw: cw.max(1), lh, base: (lh - up - down) / 2 + up, single }
}

impl Picture {
    fn new(vt: &Vt, look: &Look, cursor: bool) -> Picture {
        let mut p = Picture { font: look.font, fills: Vec::new(), runs: Vec::new(), rules: Vec::new(), frame: None, lines: Vec::new() };
        let first = (look.top - vt.dropped()) as usize;
        let marked = look.marked.map(|(a, b)| (a.min(b), a.max(b)));
        let (cx, cy, shown) = vt.cursor();
        let cy = vt.lines() - vt.rows() + cy;
        for y in 0..vt.rows() {
            let n = first + y;
            let cells = &vt.line(n).cells;
            let mut x = 0;
            while x < vt.cols().min(cells.len()) {
                let c = &cells[x];
                let wide = if c.flags & vt::WIDE != 0 { 2 } else { 1 };
                let (mut fg, mut bg) = colours(c);
                let here = (look.top + y as u64, x);
                if marked.is_some_and(|(a, b)| a <= here && here <= b) {
                    (fg, bg) = (0xFFFF_FFFF, MARKED);
                }
                if cursor && shown && (cx, cy) == (x, n) {
                    if look.focused {
                        (fg, bg) = (BACK, FRONT);
                    } else {
                        p.frame = Some((x as i32, y as i32, wide));
                    }
                }
                p.cell(c, (x as i32, y as i32), wide, fg, bg);
                x += wide as usize;
            }
            p.lines.push(vt.text((n, 0), (n, vt.cols() - 1)));
        }
        p
    }

    fn cell(&mut self, c: &Cell, (x, y): (i32, i32), n: i32, fg: u32, bg: u32) {
        if bg != BACK {
            match self.fills.last_mut() {
                Some(f) if f.1 == y && f.0 + f.2 == x && f.3 == bg => f.2 += n,
                _ => self.fills.push((x, y, n, bg)),
            }
        }
        for (flag, through) in [(vt::UNDER, false), (vt::STRIKE, true)] {
            if c.flags & flag != 0 {
                match self.rules.iter_mut().rev().take(2).find(|r| r.1 == y && r.0 + r.2 == x && r.3 == fg && r.4 == through) {
                    Some(r) => r.2 += n,
                    None => self.rules.push((x, y, n, fg, through)),
                }
            }
        }
        let bold = c.flags & vt::BOLD != 0;
        // ASCII in one piece: the font's advance is the cell's width.  (Another character may
        // come from another font.)
        let plain = c.ch.is_ascii() && c.mark == '\0' && !self.font.single;
        if let Some(r) = self.runs.last_mut().filter(|r| plain && r.y == y && r.x + r.n == x && r.colour == fg && r.bold == bold && r.text.is_ascii()) {
            r.text.push(c.ch);
            r.n += 1;
        } else if c.ch != ' ' || c.mark != '\0' {
            let mut text = String::from(c.ch);
            if c.mark != '\0' {
                text.push(c.mark);
            }
            // (one that is not plain is never gone on with: n says so)
            self.runs.push(Run { x, y, n: if plain { 1 } else { i32::MIN / 2 }, colour: fg, bold, text });
        }
    }
}

impl Terminal {
    fn new(worker: &PairedWorker, n: u32) -> Terminal {
        Terminal {
            worker: worker.clone(),
            n,
            open: Shared::new(1),
            rect: Shared::new(WinRect::new(0, 0, 900, 580, 0)),
            vt: Vt::new(80, 24),
            shell: None,
            opening: None,
            arrived: None,
            start: true,
            error: String::new(),
            ended: None,
            top: None,
            marked: None,
            marking: false,
            press: (0, 0),
            held: None,
            wheel: 0,
            size_pt: SIZE_PT,
            focused: false,
            ver: 0,
            drawn: None,
            draws: 0,
        }
    }

    fn id(&self) -> u32 {
        id::TERM_WINDOW + self.n * IDS
    }

    fn feed(&mut self, bytes: &[u8]) {
        let own = self.vt.own_screen();
        self.vt.feed(bytes);
        if own != self.vt.own_screen() {
            // (the places of the marked text are the other screen's)
            (self.marked, self.marking, self.top) = (None, false, None);
        }
        self.ver = self.ver.wrapping_add(1);
        let answers = self.vt.answers();
        if let Some(s) = self.shell.as_ref().filter(|_| !answers.is_empty()) {
            s.paste(&answers);
        }
    }

    /// what came since the last pass, the end of the shell
    fn poll(&mut self, ui: &mut Ui) {
        if let Some(r) = done(&mut self.opening) {
            match r {
                Ok(s) => {
                    s.resize(self.vt.cols() as u16, self.vt.rows() as u16);
                    self.shell = Some(s);
                }
                Err(e) => self.error = e,
            }
        }
        if self.arrived.as_ref().is_some_and(|a| !a.is_done()) {
            return;
        }
        self.arrived = None;
        let mut taken = 0;
        while let Some(s) = &self.shell {
            if taken > PASS_MAX {
                break;
            }
            match s.next(0) {
                Event::Output(b) => {
                    taken += b.len();
                    self.feed(&b);
                }
                Event::Nothing => break,
                Event::Ended(code) => {
                    self.ended = Some(code);
                    self.shell = None;
                }
                Event::Failed(e) => {
                    self.error = e;
                    self.shell = None;
                }
            }
        }
        if let Some(s) = &self.shell {
            self.arrived = Some(ui.spawn(s.arrived()));
        } else {
            self.ver = self.ver.wrapping_add(1);
        }
    }

    /// to the shell: the end of the text shows again, nothing is marked any more
    fn send(&mut self, bytes: &[u8], demo: bool) {
        if bytes.is_empty() {
            return;
        }
        (self.top, self.marked) = (None, None);
        if let Some(s) = &self.shell {
            s.paste(bytes);
        } else if demo {
            // (what a shell would echo)
            let shown: Vec<u8> = bytes.iter().flat_map(|b| if *b == b'\r' { alloc::vec![b'\r', b'\n'] } else { alloc::vec![*b] }).filter(|b| *b >= b' ' || *b == b'\r' || *b == b'\n').collect();
            self.feed(&shown);
        }
    }

    /// the first line at the end of the text
    fn end_top(&self) -> u64 {
        self.vt.dropped() + (self.vt.lines() - self.vt.rows()) as u64
    }

    fn scroll(&mut self, by: i64) {
        let end = self.end_top();
        let top = (self.top.unwrap_or(end) as i64 + by).max(self.vt.dropped() as i64) as u64;
        self.top = Some(top).filter(|t| *t < end);
    }

    fn marked_text(&self) -> Option<String> {
        let (a, b) = self.marked.map(|(a, b)| (a.min(b), a.max(b)))?;
        let line = |p: Place| (p.0.saturating_sub(self.vt.dropped()) as usize, p.1);
        Some(self.vt.text(line(a), line(b))).filter(|s| !s.is_empty())
    }

    fn copy(&mut self, ui: &mut Ui) {
        if let Some(s) = self.marked_text() {
            ui.clip_set(CLIP_TEXT, s.as_bytes());
        }
    }

    fn paste(&mut self, ui: &mut Ui, demo: bool) {
        if let Some(b) = ui.clip_get(CLIP_TEXT) {
            let bytes = self.vt.paste(&String::from_utf8_lossy(&b));
            self.send(&bytes, demo);
        }
    }

    /// The keys of a pass, in their order: a key that types a character takes the next of what
    /// was typed (the two come in queues of their own).
    fn keys(&mut self, ui: &mut Ui, demo: bool) {
        let mut typed = ui.text_take(usize::MAX).into_iter().filter_map(char::from_u32).filter(|c| *c >= ' ' && *c != '\u{7f}');
        let mut out: Vec<u8> = Vec::new();
        let mut buf = [0u8; 4];
        loop {
            let k = ui.key_take();
            if k == 0 {
                break;
            }
            let (vk, held) = (k & 0xFFFF, k >> 16);
            // (AltGr makes characters: they come as text)
            let altgr = held & MOD_ALTGR != 0 || held & (MOD_CTRL | MOD_ALT) == MOD_CTRL | MOD_ALT;
            let mut mods = 0;
            for (m, bit) in [(MOD_SHIFT, vt::SHIFT), (MOD_ALT, vt::ALT), (MOD_CTRL, vt::CTRL)] {
                if held & m != 0 && !(altgr && m != MOD_SHIFT) {
                    mods |= bit;
                }
            }
            match (vk, mods) {
                (0x43, m) if m == vt::CTRL | vt::SHIFT => {
                    self.copy(ui);
                    continue;
                }
                (0x56, m) if m == vt::CTRL | vt::SHIFT => {
                    self.send(&core::mem::take(&mut out), demo);
                    self.paste(ui, demo);
                    continue;
                }
                (VK_INSERT, vt::SHIFT) => {
                    self.send(&core::mem::take(&mut out), demo);
                    self.paste(ui, demo);
                    continue;
                }
                (VK_PRIOR | VK_NEXT, vt::SHIFT) if !self.vt.own_screen() => {
                    let page = self.vt.rows().saturating_sub(1).max(1) as i64;
                    self.scroll(if vk == VK_PRIOR { -page } else { page });
                    continue;
                }
                _ => {}
            }
            let types = vk == VK_SPACE || (0x30..=0x5A).contains(&vk) || (0x60..=0x6F).contains(&vk) || (0xBA..=0xE2).contains(&vk);
            if types && mods & (vt::CTRL | vt::ALT) == 0 {
                if let Some(c) = typed.next() {
                    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                }
                continue;
            }
            let key = match vk {
                VK_UP => Key::Up,
                VK_DOWN => Key::Down,
                VK_LEFT => Key::Left,
                VK_RIGHT => Key::Right,
                VK_HOME => Key::Home,
                VK_END => Key::End,
                VK_INSERT => Key::Insert,
                VK_DELETE => Key::Delete,
                VK_PRIOR => Key::PageUp,
                VK_NEXT => Key::PageDown,
                VK_F1..=VK_F12 => Key::F((vk - VK_F1 + 1) as u8),
                VK_RETURN => Key::Enter,
                VK_TAB => Key::Tab,
                VK_BACK => Key::Backspace,
                VK_ESCAPE => Key::Escape,
                VK_SPACE => Key::Char(' '),
                0x41..=0x5A if mods & vt::SHIFT != 0 => Key::Char(vk as u8 as char),
                0x41..=0x5A => Key::Char((vk as u8 + 32) as char),
                0x30..=0x39 => Key::Char(vk as u8 as char),
                0xBD => Key::Char('-'),
                0xBE => Key::Char('.'),
                0xDB => Key::Char('['),
                0xDC => Key::Char('\\'),
                0xDD => Key::Char(']'),
                _ => continue,
            };
            out.extend(self.vt.key(key, mods));
        }
        for c in typed {
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
        self.send(&out, demo);
    }

    /// the mouse over the text: `cell` is where it is, `area` the size of a cell
    #[allow(clippy::too_many_arguments)]
    fn mouse(&mut self, ui: &mut Ui, ev: u32, cell: (i32, i32), pressed: u32, held: u32, wheel: i32, mods: u32, demo: bool) {
        let (cols, rows) = (self.vt.cols() as i32, self.vt.rows() as i32);
        let (x, y) = (cell.0.clamp(0, cols - 1) as usize, cell.1.clamp(0, rows - 1) as usize);
        let bits = (mods & MOD_CTRL != 0) as u8 * vt::CTRL | (mods & MOD_ALT != 0) as u8 * vt::ALT;
        let theirs = self.vt.takes_mouse() && mods & MOD_SHIFT == 0;
        if wheel != 0 && mods & MOD_CTRL != 0 {
            self.size_pt = (self.size_pt + if wheel > 0 { 1.0 } else { -1.0 }).clamp(6.0, 30.0);
            ui.repass();
        } else if wheel != 0 {
            // (a touch pad sends parts of a notch)
            self.wheel += wheel;
            let notches = self.wheel / 120;
            self.wheel -= notches * 120;
            let n = notches.unsigned_abs() as usize;
            let up = notches > 0;
            if theirs {
                let one = self.vt.mouse(if up { Mouse::WheelUp } else { Mouse::WheelDown }, x, y, bits);
                self.send(&one.repeat(n), demo);
            } else if self.vt.wheel_is_keys() {
                let one = self.vt.key(if up { Key::Up } else { Key::Down }, 0);
                self.send(&one.repeat(n * NOTCH), demo);
            } else {
                self.scroll((n * NOTCH) as i64 * if up { -1 } else { 1 });
            }
        }
        // what a program there was told of a press it hears the end of
        if let Some((b, ox, oy)) = self.held {
            let bit = [1u32 << BTN_LEFT, 1 << BTN_MIDDLE, 1 << BTN_RIGHT][b as usize];
            if held & bit == 0 {
                self.held = None;
                let bytes = self.vt.mouse(Mouse::Up(b), x, y, bits);
                self.send(&bytes, demo);
            } else if (ox, oy) != (x, y) {
                self.held = Some((b, x, y));
                let bytes = self.vt.mouse(Mouse::Drag(b), x, y, bits);
                self.send(&bytes, demo);
            }
            return;
        }
        if theirs && !self.marking {
            for (b, bit) in [(0u8, 1u32 << BTN_LEFT), (1, 1 << BTN_MIDDLE), (2, 1 << BTN_RIGHT)] {
                if pressed & bit != 0 && ev & EV_HOVER != 0 {
                    self.held = Some((b, x, y));
                    let bytes = self.vt.mouse(Mouse::Down(b), x, y, bits);
                    self.send(&bytes, demo);
                    return;
                }
            }
            return;
        }
        // marking
        // (as it is drawn: the oldest lines may be gone since it was scrolled there)
        let top = self.top.unwrap_or(self.end_top()).max(self.vt.dropped());
        let place = (top + y as u64, x);
        if pressed & (1 << BTN_LEFT) != 0 && ev & EV_HOVER != 0 {
            if ev & EV_DOUBLE != 0 {
                let (a, b) = self.vt.word((place.0 - self.vt.dropped()) as usize, x);
                self.marked = Some(((place.0, a), (place.0, b)));
            } else {
                // (one cell is marked once the pointer moves)
                self.marked = None;
                self.marking = true;
                self.held = None;
                self.press = place;
            }
        } else if self.marking && held & (1 << BTN_LEFT) != 0 {
            if cell.1 < 0 {
                self.scroll(-1);
            } else if cell.1 >= rows {
                self.scroll(1);
            }
            if self.marked.is_some() || place != self.press {
                self.marked = Some((self.press, place));
            }
        } else {
            self.marking = false;
        }
    }
}

/// why this device gives no terminal, if it does not
pub fn takes(v: &WorkerView) -> Result<(), &'static str> {
    match &v.status {
        Some(s) if v.online && v.admitted => {
            if !s.knows_terminal() {
                Err(t("Erst ab Version 0.1.16: vorher dort das Update einspielen."))
            } else if !s.terminal {
                Err(t("Wer an diesem Gerät sitzt, hat kein Terminal für das Hauptgerät erlaubt (dort: „Dieses Gerät“ oder bb-worker config --terminal yes)."))
            } else {
                Ok(())
            }
        }
        _ => Err(t("Das Gerät ist gerade nicht erreichbar.")),
    }
}

impl Gui {
    /// Open a terminal on a device (the one it has already comes to the front).
    pub fn open_terminal(&mut self, ui: &mut Ui, worker: &PairedWorker) {
        if let Some(t) = self.terms.iter().find(|t| t.worker.id == worker.id) {
            t.open.set(1);
            ui.window_activate(t.id());
            return;
        }
        let Some(n) = (0..WINDOWS as u32).find(|n| self.terms.iter().all(|t| t.n != *n)) else {
            ui.toast(IB_WARNING, t("Zu viele Terminals"), t("Schließe erst eines der offenen Terminals."), 0);
            return;
        };
        let mut term = Terminal::new(worker, n);
        if self.demo {
            term.start = false;
            term.feed(DEMO.as_bytes());
        }
        self.terms.push(term);
    }

    /// what the terminals' devices sent; called with the other tasks every frame
    pub fn poll_terms(&mut self, ui: &mut Ui) {
        // (closed: dropping the Shell ends it there; one that still opens is dropped when it is
        // there, by its task)
        self.terms.retain(|t| t.open.get() != 0);
        for t in &mut self.terms {
            t.poll(ui);
        }
    }

    /// the app ends: the devices are told, for END_MS at most
    pub fn end_terms(&mut self) {
        let shells: Vec<Shell> = self.terms.drain(..).filter_map(|t| t.shell).collect();
        shells.iter().for_each(|s| s.close(0));
        let end = tick_ms() + END_MS;
        shells.iter().for_each(|s| s.close(end.saturating_sub(tick_ms())));
    }
}

/// The windows of the terminals.
pub fn windows(g: &mut Gui, ui: &mut Ui) {
    let (demo, dir) = (g.demo, g.main_dir.clone());
    for t in &mut g.terms {
        window(t, ui, demo, &dir);
    }
}

fn window(r: &mut Terminal, ui: &mut Ui, demo: bool, dir: &str) {
    let base = r.id();
    let (open, rect) = (r.open.clone(), r.rect.clone());
    let title = tf("Terminal: {}", &[&r.worker.name]);
    if ui.window_begin(base, &title, Some(&open), WF_APP | WF_RESIZABLE, Some(&rect)) {
        ui.titlebar_begin(&title, IC_DEV_TOOLS);
        ui.titlebar_end();
        ui.next_size(-1, -1);
        ui.box_begin(0, BOX_V, 0);
        ui.box_begin(0, BOX_H | BOX_XCENTER | pad(8), 8);
        let running = r.shell.is_some() || demo;
        let state = if let Some(code) = r.ended {
            tf("Beendet (Code {})", &[&format!("{}", code)])
        } else if running && !r.vt.title().is_empty() {
            String::from(r.vt.title())
        } else if running {
            tf("Verbunden mit „{}“", &[&r.worker.name])
        } else if r.error.is_empty() {
            tf("Verbinde mit „{}“ …", &[&r.worker.name])
        } else {
            String::from(t("Nicht verbunden"))
        };
        ui.next_size(-1, 0);
        ui.text(TS_BODY | TX_ELLIPSIS, &state);
        ui.next_flags(ST_COMPACT | if r.marked.is_some() { 0 } else { ST_DISABLED });
        ui.next_icon(IC_COPY);
        if ui.button(base + 1, t("Kopieren")) & EV_ACT != 0 {
            r.copy(ui);
            ui.focus_quiet(base + 10);
        }
        ui.tooltip(t("Den markierten Text kopieren (Strg+Umschalt+C)."));
        ui.next_flags(ST_COMPACT | if running { 0 } else { ST_DISABLED });
        ui.next_icon(IC_PASTE);
        if ui.button(base + 2, t("Einfügen")) & EV_ACT != 0 {
            r.paste(ui, demo);
            ui.focus_quiet(base + 10);
        }
        ui.tooltip(t("Den Text der Zwischenablage hier eingeben (Strg+Umschalt+V)."));
        if !running && (r.ended.is_some() || !r.error.is_empty()) {
            ui.next_flags(ST_COMPACT);
            ui.next_icon(IC_REFRESH);
            if ui.button(base + 3, t("Neu verbinden")) & EV_ACT != 0 {
                let mut new = Terminal::new(&r.worker, r.n);
                (new.open, new.rect, new.size_pt) = (r.open.clone(), r.rect.clone(), r.size_pt);
                *r = new;
            }
        }
        ui.box_end();
        if !r.error.is_empty() {
            ui.infobar(base + 4, IB_ERROR, t("Kein Terminal"), &r.error.clone());
        }
        screen(r, ui, base, demo, dir);
        ui.box_end();
    }
    ui.window_end();
}

/// the text itself, and the bar beside it
fn screen(r: &mut Terminal, ui: &mut Ui, base: u32, demo: bool, dir: &str) {
    ui.next_size(-1, -1);
    ui.box_begin(0, BOX_H, 0);
    let f = font(ui, r.size_pt);
    let pad = (f.cw / 2).max(2);
    // (what is shown is what the last pass knew: the drawing is made before the input is known)
    let look = Look { ver: r.ver, top: r.top.unwrap_or(r.end_top()).max(r.vt.dropped()), marked: r.marked, focused: r.focused && ui.focused() == base + 10, font: f };
    let picture = match &r.drawn {
        Some((l, p)) if *l == look => p.clone(),
        _ => {
            let p = Rc::new(Picture::new(&r.vt, &look, r.ended.is_none()));
            r.drawn = Some((look, p.clone()));
            r.draws = r.draws.wrapping_add(1);
            p
        }
    };
    ui.next_size(-1, -1);
    ui.next_flags(HB_KEYS | HB_CURSOR_SET | CUR_IBEAM << HB_CURSOR_SHIFT);
    ui.canvas_label(&tf("Terminal auf „{}“", &[&r.worker.name]));
    let inp = ui.canvas(base + 10, Some(picture.clone()), 0, r.draws);
    let (ev, x, y, pressed, held, wheel, mods, rect) = (inp.ev, inp.x, inp.y, inp.pressed, inp.btn, inp.wheel_y, inp.mods, inp.rect);
    for (i, line) in picture.lines.iter().enumerate().filter(|l| !l.1.is_empty()) {
        ui.sem_rect(K_TEXT, 0, [rect[0] + pad, rect[1] + pad + i as i32 * f.lh, rect[2] - 2 * pad, f.lh], Some(line), 0);
    }
    if !r.focused {
        r.focused = true;
        ui.focus_quiet(base + 10);
    }
    // the size in cells: the shell starts with it, and follows it
    let (cols, rows) = (((rect[2] - 2 * pad) / f.cw).clamp(2, 1000) as usize, ((rect[3] - 2 * pad) / f.lh).clamp(1, 1000) as usize);
    if rect[2] > 0 && rect[3] > 0 {
        if (cols, rows) != (r.vt.cols(), r.vt.rows()) {
            r.vt.resize(cols, rows);
            r.ver = r.ver.wrapping_add(1);
            if let Some(s) = &r.shell {
                s.resize(cols as u16, rows as u16);
            }
            ui.repass();
        }
        if core::mem::take(&mut r.start) {
            let (dir, worker) = (String::from(dir), r.worker.clone());
            r.opening = Some(ui.spawn(spawn_blocking(move || {
                let ctx = Ctx::load(&dir)?;
                Shell::open(&ctx, &worker, &Size { cols: cols as u16, rows: rows as u16, row: 1 }, true)
            })));
        }
    }
    let before = (r.ver, r.top, r.marked, r.size_pt);
    r.mouse(ui, ev, ((x - pad).div_euclid(f.cw), (y - pad).div_euclid(f.lh)), pressed, held, wheel, mods, demo);
    if ev & EV_FOCUS != 0 {
        r.keys(ui, demo);
    }
    if before != (r.ver, r.top, r.marked, r.size_pt) {
        ui.repass();
    }
    // the bar: in lines, as pixels
    let (end, first) = (r.end_top(), r.vt.dropped());
    let mut pos = (r.top.unwrap_or(end).max(first) - first) as i32 * f.lh;
    ui.next_size(0, -1);
    if ui.scrollbar(base + 11, &mut pos, r.vt.lines() as i32 * f.lh, r.vt.rows() as i32 * f.lh, true) & EV_ACT != 0 {
        let top = first + ((pos + f.lh / 2) / f.lh) as u64;
        r.top = Some(top).filter(|t| *t < end);
        ui.repass();
    }
    ui.box_end();
}

/// the demo's terminal: made up, nothing of a real machine
const DEMO: &str = concat!(
    "\x1b]0;me@laptop: ~\x07",
    "\x1b[1;32mme@laptop\x1b[0m:\x1b[1;34m~\x1b[0m$ uptime\r\n",
    " 14:02:11 up 41 days,  3:17,  1 user,  load average: 0.42, 0.36, 0.30\r\n",
    "\x1b[1;32mme@laptop\x1b[0m:\x1b[1;34m~\x1b[0m$ df -h /\r\n",
    "Filesystem      Size  Used Avail Use% Mounted on\r\n",
    "/dev/sda1       234G   58G  165G  27% /\r\n",
    "\x1b[1;32mme@laptop\x1b[0m:\x1b[1;34m~\x1b[0m$ systemctl status buildbalancer\r\n",
    "\x1b[1;32m●\x1b[0m buildbalancer.service - Build Balancer worker\r\n",
    "     Loaded: loaded (/etc/systemd/system/buildbalancer.service; \x1b[1;32menabled\x1b[0m)\r\n",
    "     Active: \x1b[1;32mactive (running)\x1b[0m since Mon 2026-08-03 10:44:50 CEST; 1 month ago\r\n",
    "   Main PID: 812 (bb-worker)\r\n",
    "      Tasks: 9 (limit: 38290)\r\n",
    "     Memory: 21.4M\r\n",
    "\x1b[1;32mme@laptop\x1b[0m:\x1b[1;34m~\x1b[0m$ ls\r\n",
    "\x1b[1;34mbackup\x1b[0m  \x1b[1;32mdeploy.sh\x1b[0m  notes.txt  \x1b[1;34mprojects\x1b[0m\r\n",
    "\x1b[1;32mme@laptop\x1b[0m:\x1b[1;34m~\x1b[0m$ ",
);
