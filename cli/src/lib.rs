// bb_main -- the main machine as a library: `bb` is its command line, the Build Balancer app
// its window
//
//   conf    what the main machine keeps (identity, paired workers, job records) and a
//           project's settings (buildbalancer.ini)
//   each    commands per system, a project's setup, one run on several machines
//   fleet   the workers as they are right now, and which of them fits a job
//   jobs    submit, follow, fetch, cancel
//   rename  another name for a worker, and who is meant by a name
//   records  the job records as a list that opens only what is new; old ones go by themselves
//   shared  a job for the first of several workers that has room for it, and urgent ones
//   ops     setup, pairing, unpairing, projects, cleaning up on workers, what they lend
//   files   the folder a worker shares: files brought there and taken from there
//   live    the live view of a worker's screen, with its mouse and keyboard
//   shell   a terminal of a worker
//   notify  what the person here is told: its settings, and the message to their phone
//   direct  the way to a worker in the same network, without the relay
#![no_std]
#![deny(unsafe_code)]

extern crate alloc;

pub mod conf;
pub mod direct;
pub mod each;
pub mod files;
pub mod fleet;
pub mod jobs;
pub mod live;
pub mod notify;
pub mod ops;
pub mod rename;
pub mod records;
pub mod shared;
pub mod shell;
