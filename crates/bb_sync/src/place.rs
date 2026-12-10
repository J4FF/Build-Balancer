// place -- an open folder of somebody's, and a new file in it
//
//   Place::open(path), .open_dir(rel)    a folder that is held: what is done in it happens in
//                                        this very folder, whatever is put in its place
//   .lstat .read_dir .open_file .mkdir   what is in it, never through a link
//   .create() -> New                     a new file under a name of its own
//   New::put(name, replace)              ... which takes its place in one step when it is
//                                        complete; one that does not is gone when it is dropped
//   .old(name) -> Old, .replace(new)     a file that is to be replaced as it is now: read it
//                                        first; one that changed since then stays
//   .disk() -> Disk                      what is free where the folder is
//
// On Linux and macOS plat::fs::Dir does all of it but the last step: its rename() writes over
// whatever has the name by then.  On Windows (JFLib 0.2.1) it does not hold the folder: it
// opens it for its attributes only, and Windows does not count such a handle when somebody
// wants to move the folder; its calls then go by path, into whatever is there now.  So here
//
//   - a folder is held by a handle that counts.  Nobody moves or removes it meanwhile; one
//     that somebody holds to do just that is not opened at all
//   - folders and files are made and opened from that handle (NtCreateFile with a root).  An
//     empty folder can still be turned into a junction where it is: what is tried from its
//     handle fails then
//   - a file is read, written, renamed and dropped by its own handle
//
// What stays by path on Windows is looking: lstat() and read_dir().
//
// The one file of this crate with `unsafe`: Windows calls through raw-dylib imports, Linux
// through the system calls of rt::os, macOS through libSystem.
#![allow(unsafe_code)]

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use bb_core::util::new_id;
use plat::fs::{Dir, DirEntry, Meta};

use crate::scan::Content;

/// an open folder
#[derive(Clone)]
pub struct Place(Arc<Held>);

struct Held {
    dir: Dir,
    hold: sys::Hold,
    _up: Option<Place>,
}

impl Place {
    /// the folder `path` (a link to it is followed)
    pub fn open(path: &str) -> Option<Place> {
        Place::of(Dir::open(path)?, sys::Hold::open(path)?, None)
    }

    /// (both have to be the same folder: something may have come in between)
    fn of(dir: Dir, hold: sys::Hold, up: Option<Place>) -> Option<Place> {
        let m = dir.lstat("")?;
        (hold.id()? == (m.dev, m.ino)).then(|| Place(Arc::new(Held { dir, hold, _up: up })))
    }

    /// a folder below this one ("a/b"); None where there is none, or a link is on the way
    pub fn open_dir(&self, rel: &str) -> Option<Place> {
        let mut at = self.clone();
        for name in rel.split(|c| c == '/' || (cfg!(windows) && c == '\\')) {
            let next = Place::of(at.0.dir.open_dir(name)?, at.0.hold.open_dir(name)?, Some(at))?;
            at = next;
        }
        Some(at)
    }

    pub fn path(&self) -> &str {
        self.0.dir.path()
    }

    /// what `name` is ("": the folder itself), a link as the link
    pub fn lstat(&self, name: &str) -> Option<Meta> {
        self.0.dir.lstat(name)
    }

    /// all of it; None also where the system cut it short
    pub fn read_dir(&self) -> Option<Vec<DirEntry>> {
        sys::read_dir(&self.0)
    }

    /// a regular file, to read
    pub fn open_file(&self, name: &str) -> Option<Reader> {
        sys::Reader::open(&self.0, name).map(Reader)
    }

    /// false also where the name is taken
    pub fn mkdir(&self, name: &str) -> bool {
        sys::mkdir(&self.0, name)
    }

    /// Let those who may read a file run it (Windows: nothing to do).  `was`: lstat() of the
    /// one that is meant; false also where it changed, or the name leads to another by now.
    pub fn make_program(&self, name: &str, was: &Meta) -> bool {
        sys::make_program(&self.0, name, was)
    }

    /// how much is free on the disk the folder is on, asked of the folder itself
    pub fn disk(&self) -> Option<Disk> {
        sys::disk(&self.0)
    }

    /// a file that is there and is to be replaced
    pub fn old(&self, name: &str) -> Option<Old> {
        let file = sys::Old::open(&self.0, name)?;
        Some(Old { at: self.clone(), name: String::from(name), file })
    }

    pub fn create(&self) -> Option<New> {
        let name = hidden();
        let file = sys::Part::create(&self.0, &name)?;
        Some(New { at: self.clone(), name, file, there: false })
    }
}

/// a name nobody else has, for a file on its way
fn hidden() -> String {
    format!(".{}.part", new_id("f"))
}

/// the disk a folder is on
pub struct Disk {
    pub free: u64,
    /// a number for what that is free of: volumes that share their space (btrfs, APFS) have the
    /// same one, others never
    pub pool: u64,
}

/// a file that is being read
pub struct Reader(sys::Reader);

impl Content for Reader {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Option<usize> {
        self.0.read_at(off, buf)
    }
}

/// what came of New::put
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Put {
    Done,
    /// the name is taken, and what has it stays
    Taken,
    Failed,
}

/// a new file that is being written
pub struct New {
    at: Place,
    name: String,
    file: sys::Part,
    there: bool,
}

