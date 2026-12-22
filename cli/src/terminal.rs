// terminal -- bb shell WORKER: this terminal becomes the worker's
//
// At a terminal every key goes to the machine there (also Ctrl+C) and what comes back to the
// screen as it is; "Enter ~ ." leaves, as with ssh, "~~" after Enter types one "~".  When
// standard input or output is no terminal (`echo uptime | bb shell NAME`), its lines are the
// commands and nothing but their output comes back: no prompt, no colours.  Either way the exit
// code is the shell's.
//
// The modes a program there switched on (its own screen, the mouse, a hidden cursor) are
// followed (Screen), so that leaving in the middle of it leaves a terminal that can be used.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::AtomicBool;
use core::sync::atomic::Ordering::SeqCst;

use bb_core::util::err;
use bb_exec::console::{self, Raw};
use bb_main::shell::{Event, Shell, Size};

use crate::{ctx, parse, say};

/// how often the size of this terminal is looked at (ms)
const LOOK_MS: u32 = 200;
/// how long leaving waits until the worker was told (ms)
const CLOSE_MS: u64 = 5000;

/// -> the shell's exit code
pub fn shell(args: &[String]) -> Result<i32, String> {
    let cli = parse(args, &[], &[], &[], false)?;
    let [name] = cli.pos.as_slice() else { return Err(String::from("bb shell WORKER")) };
    let ctx = ctx(&cli)?;
    let w = ctx.worker(name)?.clone();
    if console::is_terminal() { at_terminal(&ctx, &w) } else { lines(&ctx, &w) }
}

/// a list of commands from standard input
fn lines(ctx: &bb_main::conf::Ctx, w: &bb_main::conf::PairedWorker) -> Result<i32, String> {
    let shell = Arc::new(Shell::open(ctx, w, &Size { cols: 80, rows: 24, row: 1 }, false)?);
    let typed = shell.clone();
    let task = Box::new(move || {
        let mut buf = alloc::vec![0u8; 16 << 10];
        while let Ok(n) = plat::read_stdin(&mut buf) {
            if n == 0 {
                break;
            }
            typed.keys(&buf[..n]);
        }
        typed.eof();
    });
    plat::thread_spawn(0, task).ok_or("the system gives no thread for the terminal")?;
    loop {
        match shell.next(1000) {
            // (nobody reads it any more, as with `| head`: the end)
            Event::Output(b) if !console::write(&b) => {
                shell.close(CLOSE_MS);
                return Ok(1);
            }
            Event::Output(_) | Event::Nothing => {}
            Event::Ended(code) => {
                shell.close(CLOSE_MS);
                return Ok(code);
            }
            Event::Failed(e) => {
                shell.close(CLOSE_MS);
                return Err(e);
            }
        }
    }
}

fn at_terminal(ctx: &bb_main::conf::Ctx, w: &bb_main::conf::PairedWorker) -> Result<i32, String> {
    let (cols, rows) = console::size().unwrap_or((80, 24));
    // A Windows machine draws its terminal at fixed places of the screen: it gets an empty
    // one, below the first lines.  (What was there goes up and can be scrolled back to.)
    let below = w.os == "windows" && rows > 6;
    let row = if below { 3 } else { 1 };
    // (before anything else: on Linux the threads that follow leave its signals to it)
    let raw = Arc::new(Raw::new()?);
    let shell = match Shell::open(ctx, w, &Size { cols, rows, row }, true) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            raw.restore();
            return Err(e);
        }
    };
    if below {
        console::write(format!("{}\x1b[H", "\r\n".repeat(rows as usize)).as_bytes());
    }
    err(&format!("bb: this is a terminal on \"{}\" now.  To leave: exit, or Enter ~ .\r\n{}", w.name, if below { "\r\n" } else { "" }));
    let left = Arc::new(AtomicBool::new(false));
    let (typed, keys, leave) = (shell.clone(), raw.clone(), left.clone());
    let task = Box::new(move || {
        bb_exec::sys::urgent();
        let mut buf = alloc::vec![0u8; 16 << 10];
        let mut escape = Escape::new();
        while let Some(n) = keys.read(&mut buf) {
            let (send, over) = escape.typed(&buf[..n]);
            typed.keys(&send);
            if over {
                break;
            }
        }
        leave.store(true, SeqCst);
        typed.poke();
    });
    let started = plat::thread_spawn(0, task).is_some();
    let mut screen = Screen::default();
    let mut size = (cols, rows);
    let mut looked = 0;
    let end = loop {
        if !started {
            break Err(String::from("the system gives no thread for the terminal"));
        }
        if left.load(SeqCst) || console::asked_to_end() {
            break Ok(None);
        }
        let t = bb_core::util::tick_ms();
        if t.saturating_sub(looked) >= LOOK_MS as u64 {
            looked = t;
            if let Some(now) = console::size().filter(|s| *s != size) {
                size = now;
                shell.resize(size.0, size.1);
            }
        }
        match shell.next(LOOK_MS) {
            Event::Output(b) => {
                let b = screen.show(&b);
                if !b.is_empty() && !console::write(&b) {
                    break Ok(None);
                }
            }
            Event::Nothing => {}
            Event::Ended(code) => break Ok(Some(code)),
            Event::Failed(e) => break Err(e),
        }
    };
    console::write(screen.leave().as_bytes());
    raw.restore();
    match end {
        Ok(Some(code)) => {
            shell.close(CLOSE_MS);
            say(&format!("the terminal on \"{}\" ended", w.name));
            Ok(code)
        }
        Ok(None) => {
            say(&format!("leaving \"{}\": what was started in the terminal ends with it", w.name));
            shell.close(CLOSE_MS);
            Ok(0)
        }
        Err(e) => {
            shell.close(CLOSE_MS);
            Err(e)
        }
    }
}

