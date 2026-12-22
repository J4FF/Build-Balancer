// bb_worker -- a machine that lends its power, as a library: `bb-worker` is its command line,
// the Build Balancer app runs the same engine inside its window
//
//   config    the data folder: pairing, what is lent, workspaces
//   join      pair with a main machine by a one-time code
//   engine    Engine: the inbox, the scheduler, the limits, the status
//   job       one job from sync to result
//   host      a job's own process: starts it, holds it to its folders, outlives the worker
//   load      the machine as a task manager shows it, and what it can lend by itself
//   cleanup   remove a project's files, expire unused ones, forget everything
//   settle    the worker as a service: whose it is, and root's commands about it
//   direct    the main machine connects straight to this one, where the owner allows it
//   store     what goes that way and waits here
//   shot      a picture of the screen for the main machine
//   live      the live view of the screen, and the main machine's mouse and keyboard in it
#![no_std]
#![deny(unsafe_code)]

extern crate alloc;

pub mod cleanup;
pub mod config;
pub mod direct;
pub mod engine;
pub mod files;
pub mod host;
pub mod job;
pub mod join;
pub mod live;
mod outbox;
pub mod load;
pub mod settle;
pub mod shot;
pub mod store;

pub use engine::{Engine, Running, Sched, Worker};
