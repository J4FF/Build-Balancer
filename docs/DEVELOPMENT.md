# Building and testing Build Balancer

How to build the programs yourself, what lies in which folder, and what is tested. How it works
inside is in [ARCHITECTURE.md](ARCHITECTURE.md), how it is used in the [manual](MANUAL.md).

- [Building](#building)
- [What is tested](#what-is-tested)

## Building

Rust through rustup, nothing else (the linker is `rust-lld`, which rustup brings):

```sh
rustup target add x86_64-pc-windows-msvc x86_64-unknown-linux-gnu
./build.ps1            # on Windows        ./build.sh        # on Linux or macOS
```

Both build the four programs for Windows and Linux into `dist/` -- the Linux programs link on
Windows and the other way round, and the Linux ones are static: they run on any distribution.
By hand: `cargo build --release --target x86_64-unknown-linux-gnu` (always with `--target` for
Linux, see `.cargo/config.toml`). The macOS programs link against the system's libraries and
are built on a Mac: `./build.sh mac` (or plain `cargo build --release`).

A version is released by pushing a tag (`git tag v0.1.0 && git push origin v0.1.0`): the
workflow `.github/workflows/release.yml` builds the programs for the three systems, runs the
smoke test on them and publishes them with `SHA256SUMS` and the install scripts.

The tests, all of which the CI (`.github/workflows/ci.yml`) runs on Windows, Linux and macOS:

| Test | What it does |
| --- | --- |
| `tools/smoke.sh [FOLDER]` | a whole fleet on one machine: relay, main machine, worker, jobs, cleaning up, restarts, then the parts in `tools/smoke.d`, one for each larger feature (`BB_SMOKE_ONLY="queue jobs"`: only these, `BB_SMOKE_SKIP`: without these) |
| `tools/install-test.sh FOLDER` | packs a release on the spot and lets `install.sh` / `install.ps1` fetch, check and install it into a temporary folder |
| `tools/update-test.sh FOLDER` | a "newer release" made on the spot: `bb update` installs it, a worker asked by the main machine fetches it and starts again by itself, a job that runs meanwhile runs to its end, an update that was cut short is taken back, a download that does not match its checksum changes nothing |
| `tools/service-test.sh FOLDER` | installs the relay and the worker as services for real (Linux only; for a CI runner or a throwaway machine, as it needs root and removes Build Balancer's data folders) |
| `tools/desk-test.sh FOLDER` | the screen, its mouse and keyboard and the clipboard on X11, GNOME and KDE desktops started without a display (Linux only; for a CI runner or a machine made for it, as it moves the pointer) |
| `tools/deb-test.sh FOLDER` | builds the Debian package of the programs, installs and removes it with apt for real, and checks that an update of its own is refused (Debian, Ubuntu; for a CI runner or a throwaway machine, as it needs sudo) |
| `tools/mkdeb.py FOLDER VERSION` | the Debian package itself: the programs in /usr/bin, the app in the menu; only Python is needed, no dpkg |
| `BuildBalancer --demo --script gui/tests/demo.uis` | walks through the app's pages without a display (its pictures go to `target/shots/`, which has to exist) |

| Folder | What |
| --- | --- |
| `crates/bb_core` | protocol records, end-to-end encryption, pairing, the relay client |
| `crates/bb_sync` | a folder as a tree of encrypted blobs: scan, ignore rules, upload, apply |
| `crates/bb_exec` | processes under limits: CPU pinning, priority, memory measuring, tool detection; the programs as services, and how root's come to a new release |
| `crates/bb_update` | a newer release: found at the project's releases, fetched, checked, put in the programs' place |
| `relay` | `bb-relay`: devices, pairing slots, channels, blob store |
| `worker` | `bb-worker` and the library behind it (`bb_worker`): the engine with inbox, scheduler, job execution and watchdogs; pairing; cleaning up |
| `cli` | `bb` and the library behind it (`bb_main`): the fleet, jobs, pairing; the commands, JSON output, MCP server and guide |
| `gui` | `BuildBalancer`: the desktop app, a window around `bb_worker` and `bb_main` (JFLib's UI in the style "netlab") |
| `install.sh`, `install.ps1` | fetch the programs of the latest release, check them, put them on the PATH, and set the machine up if asked |
| `tools` | the tests above, and `mkicon.py` |
| `docs/img`, `tools/mkicon.py` | the logo (`logo.svg`), the app's icon drawn from it (`gui/res/app.ico`), and this page's pictures (`gui/tests/shots.uis` takes the screenshots) |

## What is tested

**By the CI, on every change, on Windows, Linux and macOS (Apple silicon)** -- each with relay,
main machine and worker on the one runner:

- `tools/smoke.sh`: setup (also with a setup key that begins with a dash, and with the key a
  relay showed before it was restarted), pairing, a machine that lends right after joining,
  a job with its output coming back, the exit code passing through, a changed file arriving,
  a missing program, a detached job and `wait`, removing a project from the main machine (`bb
  clean`) and on the worker (`bb-worker clean` through the running worker), a worker that is
  killed while one job runs and another waits (the first runs on and the next worker takes
  it over, the second runs after the restart), a job that writes outside its folders (refused
  on Linux and macOS, and told why; its temporary folder lies in the worker's folders on
  Windows), a picture of the worker's screen and one step of its mouse and keyboard (or, where
  the runner has no screen or does not let a program use them, why not) -- both refused where
  its owner said no --, files brought to the folder a worker shares and taken from it (nothing
  written over unasked, no way out of it, none where its owner said no), and the hint for a
  machine that paired but never ran.
- `tools/smoke.d`, on the same fleet, a part for each of these:
  - *jobs for the first free machine* (three workers; run by hand with 300 jobs, too): each
    runs exactly once, no copy stays behind, also after a cancel and with a worker that was
    away; `--no-sync` finds the project's files; urgent jobs go first, then the projects take
    turns.
  - *`[setup]` and `--each`*: once per machine, again after a change, after `bb clean` and
    without the tools' cache, a failed one, one cut off by a killed worker; the table, the
    folder per machine, a system that is missing.
  - *the job list*: its filters, its cache when it is damaged or behind, old jobs that go and
    those that have to stay.
  - *names*: a rename heard at once and later, the old name's message, names that are refused.
  - *the terminal*: refused until it is allowed, commands from a pipe with their exit code,
    200 000 lines complete and in order; a person at a terminal (played by a Python script)
    with Ctrl+C and the window's size; what was started in it ends with it.
  - *the direct connection*, both sides on this machine: a job's files, its outputs and `bb files`
    go past the relay; switched off, everything goes through it again, also outputs that still
    lay at the worker; a stranger gets no answer.
  - *every drive shared*: out of reach until the worker's owner says so, then any folder can be
    listed, brought to and taken from, and is shut again afterwards.
  - *a relay on port 443*, with a main machine and a worker of its own: found again after the
    first contact, paired through, a job runs (Linux gives that port to root only: skipped there).
  - *a relay behind an http proxy* (`HTTPS_PROXY`; a Python script plays the proxy): set up, paired
    through, a job runs; `NO_PROXY`, a proxy that refuses, one that leads to another relay.
  - *copy and paste* with a stand-in for the worker's screen, keys and clipboard (development
    builds only); on Windows and macOS the runner's own clipboard, too.
  - *a worker that is stuck* (held up on purpose, in a terminal and in the app): it says so and
    where, jobs without `-w` go elsewhere, one with `-w` waits; asked to update it starts again
    while a job runs on, and nothing is lost; one that only sends no status is found out, too.
  - *messages*: which jobs are told, once and not again after a restart; the symbol's menu;
    the phone, with a small web server in its place. The symbol and the messages are printed
    there, not shown.
- `tools/install-test.sh`: `install.sh` (Linux, macOS) and `install.ps1` (Windows) fetch a
  release that was packed on the spot, check it and install it; a download that does not
  match its checksum is refused.
- `tools/update-test.sh`: the programs updating themselves against a release packed on the
  spot -- `bb update` replaces all four programs, a worker that the main machine asks to
  update (also when the main machine itself cannot reach the releases) fetches the release
  and starts again by itself, `bb-worker update` with a worker running, a job that runs
  when the update is asked for (it runs on and the new worker takes it over, one that arrives
  meanwhile runs after the restart), a worker whose programs someone else's update replaced, an update that was
  cut short (it is taken back at the next start; where a program is in the way, what it
  kept stays until it can be), a worker that is stuck (it updates all the same), a worker that
  may not replace its programs (the main machine is told why, and it works on), a download that does not match its checksum.
- The desktop app, `gui/tests/demo.uis`: every page, the one-click removal, a pairing, a
  picture of another machine's screen, its remote control window with clicks, the wheel,
  keys and zoom, text pasted and copied there, a terminal, files dropped on a machine, beside
  it and into its folder, a rename, a run on every system, the switches for messages and the
  direct connection -- without a display and with made-up machines.
- Linux only, `tools/desk-test.sh`: the screen, the mouse and keyboard and the clipboard of
  X11, GNOME and KDE desktops that run without a display.
- Linux only, `tools/service-test.sh`, with systemd and root for real: a relay first started
  by hand keeps its data folder and its setup line when it is installed as a service; the
  worker's service runs jobs as the person who installed it, with that person's PATH, in
  that person's data folder; root has to say whom jobs run as; one command sets a server up
  -- and the install line run again on that server replaces the programs and starts the
  relay again with them (`service install` on a service that is there installs nothing
  twice); the worker's service is left running and starts again by itself when its program
  is replaced; a worker whose programs are root's has the system replace them on the main
  machine's word while a job runs on, the main machine is told when that fails, and nothing of
  it is installed where others than root could put a program in that place.

**By hand on Windows**, the app against a real relay: pairing through the window, a job on
the worker inside the app, the project appearing and going with one click. The app lending
in the background (`--background`): online, a job, ended by the window's switch, and no
login entry for a test's own folders. The app updating
itself from its settings (a release packed for the test): found, installed, started again by
itself, connected again. And asking GitHub itself for the newest version. And a relay that
is away in the middle of a job, 20 000 lines of output, unpairing and pairing the same
machine again.

**By hand on Windows 11, the features of 0.1.16**, all machines on the one PC:

- Shared jobs with three workers: idle and busy ones, one that holds the project already,
  cancelling, a worker killed after it took a job, the relay away while a job waits, every
  fifth answer of the relay cut off (20 jobs, none ran twice), a worker and a `bb` of 0.1.15
  among the new ones.
- The job list with 12 000 finished jobs: `bb jobs` takes 0.4 s (before: 2.2 s), `bb status
  last` 0.2 s (2.6 s); the first list after the update 9 s, once.
- The messages, without a display: many jobs at once, a worker that is gone and back, a full
  place, a phone service that fails first, pausing and ending from the symbol's menu.
- The direct connection: the worker killed and the way switched off in the middle of 860 MB (the
  job ran once, its output was right), another worker at the same address, strangers and silent
  connections. With the relay behind a line of 1 MB/s, 30 MB of a project's files took 5 s
  instead of 43 s, 20 MB of outputs 3 s instead of 27 s.
- The Windows clipboard, in a window station of its own, not the desktop's.

**By hand, end to end, with an earlier state of the code** (relay and main machine on
Windows, a Windows and a Linux worker): sync (first, incremental, deletions, files of several
chunks, 300 small files), commands and scripts (cmd, PowerShell, sh), the time limit, CPU
pinning (checked from inside the job on both systems), the memory limit (a job that allocates
too much is ended on both systems), tasks at once in separate slots, worker choice by
`needs`, the ignore rules, the MCP server, a relay restart while workers run.

**Not tested yet:**

- The features of 0.1.16 by hand on Linux or macOS: there only the CI has run them.
- The direct connection between two real machines in a real network: here both sides were on one
  PC. The live view went that way with made-up pictures only.
- The symbol in the notification area, its menu and real messages on any desktop, and real
  messages to a phone. Text pasted into a real program in the remote control.
- The install lines for Linux and macOS against the release on GitHub: the tests let them
  fetch a release that was packed on the spot. (The Windows line was run against release
  0.1.0 by hand, and the smoke test passes with the programs it installed.)
- The firewall hints: the code that reads ufw's and firewalld's state has not met a machine
  that runs one of them.
- The services on Windows and macOS (on Linux the CI installs them), and with them a
  service that starts again after an update: the worker ends with an error code and leaves
  the starting to the service manager (systemd's `Restart=on-failure`, launchd's
  `KeepAlive`, the restart-on-failure setting of a Windows service). Only systemd has been
  seen to do it. On Windows a service starts a copy of the program in Program Files;
  `service install` again and the `update` commands put the new program there, which no
  test has run.
- macOS beyond the CI: a Mac lends its power in a real fleet, but the app's window, the memory
  limit and low priority were not checked there.
- The disk limit (making room, ending a job that grows too large), the relay's eviction of
  old blobs, the automatic removal of unused projects after days.
- Linux and Windows on aarch64, the app's live pages on Linux, a relay over the internet
  with a slow link, very large projects.
