// names -- what a machine of the fleet may be called
//
//   check(name)   the name as it is kept (no blanks around it), or why it cannot be one
//   mended(name)  one that can be one, for a machine that calls itself something else
//   same(a, b)    whether two names mean the same machine: case does not count
//
// The rule, for every program: the name the main machine has for a worker (its workers.json) is
// the one that counts there -- in `bb -w`, in the lists, for the jobs.  A pairing starts it with
// what the worker calls itself; `bb rename` and the app change it at once, also while the worker
// is away, and tell the worker (proto::ORDER_NAME), so that its own window and its jobs
// (BB_WORKER) say the same.  A name its owner sets there afterwards (`bb-worker config --name`)
// counts on that machine, until the main machine gives it one again.

use alloc::format;
use alloc::string::String;

/// the most characters of a name
pub const MAX: usize = 60;

pub fn check(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(String::from("a name needs more than blanks"));
    }
    if name.chars().count() > MAX {
        return Err(format!("a name has {} characters at most", MAX));
    }
    if name.chars().any(char::is_control) {
        return Err(String::from("a name is one line of text: no line breaks, tabs or other control characters"));
    }
    if name.starts_with('-') {
        return Err(format!("\"{}\" would be taken for an option: begin the name with something else than \"-\"", name));
    }
    if same(name, "auto") || same(name, "all") {
        return Err(format!("\"{}\" means every machine or any of them, so none can be called that", name));
    }
    Ok(String::from(name))
}

/// What a machine is called that is just being paired, and calls itself `name`: a bad name is no
/// reason not to pair it.
pub fn mended(name: &str) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).collect();
    let clean: String = clean.trim_start_matches(|c: char| c == '-' || c.is_whitespace()).chars().take(MAX).collect();
    check(&clean).unwrap_or_else(|_| String::from("worker"))
}

pub fn same(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}
