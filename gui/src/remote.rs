// remote -- "Fernsteuern": the live view of a worker's screen in a window of its own, with this
// machine's mouse and keyboard going there (bb_main::live)
//
// The window shows the worker's screen as the last frame showed it, as large as the window
// lets it -- of several screens the main one first.  A click, the wheel and the keys over it go
// to the worker as they happen, and where the pointer is while the picture has the keyboard;
// the next frame shows what they did.  The view waits on JFLib's blocking pool for the newest
// frame: the Live goes into the task and comes back with it (remote_next; the Live's own
// threads read and unpack what comes), and the orders that carry the mouse and keyboard do
// the same (remote_send).  Closing the window ends the
// view at the worker.  Where its owner switched the mouse and keyboard off, the window only
// shows the screen.  Above the picture: how many frames come a second, a button for each of
// the machine's screens where it has several (and one for all of them, where its pictures
// hold them together), and the keyboard row -- a line of text sent as a whole, with Enter
// after it if wanted, and the keys a terminal needs most.  Text pasted and copied there goes
// between the two clipboards: clip.rs.

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::AtomicBool;
use core::sync::atomic::Ordering::SeqCst;

use bb_core::proto::{self, Input, LiveFrame, LiveScreen};
use bb_core::util::{now, tick_ms};
use bb_main::conf::{Ctx, PairedWorker};
use bb_main::live::{Live, LiveOrders};
use plat::task::spawn_blocking;
use ui::*;

use crate::id;
use crate::state::{demo_screen, done, Gui};
use crate::tr::{t, tf};

/// the most mouse and keyboard steps that wait while the last ones are on their way
const QUEUE_MAX: usize = 256;
/// a press this soon after the last one, this close to it, counts as its next click (ms, px)
const DOUBLE_MS: u64 = 500;
const DOUBLE_PX: i32 = 4;
/// a drag, and the pointer over the picture, tell where it is this often at most (ms)
const DRAG_MS: u64 = 50;
/// text typed this soon after the last shows as one (ms)
const TYPED_MS: u64 = 2000;
/// how long the app waits, when it closes, for the worker to be told that the view ends (ms)
const END_MS: u64 = 2000;
/// frames a second are told while one came this soon (ms), over this many
const RATE_MS: u64 = 2000;
const RATE_OVER: usize = 12;
/// the keys of the keyboard row: what it says, the key, the modifiers
const KEY_ROW: &[(&str, &str, &[&str])] = &[("Enter", "enter", &[]), ("Tab", "tab", &[]), ("Esc", "escape", &[]), ("↑", "up", &[]), ("↓", "down", &[]), ("Strg+C", "c", &["ctrl"]), ("Alt+Tab", "tab", &["alt"])];

/// the view the window shows
pub struct Remote {
    pub worker: PairedWorker,
    pub open: Shared<i32>,
    pub rect: Shared<WinRect>,
    pub view: ImageViewState,
    pub surface: Option<Rc<gfx::Surface>>,
    pub ver: u32,
    /// the last frame that came
    pub frame: LiveFrame,
    pub frames: u64,
    /// why there is no view, or no picture ("": there is)
    pub error: String,
    /// the worker lets the mouse and keyboard be used (as its status said when the view opened)
    pub control: bool,
    /// None while the view opens, and while an order is on its way
    orders: Option<LiveOrders>,
    /// the view is open at the worker (false while it opens, and once it failed)
    pub live: bool,
    queue: Vec<Input>,
    /// the last step that went, for people
    pub last: String,
    /// the last press: when, where (picture px), which button, its click in a row
    press: (u64, i32, i32, String, u32),
    /// a button held: when the pointer was told last, and where
    drag: (u64, i32, i32),
    /// the buttons whose press went to the worker (1 << BTN_*): only their release follows
    down: u32,
    focused: bool,
    /// a step was taken in this pass: the window is built once more to show it
    pub pushed: bool,
    /// text pasted and copied (clip.rs)
    pub clip: crate::clip::State,
    /// what was typed in a row (for people), and when last (ui.now)
    typed: (u64, String),
    /// the line of text to send (the keyboard row), and whether Enter follows it
    pub line: String,
    pub with_enter: i32,
    /// another screen to show, once the next order goes
    want_screen: Option<u32>,
    /// the worker showed all of its screens together (not where a picture holds one only)
    all_screens: bool,
    /// when the last frames came (tick_ms): how many come a second
    times: Vec<u64>,
}

