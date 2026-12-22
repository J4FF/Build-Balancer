// bb_main -- the main machine as a library: `bb` is its command line, the Build Balancer app
// its window
//
//   conf    what the main machine keeps (identity, paired workers, job records) and a
//           project's settings (buildbalancer.ini)
//   each    commands per system, a project's setup, one run on several machines
//   fleet   the workers as they are right now, and which of them fits a job
//   jobs    submit, follow, fetch, cancel
//   ops     setup, pairing, unpairing, projects, cleaning up on workers, what they lend
//   files   the folder a worker shares: files brought there and taken from there
//   live    the live view of a worker's screen, with its mouse and keyboard
#![no_std]
#![deny(unsafe_code)]

extern crate alloc;

pub mod conf;
pub mod each;
pub mod files;
pub mod fleet;
pub mod jobs;
pub mod live;
pub mod ops;
