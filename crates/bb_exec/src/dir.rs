// dir -- a folder's files with their size and the time they were last written, read in one go
//
//   files(folder, ext)    the files whose name ends in `ext` (".json")
//
// JFLib's read_dir gives names and kinds only.  On Windows the listing itself holds size and
// time, while asking for them file by file opens every one of them (and a virus scanner looks
// at each): with thousands of files that is the difference between milliseconds and seconds.
// Linux and macOS tell them per file, which costs about a microsecond there.
//
// (Windows keeps the listing's size and time behind while a program has the file open for
// writing; what is replaced in one step, as every record here is, shows as it is.)
#![allow(unsafe_code)]

use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
pub struct FileInfo {
    pub name: String,
    pub size: u64,
    /// when it was last written, in nanoseconds since 1970
    pub mtime_ns: i64,
}

/// the files of a folder whose name ends in `ext` (None: it cannot be read, or not to its end)
#[cfg(not(windows))]
pub fn files(folder: &str, ext: &str) -> Option<Vec<FileInfo>> {
    let list = plat::fs::read_dir(folder)?;
    Some(
        list.into_iter()
            .filter(|e| e.name.ends_with(ext))
            .filter_map(|e| {
                // (gone since the listing: another program removed it)
                let m = plat::fs::lstat(&plat::fs::join(folder, &e.name)).filter(|m| m.is_file())?;
                Some(FileInfo { name: e.name, size: m.size, mtime_ns: m.mtime_ns })
            })
            .collect(),
    )
}

/// the files of a folder whose name ends in `ext` (None: it cannot be read, or not to its end)
#[cfg(windows)]
pub fn files(folder: &str, ext: &str) -> Option<Vec<FileInfo>> {
    /// WIN32_FIND_DATAW
    #[repr(C)]
    struct FindData {
        attrs: u32,
        created: [u32; 2],
        accessed: [u32; 2],
        written: [u32; 2],
        size_high: u32,
        size_low: u32,
        reserved: [u32; 2],
        name: [u16; 260],
        short: [u16; 14],
    }
    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn FindFirstFileExW(name: *const u16, level: u32, data: *mut FindData, op: u32, filter: usize, flags: u32) -> isize;
        fn FindNextFileW(h: isize, data: *mut FindData) -> i32;
        fn FindClose(h: isize) -> i32;
        fn GetLastError() -> u32;
    }
    const DIRECTORY: u32 = 0x10;
    const FILE_NOT_FOUND: u32 = 2;
    const NO_MORE_FILES: u32 = 18;
    const EPOCH_DIFF: i64 = 116_444_736_000_000_000; // 1601 -> 1970 in 100 ns

    let pattern: Vec<u16> = plat::fs::long_path(&plat::fs::join(folder, &alloc::format!("*{}", ext))).encode_utf16().chain([0]).collect();
    let mut d = FindData { attrs: 0, created: [0; 2], accessed: [0; 2], written: [0; 2], size_high: 0, size_low: 0, reserved: [0; 2], name: [0; 260], short: [0; 14] };
    // level 1: without the short names; flag 2: large pieces at a time
    // SAFETY: a NUL-terminated pattern and an output record of the layout the call fills;
    // GetLastError right after the failed call.
    let (h, e) = unsafe {
        let h = FindFirstFileExW(pattern.as_ptr(), 1, &mut d, 0, 0, 2);
        (h, if h == -1 { GetLastError() } else { 0 })
    };
    if h == -1 {
        return (e == FILE_NOT_FOUND).then(Vec::new);
    }
    let mut out = Vec::new();
    let end = loop {
        let n = d.name.iter().position(|&c| c == 0).unwrap_or(d.name.len());
        let name = String::from_utf16_lossy(&d.name[..n]);
        if d.attrs & DIRECTORY == 0 && name.ends_with(ext) {
            let written = (d.written[1] as i64) << 32 | d.written[0] as i64;
            out.push(FileInfo { name, size: (d.size_high as u64) << 32 | d.size_low as u64, mtime_ns: (written - EPOCH_DIFF) * 100 });
        }
        // SAFETY: the search handle and the record from above; GetLastError right after the
        // failed call.
        if unsafe { FindNextFileW(h, &mut d) } == 0 {
            break unsafe { GetLastError() };
        }
    };
    // SAFETY: the search handle, closed once.
    unsafe { FindClose(h) };
    (end == NO_MORE_FILES).then_some(out)
}
