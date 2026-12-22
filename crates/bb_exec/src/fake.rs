// fake -- a desktop in a folder instead of the machine's own: for tests, in development builds
// only (build.rs; a release has none of this)
//
// With the environment variable BB_FAKE_DESK set to a folder, the live view shows a made-up
// screen, its mouse and keyboard and its clipboard go no further than that folder, and nothing
// of the real desktop is looked at, typed into or changed.  A test reads and writes the files:
//
//   steps        what the mouse and keyboard did, a line each ("key ctrl+v", "text 5")
//   clipboard    the text in the clipboard (no file: it is empty)
//   selection    the text a copy key (Ctrl+C, Ctrl+X, Ctrl+Insert, on macOS with Command) puts
//                into the clipboard, as late as a slow program does (no file: nothing)
//   pasted       what the paste keys pasted, one after the other
//   refuse       while it is there: the clipboard takes no text, for the reason in it
//   real-clipboard   while it is there: the clipboard is the machine's own after all (for a
//                machine made for tests only: the CI's)

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::screen::{Grab, Place, Shown};
use crate::sys::{Act, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};

/// how long a copy takes
const COPY_MS: u32 = 300;

/// the folder of the stand-in (None: the machine's own desktop)
pub fn dir() -> Option<String> {
    plat::env("BB_FAKE_DESK").filter(|d| !d.is_empty())
}

/// the folder whose clipboard stands in (None: the machine's own)
pub fn clip_dir() -> Option<String> {
    dir().filter(|d| plat::file_exists(&file(d, "real-clipboard")) != 1)
}

fn file(dir: &str, name: &str) -> String {
    plat::fs::join(dir, name)
}

fn read(dir: &str, name: &str) -> Option<String> {
    plat::read_file(&file(dir, name)).map(|b| String::from_utf8_lossy(&b).into_owned())
}

fn append(dir: &str, name: &str, text: &str) {
    let mut all = plat::read_file(&file(dir, name)).unwrap_or_default();
    all.extend_from_slice(text.as_bytes());
    bb_core::util::put_file(&file(dir, name), &all);
}

/// a grey screen with a bar that is longer with every step
pub fn screen(dir: &str) -> Shown {
    let (width, height) = (640u32, 400u32);
    let bar = 40 + 8 * (read(dir, "steps").map_or(0, |s| s.lines().count()) as u32 % 70);
    let mut px = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            px.extend_from_slice(if (180..220).contains(&y) && x < bar { &[60, 160, 60, 255] } else { &[90, 90, 90, 255] });
        }
    }
    Shown { grab: Grab { width, height, px, screens: Vec::new() }, screens: Vec::new(), screen: 0, place: Place::default() }
}

/// the mouse and keyboard: written down, the keys of the clipboard done
pub fn input(dir: &str, acts: &[Act]) -> Result<(), String> {
    for a in acts {
        let step = match a {
            Act::Key { key, mods } => {
                let held: Vec<&str> = [(MOD_CTRL, "ctrl"), (MOD_SHIFT, "shift"), (MOD_ALT, "alt"), (MOD_SUPER, "super")].iter().filter(|m| mods & m.0 != 0).map(|m| m.1).chain([key.as_str()]).collect();
                format!("key {}", held.join("+"))
            }
            Act::Text(t) => format!("text {}", t.chars().count()),
            Act::Move { .. } => String::from("move"),
            Act::Button { down, .. } => String::from(if *down { "down" } else { "up" }),
            Act::Wheel { .. } => String::from("wheel"),
        };
        append(dir, "steps", &format!("{}\n", step));
        let main = if cfg!(target_os = "macos") { "super" } else { "ctrl" };
        let step = step.trim_start_matches("key ").replace("shift+", "");
        if step == format!("{}+v", main) || (step == "insert" && matches!(a, Act::Key { mods: MOD_SHIFT, .. })) {
            append(dir, "pasted", &read(dir, "clipboard").unwrap_or_default());
        }
        if ["c", "x", "insert"].iter().any(|k| step == format!("{}+{}", main, k))
            && let Some(text) = read(dir, "selection")
        {
            let to = file(dir, "clipboard");
            plat::thread_spawn(
                0,
                alloc::boxed::Box::new(move || {
                    plat::sleep_ms(COPY_MS);
                    bb_core::util::put_file(&to, text.as_bytes());
                    COPIES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                }),
            );
        }
    }
    Ok(())
}

/// how often a copy key copied something: the same text again is a copy, too
static COPIES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn count(dir: &str) -> u64 {
    // (also of a test that writes the file, as someone at the machine would copy)
    let text = read(dir, "clipboard").unwrap_or_default();
    let h = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    h.wrapping_add(COPIES.load(core::sync::atomic::Ordering::Relaxed))
}

pub fn get(dir: &str) -> Result<Option<String>, String> {
    match read(dir, "clipboard") {
        Some(t) if !bb_core::proto::clip_fits(&t) => Err(crate::clip::too_large()),
        t => Ok(t.map(|t| t.replace("\r\n", "\n")).filter(|t| !t.is_empty())),
    }
}

/// what set() put there, until release()
static OURS: plat::sync::Mutex<Option<String>> = plat::sync::Mutex::new(None);

pub fn set(dir: &str, text: &str) -> Result<(), String> {
    if let Some(why) = read(dir, "refuse") {
        return Err(String::from(why.trim()));
    }
    if !bb_core::util::put_file(&file(dir, "clipboard"), text.as_bytes()) {
        return Err(String::from("the stand-in's folder cannot be written"));
    }
    *OURS.lock() = Some(String::from(text));
    Ok(())
}

pub fn release(dir: &str) {
    if let Some(ours) = OURS.lock().take()
        && read(dir, "clipboard").is_some_and(|t| t == ours)
    {
        plat::delete(&file(dir, "clipboard"));
    }
}
