// guide -- `bb guide`: how to work with Build Balancer, written for an AI agent that sits on
// the main machine and decides which machine builds what (people may read it too).  It is
// also what the MCP server hands out as its instructions.

pub const TEXT: &str = "\
BUILD BALANCER -- guide for agents

What it is.  This machine (the main machine) can hand build work to other machines of its
owner (workers).  A job = this project's files + one command, run on one worker.  The worker
keeps its copy of the project between jobs, so its own build cache stays warm and only changed
files travel.  Files you name as outputs come back into the project folder.

The loop.
  1. bb workers --json          who is there: online, os/arch, processors and memory lent and
                                idle, running jobs, tools (cargo, gcc, cmake, python ...), tags.
  2. Decide which worker gets which piece of work.  Split the work into commands that are
     independent (per target, per test suite, per sub-project).  Leave -w out
     and say what each needs (--needs): the first free worker that fits takes it.
  3. bb run -w NAME --out \"PATTERN\" --json -- COMMAND ARGS...
       blocks until the command ended; prints one JSON document: state, exit_code,
       duration_ms, log_tail, outputs.  Exit code of bb = exit code of the command.
     For several at once, start them detached and wait:
       bb run -d -w a --json -- CMD1      -> {\"job\": \"j-...\"}
       bb run -d -w b --json -- CMD2
       bb wait j-... j-... --json
     The same command on one worker of every system, or on every worker that fits:
       bb run --each os --json -- cargo test       (--each worker; bb task NAME --each os)
       -> {\"ok\", \"jobs\": [one per worker, with \"system\"], \"absent\": [{\"system\", \"why\"}]}
     Exit code 0 only when all succeeded and no system was missing.  Outputs come back to
     bb-out/SYSTEM/ (--each worker: bb-out/WORKER/), not to their own paths.
  4. On failure read the log: bb logs JOB --tail 200   (or --json; the whole log: bb logs JOB)

Choosing a worker.
  -w NAME               that worker.
  (no -w)               every worker that fits --needs is offered the job; the first with
                        room for it runs it (one that holds the project already goes first).
                        Better than naming one, unless you need that machine: a job sent with
                        -w waits there even while another one is idle.  Until a worker has it,
                        \"worker\" is \"\" and \"waits_for\" names the candidates.
  --needs \"os=linux arch=x86_64 cpu>=8 ram>=16G tool=cargo tag=gpu\"
  --cpu N --ram 8G      what the job holds there.  Default: all processors the worker lends,
                        so jobs on one worker run one after the other.  Give --cpu to let
                        several run side by side (the job is pinned to N processors and gets
                        BB_CPUS=N, CARGO_BUILD_JOBS=N, CMAKE_BUILD_PARALLEL_LEVEL=N).
  A worker that is offline can still be named: the job waits at the relay until it is back.
  \"stuck_seconds\" above 0 in bb workers --json: it answers, but starts no job (\"stuck_at\":
  what holds it up; \"hint\": what helps).  Leave it out and tell your person.
  \"way\" in bb workers --json: \"direct\" -- files go straight to that worker, large projects
  and outputs cost little; \"relay\" -- they go through the relay.  \"direct_hint\" says what
  its owner could do about that: tell your person, it cannot be done from here.
  The error \"it is called NAME now\" means the same machine under a new name: use that one.
  Its \"id\" never changes and works with -w, too.  (bb rename WORKER NEW-NAME gives one another
  name: only when your person asks for it.)

Commands and scripts.
  bb run -- cargo build --release          a program with arguments, no shell involved
  bb run --sh 'make -j$BB_CPUS && make test'   a script for the worker's shell (sh on Linux
                                           and macOS, cmd on Windows; --shell bash|powershell|
                                           pwsh).  Single quotes: $BB_CPUS is the worker's to
                                           fill in, not the shell's that starts bb.
  --cwd sub/dir   --env NAME=VALUE   --timeout 30m
  The command runs in the same folder below the project's root that bb was started in.
  Windows and Linux workers differ: paths, shells, tool names.  Check \"os\" before you write
  the command.  A task can have one per system: run.windows, sh.linux, sh.macos ...
  A job writes into its own folders only: the project's copy ($BB_WORKSPACE), its temporary
  folder ($TMPDIR, gone after the job) and the worker's tool cache (CARGO_HOME, pip's, npm's
  ... point there, shared by all jobs on that worker).  On Linux and macOS a write anywhere
  else is refused (\"limits_held_by\" -> \"disk\" in bb workers --json says how): no
  CARGO_TARGET_DIR in the home folder, no fixed path in /tmp -- leave CARGO_TARGET_DIR unset,
  or point it inside the workspace.  The workspace stays between jobs, so its target/ folder
  is the build cache.

Outputs.
  --out \"target/release/app\" --out \"build/**/*.exe\" --out reports/
  Patterns are relative to the project's root: a file, a folder (everything below it) or a
  glob (* within a name, ** across folders).  They come back to the same paths here, also
  when the command failed.  Without --out nothing comes back but the log.
  --no-fetch leaves them at the relay; bb fetch JOB [--to DIR] gets them later.  A job sent
  with -d keeps both: bb wait (and the MCP tools) fetch its outputs as bb run was told.

What is sent.  Every file of the project except what .gitignore and .bbignore (same syntax)
leave out; .git itself is left out.  So generated files that the build needs but git ignores
must be listed in buildbalancer.ini under [sync] include.  bb sync -w NAME sends without
running anything.  --no-sync runs in the workspace as the worker already has it; without -w
it goes to the worker that has it, also behind a job you just sent with -d.

Light jobs.  A job holds processors (all the worker lends, or --cpu N) and waits until they are
free.  bb run --light holds none: it starts at once beside the running jobs, on the lent
processors -- for what needs almost nothing and should be answered now (a
screenshot, pgrep, a look at a log, ls).  Two at a time per worker, 10 minutes at most; the
memory it takes counts, but none is set aside for it.  With --no-sync it runs in the
workspace even while another job builds there.

Order.  On a worker the projects take turns, and jobs of one project keep their order.
--urgent goes before every waiting job that is not urgent, bb urgent JOB moves one that
waits.  Only when a person is waiting for that result: everybody's jobs share the queue.
--notify (bb run, bb task) tells your person when the job ended, on their screen and their
phone if they set that up: for a job they wait for, not for every one.  bb says so when
nobody would be told.  The phone's address is a secret: do not ask for it.

What a job starts ends with it.  The worker ends the job's whole process tree when the job
ends, also what was started with nohup or &.  bb run --leave-running starts the program on its
own instead and leaves it running (an app with a window, a server): the job ends as soon as
the start is handed to the system, says the program's process id (Linux, macOS) and what it
said in its first moment (one that could not start says so); the rest of its output goes to
a file on the worker.  The worker neither counts, watches nor ends it.  Only where the worker's owner
allows it: bb-worker config --leave-running yes there (or the switch in the app); bb workers
--json says it (leave_running).  A program with a window needs a worker that runs in the
user's session -- the app or bb-worker run in a terminal, not the service.

Slots.  A worker holds one copy of a project per slot (default slot: main); jobs of one slot
run one after the other.  --slot NAME gives a job its own copy, e.g. one per target, so they
can run at the same time on one worker without sharing build folders.

Tasks.  buildbalancer.ini can name commands:
    [task.linux-release]
    run = cargo build --release
    needs = os=linux tool=cargo
    outputs = target/release/app
  bb tasks --json lists them, bb task NAME.. runs them (several: at once, spread over the
  workers), bb task --all runs every task.

Setup.  [setup] in buildbalancer.ini says what the project needs on a worker: sh = SCRIPT
(sh.windows, sh.linux, sh.macos), check = COMMAND that ends with 0 when it is all there,
timeout (30m).  Each worker runs it once, before its first job of the project (state
\"setup\"), without root and within a job's folders: put programs into $BB_CACHE/bin (on
every job's PATH); CARGO_HOME and RUSTUP_HOME are set for rustup (--no-modify-path).  When it
fails, the job ends with state error; its output is in the job's log.  A changed section runs
again, a changed script file it calls does not: change the line as well.

Jobs.  bb jobs --json | bb status JOB --json | bb logs JOB [-f] | bb cancel JOB
  bb jobs shows the newest 20 (\"more\": how many older ones there are); -n COUNT, --all,
  --project NAME, --state failed (open: all that have not ended) choose others.  Finished
  jobs and their logs go after 30 days.
  JOB is an id, the start of one, or \"last\".  States: submitted -> queued -> syncing ->
  (setup ->) running -> collecting -> done | failed | cancelled | killed | error.
    done       exit code 0
    failed     the command ended with another exit code (see exit_code and the log)
    killed     a limit ended it: time (--timeout), the worker's memory or disk limit (see error)
    error      it never ran or its result is incomplete: no such program on that worker, the
               sync or the setup failed, its process was ended from outside (see error;
               usually: fix and run again).  A worker that starts again (an update) takes a
               running job over: the job runs on.
  Exit code of bb run / bb wait: the command's own, 130 cancelled, 137 killed, 1 error,
  124 not finished within --timeout.

Tidying up.  A worker keeps a project (its files and the build output that grew there) for
the next job.  bb clean -w NAME removes this project there, bb clean --all on every worker;
the next job simply sends it again.  Workers also drop projects nobody used for some days.

What a worker lends is its owner's call.  When your person asks for it, bb limits NAME
--cpu N --ram SIZE --disk SIZE --jobs N changes it from here (where that machine's owner
allows it: main_may_set in bb workers --json); never on your own to make a job fit.
A worker with \"auto\": true lends by itself what its machine has free: cpu.lent and
ram.lent move with what its owner does there, so read them right before you send work.
bb top NAME (or \"load\" in bb workers --json) shows the machine as a task manager does:
how busy processors, memory and graphics card are, and which programs take the most.
bb screenshot NAME [-o FILE.png] brings a picture of its screen here (a dialog a job waits
for, an app it started): read the PNG file.  Where its owner switched that off (\"screenshots\":
false in bb workers --json) there is none; the worker notes every picture in its log.
bb input NAME STEP [-o FILE.png] uses its mouse or keyboard once -- to answer a dialog a
job waits for, when your person asks for it: click X Y (pixels of the screenshot), scroll
X Y -3, key enter, key ctrl+s, type TEXT; -o brings the screen afterwards.  Look before
every click (bb screenshot), and click nothing your person did not ask for.  Where its
owner switched that off (\"control\": false in bb workers --json) it is refused.
bb input NAME paste TEXT (or - for standard input, 256 KB at most) puts TEXT into its
clipboard and pastes it where its keyboard is; bb input NAME copy prints the text in its
clipboard.  That can be a password: copy only when your person asks for it, and do not
repeat what it printed unasked.
bb shell NAME runs commands from its standard input in the login shell of that machine's
user (echo uptime | bb shell NAME): their output comes back, the exit code is the shell's.
It is held to no folder and no limit, so use it only when your person asks for something on
that machine itself; builds and tests belong into bb run.  Where its owner did not allow it
(\"terminal\": false in bb workers --json) it is refused.
bb files NAME lists the folder a worker shares; bb files NAME put FILE.. [--to FOLDER]
brings files there, bb files NAME get NAME.. [-o FOLDER] brings them here (for a project's
files use bb run: it sends what changed and brings the outputs).  Nothing is written over
without --replace.  Where its owner shares none (\"files\": \"\" in bb workers --json) it is
refused.

Rules of thumb.
  - Look at bb workers before every batch: owners change what they lend, machines go offline.
  - Respect \"idle\": cpu.idle and ram.idle are what running jobs leave free of what is lent.
  - One heavy job per worker, or several with --cpu that add up to what it lends.
  - Keep the main machine's own build for what must be local; everything independent can go out.
  - A first job on a worker sends the whole project (minutes for a large one); later ones
    send only what changed.
  - Do not retry a failed command blindly: read log_tail first.
";