impl Remote {
    fn new(worker: &PairedWorker) -> Remote {
        Remote {
            worker: worker.clone(),
            open: Shared::new(1),
            rect: Shared::new(WinRect::new(0, 0, 1120, 740, 0)),
            view: {
                let mut v = ImageViewState::default();
                v.label = tf("Bildschirm von „{}“", &[&worker.name]);
                v
            },
            surface: None,
            ver: 0,
            frame: LiveFrame::default(),
            frames: 0,
            error: String::new(),
            control: false,
            orders: None,
            live: false,
            queue: Vec::new(),
            last: String::new(),
            press: (0, 0, 0, String::new(), 0),
            drag: (0, 0, 0),
            down: 0,
            focused: false,
            pushed: false,
            clip: Default::default(),
            typed: (0, String::new()),
            line: String::new(),
            with_enter: 1,
            want_screen: None,
            all_screens: false,
            times: Vec::new(),
        }
    }

    /// frames a second, over the last ones (None: none came lately -- a screen at rest sends
    /// none)
    pub fn rate(&self) -> Option<f64> {
        let (first, last) = (*self.times.first()?, *self.times.last()?);
        if self.times.len() < 3 || tick_ms().saturating_sub(last) > RATE_MS || last <= first {
            return None;
        }
        Some((self.times.len() - 1) as f64 * 1000.0 / (last - first) as f64)
    }

    /// End the view at the worker (the app closes): on a thread of its own, waited for
    /// END_MS at most -- a relay that does not answer keeps the app open no longer (the
    /// worker ends the view by itself LIVE_SECS after the last order).
    pub fn end_now(self) {
        let Some(o) = self.orders else { return };
        let gone = Arc::new(AtomicBool::new(false));
        let flag = gone.clone();
        let task = Box::new(move || {
            let _ = o.stop();
            flag.store(true, SeqCst);
        });
        if plat::thread_spawn(0, task).is_none() {
            return;
        }
        let end = tick_ms() + END_MS;
        while !gone.load(SeqCst) && tick_ms() < end {
            plat::sleep_ms(20);
        }
    }

    /// Queue a step -> whether it is queued.  Text typed in a row goes as one step while the
    /// one before still waits (proto::INPUT_TEXT_MAX characters at most: what a worker takes),
    /// and a release finds room where nothing else does -- one for each button -- so that no
    /// press is left held at the worker.
    pub fn push(&mut self, e: Input, said: String) -> bool {
        let room = self.queue.len() < QUEUE_MAX || (e.kind == "up" && self.queue.len() < QUEUE_MAX + 3);
        let queued = match self.queue.last_mut() {
            Some(last) if last.kind == "text" && e.kind == "text" && last.text.chars().count() + e.text.chars().count() <= proto::INPUT_TEXT_MAX => {
                last.text.push_str(&e.text);
                true
            }
            // (where the pointer was before it is where it is now tells nobody anything)
            Some(last) if last.kind == "move" && e.kind == "move" => {
                *last = e;
                true
            }
            _ if room => {
                self.queue.push(e);
                true
            }
            _ => false,
        };
        self.last = said;
        self.pushed = true;
        queued
    }

    /// how much text waits to go (bytes)
    pub fn waiting_text(&self) -> usize {
        self.queue.iter().map(|e| e.text.len()).sum()
    }
}

/// The screen of a live view as a surface the window can show.  XRGB: the image view draws a
/// copy of its own then, and the window's surface can take the next frame's pixels in place --
/// a new one would make the view show the whole picture again, whatever was zoomed.
fn surface_from(w: u32, h: u32, px: &[u8]) -> gfx::Surface {
    let mut sf = gfx::Surface::new(w as i32, h as i32, gfx::FMT_XRGB);
    let (row, stride) = (w as usize * 4, sf.stride as usize);
    for y in 0..h as usize {
        if let (Some(to), Some(from)) = (sf.px.get_mut(y * stride..y * stride + row), px.get(y * row..(y + 1) * row)) {
            to.copy_from_slice(from);
        }
    }
    sf
}