impl New {
    /// the folder it is in, and its name until it has its own
    pub fn at(&self) -> &Place {
        &self.at
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn write_at(&self, off: u64, data: &[u8]) -> bool {
        self.file.write_at(off, data)
    }

    /// It is complete (`exec`: a program): on the disk, so that the name never stands for half
    /// of it.
    pub fn sync(&self, exec: bool) -> bool {
        self.file.sync(exec)
    }

    /// Give it its name.  Without `replace` a name that is taken stays what it is, also when it
    /// was taken just now.
    pub fn put(&mut self, name: &str, replace: bool) -> Put {
        let r = self.file.put(&self.at.0, &self.name, name, replace);
        self.there = r == Put::Done;
        r
    }
}

impl Drop for New {
    fn drop(&mut self) {
        if !self.there {
            self.file.remove(&self.at.0, &self.name);
        }
    }
}

/// A file that is to be replaced.  On Windows nobody changes it while this lives.
pub struct Old {
    at: Place,
    name: String,
    file: sys::Old,
}

/// what came of Old::replace
#[derive(Clone, PartialEq, Debug)]
pub enum Swap {
    Done,
    /// it is not what it was, or another one has its name now: what is there stays
    Changed,
    Failed,
    /// ... and it has this name now, as its own was taken in that moment
    Kept(String),
    /// done, but the old one could not be removed: it has this name now
    Left(String),
}

impl Content for Old {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Option<usize> {
        self.file.read_at(off, buf)
    }
}

impl Old {
    /// `new` takes its place, if it is what it was when old() opened it.  It is put aside first
    /// and looked at there: a rename over it would also take a file that came there just now.
    pub fn replace(self, mut new: New) -> Swap {
        let (d, aside) = (&self.at.0, hidden());
        match self.file.put_aside(d, &self.name, &aside) {
            Put::Done => {}
            Put::Taken => return Swap::Changed,
            Put::Failed => return Swap::Failed,
        }
        let r = match self.file.is_at(d, &aside).then(|| new.put(&self.name, false)) {
            Some(Put::Done) => {
                return if self.file.remove(d, &aside) { Swap::Done } else { Swap::Left(aside) };
            }
            Some(Put::Failed) => Swap::Failed,
            _ => Swap::Changed,
        };
        if self.file.put_back(d, &aside, &self.name) {
            return r;
        }
        let kept = match self.name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()) {
            Some((stem, ext)) => format!("{} ({}).{}", stem, new_id("kept"), ext),
            None => format!("{} ({})", self.name, new_id("kept")),
        };
        Swap::Kept(if self.file.keep(d, &aside, &kept) { kept } else { aside })
    }
}

#[cfg(windows)]
mod sys {
    use super::{Disk, Held, Put};
    use alloc::vec::Vec;
    use plat::fs::{DirEntry, Meta};

    const READ_DATA: u32 = 1; // of a folder: list it
    const TRAVERSE: u32 = 0x20;
    const READ_ATTRIBUTES: u32 = 0x80;
    const DELETE: u32 = 0x1_0000;
    const SYNCHRONIZE: u32 = 0x10_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FOLDER: u32 = READ_DATA | TRAVERSE | READ_ATTRIBUTES | SYNCHRONIZE;

    const SHARE_READ: u32 = 1;
    const SHARE_WRITE: u32 = 2;
    const SHARE_ALL: u32 = 7;

    const OPEN_EXISTING: u32 = 3;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const INVALID: isize = -1;

    // NtCreateFile: what is to be there, and how
    const OPEN: u32 = 1;
    const CREATE: u32 = 2;
    const DIRECTORY_FILE: u32 = 1;
    const SYNCHRONOUS: u32 = 0x20;
    const NON_DIRECTORY_FILE: u32 = 0x40;
    const BACKUP_INTENT: u32 = 0x4000;
    const OPEN_REPARSE_POINT: u32 = 0x20_0000;
    const CASE_INSENSITIVE: u32 = 0x40;
    const ATTR_NORMAL: u32 = 0x80;

    // NtSetInformationFile
    const RENAME: u32 = 10;
    const DISPOSITION: u32 = 13;
    const DISPOSITION_EX: u32 = 64;
    const RENAME_EX: u32 = 65;
    const REPLACE: u32 = 1;
    const POSIX: u32 = 2;
    /// DISPOSITION_EX: it goes at once, also one that is only to be read
    const GONE: u32 = 1 | POSIX | 0x10;

    /// NtQueryVolumeInformationFile: FILE_FS_FULL_SIZE_INFORMATION
    const FULL_SIZE: u32 = 7;

    const NAME_INVALID: u32 = 0xC000_0033;
    const COLLISION: u32 = 0xC000_0035;
    const ACCESS_DENIED: u32 = 0xC000_0022;
    const SHARING_VIOLATION: u32 = 0xC000_0043;

    const ERROR_HANDLE_EOF: u32 = 38;

    const ATTRIBUTE_TAG_INFO: u32 = 9;
    const ATTR_REPARSE: u32 = 0x400;
    /// of a reparse tag: the name stands for another one (a symbolic link, a junction)
    const NAME_SURROGATE: u32 = 0x2000_0000;

    /// UNICODE_STRING: lengths in bytes
    #[repr(C)]
    struct Name {
        len: u16,
        max: u16,
        text: *const u16,
    }

    /// OBJECT_ATTRIBUTES
    #[repr(C)]
    struct Object {
        len: u32,
        root: isize,
        name: *const Name,
        attributes: u32,
        security: usize,
        quality: usize,
    }

