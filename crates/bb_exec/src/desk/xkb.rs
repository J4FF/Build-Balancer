// xkb -- the keyboard layout a Wayland compositor uses, as it hands it to every program
// (wl_keyboard.keymap: the layout in XKB's text form, as libxkbcommon writes it): which key,
// and which of its levels, types a character
//
//   Keymap::read(wl)          wl_seat.get_keyboard, its keymap event's file read and parsed
//   Keymap::find(sym, group)  the key (evdev code) and level (0 none, 1 Shift, 2 AltGr, 3 both)
//                             that type the keysym `sym` in the layout `group` (the first of
//                             the lowest level)
//   Keymap::has(sym)          whether any layout of it types `sym`
//
// Only the names of keysyms up to Latin-1 (and the euro sign) are known here, besides U+...
// and 0x... ones: a character a layout names otherwise (aogonek, Cyrillic_a ...) is not
// found, and the one who asked is told so -- nothing is typed in its place.

use alloc::string::String;
use alloc::vec::Vec;

use super::unix;
use super::wl::{Arg, Wl};

pub struct Keymap {
    /// each key: its code in Linux's input layer, and for each layout (group) the keysyms of
    /// its levels
    keys: Vec<(u32, Vec<Vec<u32>>)>,
}

/// the largest keymap read (one is some 60 KiB)
const KEYMAP_MAX: usize = 4 << 20;

impl Keymap {
    /// The keymap the compositor on `wl` gives its programs.
    pub fn read(wl: &mut Wl) -> Result<Keymap, String> {
        let (seat, v) = wl.bind("wl_seat", 5).ok_or("the Wayland display has no seat")?;
        while wl.take_fd().is_some() {}
        let kb = wl.new_id();
        wl.request(seat, 1, &[Arg::U(kb)])?;
        wl.roundtrip()?;
        let mut found = None;
        for (op, args) in wl.events(kb) {
            // keymap(format, fd, size): the descriptor comes beside the words
            if op == 0 && args.len() >= 8 {
                let word = |i: usize| u32::from_le_bytes([args[i * 4], args[i * 4 + 1], args[i * 4 + 2], args[i * 4 + 3]]);
                found = Some((word(0), word(1)));
            }
        }
        let fd = wl.take_fd();
        // (wl_keyboard.release, wl_seat.release: nothing more of them is wanted, and a
        // connection that stays -- KWin's fake input -- gets no more of their objects)
        if v >= 3 {
            let _ = wl.request(kb, 0, &[]);
        }
        if v >= 5 {
            let _ = wl.request(seat, 3, &[]);
        }
        let ((format, size), fd) = found.zip(fd).ok_or("the Wayland display gave no keyboard layout")?;
        if format != 1 || size as usize > KEYMAP_MAX {
            return Err(String::from("the Wayland display gave a keyboard layout this program does not read"));
        }
        let mut buf = alloc::vec![0u8; size as usize];
        let n = unix::pread(&fd, &mut buf, 0)?;
        buf.truncate(n);
        let keymap = Keymap::parse(&String::from_utf8_lossy(&buf));
        if keymap.keys.is_empty() {
            return Err(String::from("the Wayland display gave a keyboard layout without keys"));
        }
        Ok(keymap)
    }

    /// A keymap from its text (xkb_keymap_get_as_string's form: "<AC01> = 38;" in
    /// xkb_keycodes, "key <AC01> { [ a, A ] };" or "key <AC01> { type= ..,
    /// symbols[Group1]= [ .. ], symbols[Group2]= [ .. ] };" in xkb_symbols).
    pub fn parse(text: &str) -> Keymap {
        let section = |name: &str| -> &str {
            let Some(at) = text.find(name) else { return "" };
            let rest = &text[at..];
            // (the section ends where a line closes it: "};" at the start)
            let end = rest.find("\n};").unwrap_or(rest.len());
            &rest[..end]
        };
        let mut codes: Vec<(&str, u32)> = Vec::new();
        for line in section("xkb_keycodes").lines() {
            let line = line.trim();
            if !line.starts_with('<') {
                continue;
            }
            let Some((name, rest)) = line.split_once('=') else { continue };
            if let Ok(code) = rest.trim().trim_end_matches(';').trim().parse::<u32>() {
                codes.push((name.trim(), code));
            }
        }
        let mut keys = Vec::new();
        let symbols = section("xkb_symbols");
        let mut rest = symbols;
        while let Some(at) = rest.find("\tkey <") {
            rest = &rest[at + 5..];
            let Some(close) = rest.find('>') else { break };
            let name = &rest[..close + 1];
            let Some(end) = rest.find("};") else { break };
            let body = &rest[close + 1..end];
            rest = &rest[end..];
            // (evdev codes are XKB's less 8)
            let Some(code) = codes.iter().find(|c| c.0 == name).map(|c| c.1.saturating_sub(8)) else { continue };
            let mut groups: Vec<Vec<u32>> = Vec::new();
            if body.contains("symbols[") {
                let mut b = body;
                while let Some(at) = b.find("symbols[") {
                    b = &b[at + 8..];
                    let n = b.trim_start_matches(|c: char| c.is_ascii_alphabetic()).split(']').next().and_then(|n| n.trim().parse::<usize>().ok()).unwrap_or(1);
                    let Some(list) = list_after(b) else { break };
                    if (1..=8).contains(&n) {
                        if groups.len() < n {
                            groups.resize(n, Vec::new());
                        }
                        groups[n - 1] = levels(list);
                    }
                }
            } else if let Some(list) = list_after(body) {
                groups.push(levels(list));
            }
            if !groups.is_empty() {
                keys.push((code, groups));
            }
        }
        Keymap { keys }
    }