impl Gui {
    /// Open the live view of a worker's screen in its own window (the one it has already
    /// comes to the front).
    pub fn open_remote(&mut self, ui: &mut Ui, worker: &PairedWorker) {
        if let Some(r) = self.remote.as_ref().filter(|r| r.worker.id == worker.id && (r.live || self.remote_open.is_some())) {
            r.open.set(1);
            ui.window_activate(id::REMOTE);
            return;
        }
        let rect = self.remote.as_ref().map(|r| r.rect.get());
        self.close_remote(ui);
        let mut r = Remote::new(worker);
        if let Some(rect) = rect {
            r.rect.set(rect);
        }
        if self.demo {
            r.surface = Some(Rc::new(demo_screen()));
            r.ver = 1;
            r.control = true;
            r.live = true;
            r.clip.known = true;
            // (two screens side by side: the buttons for them show)
            let half = |x: i32, name: &str, primary: bool| LiveScreen { x, y: 0, width: 800, height: 900, name: String::from(name), primary };
            r.frame = LiveFrame { n: 1, time: now(), width: 1600, height: 900, screens: alloc::vec![half(0, "DISPLAY1", true), half(800, "DISPLAY2", false)], ..LiveFrame::default() };
            r.all_screens = true;
            r.frames = 1;
            self.remote = Some(r);
            return;
        }
        self.remote = Some(r);
        // (one that still opens for another machine is ended once it is there: poll_remote)
        if let Some(t) = self.remote_open.take() {
            self.remote_displaced.push(t);
        }
        let (dir, worker) = (self.main_dir.clone(), worker.clone());
        self.remote_open = Some(ui.spawn(spawn_blocking(move || {
            let ctx = Ctx::load(&dir)?;
            Live::open(&ctx, &worker, false, true)
        })));
    }

    /// End the live view: the window goes, the worker stops looking at its screen.
    pub fn close_remote(&mut self, ui: &mut Ui) {
        if let Some(mut r) = self.remote.take()
            && let Some(o) = r.orders.take()
        {
            self.remote_stops.push(ui.spawn(spawn_blocking(move || o.stop())));
        }
        // (a Live in a task is ended when it comes back: poll_remote)
    }

    /// what the view's tasks brought; called with the other tasks every frame
    pub fn poll_remote(&mut self, ui: &mut Ui) {
        self.remote_stops.retain(|t| !t.is_done());
        if self.remote.as_ref().is_some_and(|r| r.open.get() == 0) {
            self.close_remote(ui);
        }
        // views that were still opening when another took their place: ended once there
        let mut i = 0;
        while i < self.remote_displaced.len() {
            if !self.remote_displaced[i].is_done() {
                i += 1;
                continue;
            }
            if let Some(Ok(live)) = self.remote_displaced.swap_remove(i).take() {
                self.stop_live(ui, live);
            }
        }
        if let Some(r) = done(&mut self.remote_open) {
            match r {
                Ok(live) => match self.remote.as_mut().filter(|r| r.worker.id == live.worker.id && !r.live) {
                    Some(rm) => {
                        rm.control = live.control;
                        rm.clip.known = live.clip;
                        rm.orders = Some(live.orders());
                        rm.live = true;
                        rm.error.clear();
                        self.next_frame(ui, live);
                    }
                    None => self.stop_live(ui, live),
                },
                Err(e) => {
                    if let Some(rm) = self.remote.as_mut() {
                        rm.error = e;
                    }
                }
            }
        }
        if let Some(r) = done(&mut self.remote_next) {
            match r {
                Ok((live, frame, sf)) => match self.remote.as_mut().filter(|r| r.worker.id == live.worker.id && r.live) {
                    Some(rm) => {
                        rm.clip_answers(ui, live.clips());
                        if let Some(f) = frame {
                            if f.error.is_empty() {
                                if let Some(sf) = sf {
                                    // (the same surface while the size stays: the zoom stays)
                                    match rm.surface.as_mut().and_then(Rc::get_mut).filter(|s| s.w == sf.w && s.h == sf.h) {
                                        Some(s) => *s = sf,
                                        None => rm.surface = Some(Rc::new(sf)),
                                    }
                                    rm.ver = rm.ver.wrapping_add(1);
                                    rm.times.push(tick_ms());
                                    if rm.times.len() > RATE_OVER {
                                        rm.times.remove(0);
                                    }
                                }
                                if f.screens.len() > 1 && f.screen == 0 {
                                    // (the view opens on the main screen: three of them in one
                                    // picture are small to read and three times as much to send)
                                    if !rm.all_screens && rm.want_screen.is_none() {
                                        rm.want_screen = f.screens.iter().position(|s| s.primary).map(|i| i as u32 + 1);
                                    }
                                    rm.all_screens = true;
                                }
                                rm.error.clear();
                            } else {
                                rm.error = f.error.clone();
                            }
                            rm.frames += 1;
                            rm.frame = f;
                        }
                        self.next_frame(ui, live);
                    }
                    None => self.stop_live(ui, live),
                },
                Err(e) => {
                    if let Some(rm) = self.remote.as_mut() {
                        rm.error = e;
                        rm.live = false;
                    }
                }
            }
        }
        if let Some(r) = done(&mut self.remote_send) {
            match r {
                Ok((orders, error)) => match self.remote.as_mut().filter(|r| r.live && r.orders.is_none()) {
                    Some(rm) => {
                        if !error.is_empty() {
                            rm.error = error;
                        }
                        rm.orders = Some(orders);
                    }
                    None => self.remote_stops.push(ui.spawn(spawn_blocking(move || orders.stop()))),
                },
                Err(e) => {
                    if let Some(rm) = self.remote.as_mut() {
                        rm.error = e;
                    }
                }
            }
        }
        self.send_input(ui);
    }

