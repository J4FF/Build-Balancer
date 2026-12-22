// vt -- the screen of a terminal: what the bytes a machine sends make of it (term.rs shows it)
//
//   Vt::new(cols, rows)
//   vt.feed(bytes)            what the machine wrote, in pieces of any size
//   vt.line(n)                a line: 0 is the oldest kept, lines() - rows() the first of the screen
//   vt.cursor()               where the cursor is, and whether it shows
//   vt.resize(cols, rows)
//   vt.answers()              what the terminal has to say back (a program asked where the
//                             cursor is)
//   vt.key(key, mods), vt.mouse(..), vt.paste(text)   what goes to the machine for a key, the
//                             mouse, a pasted text: that depends on what the program there set
//   vt.text(from, to)         the text between two places, for the clipboard
//
// The part of xterm that the programs of a terminal use (top, htop, less, nano, vim, tmux,
// apt's progress bar, what ConPTY makes of a Windows console): a grid of cells with cursor
// addressing, 16, 256 and true colours, scroll regions, the alternate screen, insert and
// delete, tab stops, DEC line drawing, bracketed paste, mouse reports, titles.  Not in it, on
// purpose: anything that gives a program there a hold on this machine -- setting the clipboard
// (OSC 52), reading the title back.  Lines do not flow anew when the width changes.
//
// This file knows nothing of the window, so it can be checked by feeding it bytes.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// lines kept above the screen
const HISTORY_MAX: usize = 5000;
/// numbers in one sequence
const PARAMS_MAX: usize = 32;
/// the longest title
const TITLE_MAX: usize = 200;

pub const BOLD: u16 = 1;
pub const DIM: u16 = 2;
pub const ITALIC: u16 = 4;
pub const UNDER: u16 = 8;
pub const REVERSE: u16 = 16;
pub const HIDDEN: u16 = 32;
pub const STRIKE: u16 = 64;
/// a character of two cells: this one, and the one behind it, which holds nothing
pub const WIDE: u16 = 128;
pub const SPACER: u16 = 256;

/// a colour of a cell: the terminal's own (DEFAULT), one of the 256 (INDEX | n) or one of its
/// own (RGB | rrggbb)
pub const DEFAULT: u32 = 0;
pub const INDEX: u32 = 1 << 24;
pub const RGB: u32 = 2 << 24;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Cell {
    pub ch: char,
    /// an accent on it ('\0': none)
    pub mark: char,
    pub fg: u32,
    pub bg: u32,
    pub flags: u16,
}

const BLANK: Cell = Cell { ch: ' ', mark: '\0', fg: DEFAULT, bg: DEFAULT, flags: 0 };

#[derive(Clone, Default)]
pub struct Line {
    pub cells: Vec<Cell>,
    /// it goes on in the next one: the text was longer than the screen is wide
    pub wraps: bool,
}

/// a key that types no character by itself
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Key {
    Up,
    Down,
    Right,
    Left,
    Home,
    End,
    Insert,
    Delete,
    PageUp,
    PageDown,
    F(u8),
    Enter,
    Tab,
    Backspace,
    Escape,
    /// a letter, a digit or a sign held with Ctrl or Alt
    Char(char),
}

pub const SHIFT: u8 = 1;
pub const ALT: u8 = 2;
pub const CTRL: u8 = 4;

/// what the mouse did
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mouse {
    /// 0 left, 1 middle, 2 right
    Down(u8),
    Up(u8),
    /// moved, with this button held
    Drag(u8),
    WheelUp,
    WheelDown,
}

/// the cursor and what is written next, as ESC 7 keeps it
#[derive(Clone, Copy)]
struct Pen {
    x: usize,
    y: usize,
    /// the last column was written: the next character goes to the next line
    full: bool,
    cell: Cell,
    origin: bool,
    /// which of the two sets is used, and which of them draw lines
    shift: usize,
    drawing: [bool; 2],
}

const PEN: Pen = Pen { x: 0, y: 0, full: false, cell: BLANK, origin: false, shift: 0, drawing: [false; 2] };

#[derive(Clone, Copy, PartialEq)]
enum State {
    Ground,
    Escape,
    /// ESC and a sign that takes one more character
    Charset(u8),
    Csi,
    /// a title and the like, until BEL or ESC \
    Osc,
    /// another string nobody here reads
    Text,
}

pub struct Vt {
    cols: usize,
    rows: usize,
    screen: Vec<Line>,
    history: VecDeque<Line>,
    /// lines that were dropped from the history: the number of the oldest kept
    dropped: u64,
    pen: Pen,
    saved: Pen,
    /// the main screen while a program shows its own: its lines, its cursor
    main: Option<(Vec<Line>, Pen)>,
    /// the lines that scroll: first and last
    top: usize,
    bottom: usize,
    tabs: Vec<bool>,
    insert: bool,
    wrap: bool,
    shown: bool,
    app_keys: bool,
    bracketed: bool,
    /// the mouse goes to the program: 1000 presses, 1002 with drags (1003 as that); in the form
    /// without limits (1006); the wheel moves the cursor on its own screen (1007)
    mouse: u32,
    mouse_sgr: bool,
    wheel_keys: bool,
    title: String,
    answers: Vec<u8>,
    last: char,
    state: State,
    /// the numbers of a sequence (a sub-number after ":" is marked), and its signs
    params: Vec<(u32, bool)>,
    private: u8,
    sign: u8,
    string: Vec<u8>,
    /// ESC came inside a string: "\" ends it
    string_esc: bool,
    /// a character of UTF-8 that is not complete: its bits, how many bytes are missing, the
    /// smallest value of that length
    utf: (u32, u8, u32),
}

