# One command on every system, and a project that sets itself up

## README

*(In "Working with it", after the table of the options of `bb run`; one more row for the table:)*

| `--each os`, `--each worker` | on one machine of every system in the fleet at once, or on every machine that fits |

*(then, as a section of its own before "What is sent":)*

### One command on every system

```sh
bb run --each os -- cargo test            # one Windows, one Linux and one macOS machine, at once
bb run --each worker -- cargo --version   # every machine that fits
```

It ends with a table, and with exit code 0 only when all of them succeeded:

```
SYSTEM   MACHINE  STATE    EXIT  TIME  JOB
windows  tower    done     0     1m2s  j-k7m2x9pq4d
linux    laptop   failed   101   48s   j-4tq8hw2mzc
macos    -        not run  -     -     no machine for it: mini offline for 3h

failed on laptop: exit code 101 (linux)
  | test canvas::undo_after_resize ... FAILED
  all of it: bb logs j-4tq8hw2mzc
```

`--needs` narrows the choice as usual. What `--out` names comes back into a folder per system
(`bb-out/windows/`, `bb-out/linux/`; with `--to DIR`: `DIR/windows/`), so the results do not
overwrite each other; neither git nor a later run takes `bb-out` for a part of the project.
With `-d` it prints the jobs and the `bb wait` line that shows the table later.

A task can say it, and can have a command of its own per system -- that one also counts where the
task runs on a single machine:

```ini
[task.tests]
each = os
run = cargo test
run.windows = cargo test --features winapi
sh.macos = brew list && cargo test
```

`bb task tests --each os` does it for a task that does not say so, `bb task tests -w tower` keeps
one that does to one machine. In the app the page "Project" has the choice "On every system", and
below it how the last such run went, system by system -- also one started in a terminal.

*(after that, a section:)*

### What a project needs

A machine that has just joined may not have what your project is built with. Say it once, and
every machine sets it up by itself before its first job of the project:

```ini
[setup]
check = cargo --version
sh = curl -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal
sh.windows = tools\setup.cmd
timeout = 20m
```

`sh` is a script (`sh.linux`, `sh.windows`, `sh.macos`: per system; `shell = bash` as with
`--shell`). Where `check` ends with exit code 0 everything is there already, and nothing runs. It
runs once per machine, and again when the section changed, after `bb clean`, or when the tools'
cache there was removed. While it runs the job's state is `setup`; what it says is in the job's
log, and when it fails the job ends with that error instead of running.

It is no installer with rights of its own: it runs as a job does, as the same user, within the same
limits, and may write only where jobs may. Programs go into `$BB_CACHE/bin`, which is on the `PATH`
of every job; `CARGO_HOME` points into the same cache, and so does `RUSTUP_HOME` on a machine
without a rustup of its own. Machines that have their tools keep using them. For anything that needs
root (`apt install`), see "Install what your builds need".

## ARCHITECTURE

*(in "States": `syncing -> setup -> running`; `setup` only where the project has one to run)*