/// finds "Enter ~ ." in what is typed
struct Escape {
    /// at the start of a line
    start: bool,
    /// a "~" there, which waits for what follows
    held: bool,
}

impl Escape {
    fn new() -> Escape {
        Escape { start: true, held: false }
    }

    /// -> what goes to the worker, and whether the person leaves
    fn typed(&mut self, bytes: &[u8]) -> (Vec<u8>, bool) {
        let mut out = Vec::with_capacity(bytes.len() + 1);
        for &b in bytes {
            if self.held {
                self.held = false;
                match b {
                    b'.' => return (out, true),
                    b'~' => {}
                    _ => out.push(b'~'),
                }
            } else if self.start && b == b'~' {
                self.held = true;
                self.start = false;
                continue;
            }
            out.push(b);
            self.start = matches!(b, b'\r' | b'\n');
        }
        (out, false)
    }
}

/// what the programs there did to this terminal
#[derive(Default)]
struct Screen {
    /// the private modes that are on (ESC [ ? N h), without the cursor
    on: Vec<u32>,
    /// the cursor is hidden, the keypad sends codes, the cursor has a shape, a part scrolls
    hidden: bool,
    keypad: bool,
    shaped: bool,
    region: bool,
    /// the start of a sequence or a character whose rest has not come yet
    rest: Vec<u8>,
}

/// modes that are on in a terminal nobody touched: lines wrap, the cursor blinks
const NORMAL: [u32; 2] = [7, 12];
/// win32-input-mode: a console there asks for keys in a form only a Windows console sends
const WIN32_INPUT: u32 = 9001;

impl Screen {
    /// Take note of the modes in this -> what goes to the screen: the same, whole sequences
    /// and characters only (a Windows console shows half a character as two wrong ones).
    fn show(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut all = core::mem::take(&mut self.rest);
        all.extend_from_slice(bytes);
        let mut out = Vec::with_capacity(all.len());
        let mut i = 0;
        while i < all.len() {
            let b = all[i];
            let len = match b {
                0x1b => match all.get(i + 1) {
                    None => 0,
                    Some(b'[') => all[i + 2..].iter().position(|c| (0x40..=0x7e).contains(c)).map_or(0, |n| n + 3),
                    Some(_) => 2,
                },
                0xc2..=0xf4 => {
                    let want = 2 + (b >= 0xe0) as usize + (b >= 0xf0) as usize;
                    let have = all[i + 1..].iter().take(want - 1).take_while(|c| **c & 0xc0 == 0x80).count();
                    // (cut off by the end of this, or broken: the terminal's business)
                    if i + 1 + have == all.len() && have + 1 < want { 0 } else { 1 + have }
                }
                _ => 1,
            };
            if len == 0 && all.len() - i < 256 {
                self.rest = all.split_off(i);
                break;
            }
            let seq = &all[i..i + len.max(1)];
            if b == 0x1b {
                out.extend(self.sequence(seq));
            } else {
                out.extend_from_slice(seq);
            }
            i += len.max(1);
        }
        out
    }

    /// one escape sequence -> what goes to the screen of it
    fn sequence(&mut self, seq: &[u8]) -> Vec<u8> {
        match seq {
            [_, b'='] => self.keypad = true,
            [_, b'>'] => self.keypad = false,
            [_, b'c'] => *self = Screen::default(),
            [_, b'[', b'?', nums @ .., set @ (b'h' | b'l')] => {
                let text = core::str::from_utf8(nums).unwrap_or("");
                let mut nums: Vec<u32> = text.split(';').filter_map(|n| n.parse().ok()).collect();
                let asked = nums.len();
                nums.retain(|n| *n != WIN32_INPUT);
                for n in &nums {
                    let on = *set == b'h';
                    self.on.retain(|m| m != n);
                    match n {
                        25 => self.hidden = !on,
                        n if on && !NORMAL.contains(n) => self.on.push(*n),
                        _ => {}
                    }
                }
                if nums.len() < asked {
                    if nums.is_empty() {
                        return Vec::new();
                    }
                    let list: Vec<String> = nums.iter().map(|n| format!("{}", n)).collect();
                    return format!("\x1b[?{}{}", list.join(";"), *set as char).into_bytes();
                }
            }
            [_, b'[', nums @ .., b' ', b'q'] => self.shaped = !matches!(nums, b"" | b"0"),
            [_, b'[', nums @ .., b'r'] if nums.iter().all(|c| c.is_ascii_digit() || *c == b';') => self.region = !nums.is_empty(),
            _ => {}
        }
        seq.to_vec()
    }

    /// what puts the terminal back into order
    fn leave(&self) -> String {
        let mut s = String::new();
        if self.region {
            // (setting it moves the cursor)
            s += "\x1b7\x1b[r\x1b8";
        }
        for m in self.on.iter().rev() {
            s += &format!("\x1b[?{}l", m);
        }
        if self.keypad {
            s += "\x1b>";
        }
        if self.shaped {
            s += "\x1b[0 q";
        }
        if self.hidden {
            s += "\x1b[?25h";
        }
        s + "\x1b[m\r\n"
    }
}