    /// wait for the next frame of the view
    fn next_frame(&mut self, ui: &mut Ui, mut live: Live) {
        self.remote_next = Some(ui.spawn(spawn_blocking(move || {
            // (the surface is the picture of that very frame: a click is mapped with both)
            let (frame, sf) = live.next(5, |f, w, h, px| f.error.is_empty().then(|| surface_from(w, h, px)))?.unzip();
            Ok((live, frame, sf.flatten()))
        })));
    }

    fn stop_live(&mut self, ui: &mut Ui, live: Live) {
        self.remote_stops.push(ui.spawn(spawn_blocking(move || {
            live.stop();
            Ok(())
        })));
    }

    /// send what waits of the mouse and keyboard, when no order is on its way
    fn send_input(&mut self, ui: &mut Ui) {
        if self.remote_send.is_some() {
            return;
        }
        let Some(rm) = self.remote.as_mut().filter(|r| !r.queue.is_empty() || r.want_screen.is_some()) else { return };
        if self.demo {
            let events = core::mem::take(&mut rm.queue);
            rm.clip_demo(ui, &events);
            if let Some(n) = rm.want_screen.take() {
                rm.frame.screen = n;
            }
            return;
        }
        let Some(orders) = rm.orders.take() else { return };
        let events = core::mem::take(&mut rm.queue);
        let screen = rm.want_screen.take();
        self.remote_send = Some(ui.spawn(spawn_blocking(move || {
            if let Some(n) = screen {
                orders.set_screen(n);
            }
            let error = orders.send(&events).err().unwrap_or_default();
            Ok((orders, error))
        })));
    }
}

/// a key of the main machine's keyboard -> its name for the worker (proto::KEYS, a letter, a
/// digit), and whether it types a character by itself (it comes as text then)
fn key_name(vk: u32) -> Option<(String, bool)> {
    let s = |n: &str| Some((String::from(n), false));
    match vk {
        0x41..=0x5A => Some((String::from((vk as u8 + 32) as char), true)),
        0x30..=0x39 => Some((String::from(vk as u8 as char), true)),
        VK_SPACE => Some((String::from("space"), true)),
        VK_F1..=VK_F12 => Some((format!("f{}", vk - VK_F1 + 1), false)),
        VK_RETURN => s("enter"),
        VK_TAB => s("tab"),
        VK_ESCAPE => s("escape"),
        VK_BACK => s("backspace"),
        VK_DELETE => s("delete"),
        VK_INSERT => s("insert"),
        VK_UP => s("up"),
        VK_DOWN => s("down"),
        VK_LEFT => s("left"),
        VK_RIGHT => s("right"),
        VK_HOME => s("home"),
        VK_END => s("end"),
        VK_PRIOR => s("pageup"),
        VK_NEXT => s("pagedown"),
        VK_APPS => s("menu"),
        _ => None,
    }
}

/// what people read for a key and its modifiers: "Strg+S", "Enter"
fn key_text(key: &str, mods: &[String]) -> String {
    let mut parts: Vec<String> = mods
        .iter()
        .map(|m| match m.as_str() {
            "ctrl" => String::from(t("Strg")),
            "shift" => String::from(t("Umschalt")),
            "alt" => String::from("Alt"),
            _ => String::from(t("Windows-Taste")),
        })
        .collect();
    let mut k = String::from(key);
    if let Some(c) = k.get_mut(0..1) {
        c.make_ascii_uppercase();
    }
    parts.push(k);
    parts.join("+")
}