    /// The key and level (0 none, 1 Shift, 2 AltGr, 3 Shift and AltGr) that type `sym` in the
    /// layout `group` -- the lowest level of any key (a key with fewer layouts uses its first
    /// then, as XKB wraps the group).
    pub fn find(&self, sym: u32, group: usize) -> Option<(u32, usize)> {
        let mut best: Option<(u32, usize)> = None;
        for (code, groups) in &self.keys {
            let g = &groups[group % groups.len()];
            for (level, &s) in g.iter().enumerate().take(4) {
                if s == sym && best.is_none_or(|b| level < b.1) {
                    best = Some((*code, level));
                }
            }
        }
        best
    }

    /// whether any layout of it types `sym`
    pub fn has(&self, sym: u32) -> bool {
        self.keys.iter().any(|(_, groups)| groups.iter().any(|g| g.iter().take(4).any(|&s| s == sym)))
    }
}

/// what is between the first "[" of `s` and its "]"
fn list_after(s: &str) -> Option<&str> {
    let open = s.find('[')?;
    let close = s[open..].find(']')? + open;
    Some(&s[open + 1..close])
}

/// the keysyms of a list of levels ("a, A, ae, AE"; a level of several keysyms, "{ a, b }",
/// types none here)
fn levels(list: &str) -> Vec<u32> {
    let mut out = Vec::new();
    let mut multi = false;
    for part in list.split(',') {
        let t = part.trim();
        if t.starts_with('{') {
            multi = true;
        }
        if multi {
            if t.ends_with('}') {
                multi = false;
                out.push(0);
            }
            continue;
        }
        out.push(keysym_of(t));
    }
    out
}

/// a keysym's value from its name in a keymap (0: one not known here)
fn keysym_of(name: &str) -> u32 {
    let b = name.as_bytes();
    if b.len() == 1 && b[0].is_ascii_alphanumeric() {
        return b[0] as u32;
    }
    if let Some(hex) = name.strip_prefix("0x") {
        return u32::from_str_radix(hex, 16).unwrap_or(0);
    }
    if let Some(hex) = name.strip_prefix('U').filter(|h| h.len() >= 4 && h.bytes().all(|c| c.is_ascii_hexdigit())) {
        return u32::from_str_radix(hex, 16).map_or(0, |cp| if cp < 0x100 { cp } else { 0x0100_0000 + cp });
    }
    if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=35).contains(n)) {
        return 0xffbe + n - 1;
    }
    NAMES.iter().find(|(n, _)| *n == name).map_or(0, |(_, v)| *v)
}

