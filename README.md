<p align="center">
  <img src="docs/img/logo.svg" width="112" height="112" alt="Build Balancer logo">
</p>
<h1 align="center">Build Balancer</h1>
<p align="center"><b>Spread builds over the machines you own.</b></p>
<p align="center">
  <a href="https://github.com/J4FF/Build-Balancer/actions/workflows/ci.yml"><img src="https://github.com/J4FF/Build-Balancer/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
</p>

You have one main machine and a build that takes too long -- and a laptop, an old tower, a
Linux box that sit idle. Build Balancer lets the main machine hand work to them: it sends a
project's files to a worker, runs a command there and brings the results back. Which machine
gets which piece of work is decided on the main machine, by you or by an AI agent that sees
what every worker lends and is doing.

<p align="center">
  <img src="docs/img/overview.svg" width="900" alt="The main machine sends jobs and changed files to the relay; the machines that lend power fetch them there and send output and results back. Every machine connects out to the relay.">
</p>

- **Four programs, one file each**, for Windows, Linux and macOS: `bb` (main machine),
  `bb-worker` (machines that lend power), `bb-relay` (the one address everything can reach)
  and `BuildBalancer`, the [desktop app](#the-desktop-app) that does what `bb-worker` and
  the everyday part of `bb` do, with a window.
- **One line per machine.** One command makes a server the relay, and every other machine
  joins with one line that the main machine shows you. Nothing to install first, and no port
  to open on your PCs.
- **Updates itself.** The app's settings look for a newer release and install it with one
  click; the app starts again by itself and reconnects. The main machine can have every
  other machine do the same, without anyone walking over -- and a job that runs meanwhile
  runs on: the new version takes it over.
- **Gets in nobody's way.** On a PC that lends, the app lends in the background without a
  window, from every login on; opening it shows what it does.
- **Any build system.** A job is a command: `cargo build`, `make`, `python build.py`, a test
  suite. Nothing wraps your compiler.
- **Incremental.** A worker keeps its copy of the project (and so its own build cache)
  between jobs; only changed files travel, identical content is stored once.
- **The owner of a worker decides what it lends:** how many processors (jobs are pinned to
  them), how much memory (jobs beyond it are ended), how much disk, and whether jobs run at
  low priority so the machine stays usable. Or the machine lends **by itself** whatever is
  free, and gives it back before whoever sits at it misses it.
- **Jobs stay in their folders.** A job writes into its copy of the project, its temporary
  folder and the tools' cache -- all counted in what is lent. On Linux and macOS a write
  anywhere else is refused; the disk keeps a reserve no job can take.
- **No waiting behind one machine.** A job goes to the first machine with room for it, and
  what you start in the app goes before the jobs your agents sent.
- **Every system at once.** `bb run --each os -- cargo test` runs on a Windows, a Linux and a
  macOS machine at the same time and ends with a table. What a project needs there, each
  machine sets up by itself.
- **Tells you when it is done:** a message on your main machine and, if you like, on your
  phone -- also when a machine is gone, does not get on or hardly has room left.
- **A task manager for every machine**, on the main machine: how busy processors, memory
  and graphics card are, and which programs take the most -- and its screen, its files and,
  where its owner allows it, a terminal.
- **Nothing to clean up after.** One click (or one command) removes everything a project
  left on a machine; projects nobody used for two weeks go by themselves.
- **The relay only passes data on.** Sources, logs and results are encrypted between the
  machines; the relay has no key. Pairing is a one-time code.
- **Made for agents.** Every command has `--json`, `bb guide` explains the workflow to an
  agent, and `bb mcp` serves everything as MCP tools.
- **No dependencies** beyond [JFLib](https://jflib.org): the programs are `no_std` Rust,
  link no C runtime and need nothing installed.

Status: version 0.1 -- it works end to end on Windows and Linux, and the CI tests it on
Windows, Linux and macOS with every change (see [What is tested](#what-is-tested)). It is
young: the interface may still change, and nobody has worked with it on a Mac beyond those
tests.

## Set it up in three steps

<p align="center">
  <img src="docs/img/setup.svg" width="900" alt="1: on the server, bb-relay service install prints one line. 2: on your main PC open BuildBalancer, choose This is my main machine and paste the line. 3: on every other PC open BuildBalancer, choose This machine lends power and enter the code your main PC shows.">
</p>

Nothing has to be installed first: the programs are single files, and one line fetches them
from the [latest release](https://github.com/J4FF/Build-Balancer/releases/latest), checks them
and puts them on your PATH.

On Debian and Ubuntu there is a package as well, with the app in the menu:
[buildbalancer-linux-x86_64.deb](https://github.com/J4FF/Build-Balancer/releases/latest/download/buildbalancer-linux-x86_64.deb),
then `sudo apt install ./buildbalancer-linux-x86_64.deb`.  Programs installed that way are
the package manager's: a newer version comes with the next package, not with the update
button or `bb update` (they say so).

| | |
| --- | --- |
| Linux, macOS | `curl -fsSL https://github.com/J4FF/Build-Balancer/releases/latest/download/install.sh \| sh` |
| Windows (PowerShell) | `irm https://github.com/J4FF/Build-Balancer/releases/latest/download/install.ps1 \| iex` |

The lines for the server and for the other machines below fetch the programs themselves,
and running a line again updates them: the relay's service is started again with the new
version, a worker takes it by itself while its jobs run on (see [Updating](#updating)). (No
release for your system, or you would rather build: see [Building](#building).)

### 1. The relay: one command on the server

The relay is the one address all your machines talk to: a small server -- or simply your
main PC when all machines are in the same network.

```sh
curl -fsSL https://github.com/J4FF/Build-Balancer/releases/latest/download/install.sh | sudo sh -s -- relay
```

It installs the relay as a system service, starts it and prints a line that starts with
`bb setup`. **Copy that line.** It stays valid until it is used, and `bb-relay status` shows
it again.

The relay listens on TCP port 7700. If a firewall on the server (ufw, firewalld) has the port
closed, the command says so and prints what opens it (`sudo ufw allow 7700/tcp`); at a hoster,
open the port in its firewall (security group) as well. `bb setup` on the main machine tells
you when it cannot get through.

### 2. Your main PC

Fetch Build Balancer (the line above), open **BuildBalancer**, choose **This is my main
machine**, paste the line into the first field and click **Set up**.

### 3. Your other PCs

On the main PC open **Machines** and click **Add a machine**. It shows the relay's address
and a code that works once, for 30 minutes:

![The main machine shows the relay's address, a one-time code, and the line for a machine without Build Balancer](docs/img/pairing.png)

- **The other PC has nothing yet:** click **Copy for Linux and macOS** (or **Copy for
  Windows**) and paste the line into a terminal there. It fetches Build Balancer, pairs the
  machine and starts lending right away -- on a desktop in the background, without a window,
  and again after every login; the app's page **This machine** shows it and sets how much
  the PC lends. Use a normal terminal, not one started "as administrator": what Build
  Balancer writes there belongs to the administrators.
- **The other machine is a Linux server:** run the same line as root (`ssh root@SERVER`, or
  put `sudo` before `sh`). That one line is all: the worker becomes a system service, so you
  can close the terminal, and it is there again after a restart. Its jobs do not run as root,
  see below.
- **Build Balancer is there already:** open **BuildBalancer** on it, choose **This machine
  lends power**, enter the address and the code, and click **Pair** -- or run the line
  `bb-worker join ...` in a terminal.

![The other machine: address, code, Pair](docs/img/connect.png)

That is all. The machine shows up under **Machines** and stays paired; do the same on every
PC that should help. A machine that was paired but shows as "never online" has nothing
running yet: `bb workers` says what to start (or, if the machine was paired anew since, that
the entry is left over). A worker that the main machine removed says so in the app ("no
longer paired", with a button to pair again) and once in its log.

A machine lends power through the app -- in the background, without a window: it goes on
when the window is closed and starts by itself at every login (**Start in the background at
login** on the page **This machine** switches that off) -- or while `bb-worker join` /
`bb-worker run` runs in a terminal. One of them at a time: when a worker runs in a terminal
or as a service, the app says so, its settings apply to that worker, and the app takes over
by itself once that one ends. To lend whenever the machine is switched on, also before
anyone logs in:

```sh
sudo bb-worker service install      # Linux, macOS;  Windows: in a terminal run as administrator
```

On Linux the service runs **as you**, not as root: jobs get your rights, your pairing and
your PATH (so `~/.cargo/bin` and the like are found). Where there is nobody but root, the
jobs get a user made for them, `buildbalancer`: it has a home, no password and no rights of
root's. Install what your builds need for that user (`su - buildbalancer`, then rustup, for
example) or for the whole machine. `--user NAME` takes another user. Commands typed as root
(`bb-worker status`, `config`, `clean`) are about that worker; `bb-worker leave --purge` as
root ends it, with its service, its pairing and its files. How much of a PC may be used is set
with the sliders on that PC (page **This machine**) or with `bb-worker config` -- or from the
main machine: **Lending ...** in that PC's card under **Machines**, or `bb limits NAME`.

### Install what your builds need

A worker runs your build commands itself, so the compiler and tools have to be on it: for a
Rust project on Debian, for example, `sudo apt install build-essential pkg-config` and
[rustup](https://rustup.rs). **Machines** (or `bb workers`) lists the tools each machine has,
and the app marks a task that needs a tool no machine has. Tools installed later are found by
themselves within half an hour, or at once when the worker is started again. What needs no
root a project can bring along itself: see [What a project needs](#what-a-project-needs).

### Build something

On the main PC open **Project**, choose your project's folder (the first time, click **Set
up as a project**), type the command you would run yourself, and click **Run**. The first
machine with room for it builds it; the output appears under **Jobs**.

![The page "Project": a folder, where to run, the project's tasks, a command](docs/img/project.png)

The same from a terminal, inside the project's folder:

```sh
bb init                                       # once: writes buildbalancer.ini, nothing else
bb run -- cargo build --release               # runs on the first free machine that fits
bb run -w laptop --out "target/release/app" -- cargo build --release     # ... and brings the result back
```

<details>
<summary><b>The whole setup without a window, and without the install script</b></summary>

```sh
sudo ./bb-relay service install                       # 1  on the server: prints  bb setup ADDRESS KEY
bb setup relay.example.org:7700 KEY                   # 2  on the main machine: that line
bb pair                                               # 3  on the main machine: prints the next line, with a code
bb-worker join relay.example.org:7700 K7QF-2M9X-PD4T  #    on the other machine: pairs and starts lending
sudo bb-worker service install                        #    ... to lend whenever that machine runs
                                                      #    (as root, `join` has done that already)
bb workers                                            # on the main machine: who is there, what they lend
```

Copying the programs by hand: `scp bb-relay SERVER:` with the same name for the server you
use with `ssh` (a key that is set for a `Host` alias in `~/.ssh/config` only works with that
alias), then `chmod +x bb-relay` there -- a copy loses the permission to run.

`./bb-relay` without `service install` runs the relay in the terminal, for as long as the
terminal is open: good for trying it out. Installing the service later keeps the same data
folder and the same setup line, whoever started it first.

</details>

## Updating

![The settings: the installed version, a newer one, and the one click that installs it](docs/img/settings.png)

**In the app:** open **Settings**. It shows the installed version and looks for a newer
release (at start, and with **Check for updates**). **Update now** fetches it, checks it
against the release's checksums and puts it in the programs' place; the app then starts
again by itself, and the worker lends and reconnects as before. Jobs that run on the
machine run on: each runs in a process of its own, and the new version takes it over.

**The other machines, from the main machine:** under **Machines** every machine shows its
version, and **Install update** next to an older one has that machine fetch the new release
itself and start again with it -- whether the worker runs in the app, in a terminal or as a
service on Linux. From a terminal: `bb update --workers`. A machine that still runs 0.1.0 or
0.1.1 is named instead of asked: it needs the install line once more. Where an update did not
work, the machine's card and `bb workers` say why, and what to do there.

**A machine that answers and does nothing** is shown as stuck, not as online: something holds
its worker up, mostly a drive that does not answer, or a question of the system's that waits on
its screen. The card and `bb workers` say for how long, and what it is stuck at. No job without
`-w` goes there; one with `-w` waits until it gets on. **Start again** on the card, or
`bb update -w NAME`, starts its worker anew, with nobody at that machine; jobs that run go on.
Where it is stuck again at the same place, somebody has to look there. (A worker before 0.1.18
does not say what it is stuck at and cannot be started again from here: it is shown as stuck
once it has sent no status for ten minutes.)

**A server set up before 0.1.17** needs somebody there once more. Its programs are root's
(`/usr/local/bin`) and its worker is not, so that worker could not replace them. This brings
it up to date, stops no job, and from then on it updates itself on the main machine's word:

```sh
curl -fsSL https://github.com/J4FF/Build-Balancer/releases/latest/download/install.sh | sudo sh
```

**In a terminal:**

```sh
bb update                 # this machine's programs (bb update --check only looks)
bb update --all           # this machine, and the word to every worker to do the same
bb-worker update          # on a worker: the programs, and the worker that runs starts again
sudo bb-relay update      # on the server: the programs, and the service starts again
```

Every way does the same thing: it asks the project's releases on GitHub for the newest
version, fetches the archive for this system over https, checks it against the release's
`SHA256SUMS`, and replaces the four programs in the folder the running one lies in -- all
four or none: an update that is cut short is taken back by the next program that starts. A
worker that is running while its programs are replaced, by whichever way, sees it and
starts again by itself; no update stops a job. From 0.1.9 on that is at once, and the jobs
that run go on. Only a short while may pass before it: a job that is fetching its files,
setting its project up or sending its outputs is waited for, and so is a terminal somebody
used in the last ten minutes. A worker of 0.1.8 or before waits until no job runs. (On Linux
a worker's service installed before 0.1.9 ends its jobs when it stops: `sudo bb-worker
service install` once more lets them run on.) Versions before 0.1.2 cannot update
themselves: bring them up to date once more with the install line of the setup above.

## The desktop app

`BuildBalancer` is one window for a machine that lends its power, for the main machine, or
for both.

![The page "This machine": what it lends, what runs, the projects kept here](docs/img/this-machine.png)

**On a machine that lends power**, the switch **Lend power** turns the worker on and off;
the sliders set how many processors and how much memory jobs may use, and take effect at
once.

Under **Room for projects** every drive of the machine is listed -- the one with the data
folder, other built-in ones, and external drives and sticks as soon as they are plugged in
-- each with its free space. Switch a drive on and set how much of it projects may take;
each drive keeps to its own limit, and a new project goes to the drive with the most room.
A drive counts only while it is plugged in: a project that lay on one that was unplugged is
simply sent again with its next job. Switching a drive off empties it (a job that runs there
is waited for).

Under **Projects on this machine** every project that has files here is listed with its size.
**Remove** deletes everything of one -- its files, the build output that grew next to them,
the logs of its jobs -- and **Remove everything** does it for all. Nothing breaks by that:
the next job sends the project again. **Unpair and remove everything** leaves the machine as
if Build Balancer had never run on it.

**On the main machine** the app shows the workers with what they lend and do (**Machines**,
also with a **Remove** per project and worker, and **Load**, **Screen**, **Remote control**,
**Terminal**, **Files** and **Lending ...** for each), the jobs with their output (**Jobs**;
**Move ahead** has one that waits go first), and runs a project's tasks or a command
(**Project**), on one machine or on every system. It works on the same files as `bb`, so
jobs an agent starts through `bb` show up in the window too.

![The page "Machines" on the main machine](docs/img/machines.png)

![The page "Jobs": every job with its state, its result and the end of its output](docs/img/jobs.png)

The app lends in the background (`BuildBalancer --background`, a process without a window,
with a symbol in the notification area): it goes on when the window is closed, and starts at
login unless **Start in the background at login** is switched off. The window shows what that
worker does and sets what it lends; **Lend power** off stops it, and so does **Pause lending**
in the symbol's menu -- at once, or when the running jobs are done. For a machine nobody is
logged in to, use `sudo bb-worker service install` instead. `BuildBalancer --demo` shows the
app with made-up machines and contacts nothing.

## Working with it

<p align="center">
  <img src="docs/img/job.svg" width="900" alt="A build in five steps: compare your folder with the worker's copy, send only changed files, build on the lent processors, collect the files you named, receive them in your project folder.">
</p>

```sh
bb workers                          # who is there, what they lend and do, their tools
bb run [options] -- COMMAND ARGS    # send the project, run COMMAND on a worker, wait for it
bb run --sh 'make -j$BB_CPUS && make test'      # a script for the worker's shell
bb task linux-release windows-release           # tasks of buildbalancer.ini, at once
bb jobs / status JOB / logs JOB -f / wait JOB.. / cancel JOB / urgent JOB / fetch JOB
bb jobs --state open / --project NAME / -n 50   # the job list, only what you look for
bb clean -w laptop / bb clean --all             # remove what workers keep of this project
```

The important options of `bb run`:

| Option | Meaning |
| --- | --- |
| `-w NAME` | this worker; without it every worker that fits `--needs` is offered the job, and the first with room for it runs it |
| `--needs "os=linux cpu>=8 ram>=16G tool=cargo tag=gpu"` | what the worker must have |
| `--cpu N`, `--ram 8G` | what the job holds on the worker (default: all processors it lends, so jobs there run one after the other) |
| `--out PATTERN` | files to bring back: a file, a folder, a glob like `build/**/*.exe` (repeatable) |
| `--sh 'SCRIPT'`, `--shell bash` | a shell script instead of a command (`sh` on Linux and macOS, `cmd` on Windows by default). Single quotes keep `$BB_CPUS` for the worker's shell. |
| `--env NAME=VALUE`, `--cwd DIR`, `--timeout 30m` | |
| `--slot NAME` | a separate copy of the project on the worker, so jobs can run side by side |
| `--each os`, `--each worker` | on one machine of every system in the fleet at once, or on every machine that fits ([below](#one-command-on-every-system)) |
| `--urgent` | before every waiting job that is not urgent; it stops none that runs |
| `--notify` | the app tells you when the job ended ([It tells you](#it-tells-you)) |
| `-d` | do not wait; `bb wait JOB`, `bb logs -f JOB` follow later |
| `--no-sync`, `--no-fetch`, `--to DIR` | skip sending files / leave outputs at the relay / write them elsewhere (a job sent with `-d` keeps the last two for `bb wait`) |
| `--light` | holds no processors and starts at once, beside the jobs that hold them: for what needs almost nothing and should be answered now (a screenshot, `pgrep`, a look at a log). Two at a time per worker, 10 minutes at most; the memory it takes counts, but none is set aside for it. |
| `--leave-running` | start the program and leave it running on the worker (an app with a window, a server): the job ends as soon as the start is handed to the system |
| `--json` | one JSON document instead of text (on every command) |

`bb run` exits with the command's own exit code (130 cancelled, 137 ended by a limit, 1 when
it could not run).

Finished jobs go from the list by themselves after 30 days, their output with them; `bb jobs
--keep-days 14` or the app's settings say otherwise (0 keeps them all). A job that has not
ended stays, and so does one whose outputs still wait to be fetched.

**What a job starts ends with it** -- also what it starts with `nohup` or `&`: the worker ends
the job's whole process tree, so nothing is left behind. `--leave-running` is the way to start
something that is to go on: the worker hands it to the system to start on its own, says its
process id (Linux, macOS), and sends its output to a file there -- the job's output shows
what the program said in its first moment, so one that could not start says so; the worker
neither counts, watches nor ends it. A worker
allows that only when its owner says so, with `bb-worker config --leave-running yes` or the
switch on the app's page **This machine**. A program with a window needs a worker that runs in
the user's session: the app, or `bb-worker run` in a terminal -- not the service.

### One command on every system

```sh
bb run --each os -- cargo test            # one Windows, one Linux and one macOS machine, at once
bb run --each worker -- cargo --version   # every machine that fits
```

It ends with a table, and with exit code 0 only when all of them succeeded and no system was
missing:

```
SYSTEM   MACHINE  STATE    EXIT  TIME    JOB
windows  tower    done     0     1m 02s  j-k7m2x9pq4d
linux    laptop   failed   101   48.2 s  j-4tq8hw2mzc
macos    -        not run  -     -       no machine for it: mini offline for 3h 05m

failed on laptop: exit code 101 (linux)
  | test canvas::undo_after_resize ... FAILED
  all of it: bb logs j-4tq8hw2mzc
```

`--needs` narrows the choice as usual. What `--out` names comes back into a folder per system
(`bb-out/windows/`, `bb-out/linux/`; with `--to DIR`: `DIR/windows/`), and neither git nor a
later run takes `bb-out` for a part of the project. With `-d` it prints the jobs and the `bb
wait` line that shows the table later.

A task can say it, and can have a command of its own per system -- that one also counts where
the task runs on a single machine:

```ini
[task.tests]
each = os
run = cargo test
run.windows = cargo test --features winapi
sh.macos = brew list && cargo test
```

`bb task tests -w tower` keeps such a task to one machine. In the app the page **Project** has
the choice **On every system**, and shows below it how the last such run went -- also one
started in a terminal.

![The page "Project" after a run on every system: a line per system with its machine, how it ended and how long it took](docs/img/project-each.png)

### What a project needs

A machine that has just joined may not have what your project is built with. Say it once in
`buildbalancer.ini`, and every machine sets it up by itself before its first job of the
project:

```ini
[setup]
check = cargo --version
sh = curl -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal
sh.windows = tools\setup.cmd
timeout = 20m
```

`sh` is a script (`sh.windows`, `sh.linux`, `sh.macos`: per system; `shell = bash` as with
`--shell`). Where `check` ends with exit code 0 everything is there already, and nothing runs.
The setup runs once per machine, and again when the section changed, after `bb clean`, or
when the tools' cache there was removed; `timeout` is 30 minutes unless you name one.
Meanwhile the job's state is `setup`. What the setup says is in the job's log, and when it
fails -- or `check` still does not find what it was to bring -- the job ends with that error
instead of running.

It is no installer with rights of its own: it runs as a job does, as the same user, within
the same limits, and writes only where jobs may. Programs go into `$BB_CACHE/bin`, which is on
the `PATH` of every job; `CARGO_HOME` points into the same cache, and so does `RUSTUP_HOME` on
a machine without a rustup of its own. Machines that have their tools go on using them. What
needs root (`apt install`) stays with [you](#install-what-your-builds-need).

### What is sent

Every file of the project folder except what `.gitignore` and `.bbignore` (same syntax)
leave out, and without `.git`. So build output stays at home, and every worker keeps its own.
`buildbalancer.ini` can adjust it:

```ini
[project]
name = myapp
# (written by bb init; names the workspace on every worker)
id = p-k7m2x9pq4d

[sync]
gitignore = true
# (true: send .git too, for builds that read the commit from it)
git = false
exclude = docs/ ; *.psd
# (ignored by git, but the build needs it)
include = generated/api.rs

[task.linux-release]
run = cargo build --release
needs = os=linux tool=cargo cpu>=4
outputs = target/release/myapp

[task.tests]
sh = make -j$BB_CPUS && make test
cpu = 8
ram = 8G
timeout = 1h
outputs = reports/*.xml
slot = tests
```

A task takes these keys, too: `worker` (one machine) or `each = os` / `each = worker`, `urgent`,
`shell`, `cwd` and `env`; `run`, `sh` and `shell` also per system, as `run.windows`. A comment
has a line of its own.

An `include` pattern with a path in it (`generated/api.rs`, `out/**/*.h`, `*/gen/*.rs`) also
reaches into a folder that is ignored as a whole; a bare name (`*.h`) only applies where the
walk goes anyway. Symbolic links are not sent (they rarely mean the same on Windows and Linux).

### What a job sees

It runs in the worker's copy of the project, as the user `bb-worker` runs as, with the
worker's own tools and PATH, plus: `BB_CPUS` (the processors it holds), `BB_RAM_MB`,
`BB_JOB_ID`, `BB_PROJECT`, `BB_WORKSPACE`, `BB_WORKER`; and `CARGO_BUILD_JOBS`,
`CMAKE_BUILD_PARALLEL_LEVEL`, `GOMAXPROCS` set to the same number so those tools do not
start one process per processor of the whole machine.

It writes into its own folders: the copy of the project, a temporary folder of its own
(`TMPDIR`, `TMP`, `TEMP`; gone when the job ends) and the tools' cache that all projects on
the worker share (`BB_CACHE`; `CARGO_HOME`, `npm_config_cache`, `PIP_CACHE_DIR`, `GOCACHE`,
`GOPATH`, `GRADLE_USER_HOME`, `NUGET_PACKAGES`, `XDG_CACHE_HOME` ... point there; the settings
of `~/.cargo` are copied in). All of it counts in the disk the worker lends. On **Linux**
(Landlock, Linux 5.19 or later) and **macOS** (the system's sandbox) a write anywhere else is
refused -- a `CARGO_TARGET_DIR` in the home folder, a fixed path in `/tmp` -- and a job that
fails that way is told so at the end of its output. On **Windows** jobs are not held: the
one way to do it without administrator rights stops every program of Git Bash and MSYS2
(`bash`, `sh`, `make`, `perl`). Everywhere, a job is ended when the disk gets close to full:
a fiftieth of it (1 to 20 GiB) stays free whatever jobs do. `bb-worker config
--write-anywhere yes` lets jobs write anywhere their user may. Two things are not held: a
program left running (`--leave-running`, which the worker's owner has to allow), and, before
Linux 6.2 (Landlock 3), cutting a file outside short (`truncate`), which takes no room.

The command runs in a process of its own, outside the worker's: when the worker starts
again for an update, the job runs on, and the new worker takes it over.

### Who runs a job, and when

A job without `-w` waits at every worker that fits it, and the first one with room for it
takes it. So a job never waits behind one machine's queue while another stands idle:

```
$ bb status last
job j-7hn3v5xq2t: queued (waits for the first free of: laptop, tower)
```

As soon as a worker has it, that one's name stands there. Where several have room, the one
that already holds this project (and slot) comes first -- its build goes on from the last one
instead of starting cold --, then the one that gives the job more processors. The others give
it a head start of a few seconds and no more. `--no-sync` without `-w` runs where the
project's files are, or will be once the job you sent before has run there.

On a worker, urgent jobs go first; then the projects take turns, so a project with one job
does not wait behind another one's hundred. Jobs of one project keep their order. A job that
needs more room than there is may be passed by smaller ones for two minutes; then room is
kept for it.

```sh
bb run --urgent -- cargo test       # goes before the waiting jobs; stops none that runs
bb urgent JOB                       # the same for a job that waits already
```

`urgent = true` in a `[task.NAME]` does it for a task. What you start in the app is always
urgent: agents fill the queue, and you should not wait behind them.

Workers before 0.1.16 cannot share a job. Such a one gets it for itself, when it has room and
no newer one does, or less to do than each of them.

## What a worker lends

```sh
bb-worker config --cpu 6 --ram 12G --disk 40G --jobs 4 --priority low --tags gpu,fast-disk
bb-worker drives                                 # the drives of this machine, with their free space
bb-worker config --store E:=200G                 # projects on another drive, too
bb-worker config --store /media/me/Extern=50%    # (Linux, macOS: where it is mounted)
bb-worker config --store E:=off                  # given up: what lies there is removed
bb-worker config --disk 0 --store E:=200G        # on that drive only
bb-worker config --leave-running yes             # jobs may start programs that go on after them
bb-worker config --auto yes                      # lend by itself what the machine has free (see below)
bb-worker config --screenshots no                # the main machine takes no pictures of this screen
bb-worker config --control no                    # ... and does not use its mouse and keyboard
bb-worker config --files no                      # ... and brings no files here and takes none
bb-worker config --terminal yes                  # the main machine may open a terminal here (else: no)
bb-worker config --direct yes                    # ... and connect to this machine directly (else: no)
bb-worker top                                    # how busy this machine is, and with what
bb-worker config                # show
bb-worker tools                 # the build tools jobs can use here
```

A running worker takes changes over within seconds. Shares work too: `--cpu 50%`,
`--ram 50%`, `--disk 50%` (of the free space), `--store E:=50%` (of that drive's). On a drive
the worker keeps its projects in `BuildBalancer/<worker id>/`; a drive that is not plugged in
is passed over until it is back.

### Set from the main machine

Nobody has to walk over to change what a machine lends. In the app, **Lending ...** in
a machine's card under **Machines** opens its sliders: processors, memory, the room for
projects on each of its drives, jobs at once, priority. **Apply** sends what was moved.

![A machine's card on the main machine with its sliders: processors, memory, the data folder, another drive, jobs at once and priority](docs/img/machine-offer.png)

```sh
bb limits tower                                  # what "tower" lends, drive by drive
bb limits tower --cpu 8 --ram 16G --jobs 2       # change it from here
bb limits tower --store E:=200G --disk 0         # its projects on its drive E: only
bb limits tower --priority normal --cpu 75%      # shares are of that machine's own
```

The machine checks a change as `bb-worker config` there would, and `bb limits` waits for its
answer: what it lends now, or why it did not take it (in the app: a note). One that is
offline takes the change when it is back; one that runs an older version than 0.1.7 needs the
update first. The main machine sets the power that is lent, not what else is allowed there
(`--leave-running`, `--terminal` and the like stay with the machine). Whoever sits at that
machine can keep it all to themselves: the switch "... may set from there what this machine
lends" on its page **This machine**, or `bb-worker config --main-may-set no`.

### Another name for a machine

A machine is called what its host name was when it was paired. The pencil beside its name
under **Machines** gives it a better one -- Enter takes it, Esc leaves it --, and so does

```sh
bb rename desktop-4k7q2 "Office PC"
```

The name counts on your main machine at once, also for a machine that is switched off, and the
machine shows the same one as soon as it hears of it. Jobs of before stay as they are and show
the new name. A script, or a task in `buildbalancer.ini`, that still uses the old one is told:
`no worker "desktop-4k7q2"; it is called "Office PC" now`.

A name has 1 to 60 characters and differs from the others in more than capital letters. One
set on the machine itself (`bb-worker config --name`) counts there, in its window and for its
jobs, not on the main machine.

### The machine as a task manager shows it

Before raising what a machine lends, look at what it does: **Load** in its card under
**Machines** shows how busy its processors, its memory and its graphics card are, and the
programs that take the most -- every process of one name together, the ones of your own
jobs marked. While the view is open the machine measures every two seconds.

![A machine's card with its load: processors, memory and graphics card as bars, below them the programs with their share of the processors, their memory and their share of the graphics card](docs/img/machine-load.png)

```sh
bb top tower            # the same in the terminal: one look
bb top tower -f         # ... and again every two seconds, until Ctrl+C
bb-worker top           # on the machine itself (also what it would lend by itself right now)
```

| | Processors and memory, per program | Graphics card |
| --- | --- | --- |
| Windows | every process | every card: how busy, its memory, and each program's share |
| Linux | every process | NVIDIA (through `nvidia-smi`) and AMD: how busy, its memory |
| macOS | the processes of the user the worker runs as | no reading |

The list goes to the main machine only, sealed like everything a worker sends: the relay
passes it on and cannot read it.

### A picture of its screen

To see what a machine shows -- a dialog a job waits for, an app it started -- **Screen ...**
in its card under **Machines** fetches a picture of its screen and shows it in the card: the
wheel scrolls it, Ctrl + wheel zooms, a double click switches between 100 % and the whole
picture, **Save as ...** keeps it as a PNG file. The machine notes every picture in its log.
Whoever sits there can say no: the switch "... may fetch pictures of this screen" on its page
**This machine**, or `bb-worker config --screenshots no` -- the main machine cannot switch it
on again.

![A machine's card with a picture of its screen, below it its size and the buttons to take a new one and to save it](docs/img/machine-screen.png)

```sh
bb screenshot tower                  # tower-screen-<time>.png in this folder
bb screenshot tower -o tower.png     # ... or where you say
```

| | How the picture is taken |
| --- | --- |
| Windows | all screens together, in their own pixels; a worker that runs as a service has no screen |
| macOS | `screencapture`; the worker needs the right "Screen Recording" (System Settings, Privacy & Security), which the system asks for once |
| Linux | by the desktop itself, with nothing to install: GNOME on Wayland through its remote desktop (its main screen; the sign for a shared screen shows in the top bar while the main machine looks, and its "Stop" ends the view), KDE Plasma on Wayland through KWin (the worker writes the desktop file that allows it, `~/.local/share/applications/buildbalancer-remote-*.desktop`), any X11 desktop through the X protocol. Other Wayland compositors (sway, Hyprland): `grim`, or another tool for it that is there. Only on the display the worker was started in -- the app in the background has it, a service or a session over ssh has none |

The picture travels like a job's output: sealed with the key only the main machine and the
worker have, so the relay cannot read it; on the worker it is gone once it is sent. A
machine before 0.1.10 takes none.

### Remote control

When a picture is not enough -- a dialog wants an answer, a window has to be scrolled --
**Remote control** in a machine's card opens its screen live in a window of its own, ten
pictures a second and more while something moves there: a click, the wheel and the keyboard go
to that machine, and the top of the window says what went last. Below it, a line for text:
type a command there and **Enter** sends it as a whole, with Enter after it (**with Enter**)
-- `sudo apt update` in a terminal on a server -- and buttons for Enter, Tab, Esc, the
arrows up and down, Ctrl+C and Alt+Tab. A machine with several screens shows **All** and a
button for each and begins with the main one (macOS: one display at a time; GNOME: its main
monitor only). Ctrl + wheel
zooms here without reaching the machine, **Whole** and **100 %** switch between the whole
screen and its own pixels. Closing the window ends the view (and a machine whose main
machine went quiet ends it by itself after 20 seconds).

**Text goes along with copy and paste.** Copy something here, press **Ctrl+V** over the
picture, and it is pasted there; **Ctrl+C** or **Ctrl+X** over the picture brings what it
copied there into the clipboard here (also Shift+Insert, Ctrl+Insert and a terminal's
Ctrl+Shift+C / V; Command on a Mac). For what is copied and pasted with the mouse there are
two buttons beside the keys, **Paste text** and **Get text**. The clipboards are never kept
the same in the background: yours is read at the moment you paste, the other one at the
moment you copy there, and a text you pasted is taken out of the clipboard there when the
view ends. Text only, 256 KB at a time; what was copied *there* -- a picture, a file -- is
pasted there as ever.

![The remote control window: the screen of the machine "laptop" live, above it what went there last, the buttons for its two screens, the whole screen and 100 %, and the line for text with the keys of a terminal](docs/img/machine-remote.png)

```sh
bb input tower click 640 400                  # a click there -- the pixels of bb screenshot's picture
bb input tower click 640 400 double           # ... twice; or right, middle
bb input tower scroll 640 400 -5              # the wheel there: five notches down
bb input tower key enter                      # also ctrl+s, alt+f4, tab, escape, f5 ...
bb input tower type "hello"
bb input tower move 640 400 -o after.png      # one step and a picture of the screen after it
bb input tower paste "hello"                  # into the clipboard there, and pasted
bb input tower paste - < notes.txt            # ... from a file
bb input tower copy                           # prints the text in the clipboard there
```

The machine notes every view in its log: when it starts, when it ends, how many steps of its
mouse and keyboard came, and how many characters were pasted or copied, never the text.
Whoever sits there can say no: the switch "... may control this screen remotely" on its page
**This machine**, or `bb-worker config --control no` -- the main machine can still not switch
it on again. That covers the clipboard, too. Without pictures of the screen there is no
remote control either.

| | Mouse, keyboard and clipboard |
| --- | --- |
| Windows | as if the person who is logged in used them; not in windows of programs run as administrator, not on the lock screen or in a "User Account Control" question (Windows lets no ordinary program reach them). While such a window is in front -- the Task Manager, an administrator's terminal -- Windows lets no click past it either: a click on another window brings that one to the front first where Windows allows it, and otherwise the window says which one is in the way (close it at the machine, or run the worker as administrator); a worker that runs as a service has no screen and no clipboard |
| macOS | the worker needs the right "Accessibility" besides "Screen Recording" (System Settings, Privacy & Security), which the system asks for once. The keys that copy and paste arrive as Command+C / X / V, whatever the main machine's system is; the button **Ctrl+C** interrupts a program in a terminal |
| Linux | as the pictures, with nothing to install: GNOME's remote desktop, KWin's input for programs (Plasma 5.27 and later), XTEST on X11. On GNOME and KDE text is typed with the keyboard layout in use: a character it has not is refused before anything is typed (GNOME leaves out one that only another of its layouts has; KDE also refuses a letter while KWin does not say whether Caps Lock is on); X11 types any character, in the first two layouts. Other Wayland compositors, and GNOME or KDE when they give no session: `ydotool` with its `ydotoold` running (1.0.4 or later turns the wheel, and the pointer lands where it should only with the display at 100 % and pointer acceleration off -- ydotool moves it by steps from a corner). The clipboard needs nothing installed on GNOME, KDE, X11 desktops and Wayland desktops with `ext_data_control` or `zwlr_data_control` (sway, Hyprland); on GNOME the sign for a shared screen stands for it as well |

Only what changed travels, as good as the machine's line carries it: the worker measures the
line all the time, sends what moves as a rougher picture rather than a later one, and makes
it sharp to the pixel once it rests (photos and films stay fine JPEGs). A page that is
scrolled is moved here instead of being sent again. Over a line of 9 Mbit/s up and 28 ms that
came to 12 to 14 pictures a second for a window dragged about, a page of text scrolled and
a film over the whole screen, on a machine whose processors were all busy. It is slower
where a system program takes each picture (a Linux tool such as `grim`, a Mac that gives its
picture to `screencapture` only). Pieces, clicks and keys are sealed like a job's files, so
the relay sees neither the screen nor what is typed. There is no sound; files dropped on the
picture go to the machine ([below](#files-to-a-machine-and-back)). A machine before 0.1.11 has
no remote control, one before 0.1.14 shows fewer pictures a second, and one before 0.1.16
takes Ctrl+V as any other key: it pastes what is in its own clipboard.

### A terminal

**Terminal ...** in a machine's card opens a command line there in a window of its own -- also
on a server without a screen. It is a real terminal: `top`, `nano`, `vim`, `less` and `apt`
work in it, with colours, the mouse and the window's size. The mouse marks text (a double
click a word; hold Shift where a program takes the mouse), **Ctrl+Shift+C** copies and
**Ctrl+Shift+V** pastes, the wheel looks at what went up, Ctrl + wheel changes the size of the
text. Closing the window ends the terminal, and everything that was started in it.

![The terminal window of the machine "laptop": the free space of its disks in colours, and the next command being typed](docs/img/machine-terminal.png)

```sh
bb shell tower                                # this terminal is the machine's; exit, or Enter ~ . leaves
echo uptime | bb shell tower                  # commands from a pipe: their output, the shell's exit code
```

**It is off until the machine's owner allows it there:** a job is held to its folders, a
terminal may do all that the worker's user may. The switch is "... may open a terminal here"
on the page **This machine**, or

```sh
bb-worker config --terminal yes               # on the machine itself; --terminal no ends open ones, too
```

The main machine cannot switch it on. The machine notes each terminal in its log with its
start and its end, never what is typed or shown; the relay sees neither. The shell is the
user's own (Windows: PowerShell; needs Windows 10 version 1809 or later). A worker that runs
as a service has the rights of the service's user, root only where the worker itself runs as
root. A machine whose main machine went quiet ends the terminal by itself after 45 seconds. A
machine before 0.1.16 has none.

### Files to a machine and back

**Files ...** in a machine's card under **Machines** opens the folder it shares with the main
machine. Drag files and folders from the file manager into that window and they are there;
select some and **Download** puts them into your downloads, in the folder "Build Balancer".
Files can also be dropped on a machine's card, on the picture of its screen while it is
controlled remotely -- and anywhere else in the app: then it asks which machines get them, to
hand something out to all of them at once.

![The window "Files: laptop": the folder the machine shares with its files, their size and age, the buttons for a new folder and to upload, and below "Download"](docs/img/machine-files.png)

```sh
bb files tower                                 # what is in the folder it shares
bb files tower put report.pdf fonts            # files and folders there
bb files tower put report.pdf --to fonts/new   # ... into a folder of it
bb files tower get report.pdf fonts -o here    # ... and back
bb files tower mkdir fonts/new
```

Nothing is written over unasked: where a file of the same name but other content is there,
nothing is transferred until you say so (the app asks, `bb` wants `--replace`). What went half
way is not sent a second time. Files travel sealed, through the relay (or
[directly](#in-the-same-network)), which keeps 20 GiB as a rule (`--store-limit`): half of
that is the most at once.

The folder is "Build Balancer" in the downloads of whoever runs the worker, made when it is
needed first, and nothing else of the machine can be seen or written. Who sits there decides,
on its page **This machine** or with `bb-worker config`; the main machine cannot change it:

```sh
bb-worker config --files /srv/exchange    # another folder
bb-worker config --files all              # every drive, as far as this machine's user may
bb-worker config --files no               # none
bb-worker config --files yes              # the one in the downloads again
```

The machine notes in its log what was brought and taken. There is no deleting and no renaming
from afar. A machine before 0.1.14 shares no folder.

### In the same network

Your main PC and a worker beside it need not send files to a server on the internet and back.
Allow it on the worker -- with the switch "... may connect directly in the same network" on
its page **This machine**, or:

```sh
bb-worker config --direct yes     # the main machine may connect to this one directly
bb-worker config --direct 7750    # ... on this port (else the first free one from 7701 on)
bb-worker config --direct no      # as it was: this machine opens no port
```

From then on a project's files, a job's outputs, `bb files` and the live view go straight
between the two whenever they see each other, and through the relay when they do not -- on the
road, with a firewall in between, or when the connection breaks half way. (A project's files
go directly when the job is for that one machine: `-w`, or no other fits.) `bb workers` says
`way:   direct (192.168.1.20:7701)` or `way:   through the relay`, and so does the machine's
card in the app. Both machines need 0.1.16.

It is off until the worker's owner switches it on, because the worker listens on a port then:
only on its private addresses (also those of a VPN such as Tailscale), and it answers nobody
but the main machine it paired with. The system's firewall may ask about it once; allow it for
private networks. On a Linux server with a firewall of its own open the port yourself (`sudo
ufw allow from 192.168.1.0/24 to any port 7701 proto tcp`).

What came this way lies in the worker's data folder, sealed, and takes up to half of the disk
it lends (20 GiB at most). Outputs you do not fetch at once are brought to the relay soon
after, so `bb fetch` works the next day, too, when the worker is off.

### Lending by itself

With **Automatic** a machine lends whatever is free and gives it back before anyone misses
it -- for a PC that somebody also works or plays on. Switch it on in the app (on the machine:
**This machine**; from the main machine: **Lending ...**), or:

```sh
bb-worker config --auto yes         # on the machine
bb limits tower --auto yes          # from the main machine
```

- It measures every two seconds what all other programs take of the processors and the
  memory. A rise counts at once, a fall only when it lasted half a minute.
- It lends the rest, less a margin that stays free: the better part of a processor, and an
  eighth of the memory (1 to 4 GiB). So a program that is started finds room that is there.
- Jobs always run at low priority: on the processors they hold, the system serves the
  machine's own programs first.
- A job starts only into memory that is free at that moment: what it asks for (256 MiB at
  least), on top of what running jobs asked for and have not taken yet, above a twentieth
  of the memory that always stays free. Until then it waits.
- A job that runs is never ended because the machine's owner needs more -- only when the
  machine itself runs out of memory (less than that twentieth free).
- The disk stays as set: what lies on a drive does not get in anyone's way.

The sliders for processors and memory rest while it is on, and show what the machine lends
at the moment; what was set comes back when it is switched off. `bb workers` marks such a
machine with `auto`: what it lends moves, so look before a batch of jobs.

| Limit | How it is held |
| --- | --- |
| Processors | Jobs are pinned to the lent processors (CPU affinity), each job to its own. A job with `--cpu 2` runs on exactly two. Machines with more than 64 processors: a hint only. |
| Memory | The worker measures every job's processes. When the jobs together hold more than is lent, the one furthest above what it asked for is ended (`killed`, with the reason). |
| Disk | The projects' workspaces count against the lent space, on every drive against its own. Before a sync, workspaces unused the longest make room; a job that grows beyond the limit is ended. |
| Priority | `low` (the default): jobs run below normal priority and yield to whatever else the machine does. `normal` for a dedicated build machine. |
| Jobs at once | `--jobs`; jobs of the same project and slot always run one after the other. |

Defaults when a worker joins: three quarters of the processors, half of the memory, half of
the free disk (50 GiB at most), low priority.

### It tells you

Switch on **Keep running in the background and notify me** in the app's settings, and Build
Balancer goes on without its window on your main machine: a symbol in the notification area,
and a message when

- **a job ended** -- those you started in the app, and those sent with `bb run --notify` or
  `bb task --notify`. (An agent sends hundreds of jobs a day; you may choose **All failed
  ones, too**, or **All**.) Many that end shortly after one another become one message: "12
  jobs done, 2 failed".
- **a machine is gone** for longer than ten minutes, and when it is back.
- **a machine is stuck**: it answers, and starts no job; and when it works again.
- **the room on a machine** is nearly full: what it lends for projects, or its drive.

A click on a message opens the app at that job. While you look at a job in the window there is
no message about it. The symbol's menu says what goes on right now, opens the window, mutes
the messages and ends the app. A machine that lends shows the symbol, too, but gets no
messages about your jobs.

**On your phone, too:** enter the address of an [ntfy](https://ntfy.sh) topic or of a Discord
webhook in the settings, or with

```sh
bb notify --url https://ntfy.sh/a-topic-nobody-guesses
bb notify --url -         # asks for it: so it is not in the shell's history
bb notify --test          # send a message now
bb notify --off           # forget the address
bb notify                 # what is told, and where
```

These messages leave your machines; [Security](#security) says what they hold.

### Nothing is left behind

A worker keeps a project between jobs so the next build is incremental. What it keeps is a
cache -- the sources live on the main machine -- so it can go at any time:

| Where | How |
| --- | --- |
| The app, on the worker | **Remove** next to a project, or **Remove everything** |
| A terminal on the worker | `bb-worker clean` lists the projects, `bb-worker clean NAME` removes one, `bb-worker clean --all` all of them |
| The main machine | `bb clean -w WORKER` or `bb clean --all` in the project's folder; in the app **Remove** next to a project under **Machines** |
| By itself | Projects unused for 14 days are removed (`bb-worker config --keep-days N`, 0 = never). Folders of finished jobs go after a week. |
| For good | `bb-worker leave --purge` (the app: **Unpair and remove everything**): the pairing and every file are gone. |

A project a job is running in right now is kept until the job ended; everything else goes
at once.

## For AI agents

The point of the design: an agent on the main machine can see the fleet and decide.

```sh
bb guide                    # the workflow, written for an agent (put it into AGENTS.md / CLAUDE.md)
bb workers --json           # online, os/arch, processors and memory lent and idle, running jobs, tools, tags,
                            # and a "hint" for a machine that is not there, or stuck: what to do
bb run --json -w laptop --out "build/**" -- make        # -> state, exit_code, duration_ms, log_tail, outputs
bb run -d --json ... ; bb wait JOB JOB --json           # several at once
bb run --json --each os -- make test                    # one machine of every system
```

Or as tools over the Model Context Protocol:

```sh
claude mcp add build-balancer -- bb mcp
```

gives the agent `bb_workers`, `bb_run`, `bb_task`, `bb_tasks`, `bb_job`, `bb_logs`,
`bb_jobs`, `bb_cancel`, `bb_urgent` and `bb_fetch`; the guide is the server's instructions.

A job is not lost when something restarts in between: a worker keeps the jobs that wait
their turn across a restart, takes over a job that ran on while it was away (an update, a
crash: the job's own process outlives the worker), reports one whose process is gone as
`error`, and tells the result of a finished job again when the relay could not be reached at
the time.

A job writes into its own folders only (see [What a job sees](#what-a-job-sees)): a build
folder in the home folder or a fixed path in `/tmp` is refused on Linux and macOS. Keep
`CARGO_TARGET_DIR` and the like inside the project's copy, or leave them unset.

## Security

- **Who trusts whom.** A worker runs the commands of the one main machine it paired with, as
  the user `bb-worker` runs as. Pair only your own machines. Workers do not trust each other
  or the relay. (A job without `-w` is offered to every worker that fits it, so each of them
  can read its command.)
- **What a worker's owner has to allow first.** A job -- and the `[setup]` script of a project,
  which runs as one -- is held to its folders (see [What a job sees](#what-a-job-sees)). A
  terminal (`bb shell`) is held to nothing but the worker's user, and the direct connection
  opens a port: both are off until the machine's owner allows them there. The main machine
  cannot.
- **Updates of a server.** Where a worker's service runs as a user and its programs are root's,
  that user cannot replace them. It can only say that there is something to fetch: a systemd unit
  of root's (`buildbalancer-worker-update`) then looks for the newest release itself, checks it
  and puts it in place. It reads nothing the worker wrote and writes nothing into the worker's
  folder. It is there only where nobody but root can write to the programs' folder, and the
  system looks at that again each time before it starts anything. Who does not want it: `sudo
  systemctl disable --now buildbalancer-worker-update.path`.
- **The relay** sees who is online, sizes and timing -- not content. Jobs, logs, status and
  every file are sealed between main machine and worker (X25519, XChaCha20-Poly1305); file
  content is addressed by a keyed hash, so the relay cannot even test a guess of a file
  against what it stores. It can drop or delay data (one that does so on purpose could make a
  job that several workers were offered run twice); it cannot read, forge or change it.
- **Pairing.** The code (60 random bits, valid once, for 30 minutes by default) is stretched with Argon2id
  into the meeting point at the relay and the key of the two pairing messages. The worker
  compares the relay certificate it sees with the one the main machine pinned: someone in
  between is noticed and nothing is kept.
- **Transport.** TLS 1.3 with the relay's own certificate, pinned by its fingerprint (it is
  part of the setup key). `bb-relay --plain` serves http for a relay on the same machine or
  inside a trusted network; content stays sealed then, access tokens do not.
- **The direct connection** (off by default). A worker that allows it listens on its private
  addresses only. In the TLS 1.3 handshake it shows the certificate it named in its sealed
  status, and the main machine a key derived from what the two agreed on when they paired;
  anyone else gets nothing but a failed handshake, and after five of them is not listened to
  for ten minutes. What travels is sealed as it is for the relay.
- **Messages to your phone** (off until you enter an address) go through a service of somebody
  else's. They hold the project, the task's name or the job's number, the machine's name and
  how it ended, or which machine is gone, stuck or short of room -- never the command, its output,
  paths, environment variables, the relay's address or keys. Whoever has the address can read
  along: it is kept like your keys, and `bb` does not print it.
- Keys and tokens live in files only their owner can read (`main.json`, `worker.json`,
  `notify.json`).

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) has the details: records, channels, blob format.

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

A checkout in a path with a blank in it (`My Projects/...`) needs `CARGO_TARGET_DIR` set to a
folder without blanks for the Linux build -- JFLib 0.2.1's build helper splits a linker
argument there ([fixed upstream](https://github.com/JFLibrary/JFLib/pull/8) for the release
after it). The build scripts do that by themselves.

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
- An update from a real release on GitHub: the tests update from a release packed on the
  spot. The first release that can be updated to is the one after 0.1.2.
- macOS beyond the CI: nobody has looked at the app's window on a Mac, and the memory limit
  and low priority were not checked there.
- The disk limit (making room, ending a job that grows too large), the relay's eviction of
  old blobs, the automatic removal of unused projects after days.
- Linux and Windows on aarch64, the app's live pages on Linux, a relay over the internet
  with a slow link, very large projects.

## Known limits and plans

- One main machine per fleet works today; the relay already admits several (`bb-relay
  setup-key --new`), but workers trust the one they paired with.
- Machines in one network connect directly only where the worker's owner allows it, and only
  for files and the live view. Orders and messages about jobs always go through the relay, and
  so do the files of a job that several workers may take.
- A worker that took a job and is then switched off for good keeps it, as it may have started
  it: `bb jobs` shows the worker's name; cancel the job and run it again. A worker that is
  offline when a job is sent without `-w` is not offered it, and one nobody had room for ends
  after 7 days with an error.
- A project's setup is known by the lines of its section: a change in a script file it calls
  does not run it again. All projects on a machine share `$BB_CACHE/bin`, so two that put
  different versions of one program there get in each other's way. A light job starts no setup.
- No automatic splitting of a build: Build Balancer runs the commands you (or your agent)
  choose. It is not a distributed compiler.
- Symbolic links, file permissions beyond the executable bit and empty-folder timestamps do
  not travel.
- macOS: processors cannot be pinned there (the system has no such call); jobs get the lent
  number as a hint (`BB_CPUS`, `CARGO_BUILD_JOBS`, ...). Low priority and the memory and disk
  limits work as elsewhere.
- The app lends from the login on. Use the service for machines that should help before
  anyone logs in. A desktop without a notification area (GNOME without an extension) shows no
  symbol; everything else works as elsewhere. macOS shows messages only for a program in an
  app bundle, which the releases do not have yet.
- Copy and paste in the remote control: text only. What was in the clipboard there before a
  paste does not come back. Wayland desktops without a data-control protocol cannot do it, nor
  can older versions of GNOME; the window says so.
- The terminal: Windows before 10 version 1809 has none (commands from a pipe work). On macOS a
  program that made itself independent (a daemon) goes on when the terminal ends.
- Jobs whose outputs were never fetched stay in the job list until `bb fetch`, `bb forget JOB`
  or `bb forget --done` ends that.
- `bb-relay status` on the server shows the name a machine was paired with, not a later one.
- Jobs are held to their folders on Linux (5.19 or later, with Landlock switched on) and
  macOS; on Windows they are only pointed there (temporary folder, tools' caches), and the
  free-space reserve guards the disk.
- Updates are installed when someone asks for them -- one click in the app, or the main
  machine's word to its workers. Nothing updates itself unasked, and the relay is updated
  on the server (`sudo bb-relay update`).
- The worker's service runs as you on Linux. On Windows it runs as LocalSystem and on macOS
  as root: jobs have that account's rights there and do not see tools installed for your user
  only (rustup in your profile). On those systems the app, or `bb-worker run` in a terminal,
  is the better choice for now.
- The remote control has been used by hand on Windows. On Linux the CI tries it against GNOME,
  KDE and X11 desktops that run without a screen (with a window that tells what reached it);
  on macOS it is built the same way. Neither has been tried on a real desktop yet. The choice of
  a screen has been tried with a made-up picture of two only, and a click past a window of a
  program run as administrator on Windows has not been tried at all.
- Releases have programs for Linux and Windows on x86-64 and for macOS on Apple silicon. Other
  systems (a Raspberry Pi, an Intel Mac) build from the source.

## License

MIT or Apache-2.0, at your choice ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).
Built on [JFLib](https://github.com/JFLibrary/JFLib) (MIT or Apache-2.0).
