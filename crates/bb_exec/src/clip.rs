// clip -- this machine's clipboard, for text pasted and copied in the live view
//
//   count() -> u64           another number once a program copied something (compared with one
//                            count() gave before; what set() does is not told of on every
//                            system)
//   get() -> Option<String>  its text, lines ended by \n (None: it is empty, or has no text);
//                            more than CLIP_MAX is an error
//   set(text)                the text goes into it, lines ended as the system wants them
//   release()                the live view is over: a text of set()'s that is still in there
//                            goes, so that a password pasted here does not stay behind
//
//   Windows  the clipboard of the window station this program runs in (a system service has
//            none anyone uses).  The text is kept out of Windows' clipboard history and its
//            cloud.
//   macOS    the pasteboard, through the C functions of the ApplicationServices framework
//            (they need no window).  The text carries the mark by which programs that keep
//            what was copied leave out passwords (org.nspasteboard.ConcealedType).
//   Linux    what the desktop has itself: desk/clip.rs
//
// Nothing here is called unless the main machine asks for a paste or a copy, or its live view
// is watched by someone (count() only): worker/src/clip.rs decides that.  No error tells what
// the clipboard holds.
#![allow(unsafe_code)]

use alloc::format;
use alloc::string::String;

use bb_core::proto::{clip_fits, CLIP_MAX};

#[cfg(target_os = "linux")]
use crate::desk::clip as imp;

/// what is said of a text of more than CLIP_MAX
pub fn too_large() -> String {
    format!("the text is larger than {} KB, the most that goes from one clipboard to the other at once", CLIP_MAX >> 10)
}

pub fn count() -> Result<u64, String> {
    #[cfg(bb_fake_desk)]
    if let Some(d) = crate::fake::clip_dir() {
        return Ok(crate::fake::count(&d));
    }
    imp::count()
}

pub fn get() -> Result<Option<String>, String> {
    #[cfg(bb_fake_desk)]
    if let Some(d) = crate::fake::clip_dir() {
        return crate::fake::get(&d);
    }
    match imp::get()?.map(|t| t.replace("\r\n", "\n")) {
        Some(t) if !clip_fits(&t) => Err(too_large()),
        t => Ok(t.filter(|t| !t.is_empty())),
    }
}

pub fn set(text: &str) -> Result<(), String> {
    if !clip_fits(text) {
        return Err(too_large());
    }
    #[cfg(bb_fake_desk)]
    if let Some(d) = crate::fake::clip_dir() {
        return crate::fake::set(&d, text);
    }
    imp::set(text)
}

pub fn release() {
    #[cfg(bb_fake_desk)]
    if let Some(d) = crate::fake::clip_dir() {
        return crate::fake::release(&d);
    }
    imp::release();
}

#[cfg(windows)]
mod imp {
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;

    use plat::sync::Mutex;