/// the names of the keysyms known here (X11's keysymdef.h): the keys proto::KEYS names, the
/// modifiers, ASCII's signs and Latin-1
const NAMES: &[(&str, u32)] = &[
    ("Return", 0xff0d),
    ("Tab", 0xff09),
    ("Escape", 0xff1b),
    ("BackSpace", 0xff08),
    ("Delete", 0xffff),
    ("Insert", 0xff63),
    ("Home", 0xff50),
    ("Left", 0xff51),
    ("Up", 0xff52),
    ("Right", 0xff53),
    ("Down", 0xff54),
    ("Prior", 0xff55),
    ("Next", 0xff56),
    ("End", 0xff57),
    ("Menu", 0xff67),
    ("Shift_L", 0xffe1),
    ("Shift_R", 0xffe2),
    ("Control_L", 0xffe3),
    ("Control_R", 0xffe4),
    ("Alt_L", 0xffe9),
    ("Alt_R", 0xffea),
    ("Super_L", 0xffeb),
    ("Super_R", 0xffec),
    ("ISO_Level3_Shift", 0xfe03),
    ("EuroSign", 0x20ac),
    ("space", 0x20),
    ("exclam", 0x21),
    ("quotedbl", 0x22),
    ("numbersign", 0x23),
    ("dollar", 0x24),
    ("percent", 0x25),
    ("ampersand", 0x26),
    ("apostrophe", 0x27),
    ("parenleft", 0x28),
    ("parenright", 0x29),
    ("asterisk", 0x2a),
    ("plus", 0x2b),
    ("comma", 0x2c),
    ("minus", 0x2d),
    ("period", 0x2e),
    ("slash", 0x2f),
    ("colon", 0x3a),
    ("semicolon", 0x3b),
    ("less", 0x3c),
    ("equal", 0x3d),
    ("greater", 0x3e),
    ("question", 0x3f),
    ("at", 0x40),
    ("bracketleft", 0x5b),
    ("backslash", 0x5c),
    ("bracketright", 0x5d),
    ("asciicircum", 0x5e),
    ("underscore", 0x5f),
    ("grave", 0x60),
    ("braceleft", 0x7b),
    ("bar", 0x7c),
    ("braceright", 0x7d),
    ("asciitilde", 0x7e),
    ("nobreakspace", 0xa0),
    ("exclamdown", 0xa1),
    ("cent", 0xa2),
    ("sterling", 0xa3),
    ("currency", 0xa4),
    ("yen", 0xa5),
    ("brokenbar", 0xa6),
    ("section", 0xa7),
    ("diaeresis", 0xa8),
    ("copyright", 0xa9),
    ("ordfeminine", 0xaa),
    ("guillemotleft", 0xab),
    ("guillemetleft", 0xab),
    ("notsign", 0xac),
    ("hyphen", 0xad),
    ("registered", 0xae),
    ("macron", 0xaf),
    ("degree", 0xb0),
    ("plusminus", 0xb1),
    ("twosuperior", 0xb2),
    ("threesuperior", 0xb3),
    ("acute", 0xb4),
    ("mu", 0xb5),
    ("paragraph", 0xb6),
    ("periodcentered", 0xb7),
    ("cedilla", 0xb8),
    ("onesuperior", 0xb9),
    ("masculine", 0xba),
    ("ordmasculine", 0xba),
    ("guillemotright", 0xbb),
    ("guillemetright", 0xbb),
    ("onequarter", 0xbc),
    ("onehalf", 0xbd),
    ("threequarters", 0xbe),
    ("questiondown", 0xbf),
    ("Agrave", 0xc0),
    ("Aacute", 0xc1),
    ("Acircumflex", 0xc2),
    ("Atilde", 0xc3),
    ("Adiaeresis", 0xc4),
    ("Aring", 0xc5),
    ("AE", 0xc6),
    ("Ccedilla", 0xc7),
    ("Egrave", 0xc8),
    ("Eacute", 0xc9),
    ("Ecircumflex", 0xca),
    ("Ediaeresis", 0xcb),
    ("Igrave", 0xcc),
    ("Iacute", 0xcd),
    ("Icircumflex", 0xce),
    ("Idiaeresis", 0xcf),
    ("ETH", 0xd0),
    ("Eth", 0xd0),
    ("Ntilde", 0xd1),
    ("Ograve", 0xd2),
    ("Oacute", 0xd3),
    ("Ocircumflex", 0xd4),
    ("Otilde", 0xd5),
    ("Odiaeresis", 0xd6),
    ("multiply", 0xd7),
    ("Oslash", 0xd8),
    ("Ooblique", 0xd8),
    ("Ugrave", 0xd9),
    ("Uacute", 0xda),
    ("Ucircumflex", 0xdb),
    ("Udiaeresis", 0xdc),
    ("Yacute", 0xdd),
    ("THORN", 0xde),
    ("Thorn", 0xde),
    ("ssharp", 0xdf),
    ("agrave", 0xe0),
    ("aacute", 0xe1),
    ("acircumflex", 0xe2),
    ("atilde", 0xe3),
    ("adiaeresis", 0xe4),
    ("aring", 0xe5),
    ("ae", 0xe6),
    ("ccedilla", 0xe7),
    ("egrave", 0xe8),
    ("eacute", 0xe9),
    ("ecircumflex", 0xea),
    ("ediaeresis", 0xeb),
    ("igrave", 0xec),
    ("iacute", 0xed),
    ("icircumflex", 0xee),
    ("idiaeresis", 0xef),
    ("eth", 0xf0),
    ("ntilde", 0xf1),
    ("ograve", 0xf2),
    ("oacute", 0xf3),
    ("ocircumflex", 0xf4),
    ("otilde", 0xf5),
    ("odiaeresis", 0xf6),
    ("division", 0xf7),
    ("oslash", 0xf8),
    ("ooblique", 0xf8),
    ("ugrave", 0xf9),
    ("uacute", 0xfa),
    ("ucircumflex", 0xfb),
    ("udiaeresis", 0xfc),
    ("yacute", 0xfd),
    ("thorn", 0xfe),
    ("ydiaeresis", 0xff),
];
