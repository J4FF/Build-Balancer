// shell -- the main machine's terminal on a worker: what travels between the two
//
//   ShellOrder   main machine -> worker, an order of the worker's inbox (proto::ORDER_SHELL)
//   ShellOut     worker -> main machine, with the bytes the shell wrote behind it (message), in
//                one of the main machine's channels for that worker (channel)
//
// What is typed and what is written are two streams of bytes, each with its place in the
// stream, so a message that is sent twice because its answer got lost changes nothing.  Neither
// side sends more than so much beyond what the other said it has (OUT_AHEAD, KEYS_AHEAD): that
// is the back pressure, and it bounds what lies at the relay.  The names of the channels end in
// "/in": of those the relay drops what was read.  Known from 0.1.16 on.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use agent_core::record;

use crate::j::{self, Json};

/// the terminals a main machine has open on one worker at the most
pub const SLOTS: u32 = 8;
/// a session ends when nothing came from the main machine for so long, and the main machine
/// gives it up when nothing came from the worker for so long (seconds)
pub const QUIET_SECS: u64 = 45;
/// each side says something this often at least (ms)
pub const KEEP_MS: u64 = 8000;
/// how much of the output is on its way at the most, beyond what the main machine has taken
pub const OUT_AHEAD: u64 = 256 << 10;
/// the most one message carries of it
pub const OUT_MAX: usize = 128 << 10;
/// how much of what was typed (pasted) is on its way at the most, beyond what the shell took
pub const KEYS_AHEAD: u64 = 64 << 10;
/// the most one order carries of it
pub const KEYS_MAX: usize = 32 << 10;

record! {
    pub struct ShellOrder {
        /// the terminal's id (util::id_ok)
        pub session: String,
        /// which of the main machine's channels it listens to (channel)
        pub slot: u32,
        /// start it: its first order.  No other order starts one, so nothing typed can end up
        /// in a new shell.
        pub open: bool,
        /// a terminal of this size (false: pipes, for a list of commands)
        pub tty: bool,
        pub cols: u32,
        pub rows: u32,
        /// the row the first line goes to (2 on: what is above it stays; else a Windows machine
        /// starts with an empty screen)
        pub row: u32,
        /// the run of the session at the worker (ShellOut::run): what is typed counts only with
        /// it -- an order that is read again after the worker started anew names another
        pub run: u64,
        /// what was typed (base64), and how many bytes were typed before it
        pub keys: String,
        pub at: u64,
        /// nothing more comes after them: the list of commands is at its end
        pub eof: bool,
        /// how many bytes of the output the main machine has taken
        pub seen: u64,
        /// end the session and everything started in it
        pub stop: bool,
    }
}

record! {
    pub struct ShellOut {
        pub session: String,
        /// this run of the session: a number of its own for every shell that was started
        pub run: u64,
        /// how many bytes the shell wrote before those behind this
        pub at: u64,
        /// how many of the typed bytes the shell was given
        pub got: u64,
        /// the shell that runs ("bash", "PowerShell")
        pub shell: String,
        /// the session is over: the shell's exit code, or why there is none
        pub end: bool,
        pub code: i32,
        pub error: String,
    }
}

/// the main machine's channel for the output of its terminal number `slot` on a worker
pub fn channel(main: &str, worker: &str, slot: u32) -> String {
    format!("{}/shell/{}/{}/in", main, worker, slot.min(SLOTS - 1))
}

/// a message: the record as JSON, a zero byte, the bytes the shell wrote
pub fn message(head: &ShellOut, bytes: &[u8]) -> Vec<u8> {
    let mut b = j::text(&head.to_json()).into_bytes();
    b.push(0);
    b.extend_from_slice(bytes);
    b
}

pub fn message_read(b: &[u8]) -> Option<(ShellOut, &[u8])> {
    let i = b.iter().position(|c| *c == 0)?;
    Some((ShellOut::from_json(&j::parse(&b[..i])?)?, &b[i + 1..]))
}

/// typed bytes as they travel in an order, and back
pub fn keys_text(bytes: &[u8]) -> String {
    crypto::b64::encode(bytes)
}

pub fn keys_read(text: &str) -> Option<Vec<u8>> {
    crypto::b64::decode(text)
}
