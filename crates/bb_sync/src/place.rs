// place -- an open folder of somebody's, and a new file in it
//
//   Place::open(path), .open_dir(rel)    a folder that is held: what is done in it happens in
//                                        this very folder, whatever is put in its place
//   .lstat .read_dir .open_file .mkdir   what is in it, never through a link
//   .create() -> New                     a new file under a name of its own
//   New::put(name, replace)              ... which takes its place in one step when it is
//                                        complete; one that does not is gone when it is dropped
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

    pub fn read_dir(&self) -> Option<Vec<DirEntry>> {
        self.0.dir.read_dir()
    }

    /// a regular file, to read
    pub fn open_file(&self, name: &str) -> Option<Reader> {
        sys::Reader::open(&self.0, name).map(Reader)
    }

    /// false also where the name is taken
    pub fn mkdir(&self, name: &str) -> bool {
        sys::mkdir(&self.0, name)
    }

    pub fn set_mode(&self, name: &str, mode: u32) -> bool {
        self.0.dir.set_mode(name, mode)
    }

    pub fn create(&self) -> Option<New> {
        let name = format!(".{}.part", new_id("f"));
        let file = sys::Part::create(&self.0, &name)?;
        Some(New { at: self.clone(), name, file, there: false })
    }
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
    pub fn put(mut self, name: &str, replace: bool) -> Put {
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

#[cfg(windows)]
mod sys {
    use super::{Held, Put};
    use alloc::vec::Vec;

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
    const RENAME_EX: u32 = 65;
    const REPLACE: u32 = 1;
    const POSIX: u32 = 2;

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
    }

    pub struct Hold(H);

    impl Hold {
        pub fn open(path: &str) -> Option<Hold> {
            let w: Vec<u16> = plat::fs::long_path(path).encode_utf16().chain([0]).collect();
            // SAFETY: a path that ends with NUL; no security attributes, no template.
            let h = unsafe { CreateFileW(w.as_ptr(), FOLDER, SHARE_READ | SHARE_WRITE, 0, OPEN_EXISTING, BACKUP_SEMANTICS, 0) };
            (h != INVALID).then(|| Hold(H(h)))
        }

        /// `name` in this folder, opened or made
        fn at(&self, name: &str, access: u32, share: u32, disposition: u32, options: u32) -> Option<H> {
            let w: Vec<u16> = name.encode_utf16().collect();
            let len = u16::try_from(w.len() * 2).ok()?;
            // (one name: a root takes "a\b" as well, and "" is the root itself)
            if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':', '\0']) {
                return None;
            }
            let n = Name { len, max: len, text: w.as_ptr() };
            let o = Object { len: core::mem::size_of::<Object>() as u32, root: self.0.0, name: &n, attributes: CASE_INSENSITIVE, security: 0, quality: 0 };
            let (mut h, mut io) = (0isize, [0usize; 2]);
            let options = options | SYNCHRONOUS | BACKUP_INTENT;
            // SAFETY: the structures above and the name live until it returns.
            let s = unsafe { NtCreateFile(&mut h, access | SYNCHRONIZE | READ_ATTRIBUTES, &o, &mut io, 0, ATTR_NORMAL, share, disposition, options, 0, 0) };
            (s == 0).then(|| H(h))
        }

        pub fn open_dir(&self, name: &str) -> Option<Hold> {
            let h = self.at(name, FOLDER, SHARE_READ | SHARE_WRITE, OPEN, DIRECTORY_FILE | OPEN_REPARSE_POINT)?;
            (!h.is_link()).then(|| Hold(h))
        }

        /// the number of the volume, and the folder's there (as plat::fs::Meta has them)
        pub fn id(&self) -> Option<(u64, u64)> {
            self.0.info().map(|i| (i[7] as u64, (i[11] as u64) << 32 | i[12] as u64))
        }
    }

    pub fn mkdir(at: &Held, name: &str) -> bool {
        at.hold.at(name, READ_DATA, SHARE_READ | SHARE_WRITE, CREATE, DIRECTORY_FILE | OPEN_REPARSE_POINT).is_some()
    }

    pub struct Reader(H);

    impl Reader {
        pub fn open(at: &Held, name: &str) -> Option<Reader> {
            let h = at.hold.at(name, READ_DATA, SHARE_ALL, OPEN, NON_DIRECTORY_FILE | OPEN_REPARSE_POINT)?;
            let i = h.info()?;
            if i[0] & ATTR_REPARSE == 0 {
                return Some(Reader(h));
            }
            if h.is_link() {
                return None;
            }
            // (one of a cloud drive, or whose content is kept with that of others: it has to be
            // opened without the flag to get its content -- if the name still leads to it)
            let h = at.hold.at(name, READ_DATA, SHARE_ALL, OPEN, NON_DIRECTORY_FILE)?;
            let same = h.info().is_some_and(|n| (n[7], n[11], n[12]) == (i[7], i[11], i[12]));
            same.then(|| Reader(h))
        }

        /// the bytes read (none at the end of the file)
        pub fn read_at(&self, off: u64, buf: &mut [u8]) -> Option<usize> {
            let n = buf.len().min(1 << 30);
            let (mut at, mut read) = (Overlapped::at(off), 0u32);
            // SAFETY: an owned handle for synchronous use; `n` bytes of `buf` are writable.
            unsafe {
                if ReadFile(self.0.0, buf.as_mut_ptr(), n as u32, &mut read, &mut at) == 0 && GetLastError() != ERROR_HANDLE_EOF {
                    return None;
                }
            }
            Some(read as usize)
        }
    }

    pub struct Part(H);

    impl Part {
        pub fn create(at: &Held, name: &str) -> Option<Part> {
            at.hold.at(name, GENERIC_WRITE | DELETE, SHARE_READ, CREATE, NON_DIRECTORY_FILE | OPEN_REPARSE_POINT).map(Part)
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
                let mut s = self.0.set(RENAME_EX, &to(over | POSIX));
                if s != 0 && s != COLLISION {
                    s = self.0.set(RENAME, &to(over));
                }
                match s {
                    0 => return Put::Done,
                    COLLISION => return Put::Taken,
                    // (a virus scanner or the search has it open for a moment)
                    ACCESS_DENIED | SHARING_VIOLATION if wait <= 128 => {
                        plat::sleep_ms(wait);
                        wait *= 2;
                    }
                    _ => return Put::Failed,
                }
            }
        }

        pub fn remove(&self, _at: &Held, _tmp: &str) {
            self.0.set(DISPOSITION, &[1]);
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use super::{Held, Put};
    use alloc::vec::Vec;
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
            let d = &at.dir;
            if replace {
                return if d.rename(tmp, d, name) { Put::Done } else { Put::Failed };
            }
            let (fd, a, b) = (at.hold.0.0, z(tmp), z(name));
            if let Some(r) = rename_new(fd, &a, &b) {
                return r;
            }
            // a file system without such a rename (NFS): a second name for the file, which is
            // taken in one step or not at all as well
            if let Some(r) = link(fd, &a, &b) {
                if r == Put::Done {
                    d.remove(tmp);
                }
                return r;
            }
            // ... and without that (some of FUSE): an empty file takes the name.  Only here
            // another one could still come in between, in the place of that empty file
            let number = || d.lstat(name).map(|m| (m.dev, m.ino, m.size));
            if d.create_new(name).is_none() {
                return if number().is_some() { Put::Taken } else { Put::Failed };
            }
            let mine = number();
            if d.rename(tmp, d, name) {
                return Put::Done;
            }
            if mine.is_some() && number() == mine {
                d.remove(name);
            }
            Put::Failed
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
        use super::{took, Put};
        use rt::os::{syscall3, syscall6, Stat, AT_FDCWD, O_CLOEXEC, O_DIRECTORY, O_NOFOLLOW, O_PATH, SYS_CLOSE, SYS_FSTAT, SYS_LINKAT, SYS_OPENAT, SYS_RENAMEAT2};

        const RENAME_NOREPLACE: usize = 1;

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
            let mut st = core::mem::MaybeUninit::<Stat>::zeroed();
            // SAFETY: an owned descriptor and a struct stat, which may be all zero.
            let (r, st) = unsafe { (syscall3(SYS_FSTAT, fd as usize, st.as_mut_ptr() as usize, 0), st.assume_init()) };
            (r == 0).then_some((st.st_dev, st.st_ino))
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
        use super::{took, Put};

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
            fn renameatx_np(from_dir: i32, from: *const u8, to_dir: i32, to: *const u8, flags: u32) -> i32;
            fn linkat(from_dir: i32, from: *const u8, to_dir: i32, to: *const u8, flags: i32) -> i32;
            fn __error() -> *mut i32;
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
            // (struct stat is 144 bytes: the device is its first u32, the file's number its
            // second u64)
            let mut st = [0u64; 18];
            // SAFETY: an owned descriptor and room for a struct stat.
            (unsafe { fstat(fd, &mut st) } == 0).then(|| (st[0] as u32 as u64, st[1]))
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
