// keys -- the names of keys (proto::KEYS, a letter, a digit) as X11 keysyms (X11, GNOME, KWin)
// and as codes of Linux's input layer (KWin when its layout cannot be read: as on a US one);
// the keysyms a character may be typed with; the wheel in notches

pub const SHIFT_L: u32 = 0xffe1;
pub const CONTROL_L: u32 = 0xffe3;
pub const ALT_L: u32 = 0xffe9;
pub const SUPER_L: u32 = 0xffeb;
/// AltGr (the third level of a key)
pub const LEVEL3: u32 = 0xfe03;

/// the keysym of a named key, a letter or a digit
pub fn keysym(key: &str) -> Option<u32> {
    let b = key.as_bytes();
    if b.len() == 1 && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) {
        return Some(b[0] as u32);
    }
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=12).contains(n)) {
        return Some(0xffbe + n - 1);
    }
    Some(match key {
        "enter" => 0xff0d,
        "tab" => 0xff09,
        "escape" => 0xff1b,
        "backspace" => 0xff08,
        "delete" => 0xffff,
        "insert" => 0xff63,
        "space" => 0x20,
        "up" => 0xff52,
        "down" => 0xff54,
        "left" => 0xff51,
        "right" => 0xff53,
        "home" => 0xff50,
        "end" => 0xff57,
        "pageup" => 0xff55,
        "pagedown" => 0xff56,
        "menu" => 0xff67,
        _ => return None,
    })
}

/// the keysyms a layout may type `c` with: the Latin-1 or named one, the Unicode one
/// (0x01000000 + the code point); a line break is Return, a tab Tab
pub fn char_keysyms(c: char) -> [u32; 2] {
    match c {
        '\n' => [0xff0d, 0],
        '\t' => [0xff09, 0],
        ' '..='~' | '\u{a0}'..='\u{ff}' => [c as u32, 0],
        '\u{20ac}' => [0x20ac, 0x0100_20ac],
        _ => [0x0100_0000 + c as u32, 0],
    }
}

/// a key's code in Linux's input layer (linux/input-event-codes.h)
pub fn evdev(key: &str) -> Option<u32> {
    const LETTERS: [u32; 26] = [30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44];
    let b = key.as_bytes();
    if b.len() == 1 && b[0].is_ascii_lowercase() {
        return Some(LETTERS[(b[0] - b'a') as usize]);
    }
    if b.len() == 1 && b[0].is_ascii_digit() {
        return Some(if b[0] == b'0' { 11 } else { (b[0] - b'0') as u32 + 1 });
    }
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=12).contains(n)) {
        return Some(match n {
            11 => 87,
            12 => 88,
            n => 58 + n,
        });
    }
    Some(match key {
        "enter" => 28,
        "tab" => 15,
        "escape" => 1,
        "backspace" => 14,
        "delete" => 111,
        "insert" => 110,
        "space" => 57,
        "up" => 103,
        "down" => 108,
        "left" => 105,
        "right" => 106,
        "home" => 102,
        "end" => 107,
        "pageup" => 104,
        "pagedown" => 109,
        "menu" => 127,
        _ => return None,
    })
}

/// the evdev codes of the modifiers: Ctrl, Shift, Alt, Super (left ones)
pub const EVDEV_CTRL: u32 = 29;
pub const EVDEV_SHIFT: u32 = 42;
pub const EVDEV_ALT: u32 = 56;
pub const EVDEV_SUPER: u32 = 125;

/// the wheel's `d` (120 a notch) in whole notches with its sign, one at least (0: none)
pub fn notches(d: i32) -> i32 {
    if d == 0 { 0 } else { d.signum() * (d.unsigned_abs() / 120).max(1) as i32 }
}
