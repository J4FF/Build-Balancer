// named -- files and folders somebody picked, from one machine into a folder of another
//
//   gather(dir, names, key, on)   the named files and folders in `dir`, everything below them,
//                                 as a Tree whose paths begin with the names
//   in_the_way(root, tree, key)   what of it `root` has already, with other content; an error
//                                 where something of another kind lies there
//
// A project's workspace belongs to the program: transfer::apply makes room for what it writes
// there.  A folder of somebody's does not, so what is to be written is looked at first: a link
// or a file where a folder belongs (or the other way round) stays, and nothing is written.

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::crypt::DataKey;
use bb_core::util::{below, rel_ok};
use plat::fs::FileKind;

use crate::tree::{Entry, Tree};

/// the most files that travel at once
pub const FILES_MAX: usize = 50_000;

/// What of `names` there is in the folder `dir`, with everything below it -> the tree, and how
/// many things were left out of it: links, devices, names another system cannot have.
/// `progress(bytes)`: read so far; it says whether to go on.
pub fn gather(dir: &str, names: &[String], key: &DataKey, progress: &mut dyn FnMut(u64) -> bool) -> Result<(Tree, u64), String> {
    let mut tree = Tree::default();
    let mut skipped = 0u64;
    let mut bytes = 0u64;
    let mut todo: Vec<(String, FileKind)> = Vec::new();
    for n in names {
        let m = plat::fs::lstat(&below(dir, n)).ok_or_else(|| format!("\"{}\" is not there any more", n))?;
        if !rel_ok(n) || n.contains('/') {
            return Err(format!("\"{}\" is a name not every system can have: rename it first", n));
        }
        todo.push((n.clone(), m.kind.unwrap_or(FileKind::Other)));
    }
    while let Some((rel, kind)) = todo.pop() {
        if !rel_ok(&rel) {
            skipped += 1;
            continue;
        }
        let abs = below(dir, &rel);
        match kind {
            FileKind::File => {
                if tree.files.len() >= FILES_MAX {
                    return Err(format!("more than {} files: pack them into an archive first", FILES_MAX));
                }
                let exec = !cfg!(windows) && plat::fs::stat(&abs).is_some_and(|m| m.mode & 0o100 != 0);
                let mut on = true;
                let read = crate::scan::hash_file_on(&abs, key, &mut |n| {
                    on = progress(bytes + n);
                    on
                });
                let (size, chunks) = read.ok_or_else(|| if on { format!("{} cannot be read", abs) } else { String::from(crate::STOPPED) })?;
                bytes += size;
                tree.files.push(Entry { path: rel, exec, size, chunks });
            }
            FileKind::Dir => {
                let list = plat::fs::read_dir(&abs).ok_or_else(|| format!("{} cannot be listed", abs))?;
                if list.is_empty() {
                    tree.dirs.push(rel);
                    continue;
                }
                todo.extend(list.into_iter().map(|e| (format!("{}/{}", rel, e.name), e.kind)));
            }
            _ => skipped += 1,
        }
    }
    tree.files.sort_by(|a, b| a.path.cmp(&b.path));
    tree.dirs.sort();
    Ok((tree, skipped))
}

/// The tree's files that are below `root` already with other content (the same content is
/// nothing to ask about).  An error where a file or a link is where a folder of the tree
/// belongs, or something else than a file where a file belongs.
pub fn in_the_way(root: &str, tree: &Tree, key: &DataKey) -> Result<Vec<String>, String> {
    let mut there = Vec::new();
    // (folders looked at already)
    let mut fine: BTreeSet<String> = BTreeSet::new();
    let mut way = |dir: &str| -> Result<(), String> {
        let mut cur = String::new();
        for part in dir.split('/').filter(|p| !p.is_empty()) {
            if !cur.is_empty() {
                cur.push('/');
            }
            cur += part;
            if !fine.insert(cur.clone()) {
                continue;
            }
            let abs = below(root, &cur);
            match plat::fs::lstat(&abs) {
                Some(m) if !m.is_dir() => return Err(format!("{} is no folder: nothing was written", abs)),
                Some(_) => {}
                // (nothing below what is not there)
                None => break,
            }
        }
        Ok(())
    };
    for e in &tree.files {
        way(e.path.rsplit_once('/').map_or("", |p| p.0))?;
        let abs = below(root, &e.path);
        match plat::fs::lstat(&abs) {
            None => {}
            Some(m) if !m.is_file() => return Err(format!("{} is there and no file: nothing was written", abs)),
            Some(m) if m.size == e.size && crate::transfer::file_matches(&abs, key, e) => {}
            Some(_) => there.push(e.path.clone()),
        }
    }
    for d in &tree.dirs {
        way(d)?;
    }
    Ok(there)
}