/// The window of the live view, when one is open.
pub fn window(g: &mut Gui, ui: &mut Ui) {
    let Some(r) = g.remote.as_mut() else { return };
    let (open, rect) = (r.open.clone(), r.rect.clone());
    let title = tf("Fernsteuerung: {}", &[&r.worker.name]);
    let busy = g.remote_open.is_some();
    let mut reconnect = false;
    let mut dropped: Vec<String> = Vec::new();
    if ui.window_begin(id::REMOTE, &title, Some(&open), WF_APP | WF_RESIZABLE, Some(&rect)) {
        ui.titlebar_begin(&title, IC_POINTER);
        ui.titlebar_end();
        ui.next_size(-1, -1);
        ui.box_begin(0, BOX_V, 0);
        // what the view is doing
        ui.box_begin(0, BOX_H | BOX_XCENTER | pad(8), 8);
        let state = if !r.live && busy {
            tf("Verbinde mit „{}“ …", &[&r.worker.name])
        } else if !r.live {
            String::from(t("Nicht verbunden"))
        } else if r.control {
            tf("Live · Klicks, Mausrad und Tastatur gehen an „{}“", &[&r.worker.name])
        } else {
            String::from(t("Live · nur ansehen"))
        };
        ui.next_size(-1, 0);
        ui.text(TS_BODY | TX_ELLIPSIS, &state);
        if !r.last.is_empty() {
            ui.text(TS_CAPTION | TX_SECONDARY, &tf("Zuletzt: {}", &[&r.last]));
        }
        if r.frame.width > 0 {
            ui.text(TS_CAPTION | TX_SECONDARY, &tf("{} × {} Pixel", &[&format!("{}", r.frame.width), &format!("{}", r.frame.height)]));
        }
        if let Some(rate) = r.rate() {
            let shown = if rate >= 3.0 { format!("{}", (rate + 0.5) as u32) } else { format!("{:.1}", rate) };
            ui.text(TS_CAPTION | TX_SECONDARY, &tf("{} Bilder/s", &[&shown]));
        }
        // the screens, where the machine has several
        if r.live && r.frame.screens.len() > 1 {
            if r.all_screens {
                ui.next_flags(ST_COMPACT | if r.frame.screen == 0 { ST_CHECKED } else { 0 });
                if ui.button(id::REMOTE + 50, t("Alle")) & EV_ACT != 0 && r.frame.screen != 0 {
                    r.want_screen = Some(0);
                }
                ui.tooltip(t("Alle Bildschirme zusammen zeigen."));
            }
            for (i, s) in r.frame.screens.clone().iter().enumerate().take(9) {
                let n = i as u32 + 1;
                ui.next_flags(ST_COMPACT | if r.frame.screen == n { ST_CHECKED } else { 0 });
                if ui.button(id::REMOTE + 51 + i as u32, &format!("{}", n)) & EV_ACT != 0 && r.frame.screen != n {
                    r.want_screen = Some(n);
                }
                let mut about = tf("Bildschirm {}: {} × {}", &[&format!("{}", n), &format!("{}", s.width), &format!("{}", s.height)]);
                if !s.name.is_empty() {
                    about = format!("{} ({})", about, s.name);
                }
                if s.primary {
                    about = format!("{} · {}", about, t("Hauptbildschirm"));
                }
                ui.tooltip(&about);
            }
        }
        if r.surface.is_some() {
            ui.next_flags(ST_COMPACT | if r.view.fit { ST_DISABLED } else { 0 });
            ui.next_icon(IC_FULL_SCREEN);
            if ui.button(id::REMOTE + 6, t("Ganz")) & EV_ACT != 0 {
                r.view.set_fit();
            }
            ui.tooltip(t("Den ganzen Bildschirm zeigen. Strg + Mausrad vergrößert hier, ohne dass es dort ankommt."));
            ui.next_flags(ST_COMPACT);
            if ui.button(id::REMOTE + 7, "100 %") & EV_ACT != 0 {
                r.view.set_actual();
            }
            ui.tooltip(t("In seinen eigenen Pixeln: die Leisten am Rand verschieben das Bild."));
        }
        if !r.live && !busy {
            ui.next_flags(ST_COMPACT);
            ui.next_icon(IC_REFRESH);
            if ui.button(id::REMOTE + 1, t("Neu verbinden")) & EV_ACT != 0 {
                reconnect = true;
            }
        }
        ui.box_end();
        if !r.error.is_empty() {
            ui.infobar(id::REMOTE + 3, IB_ERROR, if r.live { t("Kein Bild") } else { t("Keine Verbindung") }, &r.error.clone());
        } else if !r.frame.input_error.is_empty() {
            ui.infobar(id::REMOTE + 4, IB_WARNING, t("Maus und Tastatur kamen nicht an"), &r.frame.input_error.clone());
        } else if r.live && !r.control {
            ui.infobar(id::REMOTE + 5, IB_INFO, t("Nur ansehen"), t("Wer an diesem Gerät sitzt, hat Maus und Tastatur für das Hauptgerät ausgeschaltet."));
        }
        if r.live && r.control {
            r.clip_bar(ui);
            keyboard_row(ui, r);
        }
        // the screen, and over it what takes the mouse and keyboard
        match r.surface.clone() {
            Some(sf) => {
                ui.next_size(-1, -1);
                ui.image_view(id::REMOTE + 10, &mut r.view, ViewImage::Bitmap(&sf, r.ver), IV_NO_GRID);
                let full = ui.last_rect();
                let mut area = full;
                // (the view's scroll bars, where the picture is larger than the view, stay its own)
                let bar = ui.dp(16);
                let z = r.view.zoom;
                if !r.view.fit && sf.h as f64 * z > area[3] as f64 {
                    area[2] = (area[2] - bar).max(1);
                }
                if !r.view.fit && sf.w as f64 * z > area[2] as f64 {
                    area[3] = (area[3] - bar).max(1);
                }
                ui.next_rect_px(area[0], area[1], area[2], area[3]);
                ui.next_flags(HB_KEYS | HB_CURSOR_SET | CUR_ARROW << HB_CURSOR_SHIFT);
                ui.canvas_label(&tf("Bildschirm von „{}“", &[&r.worker.name]));
                let inp = ui.canvas(id::REMOTE + 11, None, 0, 0);
                let (ev, x, y, pressed, released, held, mut wx, mut wy, mods) = (inp.ev, inp.x, inp.y, inp.pressed, inp.released, inp.btn, inp.wheel_x, inp.wheel_y, inp.mods);
                // (files dropped on the picture go to the folder the device shares)
                if ui.drop_target(id::REMOTE + 12, DT_FILES) & DS_DROP != 0 {
                    dropped = ui.drop_list().to_vec();
                }
                if !r.focused {
                    r.focused = true;
                    ui.focus_quiet(id::REMOTE + 11);
                }
                // Ctrl + wheel: larger or smaller here, about the pointer (the worker gets nothing)
                if mods & MOD_CTRL != 0 && wy != 0 {
                    zoom_at(&mut r.view, rt::x87::pow(1.25, wy as f64 / 120.0), x as f64 + 0.5 - full[2] as f64 * 0.5, y as f64 + 0.5 - full[3] as f64 * 0.5);
                    (wx, wy) = (0, 0);
                    ui.repass();
                }
                // (the line of text has the keyboard: something may be copied out of it)
                r.clip_here(ui.window_state(id::REMOTE) & UWS_ACTIVE != 0 && ui.focused() != id::REMOTE + 30);
                if r.control && r.live {
                    take_input(ui, r, &sf, full, ev, x, y, pressed, released, held, wx, wy);
                    if core::mem::take(&mut r.pushed) {
                        ui.repass();
                    }
                }
            }
            None => {
                ui.next_size(-1, -1);
                ui.box_begin(0, BOX_V | BOX_CENTER | BOX_XCENTER, 8);
                if busy || r.live {
                    ui.spinner(id::REMOTE + 2, 24);
                    ui.text(TS_BODY | TX_SECONDARY, t("Das Gerät schickt seinen Bildschirm …"));
                }
                ui.box_end();
            }
        }
        ui.box_end();
    }
    ui.window_end();
    let w = r.worker.clone();
    if !dropped.is_empty() {
        g.send_files(ui, &w, dropped, "");
    }
    if reconnect {
        g.open_remote(ui, &w);
    }
}