*(in "Workspaces", after the paragraph on the tools' cache:)*

A project's `[setup]` travels with every job (`JobSpec.setup`: shell, script, check, timeout -- the
one for the worker's system, `each::suit`). The worker (`worker/src/setup.rs`) runs it before the
job's command, on the job's processors, through the same host process and with the same limits and
folders as a job; its host's files lie in `jobs/<id>/setup/`. That it ran is written in two places,
`<slot>/setup.json` and `c-tools/shared/setup/<project id>.json`, with a hash of shell, script and
check: both must be there and match. So removing the project's copy or the tools' cache makes it run
again. One setup runs at a time per place, as all write into its one cache; another slot of the
project takes the first one's word, or asks `check`. Where an earlier setup of the project had to
run, a changed one does as well, whatever `check` says. `jobs/<id>/setup/going` marks a setup in
progress: a worker that starts and finds it ends what is left of that setup and queues the job
again. A worker is not updated while a setup runs (`Running.hosted` is set only for the command).

A job's `PATH` is `[cache/bin] [cache/cargo/bin]` around the worker's own: `cache/bin` stands before
it only for a project whose setup ran on this machine, `cache/cargo/bin` only when that setup
brought a Rust (it changed `cache/rustup`), else both stand after it. `RUSTUP_HOME` is left alone
where the worker has one set, is `~/.rustup` where that exists, and `cache/rustup` otherwise.

`needs = tool=X` does not rule out a worker that sets the project up (0.1.16 or newer, and a setup
for its system). An older worker ignores the field; `bb` says so when it sends the job.

*(in "A job":)*

A run on several machines (`cli/src/each.rs`) is one ordinary job per machine, each naming its
worker. The records on the main machine carry the run's id (`batch`), its kind (`each`) and the
systems and machines without a job (`absent`), so `bb wait` and the app show it as a whole.
`each::suit` makes a JobSpec the one for a given worker's system.

## guide

*(in "The loop", after 3:)*

     The same command on every system of the fleet, or on every machine that fits:
       bb run --each os --json -- cargo test       (--each worker; bb task NAME --each os)
       -> {"ok", "jobs": [one per machine, with "system"], "absent": [{"system", "why", "missing"}]}
       Exit code 0 only when all succeeded and no system was missing.  Outputs come back to
       bb-out/SYSTEM/ (bb-out/MACHINE/), not to their own paths.

*(in "Commands and scripts":)*

  A task can have a command per system: run.windows = ..., run.linux, run.macos, sh.SYSTEM.

*(after "Tasks":)*

Setup.  [setup] in buildbalancer.ini says what the project needs on a worker: sh = SCRIPT
(sh.windows, sh.linux, sh.macos), check = COMMAND that ends with 0 when it is all there,
timeout.  Each worker runs it once, before its first job of the project (state "setup"), without
root and within a job's folders: put programs into $BB_CACHE/bin (on every job's PATH);
CARGO_HOME and RUSTUP_HOME are set for rustup (--no-modify-path).  A failed setup ends the job
with state error; its output is in the job's log.  Changing the section runs it again; changing
only a script file it calls does not -- change the line as well.

## Tested

On Windows 11 only, with programs of this branch and workers of its own:

- `tools/smoke.d/project.sh`: the setup (once, with the tool the job needs; two jobs at once; a
  changed section; a failure; a check; a light job; `bb clean`; the tools' cache removed; the worker
  killed in the middle) and `--each` with a second worker and one that is never there.
- By hand, three workers of which two only say that they run Linux and macOS: `bb task` with
  `each = os` and commands per system, the table, the folders of the outputs, a system whose machine
  is away, `-d` and `bb wait`, `--each worker --json`, the MCP tools, and the page in the app.
- A real worker of 0.1.15 with this `bb` (the job runs without the setup, and `bb` says so), and a
  `bb` of 0.1.15 with this worker.
- `cargo check` for Linux and macOS. Nothing ran there: neither the setup held to its folders by
  Landlock or the sandbox, nor rustup into the tools' cache on a machine without a Rust.

## Known limits

- The setup is known by the lines of its section. Where it calls a script file of the project, a
  change in that file alone does not run it again.
- On a machine with a rustup of its own (`~/.rustup`) the setup sees that one, and on Linux and
  macOS it may not add toolchains to it. A setup that must have its own there sets
  `RUSTUP_HOME=$BB_CACHE/rustup` itself; its project's jobs then use it.
- The tools' cache is shared by all projects on a machine: two projects that put different versions
  of one program into `$BB_CACHE/bin` get in each other's way.
- On Windows a setup is not held to its folders, as jobs are not.
- A light job (`--light`, `--leave-running`) starts no setup. It runs with what is there.
- The tools a setup brought are not in the list of a machine's tools (`bb workers`, the app).
