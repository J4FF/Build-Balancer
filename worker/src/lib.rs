// bb_worker -- a machine that lends its power, as a library: `bb-worker` is its command line,
// the Build Balancer app runs the same engine inside its window
//
//   config    the data folder: pairing, what is lent, workspaces
//   join      pair with a main machine by a one-time code
//   engine    Engine: the inbox, the scheduler, the limits, the status
//   turns     which of the waiting jobs starts next
//   shared    jobs offered to several workers: the first that has room for one runs it
//   job       one job from sync to result
//   host      a job's own process: starts it, holds it to its folders, outlives the worker
//   load      the machine as a task manager shows it, and what it can lend by itself
//   cleanup   remove a project's files, expire unused ones, forget everything
//   rename    another name for this machine, from the main machine
//   settle    the worker as a service: whose it is, and root's commands about it
//   setup     what a project needs here, set up before its first job
//   stuck     says so when this worker does not get on, and where it is
//   update    a new release for this worker: fetched by itself, by the system, or by a person
//   direct    the main machine connects straight to this one, where the owner allows it
//   store     what goes that way and waits here
//   shot      a picture of the screen for the main machine
//   live      the live view of the screen, and the main machine's mouse and keyboard in it
//   shell     the main machine's terminal here
//   clip      text pasted and copied in the live view
#![no_std]
#![deny(unsafe_code)]

extern crate alloc;

pub mod cleanup;
mod clip;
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
mod rename;
pub mod settle;
pub mod setup;
pub mod shared;
pub mod shell;
pub mod shot;
pub mod store;
pub mod stuck;
pub mod turns;
pub mod update;

pub use engine::{Engine, Running, Sched, Worker};