/// The keyboard row: a line of text typed here and sent as a whole (with Enter after it, as a
/// command in a terminal wants it), and the keys a terminal needs most.
fn keyboard_row(ui: &mut Ui, r: &mut Remote) {
    ui.box_begin(0, BOX_H | BOX_XCENTER | pad(8), 6);
    ui.next_size(-1, 0);
    let ev = ui.textbox(id::REMOTE + 30, Some(&tf("Text für „{}“ – Enter schickt ihn ab", &[&r.worker.name])), &mut r.line, (proto::INPUT_TEXT_MAX * 4) as u32);
    // (Enter in the line sends it: the box keeps the keyboard then -- Esc and a click elsewhere
    // take it away)
    let mut send = ev & EV_COMMIT != 0 && ui.focused() == id::REMOTE + 30;
    // (a line longer than a worker takes is not cut short: it stays here, and says so)
    let text: String = r.line.chars().filter(|c| *c >= ' ' && *c != '\u{7f}').collect();
    let long = text.chars().count() > proto::INPUT_TEXT_MAX;
    ui.checkbox(id::REMOTE + 31, t("mit Enter"), &mut r.with_enter);
    ui.tooltip(t("Nach dem Text die Eingabetaste drücken – so führt ein Terminal den Befehl aus."));
    ui.next_flags(ST_COMPACT | if text.is_empty() || long { ST_DISABLED } else { 0 });
    ui.next_icon(IC_FORWARD);
    if ui.button(id::REMOTE + 32, t("Senden")) & EV_ACT != 0 {
        send = true;
    }
    if send && !text.is_empty() && !long {
        let shown: String = text.chars().take(24).collect();
        let said = tf("Text „{}“", &[&shown]);
        let queued = r.push(Input { kind: String::from("text"), text, ..Input::default() }, said.clone());
        if queued && r.with_enter != 0 {
            r.push(Input { kind: String::from("key"), key: String::from("enter"), ..Input::default() }, format!("{} + Enter", said));
        }
        if queued {
            r.line.clear();
        }
    }
    for (i, &(label, key, mods)) in KEY_ROW.iter().enumerate() {
        ui.next_flags(ST_COMPACT | ST_SUBTLE);
        if ui.button(id::REMOTE + 33 + i as u32, t(label)) & EV_ACT != 0 {
            let names: Vec<String> = mods.iter().map(|m| String::from(*m)).collect();
            let said = key_text(key, &names);
            r.push(Input { kind: String::from("key"), key: String::from(key), mods: names, ..Input::default() }, said);
        }
    }
    r.clip_buttons(ui);
    ui.box_end();
    if long {
        let max = format!("{}", proto::INPUT_TEXT_MAX);
        ui.infobar(id::REMOTE + 45, IB_WARNING, t("Der Text ist zu lang"), &tf("Ein Gerät nimmt höchstens {} Zeichen auf einmal: bitte kürzen oder in Teilen schicken.", &[&max]));
    }
}