/// characters of two cells (Unicode's East Asian Wide and Fullwidth, and pictures)
const WIDE_CHARS: &[(u32, u32)] = &[
    (0x1100, 0x115F), (0x231A, 0x231B), (0x2329, 0x232A), (0x23E9, 0x23EC), (0x23F0, 0x23F0), (0x23F3, 0x23F3), (0x25FD, 0x25FE), (0x2614, 0x2615), (0x2648, 0x2653),
    (0x267F, 0x267F), (0x2693, 0x2693), (0x26A1, 0x26A1), (0x26AA, 0x26AB), (0x26BD, 0x26BE), (0x26C4, 0x26C5), (0x26CE, 0x26CE), (0x26D4, 0x26D4), (0x26EA, 0x26EA),
    (0x26F2, 0x26F3), (0x26F5, 0x26F5), (0x26FA, 0x26FA), (0x26FD, 0x26FD), (0x2705, 0x2705), (0x270A, 0x270B), (0x2728, 0x2728), (0x274C, 0x274C), (0x274E, 0x274E),
    (0x2753, 0x2755), (0x2757, 0x2757), (0x2795, 0x2797), (0x27B0, 0x27B0), (0x27BF, 0x27BF), (0x2B1B, 0x2B1C), (0x2B50, 0x2B50), (0x2B55, 0x2B55), (0x2E80, 0x303E),
    (0x3041, 0x33FF), (0x3400, 0x4DBF), (0x4E00, 0xA4CF), (0xA960, 0xA97F), (0xAC00, 0xD7A3), (0xF900, 0xFAFF), (0xFE10, 0xFE19), (0xFE30, 0xFE6F), (0xFF00, 0xFF60),
    (0xFFE0, 0xFFE6), (0x16FE0, 0x18DFF), (0x1B000, 0x1B2FF), (0x1F004, 0x1F004), (0x1F0CF, 0x1F0CF), (0x1F18E, 0x1F18E), (0x1F191, 0x1F19A), (0x1F200, 0x1F320),
    (0x1F32D, 0x1F335), (0x1F337, 0x1F37C), (0x1F37E, 0x1F393), (0x1F3A0, 0x1F3CA), (0x1F3CF, 0x1F3D3), (0x1F3E0, 0x1F3F0), (0x1F3F4, 0x1F3F4), (0x1F3F8, 0x1F43E),
    (0x1F440, 0x1F440), (0x1F442, 0x1F4FC), (0x1F4FF, 0x1F53D), (0x1F54B, 0x1F54E), (0x1F550, 0x1F567), (0x1F57A, 0x1F57A), (0x1F595, 0x1F596), (0x1F5A4, 0x1F5A4),
    (0x1F5FB, 0x1F64F), (0x1F680, 0x1F6C5), (0x1F6CC, 0x1F6CC), (0x1F6D0, 0x1F6D2), (0x1F6D5, 0x1F6D7), (0x1F6DC, 0x1F6DF), (0x1F6EB, 0x1F6EC), (0x1F6F4, 0x1F6FC),
    (0x1F7E0, 0x1F7EB), (0x1F7F0, 0x1F7F0), (0x1F90C, 0x1F93A), (0x1F93C, 0x1F945), (0x1F947, 0x1F9FF), (0x1FA70, 0x1FAFF), (0x20000, 0x3FFFD),
];

/// characters that go onto the one before: accents, joiners, how a picture is to be drawn
const MARKS: &[(u32, u32)] = &[
    (0x0300, 0x036F), (0x0483, 0x0489), (0x0591, 0x05BD), (0x05BF, 0x05BF), (0x05C1, 0x05C2), (0x05C4, 0x05C5), (0x0610, 0x061A), (0x064B, 0x065F), (0x0670, 0x0670),
    (0x06D6, 0x06DC), (0x06DF, 0x06E4), (0x06E7, 0x06E8), (0x06EA, 0x06ED), (0x0900, 0x0902), (0x093C, 0x093C), (0x0941, 0x0948), (0x094D, 0x094D), (0x0E31, 0x0E31),
    (0x0E34, 0x0E3A), (0x0E47, 0x0E4E), (0x1AB0, 0x1AFF), (0x1DC0, 0x1DFF), (0x200B, 0x200F), (0x202A, 0x202E), (0x2060, 0x2064), (0x20D0, 0x20F0), (0x302A, 0x302D),
    (0x3099, 0x309A), (0xFE00, 0xFE0F), (0xFE20, 0xFE2F), (0xFEFF, 0xFEFF), (0x1F3FB, 0x1F3FF), (0xE0001, 0xE01EF),
];