    /// OVERLAPPED: the place in the file
    #[repr(C)]
    struct Overlapped {
        internal: [usize; 2],
        off: [u32; 2],
        event: isize,
    }

    /// FILE_RENAME_INFORMATION(_EX), with the one thing it needs of its name: where it begins
    #[repr(C)]
    struct RenameTo {
        flags: u32,
        root: isize,
        len: u32,
        name: [u16; 0],
    }

    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn CreateFileW(path: *const u16, access: u32, share: u32, security: usize, disposition: u32, flags: u32, template: isize) -> isize;
        fn CloseHandle(h: isize) -> i32;
        fn GetFileInformationByHandle(h: isize, info: *mut [u32; 13]) -> i32;
        fn GetFileInformationByHandleEx(h: isize, class: u32, info: *mut [u32; 2], size: u32) -> i32;
        fn ReadFile(h: isize, data: *mut u8, len: u32, read: *mut u32, at: *mut Overlapped) -> i32;
        fn WriteFile(h: isize, data: *const u8, len: u32, written: *mut u32, at: *mut Overlapped) -> i32;
        fn FlushFileBuffers(h: isize) -> i32;
        fn GetLastError() -> u32;
    }

    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        #[allow(clippy::too_many_arguments)]
        fn NtCreateFile(h: *mut isize, access: u32, object: *const Object, io: *mut [usize; 2], size: usize, attributes: u32, share: u32, disposition: u32, options: u32, ea: usize, ea_len: u32) -> i32;
        fn NtQueryVolumeInformationFile(h: isize, io: *mut [usize; 2], info: *mut [u64; 4], len: u32, class: u32) -> i32;
        fn NtSetInformationFile(h: isize, io: *mut [usize; 2], info: *const u8, len: u32, class: u32) -> i32;
    }

    impl Overlapped {
        fn at(off: u64) -> Overlapped {
            Overlapped { internal: [0; 2], off: [off as u32, (off >> 32) as u32], event: 0 }
        }
    }

    /// an open file or folder
    struct H(isize);

    impl Drop for H {
        fn drop(&mut self) {
            // SAFETY: an owned handle.
            unsafe { CloseHandle(self.0) };
        }
    }

    impl H {
        fn set(&self, class: u32, info: &[u8]) -> u32 {
            let mut io = [0usize; 2];
            // SAFETY: an owned handle; `info` is readable for its length.
            unsafe { NtSetInformationFile(self.0, &mut io, info.as_ptr(), info.len() as u32, class) as u32 }
        }

        /// BY_HANDLE_FILE_INFORMATION: its attributes at 0, the volume's number at 7, its own
        /// there at 11 (high) and 12
        fn info(&self) -> Option<[u32; 13]> {
            let mut i = [0u32; 13];
            // SAFETY: an owned handle; the structure is 13 u32.
            (unsafe { GetFileInformationByHandle(self.0, &mut i) } != 0).then_some(i)
        }

        /// whether it stands for another place (also where that cannot be told)
        fn is_link(&self) -> bool {
            if self.info().is_some_and(|i| i[0] & ATTR_REPARSE == 0) {
                return false;
            }
            let mut tag = [0u32; 2];
            // SAFETY: an owned handle; FILE_ATTRIBUTE_TAG_INFO is two u32.
            let ok = unsafe { GetFileInformationByHandleEx(self.0, ATTRIBUTE_TAG_INFO, &mut tag, 8) } != 0;
            // (a folder of a cloud drive has a tag as well, and is one)
            !ok || tag[1] & NAME_SURROGATE != 0
        }

        /// Give it a name in that folder.
        fn rename(&self, at: &Held, name: &str, replace: bool) -> Put {
            let w: Vec<u16> = name.encode_utf16().collect();
            let from = core::mem::offset_of!(RenameTo, name);
            let to = |flags: u32| {
                let mut b = alloc::vec![0u8; (from + w.len() * 2).max(core::mem::size_of::<RenameTo>())];
                b[..4].copy_from_slice(&flags.to_le_bytes());
                let root = core::mem::offset_of!(RenameTo, root);
                b[root..root + core::mem::size_of::<isize>()].copy_from_slice(&at.hold.0.0.to_le_bytes());
                let len = core::mem::offset_of!(RenameTo, len);
                b[len..len + 4].copy_from_slice(&((w.len() * 2) as u32).to_le_bytes());
                for (i, c) in w.iter().enumerate() {
                    b[from + i * 2..from + i * 2 + 2].copy_from_slice(&c.to_le_bytes());
                }
                b
            };
            let over = if replace { REPLACE } else { 0 };
            let mut wait = 1;
            loop {
                // (the first takes over a file others have open as well, where they let it be
                // deleted; older systems, FAT and network folders only know the second)
                let mut s = self.set(RENAME_EX, &to(over | POSIX));
                if s != 0 && s != COLLISION {
                    s = self.set(RENAME, &to(over));
                }
                match s {
                    0 => return Put::Done,
                    COLLISION => return Put::Taken,
                    // (a virus scanner or the search has it open for a moment)
                    ACCESS_DENIED | SHARING_VIOLATION if wait <= WAIT_MAX => pause(&mut wait),
                    _ => return Put::Failed,
                }
            }
        }

        fn delete(&self) -> bool {
            self.set(DISPOSITION_EX, &GONE.to_le_bytes()) == 0 || self.set(DISPOSITION, &[1]) == 0
        }

        /// the bytes read (none at the end of the file)
        fn read_at(&self, off: u64, buf: &mut [u8]) -> Option<usize> {
            let n = buf.len().min(1 << 30);
            let (mut at, mut read) = (Overlapped::at(off), 0u32);
            // SAFETY: an owned handle for synchronous use; `n` bytes of `buf` are writable.
            unsafe {
                if ReadFile(self.0, buf.as_mut_ptr(), n as u32, &mut read, &mut at) == 0 && GetLastError() != ERROR_HANDLE_EOF {
                    return None;
                }
            }
            Some(read as usize)
        }
    }

    /// as long as one waits for a file that is in use (ms, each time twice as long)
    const WAIT_MAX: u32 = 128;

    fn pause(wait: &mut u32) {
        plat::sleep_ms(*wait);
        *wait *= 2;
    }

    pub struct Hold(H);

    impl Hold {
        pub fn open(path: &str) -> Option<Hold> {
            let w: Vec<u16> = plat::fs::long_path(path).encode_utf16().chain([0]).collect();
            // SAFETY: a path that ends with NUL; no security attributes, no template.
            let h = unsafe { CreateFileW(w.as_ptr(), FOLDER, SHARE_READ | SHARE_WRITE, 0, OPEN_EXISTING, BACKUP_SEMANTICS, 0) };
            (h != INVALID).then(|| Hold(H(h)))
        }

        /// `name` in this folder, opened or made; or what the system said
        fn at(&self, name: &str, access: u32, share: u32, disposition: u32, options: u32) -> Result<H, u32> {
            let w: Vec<u16> = name.encode_utf16().collect();
            let len = u16::try_from(w.len() * 2).map_err(|_| NAME_INVALID)?;
            // (one name: a root takes "a\b" as well, and "" is the root itself)
            if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':', '\0']) {
                return Err(NAME_INVALID);
            }
            let n = Name { len, max: len, text: w.as_ptr() };
            let o = Object { len: core::mem::size_of::<Object>() as u32, root: self.0.0, name: &n, attributes: CASE_INSENSITIVE, security: 0, quality: 0 };
            let (mut h, mut io) = (0isize, [0usize; 2]);
            let options = options | SYNCHRONOUS | BACKUP_INTENT;
            // SAFETY: the structures above and the name live until it returns.
            let s = unsafe { NtCreateFile(&mut h, access | SYNCHRONIZE | READ_ATTRIBUTES, &o, &mut io, 0, ATTR_NORMAL, share, disposition, options, 0, 0) };
            if s == 0 { Ok(H(h)) } else { Err(s as u32) }
        }

        /// a regular file with its content
        fn file(&self, name: &str, access: u32, share: u32) -> Result<H, u32> {
            let h = self.at(name, access, share, OPEN, NON_DIRECTORY_FILE | OPEN_REPARSE_POINT)?;
            let i = h.info().ok_or(NAME_INVALID)?;
            if i[0] & ATTR_REPARSE == 0 {
                return Ok(h);
            }
            if h.is_link() {
                return Err(NAME_INVALID);
            }
            // (one of a cloud drive, or whose content is kept with that of others: it has to be
            // opened without the flag to get its content -- if the name still leads to it)
            drop(h);
            let h = self.at(name, access, share, OPEN, NON_DIRECTORY_FILE)?;
            let same = h.info().is_some_and(|n| (n[7], n[11], n[12]) == (i[7], i[11], i[12]));
            if same { Ok(h) } else { Err(NAME_INVALID) }
        }

        pub fn open_dir(&self, name: &str) -> Option<Hold> {
            let h = self.at(name, FOLDER, SHARE_READ | SHARE_WRITE, OPEN, DIRECTORY_FILE | OPEN_REPARSE_POINT).ok()?;
            (!h.is_link()).then(|| Hold(h))
        }

        /// the number of the volume, and the folder's there (as plat::fs::Meta has them)
        pub fn id(&self) -> Option<(u64, u64)> {
            self.0.info().map(|i| (i[7] as u64, (i[11] as u64) << 32 | i[12] as u64))
        }
    }

    pub fn mkdir(at: &Held, name: &str) -> bool {
        at.hold.at(name, READ_DATA, SHARE_READ | SHARE_WRITE, CREATE, DIRECTORY_FILE | OPEN_REPARSE_POINT).is_ok()
    }

    pub fn read_dir(at: &Held) -> Option<Vec<DirEntry>> {
        at.dir.read_dir()
    }

    pub fn make_program(_at: &Held, _name: &str, _was: &Meta) -> bool {
        true
    }

    pub fn disk(at: &Held) -> Option<Disk> {
        // (units in all, those this user may take, those that are free; sectors in a unit and
        // bytes in a sector)
        let (mut io, mut i) = ([0usize; 2], [0u64; 4]);
        // SAFETY: an owned handle; the structure is 32 bytes.
        let s = unsafe { NtQueryVolumeInformationFile(at.hold.0.0, &mut io, &mut i, 32, FULL_SIZE) };
        let unit = (i[3] & 0xFFFF_FFFF) * (i[3] >> 32);
        (s == 0).then_some(Disk { free: i[1].saturating_mul(unit), pool: at.hold.id()?.0 })
    }

    pub struct Reader(H);

    impl Reader {
        pub fn open(at: &Held, name: &str) -> Option<Reader> {
            at.hold.file(name, READ_DATA, SHARE_ALL).ok().map(Reader)
        }

        pub fn read_at(&self, off: u64, buf: &mut [u8]) -> Option<usize> {
            self.0.read_at(off, buf)
        }
    }

    /// Held so that others can only read it: what was read is what is replaced.
    pub struct Old(H);

    impl Old {
        pub fn open(at: &Held, name: &str) -> Option<Old> {
            let mut wait = 1;
            loop {
                match at.hold.file(name, READ_DATA | DELETE, SHARE_READ) {
                    Ok(h) => return Some(Old(h)),
                    Err(SHARING_VIOLATION) if wait <= WAIT_MAX => pause(&mut wait),
                    Err(_) => return None,
                }
            }
        }

        pub fn read_at(&self, off: u64, buf: &mut [u8]) -> Option<usize> {
            self.0.read_at(off, buf)
        }

        pub fn put_aside(&self, at: &Held, _name: &str, aside: &str) -> Put {
            self.0.rename(at, aside, false)
        }

        pub fn is_at(&self, _at: &Held, _aside: &str) -> bool {
            true
        }

        pub fn put_back(&self, at: &Held, _aside: &str, name: &str) -> bool {
            self.0.rename(at, name, false) == Put::Done
        }

        pub fn keep(&self, at: &Held, aside: &str, name: &str) -> bool {
            self.put_back(at, aside, name)
        }

        pub fn remove(&self, _at: &Held, _aside: &str) -> bool {
            self.0.delete()
        }
    }

    pub struct Part(H);

    impl Part {
        pub fn create(at: &Held, name: &str) -> Option<Part> {
            at.hold.at(name, GENERIC_WRITE | DELETE, SHARE_READ, CREATE, NON_DIRECTORY_FILE | OPEN_REPARSE_POINT).ok().map(Part)
        }

        pub fn write_at(&self, mut off: u64, mut data: &[u8]) -> bool {
            while !data.is_empty() {
                let n = data.len().min(1 << 30);
                let (mut at, mut written) = (Overlapped::at(off), 0u32);
                // SAFETY: an owned handle for synchronous use; `n` bytes of `data` are readable.
                let ok = unsafe { WriteFile(self.0.0, data.as_ptr(), n as u32, &mut written, &mut at) } != 0;
                if !ok || written == 0 {
                    return false;
                }
                off += written as u64;
                data = &data[written as usize..];
            }
            true
        }

        pub fn sync(&self, _exec: bool) -> bool {
            // SAFETY: an owned handle with write access.
            unsafe { FlushFileBuffers(self.0.0) != 0 }
        }

        pub fn put(&self, at: &Held, _tmp: &str, name: &str, replace: bool) -> Put {
            self.0.rename(at, name, replace)
        }

        pub fn remove(&self, _at: &Held, _tmp: &str) {
            self.0.delete();
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use super::{Disk, Held, Put};
    use alloc::vec::Vec;
    use plat::fs::{DirEntry, Meta};
    use plat::File;

    use os::{close, id, link, open, rename_new};

    fn z(s: &str) -> Vec<u8> {
        s.bytes().chain([0]).collect()
    }

    struct Fd(i32);

    impl Drop for Fd {
        fn drop(&mut self) {
            close(self.0);
        }
    }

    /// The folder by a descriptor of its own: Dir does not tell the one it has.
    pub struct Hold(Fd);

    impl Hold {
        pub fn open(path: &str) -> Option<Hold> {
            open(None, &z(path)).map(|fd| Hold(Fd(fd)))
        }

        pub fn open_dir(&self, name: &str) -> Option<Hold> {
            open(Some(self.0.0), &z(name)).map(|fd| Hold(Fd(fd)))
        }

        pub fn id(&self) -> Option<(u64, u64)> {
            id(self.0.0)
        }
    }

    pub fn mkdir(at: &Held, name: &str) -> bool {
        at.dir.mkdir(name)
    }

    pub fn read_dir(at: &Held) -> Option<Vec<DirEntry>> {
        os::read_dir(at)
    }

    pub fn make_program(at: &Held, name: &str, was: &Meta) -> bool {
        // (the file that is opened is the one that is looked at and changed, whatever its name
        // leads to meanwhile; its ctime tells one that only got the number of another)
        let Some(fd) = os::open_file(at.hold.0.0, &z(name)) else { return false };
        let done = os::stat(fd).is_some_and(|(id, mode, ctime)| id == (was.dev, was.ino) && ctime == was.ctime_ns && os::set_mode(fd, (mode & 0o777) | ((mode & 0o444) >> 2)));
        close(fd);
        done
    }

    pub fn disk(at: &Held) -> Option<Disk> {
        os::disk(at.hold.0.0)
    }

    /// `tmp` gets a name nobody has, in one step that fails on one that is taken.  Where the
    /// file system has no such step it fails: anything else could write over a file that comes
    /// up in that moment.
    fn give(at: &Held, tmp: &str, name: &str) -> Put {
        let (fd, a, b) = (at.hold.0.0, z(tmp), z(name));
        if let Some(r) = rename_new(fd, &a, &b) {
            return r;
        }
        // (a network folder: a second name for the file, then the first one goes)
        let r = link(fd, &a, &b).unwrap_or(Put::Failed);
        if r == Put::Done {
            at.dir.remove(tmp);
        }
        r
    }

    /// A file as it was when it was opened.  Nothing keeps others from writing to it here.
    pub struct Old {
        file: File,
        was: Meta,
    }

    impl Old {
        pub fn open(at: &Held, name: &str) -> Option<Old> {
            let was = at.dir.lstat(name)?;
            Some(Old { file: at.dir.open_file(name)?, was })
        }

        pub fn read_at(&self, off: u64, buf: &mut [u8]) -> Option<usize> {
            self.file.read_at(off, buf)
        }

        fn same(&self, m: Option<Meta>) -> bool {
            let w = &self.was;
            m.is_some_and(|m| (m.dev, m.ino, m.size, m.mtime_ns) == (w.dev, w.ino, w.size, w.mtime_ns))
        }

        pub fn put_aside(&self, at: &Held, name: &str, aside: &str) -> Put {
            // (its ctime tells also of a change that left its time as it was; the rename itself
            // counts as one)
            let now = at.dir.lstat(name);
            if !self.same(now) || now.is_some_and(|m| m.ctime_ns != self.was.ctime_ns) {
                return Put::Taken;
            }
            // (the same step that gives the new one the name then: where the file system has
            // none, it fails here, and the file was never away)
            let (fd, a) = (at.hold.0.0, z(name));
            if let Some(r) = rename_new(fd, &a, &z(aside)) {
                return r;
            }
            let probe = super::hidden();
            if link(fd, &a, &z(&probe)) != Some(Put::Done) {
                return Put::Failed;
            }
            at.dir.remove(&probe);
            if at.dir.rename(name, &at.dir, aside) { Put::Done } else { Put::Failed }
        }

        /// whether that is what was put aside, and not a file that took its name just before
        pub fn is_at(&self, at: &Held, aside: &str) -> bool {
            self.same(at.dir.lstat(aside))
        }

        pub fn put_back(&self, at: &Held, aside: &str, name: &str) -> bool {
            give(at, aside, name) == Put::Done
        }

        /// (a name with a number that nobody else has)
        pub fn keep(&self, at: &Held, aside: &str, name: &str) -> bool {
            at.dir.rename(aside, &at.dir, name)
        }

        pub fn remove(&self, at: &Held, aside: &str) -> bool {
            at.dir.remove(aside)
        }
    }

    pub struct Reader(File);

    impl Reader {
        pub fn open(at: &Held, name: &str) -> Option<Reader> {
            at.dir.open_file(name).map(Reader)
        }

        pub fn read_at(&self, off: u64, buf: &mut [u8]) -> Option<usize> {
            self.0.read_at(off, buf)
        }
    }

    pub struct Part(File);

    impl Part {
        pub fn create(at: &Held, name: &str) -> Option<Part> {
            at.dir.create_new(name).map(Part)
        }

        pub fn write_at(&self, off: u64, data: &[u8]) -> bool {
            self.0.write_at(off, data) == Some(data.len())
        }

        pub fn sync(&self, exec: bool) -> bool {
            plat::fs::set_file_mode(&self.0, if exec { 0o755 } else { 0o644 });
            self.0.sync()
        }

        pub fn put(&self, at: &Held, tmp: &str, name: &str, replace: bool) -> Put {
            if !replace {
                return give(at, tmp, name);
            }
            if at.dir.rename(tmp, &at.dir, name) { Put::Done } else { Put::Failed }
        }

        pub fn remove(&self, at: &Held, tmp: &str) {
            at.dir.remove(tmp);
        }
    }

    const EEXIST: i32 = 17;

    /// what a system call that takes a free name said; None: the file system cannot do it, or
    /// something else is wrong with it
    fn took(error: i32) -> Option<Put> {
        match error {
            0 => Some(Put::Done),
            EEXIST => Some(Put::Taken),
            _ => None,
        }
    }

    #[cfg(target_os = "linux")]
    mod os {
        use super::{took, Disk, Held, Put};
        use alloc::vec::Vec;
        use plat::fs::DirEntry;
        use rt::os::{syscall3, syscall6, Stat, AT_FDCWD, O_CLOEXEC, O_DIRECTORY, O_NOFOLLOW, O_PATH, SYS_CLOSE, SYS_FCHMOD, SYS_FSTAT, SYS_LINKAT, SYS_OPENAT, SYS_RENAMEAT2, SYS_STATFS};

        const RENAME_NOREPLACE: usize = 1;
        /// (the next one, on x86-64 as on ARM64)
        const SYS_FSTATFS: usize = SYS_STATFS + 1;
        const BTRFS: u64 = 0x9123_683E;

        pub fn read_dir(at: &Held) -> Option<Vec<DirEntry>> {
            at.dir.read_dir()
        }

        pub fn disk(fd: i32) -> Option<Disk> {
            // struct statfs: type, bsize, blocks, bfree, bavail, files, ffree, fsid (two u32),
            // namelen, frsize, flags, spare
            let mut b = [0u64; 15];
            // SAFETY: an owned descriptor; struct statfs is 120 bytes.
            if unsafe { syscall3(SYS_FSTATFS, fd as usize, b.as_mut_ptr() as usize, 0) } != 0 {
                return None;
            }
            let unit = if b[9] != 0 { b[9] } else { b[1] };
            // (each subvolume of btrfs is a device; they share the first half of the fsid)
            let pool = if b[0] == BTRFS { 1 << 63 | b[7] & 0xFFFF_FFFF } else { id(fd)?.0 };
            Some(Disk { free: b[4].saturating_mul(unit), pool })
        }

        pub fn close(fd: i32) {
            // SAFETY: an owned descriptor.
            unsafe { syscall3(SYS_CLOSE, fd as usize, 0, 0) };
        }

        /// a folder in `dir` (then no link), or of a path
        pub fn open(dir: Option<i32>, name: &[u8]) -> Option<i32> {
            let flags = O_PATH | O_DIRECTORY | O_CLOEXEC | if dir.is_some() { O_NOFOLLOW } else { 0 };
            // SAFETY: a name that ends with NUL.
            let r = unsafe { syscall6(SYS_OPENAT, dir.map_or(AT_FDCWD, |d| d as usize), name.as_ptr() as usize, flags, 0, 0, 0) };
            i32::try_from(r).ok().filter(|fd| *fd >= 0)
        }

        pub fn id(fd: i32) -> Option<(u64, u64)> {
            stat(fd).map(|s| s.0)
        }

        /// the device and the number, the mode, and when it last changed (ns)
        pub fn stat(fd: i32) -> Option<((u64, u64), u32, i64)> {
            let mut st = core::mem::MaybeUninit::<Stat>::zeroed();
            // SAFETY: an owned descriptor and a struct stat, which may be all zero.
            let (r, st) = unsafe { (syscall3(SYS_FSTAT, fd as usize, st.as_mut_ptr() as usize, 0), st.assume_init()) };
            (r == 0).then_some(((st.st_dev, st.st_ino), st.st_mode, st.st_ctime * 1_000_000_000 + st.st_ctime_nsec))
        }

        /// a file in `dir`, and no link (one that is a pipe by now is not waited for)
        pub fn open_file(dir: i32, name: &[u8]) -> Option<i32> {
            const O_NONBLOCK: usize = 0x800;
            // SAFETY: an owned descriptor; a name that ends with NUL.
            let fd = unsafe { syscall6(SYS_OPENAT, dir as usize, name.as_ptr() as usize, O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK, 0, 0, 0) };
            (fd >= 0).then_some(fd as i32)
        }

        pub fn set_mode(fd: i32, mode: u32) -> bool {
            // SAFETY: an owned descriptor.
            unsafe { syscall3(SYS_FCHMOD, fd as usize, mode as usize, 0) == 0 }
        }

        pub fn rename_new(fd: i32, a: &[u8], b: &[u8]) -> Option<Put> {
            // SAFETY: an owned descriptor; names that end with NUL.
            took(-unsafe { syscall6(SYS_RENAMEAT2, fd as usize, a.as_ptr() as usize, fd as usize, b.as_ptr() as usize, RENAME_NOREPLACE, 0) } as i32)
        }

        pub fn link(fd: i32, a: &[u8], b: &[u8]) -> Option<Put> {
            // SAFETY: as above.
            took(-unsafe { syscall6(SYS_LINKAT, fd as usize, a.as_ptr() as usize, fd as usize, b.as_ptr() as usize, 0, 0) } as i32)
        }
    }

    #[cfg(target_vendor = "apple")]
    mod os {
        use super::{took, Disk, Held, Put};
        use alloc::string::String;
        use alloc::vec::Vec;
        use plat::fs::{DirEntry, FileKind};

        const AT_FDCWD: i32 = -2;
        const O_NOFOLLOW: i32 = 0x100;
        const O_DIRECTORY: i32 = 0x10_0000;
        const O_CLOEXEC: i32 = 0x100_0000;
        const RENAME_EXCL: u32 = 4;

        #[link(name = "System")]
        unsafe extern "C" {
            #[link_name = "close"]
            fn c_close(fd: i32) -> i32;
            fn openat(dir: i32, path: *const u8, flags: i32, ...) -> i32;
            #[cfg_attr(target_arch = "x86_64", link_name = "fstat$INODE64")]
            fn fstat(fd: i32, st: *mut [u64; 18]) -> i32;
            fn fchmod(fd: i32, mode: u16) -> i32;
            fn renameatx_np(from_dir: i32, from: *const u8, to_dir: i32, to: *const u8, flags: u32) -> i32;
            fn linkat(from_dir: i32, from: *const u8, to_dir: i32, to: *const u8, flags: i32) -> i32;
            fn __error() -> *mut i32;
            #[cfg_attr(target_arch = "x86_64", link_name = "fstatfs$INODE64")]
            fn fstatfs(fd: i32, st: *mut [u64; 271]) -> i32;
            #[cfg_attr(target_arch = "x86_64", link_name = "fdopendir$INODE64")]
            fn fdopendir(fd: i32) -> *mut core::ffi::c_void;
            #[cfg_attr(target_arch = "x86_64", link_name = "readdir$INODE64")]
            fn readdir(dir: *mut core::ffi::c_void) -> *const Dirent;
            fn closedir(dir: *mut core::ffi::c_void) -> i32;
        }

        /// struct dirent with 64-bit inodes
        #[repr(C, packed(4))]
        struct Dirent {
            ino: u64,
            seekoff: u64,
            reclen: u16,
            namlen: u16,
            kind: u8,
            name: [u8; 1024],
        }

        /// plat's own takes an error in the middle for the end (JFLib 0.2.1)
        pub fn read_dir(at: &Held) -> Option<Vec<DirEntry>> {
            // SAFETY: an owned descriptor; a name that ends with NUL.
            let fd = unsafe { openat(at.hold.0.0, c".".as_ptr().cast(), O_DIRECTORY | O_CLOEXEC) };
            if fd < 0 {
                return None;
            }
            // SAFETY: the descriptor is the stream's from here on.
            let dir = unsafe { fdopendir(fd) };
            if dir.is_null() {
                close(fd);
                return None;
            }
            let mut all = Vec::new();
            let whole = loop {
                // SAFETY: an open stream, whose entry lives until the next call; the thread's
                // errno, which tells the end from an error.
                let e = unsafe {
                    *__error() = 0;
                    readdir(dir)
                };
                if e.is_null() {
                    // SAFETY: as above.
                    break unsafe { *__error() } == 0;
                }
                // SAFETY: an entry with `namlen` bytes of name (it may be shorter than the
                // structure: no reference to all of it).
                let (name, kind) = unsafe {
                    let n = ((*e).namlen as usize).min(1024);
                    let name = core::ptr::addr_of!((*e).name) as *const u8;
                    (String::from_utf8_lossy(core::slice::from_raw_parts(name, n)).into_owned(), (*e).kind)
                };
                if name == "." || name == ".." {
                    continue;
                }
                let kind = match kind {
                    4 => FileKind::Dir,
                    8 => FileKind::File,
                    10 => FileKind::Symlink,
                    0 => at.dir.lstat(&name).and_then(|m| m.kind).unwrap_or(FileKind::Other),
                    _ => FileKind::Other,
                };
                all.push(DirEntry { name, kind });
            };
            // SAFETY: our stream.
            unsafe { closedir(dir) };
            whole.then_some(all)
        }

        pub fn disk(fd: i32) -> Option<Disk> {
            // struct statfs, 2168 bytes: bsize (u32) at 0, bavail at 24, the file system's name
            // at 72, what is mounted at 1112
            let mut b = [0u64; 271];
            // SAFETY: an owned descriptor and room for the structure.
            if unsafe { fstatfs(fd, &mut b) } != 0 {
                return None;
            }
            let bytes: Vec<u8> = b.iter().flat_map(|w| w.to_ne_bytes()).collect();
            // (the volumes of an APFS container are "/dev/disk3s1", "/dev/disk3s5": they share
            // what is free)
            let container = bytes[1112..].strip_prefix(b"/dev/disk").filter(|_| bytes[72..].starts_with(b"apfs\0"));
            let number = container.map(|d| d.iter().take_while(|c| c.is_ascii_digit()).fold(0u64, |n, c| n.wrapping_mul(10) + (c - b'0') as u64));
            let pool = match number {
                Some(n) => 1 << 63 | n,
                None => id(fd)?.0,
            };
            Some(Disk { free: b[3].saturating_mul(b[0] & 0xFFFF_FFFF), pool })
        }

        fn error(r: i32) -> i32 {
            // SAFETY: the thread's errno.
            if r == 0 { 0 } else { unsafe { *__error() } }
        }

        pub fn close(fd: i32) {
            // SAFETY: an owned descriptor.
            unsafe { c_close(fd) };
        }

        /// a folder in `dir` (then no link), or of a path
        pub fn open(dir: Option<i32>, name: &[u8]) -> Option<i32> {
            let flags = O_DIRECTORY | O_CLOEXEC | if dir.is_some() { O_NOFOLLOW } else { 0 };
            // SAFETY: a name that ends with NUL.
            let fd = unsafe { openat(dir.unwrap_or(AT_FDCWD), name.as_ptr(), flags) };
            (fd >= 0).then_some(fd)
        }

        pub fn id(fd: i32) -> Option<(u64, u64)> {
            stat(fd).map(|s| s.0)
        }

        /// the device and the number, the mode, and when it last changed (ns)
        pub fn stat(fd: i32) -> Option<((u64, u64), u32, i64)> {
            // (struct stat is 144 bytes: the device is its first u32, the mode the u16 behind
            // it, the file's number its second u64, the ctime's seconds and nanoseconds its
            // ninth and tenth)
            let mut st = [0u64; 18];
            // SAFETY: an owned descriptor and room for a struct stat.
            (unsafe { fstat(fd, &mut st) } == 0).then(|| ((st[0] as u32 as u64, st[1]), (st[0] >> 32) as u32 & 0xFFFF, st[8] as i64 * 1_000_000_000 + st[9] as i64))
        }

        /// a file in `dir`, and no link (one that is a pipe by now is not waited for)
        pub fn open_file(dir: i32, name: &[u8]) -> Option<i32> {
            const O_NONBLOCK: i32 = 4;
            // SAFETY: an owned descriptor; a name that ends with NUL.
            let fd = unsafe { openat(dir, name.as_ptr(), O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK) };
            (fd >= 0).then_some(fd)
        }

        pub fn set_mode(fd: i32, mode: u32) -> bool {
            // SAFETY: an owned descriptor.
            unsafe { fchmod(fd, mode as u16) == 0 }
        }

        pub fn rename_new(fd: i32, a: &[u8], b: &[u8]) -> Option<Put> {
            // SAFETY: an owned descriptor; names that end with NUL.
            took(error(unsafe { renameatx_np(fd, a.as_ptr(), fd, b.as_ptr(), RENAME_EXCL) }))
        }

        pub fn link(fd: i32, a: &[u8], b: &[u8]) -> Option<Put> {
            // SAFETY: as above.
            took(error(unsafe { linkat(fd, a.as_ptr(), fd, b.as_ptr(), 0) }))
        }
    }
}