/// Zoom the view by `f` about the point `dx`, `dy` px from its centre: what lies under the
/// pointer stays there.
fn zoom_at(v: &mut ImageViewState, f: f64, dx: f64, dy: f64) {
    let z0 = v.zoom;
    if !(z0 > 0.0 && f > 0.0) {
        return;
    }
    let (px, py) = (v.cx + dx / z0, v.cy + dy / z0);
    let z1 = (z0 * f).clamp(0.01, 64.0);
    v.fit = false;
    v.zoom = z1;
    v.cx = px - dx / z1;
    v.cy = py - dy / z1;
}

/// what the mouse and keyboard did over the picture -> steps for the worker (`area`: the
/// view's rectangle, px)
#[allow(clippy::too_many_arguments)]
fn take_input(ui: &mut Ui, r: &mut Remote, sf: &gfx::Surface, area: [i32; 4], ev: u32, x: i32, y: i32, pressed: u32, released: u32, held: u32, wx: i32, wy: i32) {
    let (w, h) = (sf.w.max(1), sf.h.max(1));
    // the view's pixel -> the picture's (the view shows it whole, centred: ImageViewState)
    let z = if r.view.zoom > 0.0 { r.view.zoom } else { 1.0 };
    let px = (r.view.cx + (x as f64 + 0.5 - area[2] as f64 * 0.5) / z) as i32;
    let py = (r.view.cy + (y as f64 + 0.5 - area[3] as f64 * 0.5) / z) as i32;
    let inside = (0..w).contains(&px) && (0..h).contains(&py);
    // (the screen the picture shows, and the layout of the screens it was taken with: the worker
    // maps the place with that picture, also when it shows another one by then -- or passes it
    // over when the screens changed meanwhile)
    let (screen, layout) = (r.frame.screen, r.frame.layout);
    let at = |kind: &str| Input { kind: String::from(kind), x: px.clamp(0, w - 1), y: py.clamp(0, h - 1), w: w as u32, h: h as u32, screen, layout, ..Input::default() };
    // (the window's clock: a script's virtual one in a test)
    let t_now = ui.now() as u64;
    for (bit, button, name) in [(1u32 << BTN_LEFT, "left", t("Klick")), (1 << BTN_RIGHT, "right", t("Rechtsklick")), (1 << BTN_MIDDLE, "middle", t("Mittelklick"))] {
        if pressed & bit != 0 && inside {
            let (pt, ox, oy, ob, oc) = &r.press;
            let count = if t_now - pt < DOUBLE_MS && ob == button && (px - ox).abs() <= DOUBLE_PX && (py - oy).abs() <= DOUBLE_PX { (oc + 1).min(3) } else { 1 };
            r.press = (t_now, px, py, String::from(button), count);
            r.drag = (t_now, px, py);
            let (sx, sy) = (format!("{}", px), format!("{}", py));
            let said = match count {
                2 => tf("Doppelklick bei {}, {}", &[&sx, &sy]),
                3 => tf("Dreifachklick bei {}, {}", &[&sx, &sy]),
                _ => tf("{} bei {}, {}", &[name, &sx, &sy]),
            };
            // (held there only when the press goes: its release follows then)
            if r.push(Input { button: String::from(button), count, ..at("down") }, said) {
                r.down |= bit;
            }
        }
        if released & bit != 0 && r.down & bit != 0 {
            r.down &= !bit;
            let count = if r.press.3 == button { r.press.4 } else { 1 };
            r.push(Input { button: String::from(button), count, ..at("up") }, r.last.clone());
        }
    }
    // a drag: where the pointer is, now and then
    // -- and without one, while the picture has the keyboard: menus and buttons there show
    // what lies under the pointer (a worker before 0.1.14 stops for every step: not there)
    let over = r.frame.fluid && inside && r.down == 0 && held == 0 && ev & EV_FOCUS != 0;
    if (held & r.down != 0 || over) && (px, py) != (r.drag.1, r.drag.2) && t_now - r.drag.0 >= DRAG_MS {
        r.drag = (t_now, px, py);
        r.push(at("move"), r.last.clone());
    }
    if (wx != 0 || wy != 0) && inside {
        let said = tf("Mausrad bei {}, {}", &[&format!("{}", px), &format!("{}", py)]);
        r.push(Input { dx: wx, dy: wy, ..at("wheel") }, said);
    }
    // the keys: while the picture has the keyboard
    if ev & EV_FOCUS != 0 {
        loop {
            let k = ui.key_take();
            if k == 0 {
                break;
            }
            let (vk, mods) = (k & 0xFFFF, k >> 16);
            let Some((key, types)) = key_name(vk) else { continue };
            // (AltGr makes characters: they come as text)
            let command = mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) != 0 && mods & MOD_ALTGR == 0;
            if types && !command {
                continue;
            }
            let mut names = Vec::new();
            for (m, n) in [(MOD_CTRL, "ctrl"), (MOD_SHIFT, "shift"), (MOD_ALT, "alt"), (MOD_SUPER, "super")] {
                if mods & m != 0 && mods & MOD_ALTGR == 0 {
                    names.push(String::from(n));
                }
            }
            let said = key_text(&key, &names);
            if !r.clip_keys(ui, vk, mods, &key, &names, &said) {
                r.push(Input { kind: String::from("key"), key, mods: names, ..Input::default() }, said);
            }
        }
        let text: String = ui.text_take(1024).into_iter().filter_map(char::from_u32).filter(|c| *c >= ' ' && *c != '\u{7f}').collect();
        if !text.is_empty() {
            if t_now.saturating_sub(r.typed.0) > TYPED_MS {
                r.typed.1.clear();
            }
            r.typed = (t_now, format!("{}{}", r.typed.1, text));
            let n = r.typed.1.chars().count();
            let shown: String = r.typed.1.chars().skip(n.saturating_sub(24)).collect();
            let said = tf("Text „{}“", &[&shown]);
            r.push(Input { kind: String::from("text"), text, ..Input::default() }, said);
        }
    }
}