fn within(table: &[(u32, u32)], c: u32) -> bool {
    table.binary_search_by(|r| if r.1 < c { core::cmp::Ordering::Less } else if r.0 > c { core::cmp::Ordering::Greater } else { core::cmp::Ordering::Equal }).is_ok()
}

/// how many cells a character takes: 0, 1 or 2
fn width(c: char) -> usize {
    let c = c as u32;
    if c < 0x300 {
        1
    } else if within(MARKS, c) {
        0
    } else {
        1 + within(WIDE_CHARS, c) as usize
    }
}

/// DEC's line drawing: what stands for the letters from "`" to "~"
const DRAWING: [char; 31] = ['◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└', '┼', '⎺', '⎻', '─', '⎼', '⎽', '├', '┤', '┴', '┬', '│', '≤', '≥', 'π', '≠', '£', '·'];

fn default_tabs(from: usize, cols: usize) -> impl Iterator<Item = bool> {
    (from..cols).map(|x| x % 8 == 0)
}

impl Vt {
    pub fn new(cols: usize, rows: usize) -> Vt {
        let (cols, rows) = (cols.clamp(1, 1000), rows.clamp(1, 1000));
        let mut vt = Vt {
            cols,
            rows,
            screen: Vec::new(),
            history: VecDeque::new(),
            dropped: 0,
            pen: PEN,
            saved: PEN,
            main: None,
            top: 0,
            bottom: rows - 1,
            tabs: default_tabs(0, cols).collect(),
            insert: false,
            wrap: true,
            shown: true,
            app_keys: false,
            bracketed: false,
            mouse: 0,
            mouse_sgr: false,
            wheel_keys: false,
            title: String::new(),
            answers: Vec::new(),
            last: ' ',
            state: State::Ground,
            params: Vec::new(),
            private: 0,
            sign: 0,
            string: Vec::new(),
            string_esc: false,
            utf: (0, 0, 0),
        };
        vt.screen = (0..rows).map(|_| vt.blank_line()).collect();
        vt
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    /// all lines: those above the screen, and the screen
    pub fn lines(&self) -> usize {
        self.above() + self.rows
    }

    /// the lines above the screen (a program's own screen has none)
    fn above(&self) -> usize {
        if self.main.is_some() { 0 } else { self.history.len() }
    }

    pub fn line(&self, n: usize) -> &Line {
        let above = self.above();
        if n < above { &self.history[n] } else { &self.screen[(n - above).min(self.rows - 1)] }
    }

    /// how many lines were dropped at the top: a line keeps its number plus this
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// column, row of the screen, shown
    pub fn cursor(&self) -> (usize, usize, bool) {
        (self.pen.x.min(self.cols - 1), self.pen.y, self.shown)
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// a program shows a screen of its own (vim, less, htop)
    pub fn own_screen(&self) -> bool {
        self.main.is_some()
    }

    /// the program takes the mouse
    pub fn takes_mouse(&self) -> bool {
        self.mouse != 0
    }

    /// the wheel stands for the arrow keys
    pub fn wheel_is_keys(&self) -> bool {
        self.mouse == 0 && (self.wheel_keys || self.main.is_some())
    }

    pub fn answers(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.answers)
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.clamp(1, 1000), rows.clamp(1, 1000));
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        let blank = Line { cells: alloc::vec![BLANK; cols], wraps: false };
        // Fewer rows: the empty ones below the cursor go first, then the first ones go up.
        let fit = |lines: &mut Vec<Line>, pen: &mut Pen, history: Option<&mut VecDeque<Line>>| {
            let spare = lines.len().saturating_sub(pen.y + 1);
            lines.truncate(lines.len() - spare.min(lines.len().saturating_sub(rows)));
            let up = lines.len().saturating_sub(rows);
            let gone: Vec<Line> = lines.drain(..up).collect();
            if let Some(h) = history {
                h.extend(gone);
            }
            pen.y = pen.y.saturating_sub(up).min(rows - 1);
            pen.x = pen.x.min(cols - 1);
            pen.full = false;
            lines.resize(rows, blank.clone());
            for l in lines {
                // (what is cut off stays there until the line is written: wider again, it shows)
                if l.cells.len() < cols {
                    l.cells.resize(cols, BLANK);
                }
            }
        };
        match &mut self.main {
            Some((lines, pen)) => {
                fit(lines, pen, Some(&mut self.history));
                fit(&mut self.screen, &mut self.pen, None);
            }
            None => fit(&mut self.screen, &mut self.pen, Some(&mut self.history)),
        }
        self.saved.x = self.saved.x.min(cols - 1);
        self.saved.y = self.saved.y.min(rows - 1);
        if cols > self.tabs.len() {
            self.tabs.extend(default_tabs(self.tabs.len(), cols));
        }
        (self.cols, self.rows) = (cols, rows);
        (self.top, self.bottom) = (0, rows - 1);
        self.trim();
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.byte(b);
        }
    }

    fn byte(&mut self, b: u8) {
        if matches!(self.state, State::Osc | State::Text) {
            return self.string_byte(b);
        }
        // a character of several bytes
        if self.utf.1 > 0 {
            if b & 0xC0 == 0x80 {
                self.utf.0 = self.utf.0 << 6 | (b & 0x3F) as u32;
                self.utf.1 -= 1;
                if self.utf.1 == 0 {
                    let c = char::from_u32(self.utf.0).filter(|c| *c as u32 >= self.utf.2).unwrap_or('\u{FFFD}');
                    self.put(c);
                }
                return;
            }
            self.utf.1 = 0;
            self.put('\u{FFFD}');
        }
        match b {
            0x1B => {
                self.state = State::Escape;
                return;
            }
            // (they count also in the middle of a sequence)
            0x07..=0x0F => return self.control(b),
            0x18 | 0x1A => {
                self.state = State::Ground;
                return;
            }
            0..=0x1F | 0x7F => return,
            _ => {}
        }
        match self.state {
            State::Ground => match b {
                0x20..=0x7E => self.put(b as char),
                0xC2..=0xDF => self.utf = (b as u32 & 0x1F, 1, 0x80),
                0xE0..=0xEF => self.utf = (b as u32 & 0x0F, 2, 0x800),
                0xF0..=0xF4 => self.utf = (b as u32 & 0x07, 3, 0x1_0000),
                _ => self.put('\u{FFFD}'),
            },
            State::Escape => self.escape(b),
            State::Charset(which) => {
                match which {
                    b'(' | b')' => self.pen.drawing[(which == b')') as usize] = b == b'0',
                    b'#' if b == b'8' => {
                        let cell = Cell { ch: 'E', ..BLANK };
                        self.screen.iter_mut().for_each(|l| l.cells.fill(cell));
                    }
                    _ => {}
                }
                self.state = State::Ground;
            }
            State::Csi => match b {
                b'0'..=b'9' => {
                    if let Some(p) = self.params.last_mut() {
                        p.0 = (p.0 * 10 + (b - b'0') as u32).min(65535);
                    }
                }
                b';' | b':' => {
                    if self.params.len() < PARAMS_MAX {
                        self.params.push((0, b == b':'));
                    }
                }
                b'<'..=b'?' => self.private = b,
                0x20..=0x2F => self.sign = b,
                0x40..=0x7E => {
                    self.state = State::Ground;
                    self.csi(b);
                }
                _ => self.state = State::Ground,
            },
            State::Osc | State::Text => {}
        }
    }

    fn string_byte(&mut self, b: u8) {
        let esc = core::mem::replace(&mut self.string_esc, b == 0x1B);
        if b == 0x07 || b == 0x18 || b == 0x1A || esc {
            if self.state == State::Osc && b != 0x18 && b != 0x1A {
                self.title_from();
            }
            self.state = State::Ground;
            self.string.clear();
            self.string_esc = false;
            // (ESC and something else than "\": a sequence that begins)
            if esc && b != b'\\' && b != 0x07 {
                self.state = State::Escape;
                self.byte(b);
            }
        } else if b != 0x1B && self.state == State::Osc && self.string.len() < 4 * TITLE_MAX {
            self.string.push(b);
        }
    }

    /// OSC 0 and 2: the title of the window
    fn title_from(&mut self) {
        let text = String::from_utf8_lossy(&self.string);
        if let Some((n, title)) = text.split_once(';')
            && matches!(n, "0" | "2")
        {
            self.title = title.chars().filter(|c| !c.is_control()).take(TITLE_MAX).collect();
        }
    }

    fn control(&mut self, b: u8) {
        match b {
            0x08 => {
                self.pen.x = self.pen.x.min(self.cols - 1).saturating_sub(1);
                self.pen.full = false;
            }
            0x09 => self.tab(1),
            0x0A..=0x0C => self.line_feed(),
            0x0D => {
                self.pen.x = 0;
                self.pen.full = false;
            }
            0x0E => self.pen.shift = 1,
            0x0F => self.pen.shift = 0,
            _ => {}
        }
    }

    fn escape(&mut self, b: u8) {
        self.state = State::Ground;
        match b {
            b'[' => {
                self.state = State::Csi;
                self.params.clear();
                self.params.push((0, false));
                (self.private, self.sign) = (0, 0);
            }
            b']' => self.state = State::Osc,
            b'P' | b'X' | b'^' | b'_' => self.state = State::Text,
            0x20..=0x2F => self.state = State::Charset(b),
            b'7' => self.saved = self.pen,
            b'8' => self.pen = self.saved,
            b'D' => self.line_feed(),
            b'E' => {
                self.pen.x = 0;
                self.line_feed();
            }
            b'H' => {
                let x = self.pen.x.min(self.cols - 1);
                self.tabs[x] = true;
            }
            b'M' => {
                self.pen.full = false;
                if self.pen.y == self.top {
                    self.scroll_down(self.top, 1);
                } else {
                    self.pen.y = self.pen.y.saturating_sub(1);
                }
            }
            b'c' => {
                let (history, dropped) = (core::mem::take(&mut self.history), self.dropped);
                *self = Vt { history, dropped, ..Vt::new(self.cols, self.rows) };
            }
            _ => {}
        }
    }

    /// a cell with nothing in it, in the colour that is set (as a program erases)
    fn blank(&self) -> Cell {
        Cell { bg: self.pen.cell.bg, ..BLANK }
    }

    fn blank_line(&self) -> Line {
        Line { cells: alloc::vec![self.blank(); self.cols], wraps: false }
    }

    /// the line the cursor is in, as wide as the screen
    fn here(&mut self) -> &mut Vec<Cell> {
        let cols = self.cols;
        let line = &mut self.screen[self.pen.y];
        line.cells.truncate(cols);
        &mut line.cells
    }

    fn put(&mut self, c: char) {
        let c = match c {
            '`'..='~' if self.pen.drawing[self.pen.shift] => DRAWING[c as usize - '`' as usize],
            _ => c,
        };
        let n = width(c).min(self.cols);
        if n == 0 {
            // onto the character before the cursor (the first of several: one is shown)
            let x = if self.pen.full { self.pen.x } else { self.pen.x.saturating_sub(1) };
            let row = &mut self.screen[self.pen.y].cells;
            let x = if row[x].flags & SPACER != 0 { x.saturating_sub(1) } else { x };
            if within(&MARKS[..1], c as u32) || (row[x].mark == '\0' && (c as u32) < 0x2000) {
                row[x].mark = c;
            }
            return;
        }
        if self.pen.full || self.pen.x + n > self.cols {
            if self.wrap {
                self.screen[self.pen.y].wraps = true;
                self.pen.x = 0;
                self.line_feed();
            } else {
                self.pen.x = self.cols - n;
            }
            self.pen.full = false;
        }
        if self.insert {
            self.insert_cells(n);
        }
        let (x, cell) = (self.pen.x, Cell { ch: c, ..self.pen.cell });
        let cols = self.cols;
        let row = self.here();
        // (half of a wide character is nothing)
        if row[x].flags & SPACER != 0 && x > 0 {
            row[x - 1] = Cell { ch: ' ', flags: row[x - 1].flags & !WIDE, ..row[x - 1] };
        }
        let end = x + n;
        if end < cols && row[end].flags & SPACER != 0 {
            row[end] = Cell { ch: ' ', flags: row[end].flags & !SPACER, ..row[end] };
        }
        row[x] = cell;
        if n == 2 {
            row[x].flags |= WIDE;
            row[x + 1] = Cell { ch: ' ', flags: cell.flags | SPACER, ..cell };
        }
        self.last = c;
        if end >= cols {
            self.pen.x = cols - 1;
            self.pen.full = true;
        } else {
            self.pen.x = end;
        }
    }

    fn line_feed(&mut self) {
        self.pen.full = false;
        if self.pen.y == self.bottom {
            self.scroll_up(self.top, 1);
        } else if self.pen.y + 1 < self.rows {
            self.pen.y += 1;
        }
    }

    /// the lines from `from` to the end of the region go up by n; what leaves the screen at its
    /// top is kept
    fn scroll_up(&mut self, from: usize, n: usize) {
        let n = n.min(self.bottom + 1 - from);
        for _ in 0..n {
            let line = self.screen.remove(from);
            if from == 0 && self.main.is_none() {
                self.history.push_back(line);
            }
            let blank = self.blank_line();
            self.screen.insert(self.bottom, blank);
        }
        self.trim();
    }

    fn scroll_down(&mut self, from: usize, n: usize) {
        for _ in 0..n.min(self.bottom + 1 - from) {
            self.screen.remove(self.bottom);
            let blank = self.blank_line();
            self.screen.insert(from, blank);
        }
    }

    fn trim(&mut self) {
        while self.history.len() > HISTORY_MAX {
            self.history.pop_front();
            self.dropped += 1;
        }
    }

    fn tab(&mut self, n: usize) {
        for _ in 0..n {
            let from = self.pen.x + 1;
            self.pen.x = (from..self.cols).find(|x| self.tabs[*x]).unwrap_or(self.cols - 1);
        }
    }

    fn insert_cells(&mut self, n: usize) {
        let (x, blank, cols) = (self.pen.x, self.blank(), self.cols);
        let row = self.here();
        for _ in 0..n.min(cols - x) {
            row.pop();
            row.insert(x, blank);
        }
    }

    /// empty the cells from..to of a line
    fn erase(&mut self, y: usize, from: usize, to: usize) {
        let (blank, cols) = (self.blank(), self.cols);
        let line = &mut self.screen[y];
        line.cells.truncate(cols);
        if to >= cols {
            line.wraps = false;
        }
        for c in from..to.min(cols) {
            line.cells[c] = blank;
        }
    }

    /// the cursor to a row and a column (from 0; counted from the region where that is set)
    fn go(&mut self, x: usize, y: usize) {
        let (first, last) = if self.pen.origin { (self.top, self.bottom) } else { (0, self.rows - 1) };
        self.pen.x = x.min(self.cols - 1);
        self.pen.y = (first + y).min(last);
        self.pen.full = false;
    }

    /// the n-th number (what is not there or 0: `default`)
    fn num(&self, n: usize, default: usize) -> usize {
        self.params.get(n).map(|p| p.0 as usize).filter(|p| *p > 0).unwrap_or(default)
    }

    fn csi(&mut self, b: u8) {
        let n = self.num(0, 1);
        let (x, y) = (self.pen.x, self.pen.y);
        match (self.private, self.sign, b) {
            (0, 0, b'A') => {
                let stop = if y >= self.top { self.top } else { 0 };
                self.pen.y = y.saturating_sub(n).max(stop);
                self.pen.full = false;
            }
            (0, 0, b'B' | b'e') => {
                let stop = if y <= self.bottom { self.bottom } else { self.rows - 1 };
                self.pen.y = (y + n).min(stop);
                self.pen.full = false;
            }
            (0, 0, b'C' | b'a') => {
                self.pen.x = (x + n).min(self.cols - 1);
                self.pen.full = false;
            }
            (0, 0, b'D') => {
                self.pen.x = x.saturating_sub(n);
                self.pen.full = false;
            }
            (0, 0, b'E') => self.go_line((y + n).min(self.rows - 1)),
            (0, 0, b'F') => self.go_line(y.saturating_sub(n)),
            (0, 0, b'G' | b'`') => {
                self.pen.x = (n - 1).min(self.cols - 1);
                self.pen.full = false;
            }
            (0, 0, b'd') => self.go(x, n - 1),
            (0, 0, b'H' | b'f') => self.go(self.num(1, 1) - 1, n - 1),
            (0, 0, b'I') => self.tab(n.min(self.cols)),
            (0, 0, b'Z') => {
                for _ in 0..n.min(self.cols) {
                    self.pen.x = (0..self.pen.x).rev().find(|x| self.tabs[*x]).unwrap_or(0);
                }
            }
            (0, 0, b'g') => match self.num(0, 0) {
                0 => self.tabs[x] = false,
                3 => self.tabs.fill(false),
                _ => {}
            },
            (0 | b'?', 0, b'J') => match self.num(0, 0) {
                0 => {
                    self.erase(y, x, self.cols);
                    (y + 1..self.rows).for_each(|l| self.erase(l, 0, self.cols));
                }
                1 => {
                    (0..y).for_each(|l| self.erase(l, 0, self.cols));
                    self.erase(y, 0, x + 1);
                }
                2 => (0..self.rows).for_each(|l| self.erase(l, 0, self.cols)),
                3 => {
                    self.dropped += self.history.len() as u64;
                    self.history.clear();
                }
                _ => {}
            },
            (0 | b'?', 0, b'K') => match self.num(0, 0) {
                0 => self.erase(y, x, self.cols),
                1 => self.erase(y, 0, x + 1),
                2 => self.erase(y, 0, self.cols),
                _ => {}
            },
            (0, 0, b'L') if (self.top..=self.bottom).contains(&y) => {
                self.scroll_down(y, n);
                self.pen.x = 0;
            }
            (0, 0, b'M') if (self.top..=self.bottom).contains(&y) => {
                // (deleted, not scrolled out: nothing goes above the screen)
                for _ in 0..n.min(self.bottom + 1 - y) {
                    self.screen.remove(y);
                    let blank = self.blank_line();
                    self.screen.insert(self.bottom, blank);
                }
                self.pen.x = 0;
            }
            (0, 0, b'@') => self.insert_cells(n),
            (0, 0, b'P') => {
                let (blank, cols) = (self.blank(), self.cols);
                let row = self.here();
                for _ in 0..n.min(cols - x) {
                    row.remove(x);
                    row.push(blank);
                }
            }
            (0, 0, b'X') => self.erase(y, x, x + n),
            (0, 0, b'S') => self.scroll_up(self.top, n),
            (0, 0, b'T') if self.params.len() < 2 => self.scroll_down(self.top, n),
            (0, 0, b'b') => (0..n.min(self.cols * self.rows)).for_each(|_| self.put(self.last)),
            (0, 0, b'r') => {
                let (top, bottom) = (n - 1, self.num(1, self.rows).min(self.rows) - 1);
                if top < bottom {
                    (self.top, self.bottom) = (top, bottom);
                    self.go(0, 0);
                }
            }
            (0, 0, b's') => self.saved = self.pen,
            (0, 0, b'u') => self.pen = self.saved,
            (0, 0, b'm') => self.colours(),
            (0, 0, b'h' | b'l') => {
                if self.params.iter().any(|p| p.0 == 4) {
                    self.insert = b == b'h';
                }
            }
            (b'?', 0, b'h' | b'l') => {
                for i in 0..self.params.len() {
                    self.mode(self.params[i].0, b == b'h');
                }
            }
            (0 | b'?', 0, b'n') => {
                let ask = if self.private == b'?' { "?" } else { "" };
                match self.num(0, 0) {
                    5 => self.answers.extend_from_slice(b"\x1b[0n"),
                    6 => {
                        let row = if self.pen.origin { y.saturating_sub(self.top) } else { y };
                        self.answers.extend(format!("\x1b[{}{};{}R", ask, row + 1, x + 1).into_bytes());
                    }
                    _ => {}
                }
            }
            // what this terminal is: a VT220 with colours
            (0, 0, b'c') => self.answers.extend_from_slice(b"\x1b[?62;22c"),
            (b'>', 0, b'c') => self.answers.extend_from_slice(b"\x1b[>1;10;0c"),
            (0, 0, b't') if self.num(0, 0) == 18 => self.answers.extend(format!("\x1b[8;{};{}t", self.rows, self.cols).into_bytes()),
            // a soft reset
            (0, b'!', b'p') => {
                (self.insert, self.wrap, self.shown, self.app_keys) = (false, true, true, false);
                (self.top, self.bottom) = (0, self.rows - 1);
                self.pen = Pen { x, y, ..PEN };
                self.saved = PEN;
            }
            _ => {}
        }
    }

    fn go_line(&mut self, y: usize) {
        (self.pen.x, self.pen.y, self.pen.full) = (0, y, false);
    }

    fn mode(&mut self, n: u32, on: bool) {
        match n {
            1 => self.app_keys = on,
            6 => {
                self.pen.origin = on;
                self.go(0, 0);
            }
            7 => self.wrap = on,
            25 => self.shown = on,
            1000 | 1002 | 1003 => self.mouse = if on { n } else { 0 },
            1006 => self.mouse_sgr = on,
            1007 => self.wheel_keys = on,
            1048 if on => self.saved = self.pen,
            1048 => self.pen = self.saved,
            47 | 1047 | 1049 => match (on, self.main.take()) {
                (true, None) => {
                    let blank = (0..self.rows).map(|_| self.blank_line()).collect();
                    self.main = Some((core::mem::replace(&mut self.screen, blank), self.pen));
                }
                (false, Some((lines, pen))) => {
                    self.screen = lines;
                    if n == 1049 {
                        self.pen = pen;
                    }
                }
                (_, same) => self.main = same,
            },
            2004 => self.bracketed = on,
            _ => {}
        }
    }

    fn colours(&mut self) {
        let p = core::mem::take(&mut self.params);
        let mut i = 0;
        while i < p.len() {
            let cell = &mut self.pen.cell;
            // the numbers after a ":" belong to the one before
            let subs = p[i + 1..].iter().take_while(|s| s.1).count();
            match p[i].0 {
                0 => *cell = BLANK,
                1 => cell.flags |= BOLD,
                2 => cell.flags |= DIM,
                3 => cell.flags |= ITALIC,
                4 if subs > 0 && p[i + 1].0 == 0 => cell.flags &= !UNDER,
                4 | 21 => cell.flags |= UNDER,
                7 => cell.flags |= REVERSE,
                8 => cell.flags |= HIDDEN,
                9 => cell.flags |= STRIKE,
                22 => cell.flags &= !(BOLD | DIM),
                23 => cell.flags &= !ITALIC,
                24 => cell.flags &= !UNDER,
                27 => cell.flags &= !REVERSE,
                28 => cell.flags &= !HIDDEN,
                29 => cell.flags &= !STRIKE,
                n @ 30..=37 => cell.fg = INDEX | (n - 30),
                n @ 40..=47 => cell.bg = INDEX | (n - 40),
                n @ 90..=97 => cell.fg = INDEX | (n - 90 + 8),
                n @ 100..=107 => cell.bg = INDEX | (n - 100 + 8),
                39 => cell.fg = DEFAULT,
                49 => cell.bg = DEFAULT,
                n @ (38 | 48 | 58) => {
                    // 5;N or 2;R;G;B -- with ":" there may be a colour space before the three
                    let rest = &p[i + 1..];
                    let at = |k: usize| rest.get(k).map_or(0, |v| v.0 & 255);
                    let (colour, used) = match rest.first().map(|v| v.0) {
                        Some(5) => (Some(INDEX | at(1)), 2),
                        Some(2) => {
                            let s = (subs >= 5) as usize;
                            (Some(RGB | at(1 + s) << 16 | at(2 + s) << 8 | at(3 + s)), 4)
                        }
                        _ => (None, 0),
                    };
                    match (n, colour) {
                        (38, Some(c)) => cell.fg = c,
                        (48, Some(c)) => cell.bg = c,
                        _ => {}
                    }
                    if subs == 0 {
                        i += used;
                    }
                }
                _ => {}
            }
            i += 1 + p.get(i + 1..).map_or(0, |r| r.iter().take_while(|s| s.1).count());
        }
    }

    /// what a key sends
    pub fn key(&self, key: Key, mods: u8) -> Vec<u8> {
        let m = 1 + mods;
        let letter = |c: char| -> Vec<u8> {
            if mods != 0 {
                format!("\x1b[1;{}{}", m, c).into_bytes()
            } else if self.app_keys {
                format!("\x1bO{}", c).into_bytes()
            } else {
                format!("\x1b[{}", c).into_bytes()
            }
        };
        let tilde = |n: u8| if mods != 0 { format!("\x1b[{};{}~", n, m).into_bytes() } else { format!("\x1b[{}~", n).into_bytes() };
        let alt = |mut v: Vec<u8>| {
            if mods & ALT != 0 {
                v.insert(0, 0x1B);
            }
            v
        };
        match key {
            Key::Up => letter('A'),
            Key::Down => letter('B'),
            Key::Right => letter('C'),
            Key::Left => letter('D'),
            Key::Home => letter('H'),
            Key::End => letter('F'),
            Key::Insert => tilde(2),
            Key::Delete => tilde(3),
            Key::PageUp => tilde(5),
            Key::PageDown => tilde(6),
            Key::F(n @ 1..=4) => {
                let c = (b'P' + n - 1) as char;
                if mods != 0 { format!("\x1b[1;{}{}", m, c).into_bytes() } else { format!("\x1bO{}", c).into_bytes() }
            }
            Key::F(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][n as usize - 5]),
            Key::F(_) => Vec::new(),
            Key::Enter => alt(alloc::vec![b'\r']),
            Key::Tab if mods & SHIFT != 0 => b"\x1b[Z".to_vec(),
            Key::Tab => alt(alloc::vec![b'\t']),
            Key::Backspace => alt(alloc::vec![if mods & CTRL != 0 { 0x08 } else { 0x7F }]),
            Key::Escape => alt(alloc::vec![0x1B]),
            Key::Char(c) => {
                let mut buf = [0u8; 4];
                let v = match c {
                    _ if mods & CTRL == 0 => c.encode_utf8(&mut buf).as_bytes().to_vec(),
                    'a'..='z' | 'A'..='Z' => alloc::vec![c as u8 & 0x1F],
                    ' ' | '2' | '@' => alloc::vec![0],
                    '[' | '3' => alloc::vec![0x1B],
                    '\\' | '4' => alloc::vec![0x1C],
                    ']' | '5' => alloc::vec![0x1D],
                    '^' | '6' => alloc::vec![0x1E],
                    '_' | '/' | '-' | '7' => alloc::vec![0x1F],
                    '8' | '?' => alloc::vec![0x7F],
                    _ => return Vec::new(),
                };
                alt(v)
            }
        }
    }

    /// what the mouse sends to a program that takes it (column and row of the screen)
    pub fn mouse(&self, what: Mouse, x: usize, y: usize, mods: u8) -> Vec<u8> {
        let (code, up) = match what {
            Mouse::Down(b) => (b as u32, false),
            Mouse::Up(b) => (b as u32, true),
            Mouse::Drag(b) if self.mouse >= 1002 => (b as u32 + 32, false),
            Mouse::WheelUp => (64, false),
            Mouse::WheelDown => (65, false),
            Mouse::Drag(_) => return Vec::new(),
        };
        if self.mouse == 0 {
            return Vec::new();
        }
        let code = code + (mods & ALT != 0) as u32 * 8 + (mods & CTRL != 0) as u32 * 16;
        let (x, y) = (x.min(self.cols - 1) + 1, y.min(self.rows - 1) + 1);
        if self.mouse_sgr {
            return format!("\x1b[<{};{};{}{}", code, x, y, if up { 'm' } else { 'M' }).into_bytes();
        }
        // (the old form ends at 223, and does not say which button went up)
        let code = if up { code | 3 } else { code };
        alloc::vec![0x1B, b'[', b'M', 32 + code as u8, 32 + x.min(223) as u8, 32 + y.min(223) as u8]
    }

    /// What a pasted text sends: the lines as Enter would type them, and nothing in it that is
    /// a key of its own (a text from somewhere must not end the paste and run a command).
    pub fn paste(&self, text: &str) -> Vec<u8> {
        let mut s: String = text.replace("\r\n", "\r").replace('\n', "\r");
        s.retain(|c| c == '\r' || c == '\t' || !c.is_control());
        if self.bracketed { format!("\x1b[200~{}\x1b[201~", s).into_bytes() } else { s.into_bytes() }
    }

    /// The text from one place to another (line, column; the second is the last taken).  A line
    /// that goes on in the next is one, and what is empty at the end of one is left out.
    pub fn text(&self, from: (usize, usize), to: (usize, usize)) -> String {
        let mut out = String::new();
        for n in from.0..=to.0.min(self.lines() - 1) {
            let line = self.line(n);
            let first = if n == from.0 { from.1 } else { 0 };
            let last = if n == to.0 { (to.1 + 1).min(line.cells.len()) } else { line.cells.len().min(self.cols) };
            let mut s = String::new();
            for c in line.cells.get(first..last).unwrap_or(&[]).iter().filter(|c| c.flags & SPACER == 0) {
                s.push(c.ch);
                if c.mark != '\0' {
                    s.push(c.mark);
                }
            }
            if line.wraps && n != to.0 {
                out.push_str(&s);
            } else {
                out.push_str(s.trim_end());
                if n != to.0 {
                    out.push('\n');
                }
            }
        }
        out
    }

    /// the word at a place -> its first and last column
    pub fn word(&self, line: usize, col: usize) -> (usize, usize) {
        let cells = &self.line(line).cells;
        let part = |c: &Cell| c.flags & SPACER != 0 || !(c.ch.is_whitespace() || "\"'`()[]{}<>|;,│".contains(c.ch));
        if cells.get(col).is_none_or(|c| !part(c)) {
            return (col, col);
        }
        let first = cells[..col].iter().rposition(|c| !part(c)).map_or(0, |i| i + 1);
        let last = cells[col..].iter().position(|c| !part(c)).map_or(cells.len(), |i| col + i) - 1;
        (first, last)
    }
}
