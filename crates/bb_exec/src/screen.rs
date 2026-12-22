// screen -- a picture of the machine's screen, as a PNG file or in memory
//
//   capture(path) -> (width, height)   take it, write it to `path`
//   png_size(bytes) -> (width, height) what a PNG file says of itself
//   grab(scratch) -> Grab              take it into memory, with the screens it shows
//   grab_screen(scratch, n) -> Shown   the live view's: all screens, or the n-th of them, and
//                                      where it lies (Place: the mouse's places in it map
//                                      through it)
//   png(w, h, pixels)                  pixels as a PNG file
//   tile_encode / tile_decode          a tile of the live view (proto::LiveFrame) and back
//
//   Windows  GDI (sys::screen): all screens together, in their own pixels whatever the
//            scaling; written here as PNG (RGB, the "sub" filter, zlib).  A worker that runs as
//            a system service has no screen.
//   macOS    screencapture: the main display (-D n: the n-th one).  The program needs the right
//            "Screen Recording" (System Settings, Privacy & Security): without it the system
//            shows the desktop's background only, and asks whoever sits there once.
//   Linux    what the desktop has itself (desk/): GNOME's remote desktop on Wayland, KWin's
//            ScreenShot2 on KDE, the X protocol on X11 desktops -- on the display this program
//            was started in (DISPLAY, WAYLAND_DISPLAY: the app in the background has it, a
//            service or a session over ssh has none).  Other Wayland compositors: the first of
//            grim, gnome-screenshot, spectacle, xfce4-screenshooter, import, scrot that is there.
//   release()  the desktop's session of the live view ends (Linux: GNOME's sharing sign goes)
//   quick()    whether pictures come quickly here (not one system program run for each)

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::proto::{LiveScreen, LIVE_TILE};

/// the first bytes of every PNG file
const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Take a picture of the screen and write it to `path` (PNG) -> its width and height.
pub fn capture(path: &str) -> Result<(u32, u32), String> {
    plat::delete(path);
    #[cfg(bb_fake_desk)]
    if let Some(d) = crate::fake::dir() {
        let g = crate::fake::screen(&d).grab;
        return if bb_core::util::put_file(path, &png(g.width, g.height, &g.px)) { Ok((g.width, g.height)) } else { Err(format!("{} cannot be written", path)) };
    }
    #[cfg(target_os = "linux")]
    {
        // (a session of a live view stays; one made for this picture only goes again)
        let held = crate::desk::held();
        if let Some(g) = crate::desk::grab() {
            if !held {
                crate::desk::close();
            }
            let g = g?;
            return if bb_core::util::put_file(path, &png(g.width, g.height, &g.px)) { Ok((g.width, g.height)) } else { Err(format!("{} cannot be written", path)) };
        }
    }
    take(path)?;
    let bytes = plat::read_file(path).ok_or("the picture was not written")?;
    png_size(&bytes).ok_or_else(|| {
        plat::delete(path);
        String::from("what was written is no PNG picture")
    })
}

/// the width and height a PNG file gives in its header
pub fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || bytes[..8] != SIGNATURE || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let be = |at: usize| u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    Some((be(16), be(20)))
}

#[cfg(windows)]
fn take(path: &str) -> Result<(), String> {
    let (w, h, px) = crate::sys::screen(None)?;
    if bb_core::util::put_file(path, &png(w, h, &px)) { Ok(()) } else { Err(format!("{} cannot be written", path)) }
}

/// B, G, R, x pixels (top row first) as a PNG file: RGB, every row with the filter "sub"
/// (a screen's flat areas then compress to almost nothing)
pub fn png(w: u32, h: u32, bgrx: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((w as usize * 3 + 1) * h as usize);
    for row in bgrx.chunks_exact(w as usize * 4).take(h as usize) {
        raw.push(1);
        let mut left = [0u8; 3];
        for p in row.chunks_exact(4) {
            let rgb = [p[2], p[1], p[0]];
            raw.extend_from_slice(&[rgb[0].wrapping_sub(left[0]), rgb[1].wrapping_sub(left[1]), rgb[2].wrapping_sub(left[2])]);
            left = rgb;
        }
    }
    let mut out = Vec::from(SIGNATURE);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    // 8 bits per channel, RGB, deflate, the adaptive filters, not interlaced
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &img_core::deflate::zlib_deflate(&raw, 6));
    chunk(&mut out, b"IEND", &[]);
    out
}