    #[link(name = "user32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn OpenClipboard(window: isize) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn IsClipboardFormatAvailable(format: u32) -> i32;
        fn GetClipboardData(format: u32) -> isize;
        fn SetClipboardData(format: u32, mem: isize) -> isize;
        fn GetClipboardSequenceNumber() -> u32;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
        fn CreateWindowExW(ex: u32, class: *const u16, name: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: isize, menu: isize, module: isize, param: isize) -> isize;
        fn DestroyWindow(window: isize) -> i32;
    }

    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn GlobalAlloc(flags: u32, len: usize) -> isize;
        fn GlobalFree(mem: isize) -> isize;
        fn GlobalLock(mem: isize) -> *mut u16;
        fn GlobalUnlock(mem: isize) -> i32;
        fn GlobalSize(mem: isize) -> usize;
        fn GetLastError() -> u32;
    }

    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 2;
    /// the parent of a window that is only there for messages, never shown
    const HWND_MESSAGE: isize = -3;

    /// what set() put there last, until release()
    static OURS: Mutex<Option<String>> = Mutex::new(None);

    fn last_error() -> u32 {
        // SAFETY: no arguments.
        unsafe { GetLastError() }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// the clipboard held open by this thread, closed when dropped; `window`: made for it, gone
    /// with it
    struct Open {
        window: isize,
    }

    impl Open {
        /// Open it (another program may have it open just now: tried for a little while).
        /// `write`: with a window, without which Windows takes no data.  It is destroyed right
        /// after, before another program's copy would wait for an answer of its.
        fn new(write: bool) -> Result<Open, String> {
            if crate::sys::in_service_session() {
                return Err(String::from("it runs as a system service, which has no clipboard anyone uses (the app, or bb-worker run in a terminal, has the one of whoever is logged in)"));
            }
            let window = if write {
                let class = wide("STATIC");
                // SAFETY: a class of the system's, its name ended by NUL; values otherwise.
                unsafe { CreateWindowExW(0, class.as_ptr(), core::ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE, 0, 0, 0) }
            } else {
                0
            };
            let open = Open { window };
            for _ in 0..40 {
                // SAFETY: a window of this thread, or none.
                if unsafe { OpenClipboard(window) } != 0 {
                    return Ok(open);
                }
                plat::sleep_ms(10);
            }
            let e = last_error();
            // (nothing to close: only the window goes)
            if window != 0 {
                // SAFETY: the window made above.
                unsafe { DestroyWindow(window) };
            }
            core::mem::forget(open);
            Err(format!("Windows did not open the clipboard (system error {}): another program holds it, or the machine is locked", e))
        }
    }

    impl Drop for Open {
        fn drop(&mut self) {
            // SAFETY: this thread opened it; the window is this thread's.
            unsafe {
                CloseClipboard();
                if self.window != 0 {
                    DestroyWindow(self.window);
                }
            }
        }
    }

    /// Put `data` there as `format` (the clipboard is open, and this thread's).
    fn put(format: u32, data: &[u16]) -> Result<(), String> {
        // SAFETY: the block is as long as the data; once Windows took it, it is Windows'.
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2);
            let p = if mem == 0 { core::ptr::null_mut() } else { GlobalLock(mem) };
            if p.is_null() {
                return Err(String::from("there is no memory for the text"));
            }
            core::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            GlobalUnlock(mem);
            if format == 0 || SetClipboardData(format, mem) == 0 {
                let e = last_error();
                GlobalFree(mem);
                return Err(format!("Windows did not take the text into the clipboard (system error {})", e));
            }
        }
        Ok(())
    }

    pub fn count() -> Result<u64, String> {
        // SAFETY: no arguments.
        Ok(unsafe { GetClipboardSequenceNumber() } as u64)
    }

    pub fn get() -> Result<Option<String>, String> {
        let _open = Open::new(false)?;
        // SAFETY: the clipboard is open: the block stays while it is, and is read no further
        // than it is long.
        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
                return Ok(None);
            }
            let mem = GetClipboardData(CF_UNICODETEXT);
            let p = if mem == 0 { core::ptr::null_mut() } else { GlobalLock(mem) };
            if p.is_null() {
                return Err(format!("the program that copied the text did not hand it over (system error {})", last_error()));
            }
            let all = core::slice::from_raw_parts(p, GlobalSize(mem) / 2);
            let text = &all[..all.iter().position(|&c| c == 0).unwrap_or(all.len())];
            // (one that is far too large is not turned into another encoding first)
            let r = if text.len() > 2 * super::CLIP_MAX { Err(super::too_large()) } else { Ok(Some(String::from_utf16_lossy(text))) };
            GlobalUnlock(mem);
            r
        }
    }

    pub fn set(text: &str) -> Result<(), String> {
        let _open = Open::new(true)?;
        // SAFETY: the clipboard is open.
        if unsafe { EmptyClipboard() } == 0 {
            return Err(format!("Windows did not empty the clipboard (system error {})", last_error()));
        }
        // (first, so that no program sees the text without it)
        let name = wide("ExcludeClipboardContentFromMonitorProcessing");
        // SAFETY: a name ended by NUL.
        let _ = put(unsafe { RegisterClipboardFormatW(name.as_ptr()) }, &[0]);
        put(CF_UNICODETEXT, &wide(&text.replace('\n', "\r\n")))?;
        *OURS.lock() = Some(String::from(text));
        Ok(())
    }

    pub fn release() {
        let Some(ours) = OURS.lock().take() else { return };
        if super::get().is_ok_and(|t| t.is_some_and(|t| t == ours))
            && let Ok(_open) = Open::new(true)
        {
            // SAFETY: the clipboard is open.
            unsafe { EmptyClipboard() };
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::ffi::c_void;

    use plat::sync::Mutex;

    type Ref = *const c_void;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn PasteboardCreate(name: Ref, out: *mut Ref) -> i32;
        fn PasteboardSynchronize(board: Ref) -> u32;
        fn PasteboardClear(board: Ref) -> i32;
        fn PasteboardGetItemCount(board: Ref, out: *mut usize) -> i32;
        fn PasteboardGetItemIdentifier(board: Ref, index: isize, out: *mut *mut c_void) -> i32;
        fn PasteboardCopyItemFlavorData(board: Ref, item: *mut c_void, kind: Ref, out: *mut Ref) -> i32;
        fn PasteboardPutItemFlavor(board: Ref, item: *mut c_void, kind: Ref, data: Ref, flags: u32) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(p: Ref);
        fn CFStringCreateWithBytes(alloc: Ref, bytes: *const u8, len: isize, encoding: u32, external: u8) -> Ref;
        fn CFDataCreate(alloc: Ref, bytes: *const u8, len: isize) -> Ref;
        fn CFDataGetBytePtr(data: Ref) -> *const u8;
        fn CFDataGetLength(data: Ref) -> isize;
    }

    /// PasteboardSynchronize: another program changed it since the last time; what is in it is
    /// this program's
    const MODIFIED: u32 = 1;
    const OWNER: u32 = 2;
    const UTF8: u32 = 0x0800_0100;
    const TEXT: &str = "public.utf8-plain-text";
    const CONCEALED: &str = "org.nspasteboard.ConcealedType";

    /// an object of Core Foundation's, let go of when dropped
    struct Cf(Ref);

    impl Drop for Cf {
        fn drop(&mut self) {
            // SAFETY: an object this value owns (never null: string(), data()).
            unsafe { CFRelease(self.0) };
        }
    }

    fn made(r: Ref) -> Result<Cf, String> {
        if r.is_null() { Err(String::from("there is no memory for the text")) } else { Ok(Cf(r)) }
    }

    fn string(s: &str) -> Result<Cf, String> {
        // SAFETY: as many bytes as said, copied.
        made(unsafe { CFStringCreateWithBytes(core::ptr::null(), s.as_ptr(), s.len() as isize, UTF8, 0) })
    }

    fn data(b: &[u8]) -> Result<Cf, String> {
        // SAFETY: as many bytes as said, copied.
        made(unsafe { CFDataCreate(core::ptr::null(), b.as_ptr(), b.len() as isize) })
    }

    /// the pasteboard, made at the first use, and how often another program changed it
    struct Board {
        board: usize,
        count: u64,
        /// set() put a text there, which release() takes out again
        ours: bool,
    }

    static BOARD: Mutex<Board> = Mutex::new(Board { board: 0, count: 0, ours: false });

    impl Board {
        /// The pasteboard, with what other programs did to it known -> it, and
        /// PasteboardSynchronize's flags.
        fn get(&mut self) -> Result<(Ref, u32), String> {
            if self.board == 0 {
                let name = string("com.apple.pasteboard.clipboard")?;
                let mut board: Ref = core::ptr::null();
                // SAFETY: a string, and a place for the object.
                let e = unsafe { PasteboardCreate(name.0, &mut board) };
                if e != 0 || board.is_null() {
                    return Err(format!("macOS gives this program no clipboard (error {}): it has to run in the session of whoever is logged in", e));
                }
                self.board = board as usize;
            }
            let board = self.board as Ref;
            // SAFETY: the pasteboard made above; one thread at a time (BOARD).
            let flags = unsafe { PasteboardSynchronize(board) };
            if flags & MODIFIED != 0 {
                self.count += 1;
            }
            Ok((board, flags))
        }
    }

    pub fn count() -> Result<u64, String> {
        let mut b = BOARD.lock();
        b.get()?;
        Ok(b.count)
    }

    pub fn get() -> Result<Option<String>, String> {
        let mut b = BOARD.lock();
        let (board, _) = b.get()?;
        let kind = string(TEXT)?;
        let mut n = 0usize;
        // SAFETY: the pasteboard and places for what it says.
        if unsafe { PasteboardGetItemCount(board, &mut n) } != 0 {
            return Ok(None);
        }
        for i in 1..=n.min(64) as isize {
            let mut item: *mut c_void = core::ptr::null_mut();
            let mut d: Ref = core::ptr::null();
            // SAFETY: an item there is; the data is this function's to let go of.
            if unsafe { PasteboardGetItemIdentifier(board, i, &mut item) != 0 || PasteboardCopyItemFlavorData(board, item, kind.0, &mut d) != 0 } {
                continue;
            }
            let Ok(d) = made(d) else { continue };
            // SAFETY: the data's own bytes, as many as it says, while it lives.
            let bytes: Vec<u8> = unsafe {
                let len = CFDataGetLength(d.0) as usize;
                if len > super::CLIP_MAX {
                    return Err(super::too_large());
                }
                if len == 0 { Vec::new() } else { core::slice::from_raw_parts(CFDataGetBytePtr(d.0), len).to_vec() }
            };
            return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
        }
        Ok(None)
    }

    pub fn set(text: &str) -> Result<(), String> {
        let mut b = BOARD.lock();
        let (board, _) = b.get()?;
        let (kind, concealed, bytes, mark) = (string(TEXT)?, string(CONCEALED)?, data(text.as_bytes())?, data(b"1")?);
        // SAFETY: the pasteboard, strings and data that live during the calls; the item is a
        // number of this program's own choice.
        let e = unsafe {
            let e = PasteboardClear(board);
            PasteboardSynchronize(board);
            if e != 0 {
                e
            } else {
                let item = core::ptr::without_provenance_mut::<c_void>(1);
                PasteboardPutItemFlavor(board, item, concealed.0, mark.0, 0);
                PasteboardPutItemFlavor(board, item, kind.0, bytes.0, 0)
            }
        };
        if e != 0 {
            return Err(format!("macOS did not take the text into the clipboard (error {})", e));
        }
        b.ours = true;
        Ok(())
    }

    pub fn release() {
        let mut b = BOARD.lock();
        if !core::mem::take(&mut b.ours) {
            return;
        }
        if let Ok((board, flags)) = b.get()
            && flags & OWNER != 0
        {
            // SAFETY: the pasteboard, with this program's text in it.
            unsafe { PasteboardClear(board) };
        }
    }
}
