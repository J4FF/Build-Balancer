// taken -- who has a job that was offered to several workers: exactly one, and everybody of the
// fleet can ask who
//
//   take(relay, data, job, by)     take the job for the device `by` -> who has it: `by`, or
//                                  whoever was first
//   holders(relay, data, jobs)     who has these jobs (None: nobody yet)
//   seal / open                    a word between two devices of the fleet that share no pair key
//                                  (a worker tells the other ones that it took a job)
//
// The note is a blob at the relay.  A blob that is there keeps its content -- the relay looks
// and writes under one lock, and has done so since 0.1.0 -- so the first note about a job stays,
// whoever writes another one after it.  Writing it again changes nothing and reading it tells
// whose it is: a worker that never got the answer (the relay went away, the worker was started
// again) asks once more and learns that the job is its own.
//
// Not a channel, although the number a message gets there would tell the first one, too: a
// worker may not read the main machine's channels, so after a lost answer it could not find out
// whether number 1 was its own; and a channel that was removed counts from 1 again.
//
// The one way a note goes away is the relay making room (--store-limit), what was unused the
// longest first.  Everyone who still has the job in its queue asks about it now and then, which
// counts as use; and whoever takes a job writes that into the inbox of the others, which is
// never dropped (worker/src/shared.rs).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::client::{pack_add, Relay, RelayError, RelayResult};
use crate::crypt::{self, DataKey};
use crate::j;

fn note_id(data: &DataKey, job: &str) -> [u8; 32] {
    crypto::blake3::keyed_hash(&data.fleet_key(), format!("taken|{}", job).as_bytes())
}

fn aad(job: &str) -> Vec<u8> {
    crypt::aad("fleet", &format!("taken/{}", job))
}

/// Take a job for the device `by` -> the device that has it.  Err: nothing is known (the relay
/// is away); it can be asked again as often as it takes.
pub fn take(relay: &Relay, data: &DataKey, job: &str, by: &str) -> RelayResult<String> {
    let note = crypt::seal(&data.fleet_key(), &aad(job), j::text(&j::obj([("by", j::s(by))])).as_bytes());
    let mut pack = Vec::new();
    pack_add(&mut pack, &note_id(data, job), &note);
    relay.blobs_put(&pack)?;
    holders(relay, data, &[job])?.pop().flatten().ok_or(RelayError { status: 0, text: String::from("the relay did not keep the note about who has the job") })
}

/// who has these jobs, in their order (None: nobody yet)
pub fn holders(relay: &Relay, data: &DataKey, jobs: &[&str]) -> RelayResult<Vec<Option<String>>> {
    let ids: Vec<[u8; 32]> = jobs.iter().map(|x| note_id(data, x)).collect();
    let mut out: Vec<Option<String>> = alloc::vec![None; jobs.len()];
    let mut damaged = false;
    relay.blobs_get(&ids, &mut |id, blob| {
        let (Some(i), Some(b)) = (ids.iter().position(|x| x == id), blob) else { return };
        out[i] = crypt::open(&data.fleet_key(), &aad(jobs[i]), b).and_then(|p| j::parse(&p)).map(|v| String::from(j::str_of(&v, "by"))).filter(|by| !by.is_empty());
        damaged |= out[i].is_none();
    })?;
    if damaged {
        // (taken for "nobody has it", the job could run twice)
        return Err(RelayError { status: 0, text: String::from("a note about who has a job does not open (damaged at the relay?)") });
    }
    Ok(out)
}

/// a word to another device of the fleet, for its channel
pub fn seal(data: &DataKey, channel: &str, plain: &[u8]) -> Vec<u8> {
    crypt::seal(&data.fleet_key(), &crypt::aad("fleet", channel), plain)
}

pub fn open(data: &DataKey, channel: &str, sealed: &[u8]) -> Option<Vec<u8>> {
    crypt::open(&data.fleet_key(), &crypt::aad("fleet", channel), sealed)
}