/// a chunk: its length, type, data, and the CRC-32 of type and data
fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = img_core::checksum::crc32(0, &out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

#[cfg(target_os = "macos")]
fn take(path: &str) -> Result<(), String> {
    // -x: no sound; the whole screen (all of them: the main one is enough to see what goes on)
    match crate::tools::run_brief("/usr/sbin/screencapture", &["-x", "-t", "png", path], 30_000) {
        Some((0, _)) if plat::file_exists(path) == 1 => Ok(()),
        Some((_, out)) => Err(format!(
            "screencapture took no picture{}{} -- the worker needs the right \"Screen Recording\" (System Settings, Privacy & Security)",
            if out.trim().is_empty() { "" } else { ": " },
            out.trim()
        )),
        None => Err(String::from("screencapture did not answer")),
    }
}

/// The live view is over: the desktop's session for it ends (Linux; elsewhere there is none).
pub fn release() {
    #[cfg(target_os = "linux")]
    crate::desk::release();
    #[cfg(windows)]
    crate::sys::release_screen();
}

/// Whether whoever sits at the machine ended the desktop's session of the live view (GNOME's
/// "Stop"; it let go of the buttons the session held then).  Elsewhere never.
pub fn stopped_here() -> bool {
    #[cfg(target_os = "linux")]
    return crate::desk::stopped();
    #[cfg(not(target_os = "linux"))]
    false
}

/// Whether pictures of the screen come quickly here: Windows; Linux while the desktop's own
/// session is held; macOS while the system gives them itself (elsewhere a program is run for
/// each picture).
pub fn quick() -> bool {
    #[cfg(target_os = "linux")]
    return crate::desk::held();
    #[cfg(target_os = "macos")]
    return QUICK.load(core::sync::atomic::Ordering::Relaxed);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    cfg!(windows)
}

/// macOS: the last picture came without screencapture
#[cfg(target_os = "macos")]
static QUICK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// macOS: a picture of a display (0: the main one) from the system itself
#[cfg(target_os = "macos")]
fn quick_display(id: u32) -> Option<Grab> {
    let g = crate::sys::display_picture(id).map(|(width, height, px)| Grab { width, height, px, screens: Vec::new() });
    QUICK.store(g.is_some(), core::sync::atomic::Ordering::Relaxed);
    g
}

/// a Wayland compositor without a way of its own (desk/): the system's tools
#[cfg(target_os = "linux")]
fn take(path: &str) -> Result<(), String> {
    let wayland = plat::env("WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty());
    let x11 = plat::env("DISPLAY").is_some_and(|d| !d.is_empty());
    if !wayland && !x11 {
        return Err(String::from("this worker has no display (DISPLAY, WAYLAND_DISPLAY): it runs as a service or was started over ssh -- the app in the background has the screen of whoever is logged in"));
    }
    let tools: [(&str, &[&str], bool); 7] = [
        ("grim", &[], true),
        ("gnome-screenshot", &["-f"], true),
        ("spectacle", &["-b", "-n", "-f", "-o"], true),
        ("xfce4-screenshooter", &["-f", "-s"], true),
        ("import", &["-window", "root"], false),
        ("scrot", &["-o"], false),
        ("scrot", &[], false),
    ];
    // (a desktop with a way of its own that gave no session just now: said, too)
    let why = crate::desk::why_not();
    let mut tried = alloc::vec::Vec::new();
    for (tool, args, on_wayland) in tools {
        if (wayland && !on_wayland) || plat::process::find(tool).is_none() {
            continue;
        }
        let mut all: alloc::vec::Vec<&str> = args.to_vec();
        all.push(path);
        match crate::tools::run_brief(tool, &all, 30_000) {
            Some((0, _)) if plat::file_exists(path) == 1 => return Ok(()),
            Some((code, out)) => tried.push(format!("{} ({}{}{})", tool, code, if out.trim().is_empty() { "" } else { ": " }, out.trim().lines().next().unwrap_or(""))),
            None => tried.push(format!("{} (no answer)", tool)),
        }
        plat::delete(path);
    }
    if tried.is_empty() {
        return Err(match why {
            Some(w) => format!("{} -- and no program for pictures of the screen is installed", w),
            None if wayland => String::from("this desktop has no way of its own for pictures of the screen, and no program for them is installed: grim (sway, Hyprland), for example"),
            None => String::from("no program for pictures of the screen is installed: for example scrot, or ImageMagick's import"),
        });
    }
    let e = format!("no picture of the screen could be taken: {}", tried.join(", "));
    Err(match why {
        Some(w) => format!("{} -- and {}", w, e),
        None => e,
    })
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn take(_path: &str) -> Result<(), String> {
    Err(String::from("pictures of the screen are not made on this system"))
}

/// a picture of the screen in memory: B, G, R, x for each pixel, the top row first, rows
/// without gaps
#[derive(Clone, Default)]
pub struct Grab {
    pub width: u32,
    pub height: u32,
    pub px: Vec<u8>,
    /// the screens (monitors) it shows, in its pixels, where the system tells them (none: one,
    /// or not known)
    pub screens: Vec<LiveScreen>,
}

/// Where a picture of the live view lies: its corner in the picture of all screens and that
/// picture's size (`full` (0, 0): it is that picture itself), on macOS the display it shows (0:
/// the main one).  The mouse and keyboard's places in it are mapped through it (input.rs) --
/// each with the place of the picture it was made on.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub full: (u32, u32),
    pub display: u32,
}

/// a picture of the live view, and what it shows
pub struct Shown {
    pub grab: Grab,
    /// the machine's screens (none where it has one, or does not tell)
    pub screens: Vec<LiveScreen>,
    /// the one the picture shows: 0 all; a screen that is not there shows all, on macOS the
    /// main display
    pub screen: u32,
    pub place: Place,
}

/// The live view's picture: of all screens (`screen` 0), or of the n-th of them.
pub fn grab_screen(scratch: &str, screen: u32) -> Result<Shown, String> {
    #[cfg(bb_fake_desk)]
    if let Some(d) = crate::fake::dir() {
        return Ok(crate::fake::screen(&d));
    }
    #[cfg(target_os = "macos")]
    {
        let displays = crate::sys::displays();
        if displays.len() > 1 {
            // (screencapture takes one display a picture: the main one stands for all of them)
            let n = if (1..=displays.len() as u32).contains(&screen) { screen } else { 1 };
            let grab = match quick_display(displays[n as usize - 1].0) {
                Some(g) => g,
                None => take_display(scratch, n)?,
            };
            let place = Place { display: displays[n as usize - 1].0, ..Place::default() };
            return Ok(Shown { grab, screens: displays.into_iter().map(|d| d.1).collect(), screen: n, place });
        }
    }
    // (Windows: the one screen alone is read, not all of them and then cut)
    #[cfg(windows)]
    {
        let mut screens = crate::sys::screens();
        screens.sort_by_key(|s| (s.x, s.y));
        if screens.len() > 1
            && let Some(s) = screen.checked_sub(1).and_then(|i| screens.get(i as usize))
        {
            let full = screens.iter().fold((0, 0), |(w, h), s| (w.max(s.x as u32 + s.width), h.max(s.y as u32 + s.height)));
            let place = Place { x: s.x, y: s.y, full, display: 0 };
            let (width, height, px) = crate::sys::screen(Some([s.x, s.y, s.width as i32, s.height as i32]))?;
            return Ok(Shown { grab: Grab { width, height, px, screens: Vec::new() }, screens, screen, place });
        }
    }
    let mut g = grab(scratch)?;
    // (counted from left to right, as they stand)
    let mut screens = core::mem::take(&mut g.screens);
    screens.sort_by_key(|s| (s.x, s.y));
    if screens.len() < 2 {
        return Ok(Shown { grab: g, screens: Vec::new(), screen: 0, place: Place::default() });
    }
    let Some(s) = screen.checked_sub(1).and_then(|i| screens.get(i as usize)) else {
        return Ok(Shown { grab: g, screens, screen: 0, place: Place::default() });
    };
    // (the screen as far as it lies in the picture)
    let x0 = s.x.clamp(0, g.width as i32) as u32;
    let y0 = s.y.clamp(0, g.height as i32) as u32;
    let x1 = (s.x as i64 + s.width as i64).clamp(0, g.width as i64) as u32;
    let y1 = (s.y as i64 + s.height as i64).clamp(0, g.height as i64) as u32;
    if x1 <= x0 || y1 <= y0 {
        return Ok(Shown { grab: g, screens, screen: 0, place: Place::default() });
    }
    let (w, h) = (x1 - x0, y1 - y0);
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for r in y0..y1 {
        let at = ((r * g.width + x0) * 4) as usize;
        px.extend_from_slice(&g.px[at..at + (w * 4) as usize]);
    }
    let place = Place { x: x0 as i32, y: y0 as i32, full: (g.width, g.height), display: 0 };
    Ok(Shown { grab: Grab { width: w, height: h, px, screens: Vec::new() }, screens, screen, place })
}

/// one display of several (macOS): screencapture -D, 1 the main one
#[cfg(target_os = "macos")]
fn take_display(scratch: &str, n: u32) -> Result<Grab, String> {
    plat::delete(scratch);
    let d = format!("-D{}", n);
    match crate::tools::run_brief("/usr/sbin/screencapture", &["-x", &d, "-t", "png", scratch], 30_000) {
        Some((0, _)) if plat::file_exists(scratch) == 1 => {}
        Some((_, out)) => {
            return Err(format!(
                "screencapture took no picture of display {}{}{} -- the worker needs the right \"Screen Recording\" (System Settings, Privacy & Security)",
                n,
                if out.trim().is_empty() { "" } else { ": " },
                out.trim()
            ))
        }
        None => return Err(String::from("screencapture did not answer")),
    }
    let bytes = plat::read_file(scratch);
    plat::delete(scratch);
    decode(&bytes.ok_or("the picture was not written")?)
}

/// a PNG file the system's tool wrote -> its pixels
#[cfg(not(windows))]
fn decode(bytes: &[u8]) -> Result<Grab, String> {
    let sf: gfx::Surface = img_png::decode_pargb(bytes).filter(|s| s.w > 0 && s.h > 0).ok_or("the picture of the screen cannot be read")?;
    let (w, h, stride) = (sf.w as usize, sf.h as usize, sf.stride as usize);
    let mut px = Vec::with_capacity(w * h * 4);
    for row in sf.px.chunks(stride).take(h) {
        px.extend_from_slice(&row[..w * 4]);
    }
    Ok(Grab { width: w as u32, height: h as u32, px, screens: Vec::new() })
}

/// Take a picture of the screen into memory.  `scratch`: a file the system's tool writes
/// first (macOS, Linux without a way of its own), gone again afterwards.
pub fn grab(scratch: &str) -> Result<Grab, String> {
    #[cfg(windows)]
    {
        let _ = scratch;
        let (width, height, px) = crate::sys::screen(None)?;
        Ok(Grab { width, height, px, screens: crate::sys::screens() })
    }
    #[cfg(target_os = "linux")]
    if let Some(g) = crate::desk::grab() {
        return g;
    }
    #[cfg(target_os = "macos")]
    if let Some(g) = quick_display(0) {
        return Ok(g);
    }
    #[cfg(not(windows))]
    {
        take(scratch)?;
        let bytes = plat::read_file(scratch);
        plat::delete(scratch);
        decode(&bytes.ok_or("the picture was not written")?)
    }
}

/// where the tile (tx, ty) of a picture of `width` x `height` lies: x, y, width, height
pub fn tile_rect(width: u32, height: u32, tx: u32, ty: u32) -> (u32, u32, u32, u32) {
    let (x, y) = (tx * LIVE_TILE, ty * LIVE_TILE);
    (x, y, LIVE_TILE.min(width.saturating_sub(x)), LIVE_TILE.min(height.saturating_sub(y)))
}

/// whether two pictures of one size have the same pixels in the tile (tx, ty)
pub fn tile_same(a: &Grab, b: &Grab, tx: u32, ty: u32) -> bool {
    if a.width != b.width || a.height != b.height {
        return false;
    }
    let (x, y, w, h) = tile_rect(a.width, a.height, tx, ty);
    (y..y + h).all(|r| {
        let at = ((r * a.width + x) * 4) as usize;
        let n = (w * 4) as usize;
        a.px.get(at..at + n) == b.px.get(at..at + n)
    })
}

/// The tile (tx, ty) of a picture as it travels: deflate_rows.
pub fn tile_encode(g: &Grab, tx: u32, ty: u32) -> Vec<u8> {
    let (x, y, w, h) = tile_rect(g.width, g.height, tx, ty);
    deflate_rows(g, x, y, w, h)
}

/// A tile as tile_encode made it, `w` x `h` pixels -> its pixels as B, G, R, 255 (None: it
/// is damaged).
pub fn tile_decode(enc: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    inflate_rows(enc, w, h)
}

/// A rectangle of a picture without loss: its rows of B, G, R, each with PNG's filter "sub",
/// deflated (zlib, the fast level: a live view waits for it).
pub fn deflate_rows(g: &Grab, x: u32, y: u32, w: u32, h: u32) -> Vec<u8> {
    let mut raw = Vec::with_capacity((w * h * 3) as usize);
    for r in y..y + h {
        let at = ((r * g.width + x) * 4) as usize;
        let mut left = [0u8; 3];
        for p in g.px[at..at + (w * 4) as usize].chunks_exact(4) {
            let c = [p[0], p[1], p[2]];
            raw.extend_from_slice(&[c[0].wrapping_sub(left[0]), c[1].wrapping_sub(left[1]), c[2].wrapping_sub(left[2])]);
            left = c;
        }
    }
    img_core::deflate::zlib_deflate(&raw, 1)
}

/// what deflate_rows made of `w` x `h` pixels -> them as B, G, R, 255 (None: it is damaged)
pub fn inflate_rows(enc: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    let n = (w * h * 3) as usize;
    let mut raw = alloc::vec![0u8; n];
    if img_core::inflate::zlib_inflate(enc, &mut raw).ok()? != n {
        return None;
    }
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for row in raw.chunks_exact((w * 3) as usize) {
        let mut left = [0u8; 3];
        for p in row.chunks_exact(3) {
            let c = [p[0].wrapping_add(left[0]), p[1].wrapping_add(left[1]), p[2].wrapping_add(left[2])];
            out.extend_from_slice(&[c[0], c[1], c[2], 255]);
            left = c;
        }
    }
    Some(out)
}
