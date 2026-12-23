# Architecture

How the programs fit together, what travels between them and how it is protected.
The source files say the same in their head comments; this is the map.

## The parts

| Program | Runs on | Does |
| --- | --- | --- |
| `bb` | the main machine | decides and submits: scans the project, uploads what is missing, seals a job for a worker, reads its events, fetches its outputs |
| `bb-worker` | every machine that lends power | asks the relay for orders, syncs the project into a workspace, runs the command under the owner's limits, sends output and results |
| `bb-relay` | one address all of them reach | admits devices, passes sealed messages on (channels), stores encrypted file content (blobs) |
| `BuildBalancer` | any of the machines with a screen | the desktop app: a window around the same code. The worker's engine (`bb_worker::Engine`) runs in a process of the app without a window (`--background`, below); the main machine's pages call what `bb` calls (`bb_main`) and work on the same files |

`bb-worker` and `bb` are thin command lines over two libraries, `bb_worker` and `bb_main`;
the app links both. Whatever holds a worker's data folder -- `bb-worker run`, its service or
the app -- holds `worker.lock`, so there is one engine per folder.

The app lends in a process of its own without a window, `BuildBalancer --background`: the
window starts it when lending is switched on, and the login starts it (JFLib's
`plat::autostart`: the Run key on Windows, an XDG autostart entry, a LaunchAgent), unless
`app.ini` says `[worker] lend=0` (the switch off) or `autostart=0`. The window is a view
onto that worker: the worker writes `status.json` into its data folder with every status it
sends (`engine::LocalStatus`: online, the relay's answer, the change of what is lent, the
status itself) and deletes it when it stops; the window reads it every second and starts the
worker again when it is gone while lending is on. Settings go through `worker.json`, which
the worker reads before every job, removing a project through a request file
(`cleanup::request`), and the switch off is the file `stop.request`. A window started with
`--config` or `--data` (a test, a second pairing) starts its worker with the same folders and
makes no login entry.

**The symbol and what is told.** `BuildBalancer --background` (`gui/src/background.rs`) is the
one process of a person that goes on without a window. It lends where `app.ini` and
`worker.json` say so (the engine has a thread of its own there), and on a main machine whose
`notify.json` says `background` it watches (`gui/src/watch.rs`, another thread). The symbol in
the notification area belongs to it, never to the window's process, so there is one: whoever
holds `background.lock` in the config folder shows it, and a second start ends. The window
starts the process where it is wanted and not there; it follows the files every two seconds
and ends when neither is wanted any more. Its menu writes what the window's switches write:
`[worker] lend=0` with `paused=1` (the symbol stays, to go on with it), `muted` in
`notify.json`. "When the running jobs are done" is `engine::drain`: the engine starts nothing
new and ends with its last job. "Quit" leaves `quit.request` for a window that is open. A
click on a message starts the program again with `--open PAGE`, and a window that is open gets
these words.

- *Jobs.* The watcher looks at the time of the jobs' folder and at the records of jobs that
  have not ended, not at all records. A `bb` that follows a job writes the end into its
  record; only when the job's worker does not list it any more at two looks at the fleet, and
  the record still says nothing, does the watcher read the job's events itself (`jobs::pump`).
  `JobRec::notify` marks the jobs somebody asked for (the app's own, `--notify`, `notify` of the
  MCP tools). It stays on the main machine: nothing here needs a newer worker or relay. What
  ended more than ten minutes before the start is not told.
- *The fleet* is asked for every 10 seconds while such a job is open, else once a minute. A
  machine is gone after ten minutes without a word (the relay counts it as online for the first
  minute, so about eleven after its last one); when the watcher itself was cut off (sleep, the
  relay away) the time starts anew. One that is there and does not get on (`WorkerView::stuck`) is
  told when that is still so a minute after it was first seen. A place is full at 95 % of what is lent there, or when its
  drive has less than a tenth free, 10 GiB at most.
- *The phone.* A thread of its own sends one message after the other: 5 seconds to connect, 8
  for the answer, three tries within 20 seconds, then the message is dropped and the settings
  show why. ntfy gets the text with a `Title` header, Discord `{"content": ...}` with
  `allowed_mentions` empty, so a project's name calls nobody. An address outside one's own
  network has to be https, and no error or log line holds it.
- *For tests:* `jfgui_TRAY_DRYRUN=1` or `--tray-dry-run` prints the symbol and the messages
  instead of showing them, and lines in `tray.click` (`menu 5`, `note 1`, `symbol`) are clicks;
  `BB_NOTIFY_STEP_SECS` and `BB_NOTIFY_GONE_SECS` shorten the times.

Every program makes outgoing HTTPS connections to the relay, and by default nothing listens on
a worker or on the main machine, so NAT, laptops on the road and firewalls are no obstacle. The
one exception is a worker whose owner allows [the direct way](#the-direct-way): it listens in
its own network then, and everything still works through the relay when nobody gets there. In
one network the relay can also simply run on the main machine.

```
bb ──┐                                     ┌── bb-worker  (long poll: "<worker>/in")
     ├── HTTP/1.1 + TLS 1.3, bearer token ─┤
bb ──┘            bb-relay                 └── bb-worker
                  ├ devices     who is admitted (token hashes), last seen, sealed status
                  ├ pairing     slots that hold the two messages of a pairing for minutes
                  ├ channels    append-only lists of sealed messages, read with long polls
                  └ blobs       encrypted chunks by id, least recently used go first
```

### What the main machine keeps

In the config folder (`%APPDATA%\buildbalancer`, `~/.config/buildbalancer`; `--config`,
`BB_CONFIG`), for `bb` and the app alike:

| File | |
| --- | --- |
| `main.json` | the identity: relay, token, secret key, the fleet's data key (its owner's to read only) |
| `workers.json` | the paired workers: public keys, what each is called here, its last names |
| `jobs/<id>.json`, `.log`, `.lock` | a job's record and output; the lock is held by whoever reads the job's channel or fetches its outputs, and its file goes with the job's end |
| `jobs.cache` | what the records said when they were read last (below) |
| `jobs.json`, `jobs.lock` | after how many days finished jobs go, and when all were looked at last; the lock is held by whoever removes them |
| `projects/<id>/known` | what the last scan of a project hashed, so files with the same size and time are not read again |
| `projects/<id>/last-<slot>` | the last job sent for that project and slot; `--no-sync` goes where it is |
| `direct.json` | which addresses of the workers answered directly, and which are not asked for now |
| `shells/<worker>-<n>.lock` | held by each open terminal on a worker |
| `notify.json` | what is told, and the phone's address (its owner's to read only) |
| `notify-state.json` | what was told: open jobs, the newest 400 ended ones, machines gone, places full |
| `window.json` | which job the window shows while it has the keyboard; older than half a minute it says nothing |
| `app.ini` | the app's switches (`[worker] lend`, `paused`, `autostart`) |
| `background.lock`, `quit.request` | held by the background process; asks an open window to close |

**The job list.** `jobs.cache` holds one line per job behind the size and time of its record. A
list reads the folder once (on Windows the listing itself has size and time, `bb_exec::dir`)
and opens only records that are not in the cache as they are now. The records stay the truth:
who writes one knows nothing of the cache, so older versions and any number of programs can
write at once. A record younger than 3 seconds is not cached: written again within a tick of
the clock it could keep size and time. The first line holds the format's number and a sum over
the rest; what does not match is made anew.

`records::tidy` runs after the answer of `bb run`, `task`, `sync`, `wait` and `jobs`, in `bb mcp`
and in the app: once a day it goes through all jobs, a tenth of a second at a time, and leaves
the rest to the next command. A finished job goes after `keep_days` (30) without a write to its
record on this machine -- not one that has not ended, or whose outputs still wait to be
fetched. It takes the job's lock and reads the record once more before anything is removed; the
record goes last.

What is read has limits (`j::big`), what is written has none; a record that will be read again
is written with `j::file_text`, which refuses what `j::load` would not take.

## Keys

| Key | Made by | Held by | Used for |
| --- | --- | --- | --- |
| device key (X25519) | each device, once | that device (`main.json` / `worker.json`) | the pair key |
| pair key | X25519 of two device keys, through HKDF-SHA256 over both public keys | main machine and one worker | sealing jobs, events and status between the two; the key the main machine shows on the direct way |
| data key (32 random bytes) | the main machine, at setup | the main machine and every worker (handed over in the pairing) | blob ids and blob encryption, so content one device uploaded serves all; a key derived from it seals the notes about who has a shared job, and `job.taken` |
| access token | the relay (main machine) / the main machine (workers) | the device; the relay keeps its BLAKE3 hash | being admitted at the relay |
| relay certificate (Ed25519, self-signed) | the relay, at its first start | the relay; devices pin its SHA-256 | TLS |
| direct certificate (Ed25519, self-signed) | a worker that allows the direct way, at every start of listening | that worker; its status names the SHA-256 | TLS on the direct way |

The relay holds no pair key and no data key.

**Sealed message** = 24 random bytes of nonce ‖ XChaCha20-Poly1305(pair key, nonce,
associated data, JSON). The associated data is `bb1|<sender id>|<channel>`, so a message moved
into another channel, or sent back to its author, does not open.

**Blob** = one pack byte (0 stored, 1 LZ4, 2 zstd) ‖ XChaCha20-Poly1305(encryption key, nonce,
`bb1blob`‖pack‖id, packed content). The id is BLAKE3 keyed with a key derived from the data
key; the nonce is derived from the id. Equal content therefore gives the equal blob (stored
once, an upload can be repeated), and the relay cannot test a guess of a file against an id.
After decryption the content must hash to the id it was asked for by.

## Setting a relay up

A relay nobody took yet has a setup key: 16 random bytes and, for a relay with TLS, the
fingerprint of its certificate. The relay keeps the key's hash (`setup.hash`), which the
claim compares, and the key itself (`setup.key`, readable by its owner only) -- so that it
shows the same line at every start, in `bb-relay status` and after `bb-relay service
install`, until a main machine has used it. A line that was copied stays good when the
terminal is closed or the service is installed in between. The claim removes both files.
A running relay also notes the address it tells the other machines (`address`), which is
where `status` and `service install` have the setup line's address from.

## Services

`bb-relay service install` and `bb-worker service install` make the programs start with the
machine. What runs as a service is the same program with `run --service --data FOLDER`; who
runs it is decided so that nothing changes hands and no job gets more rights than the person
who set the machine up:

| | Runs as | Data folder |
| --- | --- | --- |
| Relay, Linux | the owner of its data folder: a relay first started by hand keeps running as that user; a new one runs as root | the folder that holds a relay already (the caller's, found through `SUDO_USER`, or the system's), else `/var/lib/buildbalancer/relay` |
| Worker, Linux | the person who installs it (the one behind `sudo`, or `--user NAME`); root alone: the user `buildbalancer`, made for the jobs, or the one user who paired the machine where root did not; as root only with `--as-root` | that user's `~/.local/share/buildbalancer/worker`, where `bb-worker join` puts the pairing |
| Windows | LocalSystem | the folder of the user who installs |
| macOS | root | `/Library/Application Support/BuildBalancer` |

On Linux the unit is JFLib's (`plat::service::unit_text`) with lines added
(`bb_exec::svc`): `User=`, `WorkingDirectory=` and, for the worker, `Environment=PATH=` with
the PATH of that user's login shell (`su - USER -c 'printenv PATH'`) plus `~/.cargo/bin` and
`~/.local/bin`, so a job finds what its owner installed for themselves, and
`KillMode=process`: when the program ends, systemd ends only it, not the jobs' host processes
(below) -- the program that starts after an update takes them over, and a stopped service
ends its jobs itself first. The worker reads its own unit (`svc::jobs_outlive_worker`);
under a unit from before 0.1.9 it updates only while no job runs, and `service install` once
more adds the line (`svc::keep_jobs`, without stopping the service). A relay or a pairing
that exists under the other identity (made with sudo and asked for without, or the other way
round) is named in the error instead of being treated as missing.

On a server there is often nobody but root. `worker/src/settle.rs` makes one command enough
there, without running the jobs as root:

- `bb-worker join` as root pairs and installs the service (where systemd runs).
- The user `buildbalancer` (`svc::account`) is a system account with a home and a shell, and
  without a password.
- A pairing that was made as root (by `join --no-run`, or by 0.1.14 and older) goes to the
  service's user. Root does not write into another user's home: it starts `bb-worker
  --take-pairing FOLDER` as that user (`runuser`) and hands the pairing and the position in
  the inbox over its standard input. Only then is root's folder removed, with the projects'
  copies in it; the next job brings them again.
- Root's `status`, `config`, `clean`, `leave` and the like are about the worker that is the
  service, and run as its user (`settle::as_keeper`), so the worker can read what they write.
  A command started this way ends with root's: its standard input is a pipe from there, and
  `join` stops pairing when that closes (Ctrl+C, a lost connection).
- What lies in another user's home is that user's word. Root alone never pairs, changes or
  ends such a worker unless it is the service here, or named with `--user`.
- On a drive where only root may write, root makes the worker's folder and gives it to that
  user -- for the drives root named, and for those of a pairing it hands over, and only where
  every folder on the way is root's alone: nobody can lead it to another place meanwhile.
- `state.json` names the pairing it is about (`State::worker`): what an engine that still runs
  writes after the machine was paired anew does not count for the new inbox.

A program in a folder that is closed to the service's user is refused with the command that
puts it elsewhere; systemd would only say so in its log. `join` on a machine that is paired
asks the relay whether that pairing still holds: one the main machine removed (401) is made
anew, with what the machine was set to lend, and a good one is left alone without `--force`.

`service install` on a machine that has the service installs nothing twice: it is what the
install line ends in when it is run again to bring a machine up to date. The relay's
service is stopped and started again with the program that is there now (a relay holds no
job; the machines reconnect), keeps the settings it was installed with, and says what it
runs -- a relay notes its version beside its address, so a service that starts another file
than the one that was just replaced is seen. The worker's service is not stopped: a worker
sees that its program was replaced and starts again by itself (Updating, below). What a
service from an older version lacks is added: `KillMode=process`, and the units that replace
root's programs.

On Windows the service does not start the program in the folder it was installed from but a
copy in `%ProgramFiles%\<service>\` (JFLib: a program in a folder of the user's could be
replaced by anything of that user's, and the service has the system's rights). An update of
the programs leaves that copy as it was, so `service install` again, `bb-relay update` and
`bb-worker update` put the new program there (`svc::refresh_program`): written over the old
one, or, where that one runs, beside it after moving it aside.

`bb-worker join` pairs and then goes on as `bb-worker run`: a machine that joined is online
without a second command (`--no-run` only pairs).

## Updating

`bb_update` is what every way of updating ends in -- the button in the app's settings, `bb
update`, `bb-worker update`, `bb-relay update`, and the order `update` that the main machine
sends a worker:

1. **Which version is the newest:** `REPOSITORY/releases/latest/download/VERSION` (a release
   from before that file existed is found through the address "the latest release" leads
   to).
2. **Fetch:** `SHA256SUMS` and the archive of this system from
   `REPOSITORY/releases/download/vVERSION/`. An archive that does not match its checksum is
   dropped and nothing changes. Every request is https, checked against the system's
   certificate authorities, and stays https wherever a server sends it on to; plain http
   is taken only from a place someone named with `BB_RELEASE_URL`.
3. **Replace** the four programs in the folder the running program lies in -- all four or
   none. One update at a time works in a folder: it holds the lock on
   `.buildbalancer-update.lock`, a file that stays there between updates (a lock is on the
   file, not on its name) and belongs to whoever the folder belongs to. The new files are
   written beside the old ones. Then the update writes down what it is about to do
   (`.buildbalancer-update.journal`: each program and the name its old file is kept under),
   and only then puts the new files in place: on Windows the old file is moved aside
   (`bb.exe.old`; a running program can be renamed, not overwritten), elsewhere it gets a
   second name and the new file then takes the first (a running program must keep its name,
   or it could not find the new one to start). When all four are in place the journal goes,
   and from then on the update counts. If one of the four cannot be put in place, the others
   go back. An update that was cut short -- the power, a kill -- leaves its journal, and
   the next program that starts takes all of it back: two new programs beside two old ones
   are worse than four old ones. Where a program cannot be put back just then (it is in
   use), the journal and the old files stay -- they are all there is to go back to --, the
   program that starts says so, and no new update is laid on top until a later start has
   taken everything back. The same start clears away what a finished update left (on
   Windows the replaced files, once the programs that ran from them have ended); while an
   update is at work in the folder, that tidying keeps its hands off.
4. **Start again**, so the new version runs: the app starts the program that is in its
   place now and closes (the new window waits for the old one to be gone, then lends and
   reconnects as at every start); `bb-worker run` in a terminal does the same, and ends only
   once the new worker holds the data folder -- nobody watches a worker in a terminal, so
   if the new one does not come up, the old one works on and tries again later; as a
   service it ends with an error code, and the service manager starts it again (systemd's
   `Restart=on-failure`).

A worker starts again while jobs run, as long as each of them runs in its host process
(A job, below) and those outlive the worker (always, but under a Linux service unit from
before 0.1.9): `Engine::hold` decides that under the scheduler's lock, and from that moment
no job starts. A job that is fetching its files, setting its project up or sending its outputs
is waited for, and so is a terminal somebody used in the last ten minutes (`Shells::in_use`):
it would end with the worker.
The engine hands over (`Engine::hand_over`): each job's thread saves where it stands
(`running.json`) and leaves the job running, and the next worker takes it over. Jobs that
arrive meanwhile are taken and wait -- on disk, too -- and run after the restart, or at once
when the update did not happen. An update that fails (a download can) is tried again a few
times, a minute apart, and the status says why it failed (`WorkerStatus::update_error`), until
one works or is asked for anew.

**Programs that are not the worker's** (`worker/src/update.rs`, `bb_exec::updater`). `install.sh`
run by root puts the programs into `/usr/local/bin`, and the worker's service runs as a user
without rights. That user should not be able to replace them: root starts them, too. So `service
install` -- and `bb-worker update` as root, and the install line run again -- adds two units:
`buildbalancer-worker-update.path` watches the file `update.request` in the worker's data folder,
and when it is written to starts `buildbalancer-worker-update.service`, which is `bb-worker update
--for-worker` as root. It finds, fetches and checks the release as every update does, and leaves a
line in `/run/buildbalancer-worker-update` for the worker to read: "ok", or why not. The worker
does not wait for that with its jobs held back; that its program was replaced it sees as after
any other update.

What the worker's user gains by it is to have a newer release installed at a time it chooses.
Root reads nothing that user wrote: the file's text means nothing, only that it was written, and
the answer goes to a folder only root can write to. It writes nothing into the worker's data
folder, either, where a link could lead that anywhere: `--for-worker` does not look at a data
folder at all. And root starts nothing unattended that somebody else could have replaced: where
the program or any folder on the way to it is not root's alone (`updater::roots_alone`), the
units are not installed, and `settle::keep_updated` removes those from before. Rights can change
without any of that running, and the program could not be trusted to notice: so the service's
`ExecStartPre=` has the system's own shell look at the same things each time (`updater::LOOK`),
and only then starts it.

Where there are no units -- there, for a package's programs, and for a worker that is no service
-- the status says what a person has to do on that machine; that is not tried again by itself.

**A worker that does not get on** (`worker/src/stuck.rs`). One thread, the scheduler, looks at the
drives, removes projects, chooses the next job and sends the status; the inbox answers the relay on
another. When the scheduler waits for something that never comes -- a drive that does not answer, a
question of the system's to its user -- the relay goes on hearing from the machine, and no job
starts there. So the scheduler says what it does next before everything that can hang
(`At::step`), and a thread that does nothing else (`stuck::watch`) looks at that: after two
minutes at one step it sends the last status once more, with what the worker is stuck at and for
how long (`WorkerStatus::stuck`, `stuck_secs`), and again every 15 seconds until it gets on.
Removing files has 15 minutes (`At::removing`): a large project on a slow drive takes long and gets
on. Everything else in such a status is as old as its `time`.

The main machine judges it in one place, `WorkerView::stuck` (`cli/src/fleet.rs`): what the worker
says itself, or, of a worker before 0.1.18, that it is online and the relay got no status from it
for ten minutes. That is measured by the relay's own clock, from the last status
(`Device::status_time`) or from when the machine came back, whichever is later (`Device::since`,
from 0.1.18 on: a machine that wakes up is heard of before it reports, and one that hung before its
first status has no other time). Everything that shows, chooses or tells of a machine asks there.

It is not started again by itself: what holds it up may hold up the next one as well, and nobody
would learn of it. The order `update` does it, also where there is nothing newer or the programs
cannot be replaced (`stuck::start_again`). The engine then waits neither for the scheduler
(`stuck::given_up`) nor for a job that has ended and only tidies up; the jobs that run are handed
over as always. The data folder's lock goes with the engine all the same: the next worker could not
take over otherwise. So should that scheduler get on after all while the program is on its way out,
it starts no job and begins no removal, and one it was in the middle of ends at the next file
(`Worker::cut`): by then the workspace may be another job's. For tests, `BB_STUCK_SECS` shortens the
two minutes, `BB_SILENT_SECS` the main machine's ten, and as long as the file `BB_FAKE_HANG` names
is there, a step whose name holds one of its lines does not get on. `BB_LEND_IN_WINDOW` has the app's
window lend itself, as it does where it cannot start one in the background.

A worker learns that it should update or start again in three ways. The order `update` in
its inbox (sealed by the main machine like every order) has it fetch the release. The file
`restart.request` in its data folder, which `bb-worker update` writes, has it start again
with the programs that are there -- "now" after the command replaced them, else the version
they have, so that a worker still running an older one starts again, too. And it sees by
itself that another file has taken its program's place (`bb_update::replaced`): an update
made from anywhere else -- `bb update`, the app, the install line, another user who cannot
write to this worker's data folder -- needs no way to ask it, and a service is never
stopped for an update, which would cut its jobs off. Each of the three sets
`Worker::restart`, and whoever runs the engine -- the app or `bb-worker run` -- acts on it
once `Engine::hold` lets it. Versions before 0.1.2 know none of this: the main machine does not send
them the order and says that those machines need the install line once more.

The main machine cannot choose what a worker installs: the worker fetches the release of
the project itself, and the word to a worker needs no way to the releases from the main
machine. `BB_RELEASE_URL` names another place with `VERSION`, `SHA256SUMS` and the archives
side by side (a mirror; the tests).

## Pairing

```
main machine                        relay                          new worker
bb pair
  code = 12 random characters (60 bits)
  slot, key = Argon2id(code, salt = relay id)      32 MiB, 2 passes
  POST /v1/pair/<slot>/open ───────▶ slot open for 30 min
  shows:  bb-worker join RELAY CODE
                                                                   bb-worker join RELAY CODE
                                                    ◀── GET /v1/info   (notes the certificate it sees)
                                                                   slot, key = Argon2id(code, relay id)
                                    hello ◀──────── POST /v1/pair/<slot>/worker
                                                    seal(key, {name, public key, os, certificate seen})
  GET /v1/pair/<slot>/worker ◀────── hello
  opens it with key; checks the certificate the worker saw against its own pin
  POST /v1/devices {id, name, token hash}          admits the worker
  POST /v1/pair/<slot>/main ───────▶ welcome ─────▶ GET /v1/pair/<slot>/main
  seal(key, {main's public key, worker id, token, data key, pinned certificate})
                                                                   checks the certificate again, keeps everything
```

The relay sees the slot (16 bytes of the Argon2id output) and two sealed messages. Guessing
the code from the slot costs an Argon2id run per guess over 2^60 codes; the slot lives for
minutes and takes one hello. A relay (or someone in the path) that answered the worker with
its own certificate is caught by the comparison in the last step, because the main machine's
pin travels inside the sealed welcome.

The setup key that makes a machine the main machine is 16 random bytes (a one-time token, the
relay keeps its hash in `setup.hash`) and the certificate's fingerprint, base64url. Whoever can
run `bb-relay setup-key` on the server can make a main machine: the server's file system is
the authority.

## A job

```
bb run -w laptop --out "build/**" -- make

 1. scan the project        Tree: every file with size and chunk ids (4 MiB chunks);
                            files known with the same size and time are not read again
 2. upload                  ask the relay which chunk ids it lacks, send those in packs;
                            the Tree's text itself becomes blobs: a TreeRef names them
 3. order                   JobSpec {id, project, slot, TreeRef, argv | script, cpu, ram,
                            timeout, outputs} sealed into channel "<worker>/in"
 4. worker: queued          checked (protocol, paths, memory asked for), waits for processors
 5. worker: syncing         fetch the Tree; compare with what the last sync wrote ("known");
                            fetch changed files, remove files the last Tree had and this one
                            has not; everything else in the workspace (build output) stays
    worker: setup           (once for a project with a [setup]: Workspaces, below)
 6. worker: running         start the command pinned to the job's processors; output goes
                            as sealed events into "<main>/job/<job id>" and into out.log
 7. worker: collecting      expand the output patterns, upload those files, TreeRef of them
 8. done                    {state, exit, duration, peak memory, outputs' TreeRef}
 9. bb                      reads the events (long poll), prints the output, fetches the
                            outputs into the project folder, deletes the channel
```

`bb` need not stay: events wait in the job's channel, and any later `bb status / logs / wait`
reads on from the number of the last event it saw (kept in the job's record). The job's lock
file lets several `bb` processes follow one job without reading events twice.

A worker named with `-w` need not be online when a job is sent: the order waits in its inbox.
Without `-w` the job goes to every fitting worker that is online (A shared job, below).

A run on several machines (`cli/src/each.rs`, `--each`) is one ordinary job per machine, each
naming its worker. The records on the main machine carry the run's id (`batch`), its kind
(`each`) and the systems and machines without a job (`absent`), so `bb wait` and the app show it
as a whole. `each::suit` makes a JobSpec the one for a given worker's system.

A light job (`JobSpec::light`, `bb run --light`) holds no processors and is not one of the
jobs at once: it starts as soon as it arrives, on all the lent processors at the jobs' priority,
`LIGHT_AT_ONCE` (2) at a time and `LIGHT_SECS` (10 minutes) at most. One that brings files
waits for its workspace like any job; one that does not shares it with the job that runs
there. The main machine sends a light job with `cpu` 1, so a worker before 0.1.4, which does
not know the field, runs it as a job of one processor.

The command runs in a process of its own between it and the worker, the job's host
(`bb-worker --job-host DIR`, in the app `BuildBalancer --job-host DIR`; `host.rs`). The
worker writes `host.json` (program, arguments, environment, processors, priority, the
folders it may write to) into the job's folder and starts the host with `bb_exec::launch`,
outside its own process tree. The host holds itself to the job's folders (`confine.rs`,
below), starts the command, and writes its output as records into `stream.bin`, then the
exit code into `exit`; the file `stop` from the worker has it end the command.
`host.pid` and `child.pid` name both processes by id and start time, so an id the system
gave to someone else since is not taken for them. The worker follows `stream.bin` (to the
main machine and `out.log`), measures the command's process tree from outside, and judges
the limits as before. So a worker can end -- an update, a crash -- and the job runs on.

What a job starts ends with it: its process runs in a process group of its own (Linux, macOS)
or job object (Windows), which ends with the job; a host that does not end the command is
helped after 15 seconds (the group is ended from outside). `JobSpec::leave_running` (`bb
run --leave-running`, always light) is the one way past that: the worker writes a small
script into the job's folder that goes to the job's folder in the workspace, sets the job's
environment and starts the program with its output appended to `left-running.log`, and
hands that script to `plat::process::launch`, which starts it outside the worker's process
tree (Linux: adopted by init in a session of its own; Windows: outside the worker's job).
The job ends as soon as that is handed over; on Linux and macOS the script notes its process
id first (exec keeps it for the program), and the job says it, with what the log holds after
a moment and a half -- so a program that could not start says so. That the job is done
means the start was handed over, not that the program runs: nothing tells the worker that. The worker only does this when its owner allows it (`Config::leave_running`, told
to the main machine in `WorkerStatus::leave_running`), and the main machine refuses to send
such a job to a worker that does not allow it or is older than 0.1.4.

### What survives a restart

A job's folder on the worker (`<worker data>/jobs/<job id>/`) says where the job stands:

| File | Written | Means |
| --- | --- | --- |
| `offer.json` | when a copy of a shared job arrives | nobody's yet; `spec.json` takes its place when this worker has it |
| `spec.json` | when the worker accepts the job, before it is queued | the job is this worker's; an order delivered twice is recognised by it |
| `started` | when the job gets its processors | from here on it cannot simply be run again |
| `setup/` | while the project is set up | the host files of the setup, as those of the job, in a folder for each step (`1` the check, `2` the script, `3` the check again); `going` marks one in progress |
| `out.log` | while it runs | all of its output (the relay gets it in pieces, 32 MiB at most) |
| `host.json`, `host.pid`, `child.pid`, `stream.bin`, `exit` | by the worker and the job's host | the command in its host (above) |
| `running.json` | while the command runs, every few seconds | where the worker stands with it: processors, memory, time limit, how far the output was read and sent, a stop it asked for (`job::RunInfo`) |
| `done.json` | at its end | the result |
| `sent` | when the relay took the result | the main machine can read it |
| `near` | when the outputs stay at the worker (The direct way) | the relay gets them if the main machine does not fetch them |

When a worker starts, jobs with only `spec.json` (or `offer.json`) are queued again in their
old order, and so is one whose setup was cut off, after what is left of that setup was ended.
A job with `started` and no `done.json` is taken over when its host still runs or wrote its
`exit` (`job::adopt`: its processors are claimed again, the output is read on from where
`running.json` says, a stop asked for is still made); otherwise it was interrupted and ends
as `error`. A result without `sent` is sent again, then and every half minute, until the
relay takes it. Folders of jobs that ended a week ago are removed.

An engine looks at those folders once, when it starts. So an engine that is stopped takes
no job any more: the stop is set under the scheduler's lock, and `spec.json` is written and
the job queued under it. An order that reached a stopped engine is not counted as read, and
the next engine on the data folder -- in the app the one after the switch, elsewhere the
program started again -- reads it and takes the job.

A job's output never holds the job up: the loop that watches the process (pipes, limits,
cancel) hands pieces to a thread that sends them. When the relay is away the pieces queue up
(256 of them), then count as "not sent" -- the worker's `out.log` has all of it, and the
job's log on the main machine says how much is missing.

On the main machine a job's record is written before its order is sent, and an event counts
as read (the record's `after`) only when what it brought is on disk; the job's channel at
the relay is deleted after the final record was written. The list of paired workers is
changed under a lock file on the list as the file holds it, and a new worker is on it before
it gets its welcome.

**Names.** Everything that is kept or sent goes by a worker's id; its name is for people and
command lines. The name that counts on the main machine is the one in its `workers.json`
(`PairedWorker::name`). The pairing starts it with what the worker calls itself (its host name
or `--name`); `bb rename` and the app change it there, under the list's lock, and then send the
order `name.set`. The worker writes the name into `worker.json`, so its window, its status and
`BB_WORKER` in its jobs say the same, and notes it in its log. It keeps its own name where its
owner keeps the settings to itself (`offer_locked`), and a worker before 0.1.16 is not told: the
name then counts on the main machine only. `bb-worker config --name` changes what the machine
calls itself and nothing on the main machine, until the next rename there. The last ten names
stay in `PairedWorker::before`, only to say what a machine is called now. A job's record keeps
the name of its day; what is shown comes from the list, by the id. The rules for a name are in
`bb_core::names`.

### A shared job

A job without a named worker is offered to every fitting worker that is online, when there are
at least two of 0.1.16 or newer (`cli/src/shared.rs`): the same `JobSpec`, with the candidates'
ids in `shared`, sealed into the inbox of each as the order `job.shared`. (Its files are sealed
with the fleet's data key, so any of them can fetch them.) A copy waits in the queue of each. A
light job, `bb sync`, and a job in a fleet with one fitting worker go to that one worker.

**Exactly one runs it.** A worker that has room for a shared job takes it at the relay first
(`bb_core::taken`): it stores a small note, "the worker X has job J", as a blob whose id follows
from the job's id, and reads that blob back. The relay keeps the content of a blob that is there,
looking and writing under one lock, and has done so since 0.1.0 -- so the first note stays, and
everyone who asks reads the same name:

| The note says | The worker |
| --- | --- |
| itself | runs the job, and tells the other candidates (`job.taken`, sealed with the key derived from the data key: workers share no pair key) |
| another one | drops its copy: no event, no error |
| nothing (the relay did not answer) | waits on and asks again: whether its note was written shows then |

A numbered message in a channel of the main machine would be atomic as well, but a worker may
not read that channel: after a lost answer it could not tell whether number 1 was its own. And a
channel that was removed counts from 1 again.

| What happens | Then |
| --- | --- |
| a worker ends before, while or right after it takes a job | the copy is on its disk; started again it asks, and runs the job or drops it |
| a worker ends for good after it took a job | the job is its own, like one sent with `-w`: `bb` shows its name, and `bb cancel` or a new job is up to the user |
| a worker comes back after days | it reads its inbox to the end before it starts a shared job, so it hears `job.taken` and `job.cancel` first; a job older than `SHARED_DAYS` (7) is not started at all, but ended with an error |
| `bb cancel` while nobody has it | the main machine takes the job itself: then no worker can. It writes the end into the job's channel under a key of its own, so everyone who follows the job sees it |
| the relay is away | nobody can take a job; what runs runs on |
| `bb` does not run | nothing depends on it |
| nobody ever has room | after 7 days one worker (or the main machine, when it looks) ends the job with an error |

The relay drops blobs only above its `--store-limit`, unused the longest first. Every worker
asks for the notes of the copies it still has twice a minute, which counts as use, and
`job.taken` lies in an inbox, which is never dropped: a worker that was away needs no note. A
relay that drops a note on purpose could make a shared job run twice.

**Who comes first** is a head start each worker keeps to by itself (`JobSpec::head`,
`head_cold`): 4 seconds for one that does not hold the project and slot while another one does --
counted anew whenever it gets room --, up to 3 seconds for one that lends less of the processors
the job asks for, 0.2 seconds for each better one.

**`--no-sync`** goes to one worker. The main machine notes the last job of every project and slot
(`projects/<id>/last-<slot>`); where that one is still nobody's, it writes the note in the name
of the least busy candidate, and both go there, in their order.

### Whose turn it is

`worker/src/turns.rs`: urgent jobs, then the project whose last job started the longest ago
(counted from the worker's start), then the order of arrival. Jobs of a slot never pass each
other (an urgent one with files of its own passes those that are not urgent; an urgent one
without takes the jobs before it along). A job that lacks room is passed by others for `PASS_MS`
(2 minutes) from the first one on, an urgent one not at all; then nothing behind it starts until
it has. A job whose workspace is in use, or that would not fit if everything else ended, keeps
nothing free. Light jobs hold nothing and start past all of them.

A status names 200 waiting jobs at most (`queued_more`: how many there are besides): the relay
takes 256 KiB, and shared copies wait at every worker.

### States

`submitted → queued → syncing → setup → running → collecting → done | failed | cancelled | killed | error`

`setup` is there only when the project's `[setup]` has to run on this worker. A shared job that
nobody has yet is `queued` without a worker (`"worker": ""` and `waits_for` in `bb`'s JSON).
`failed` is a command that ended with a non-zero exit code; `killed` a limit (time, memory,
disk), also one that stopped the setup; `error` a job that never ran or whose result is
incomplete (no such program, sync or setup failed, its host process ended from outside).

### Orders

What goes into a worker's inbox, sealed with the pair key (`proto.rs`, `ORDER_*`):

| Order | Does | From |
| --- | --- | --- |
| `job.start` | runs a job | |
| `job.shared` | offers a job to several workers (A shared job) | 0.1.16 |
| `job.taken` | another worker has that job; from worker to worker | 0.1.16 |
| `job.urgent` | a job that waits goes before those that are not urgent | 0.1.16 |
| `job.cancel` | ends a job, or takes it out of the queue | |
| `ws.remove` | removes a project's workspace | |
| `update` | fetches the newest release and starts again | 0.1.2 |
| `offer.set` | changes what is lent (Set from the main machine, below) | 0.1.7 |
| `name.set` | another name (Names, above) | 0.1.16 |
| `watch` | measures the load every two seconds for a while | 0.1.8 |
| `screenshot`, `screen.live` | a picture of the screen; the live view, remote control, clipboard | 0.1.10, 0.1.11 |
| `files` | lists, brings and takes files | 0.1.14 |
| `shell` | a terminal | 0.1.16 |
| `blobs` | outputs that stayed at the worker: to the relay, or done with | 0.1.16 |

An order a worker is too old for is not sent to it.

### Workspaces

`<worker data>/ws/<project id>/<slot>/tree` holds the project's files, `known` what the sync
wrote (size, time, chunk ids per file), `meta.json` its size and last use. Jobs of one
project and slot never run at the same time. Only files a sync wrote are ever removed by a
sync; a file a build changed is fetched again when the next Tree still has the old content.
A sync never writes through a link: whatever lies on the way to a file and is not a real
folder is removed first, and output patterns are not followed through links either.

Two more folders of a place belong to all jobs there: `ws/c-tools/shared` is the tools'
cache (`CARGO_HOME`, pip's, npm's, Go's ... caches point there, and `~/.cargo`'s settings are
copied in), and a job's temporary folder is `ws/<project>/<slot>/tmp/<job id>`, gone when the
job ends. Both count in what is lent; the tools' cache is listed like a project ("tool
caches") and is never busy while no job runs.

**A project's `[setup]`** travels with every job (`JobSpec::setup`: shell, script, check,
timeout -- the one for the worker's system). The worker (`worker/src/setup.rs`) runs it before
the job's command, on the job's processors, through a host process like a job's, with the same
limits and 30 minutes of its own unless it names a limit (`SETUP_SECS`; the check 5). It may write
where a job may but for the job's folder, of which each step has a part of its own: what one
leaves running cannot change what the next host is told to start.
The check goes first: where it ends with 0, nothing runs. After the script it runs again, and a
setup that did not bring what it looks for ends the job as `error`. That a setup ran is written
in two places, `<slot>/setup.json` and `c-tools/shared/setup/<project id>.json`, with a hash of
shell, script and check: both must be there and match, so removing the project's copy or the
tools' cache makes it run again. One runs at a time per place, as all write into its one cache;
another slot of the project takes the first one's word, or asks the check. Where an earlier
setup of the project had to run, a changed one does as well, whatever the check says. A light
job starts none.

A job's `PATH` is the worker's own with `<cache>/bin` before it only for a project whose setup
ran on this machine, and `<cache>/cargo/bin` before it only when that setup brought a Rust (it
changed `<cache>/rustup`); else both stand after it. `RUSTUP_HOME` is left alone where the worker
has one set, is `~/.rustup` where that exists, and `<cache>/rustup` otherwise. `needs = tool=X`
does not rule out a worker that would set the project up; a worker before 0.1.16 ignores the
field, and `bb` says so when it sends the job.

A workspace is a cache, so it may go at any time except while a job runs in it. Every way
of removing one -- the app's button, `bb-worker clean` (a request file in `requests/` when a
worker runs on the folder), the main machine's order `ws.remove`, the expiry after
`keep_days` without use, making room for another project -- goes through one function of the
engine that reserves the workspace first: it refuses while a job runs there, and no job
starts there until the files are gone. With a project go the folders of its finished jobs.
`bb-worker leave --purge` removes the pairing and everything else.

## The relay's interface

Plain JSON where the relay has to understand (devices), opaque bytes everywhere else.
`Authorization: Bearer <device id>.<token>`.

| Request | Who | |
| --- | --- | --- |
| `GET /v1/info` | anyone | product, version, protocol, relay id |
| `POST /v1/claim` | setup key | become a main machine |
| `GET/POST /v1/devices`, `DELETE /v1/devices/<id>` | main | admit, list (last seen, sealed status), remove |
| `POST /v1/pair/<slot>/open` | main | open a pairing slot |
| `POST/GET /v1/pair/<slot>/worker`, `.../main` | the slot / main | the two pairing messages |
| `PUT /v1/status` | device | its sealed status |
| `POST /v1/ch/<owner>/<topic>` | device | append a message (up to 1 MiB) |
| `GET /v1/ch/<owner>/<topic>?after=N&wait=S` | owner, main | messages after N: frames of number (u64), length (u32), bytes; waits up to S seconds |
| `DELETE /v1/ch/<owner>/<topic>` | owner, main | |
| `POST /v1/blobs/has` | device | ids (32 bytes each) -> one byte each |
| `POST /v1/blobs/put` | device | a pack: id, length (u32), bytes, repeated |
| `POST /v1/blobs/get` | device | ids -> id, length (u32; ffffffff = not there), bytes, repeated |
| `GET /v1/stats` | main | counts and sizes |

Channels are files (`channels/*.ch`), blobs are files (`blobs/ab/<id>`); the relay keeps only
indexes in memory, so a restart loses nothing. Blobs beyond `--store-limit` go, least
recently used first; channels nobody touched for `--keep-days` go (the last access is kept
in the channel's file, so a restart does not forget it). A job whose blobs were
dropped fails with a message that says so, and sending the project again repairs it.

## The direct way

`Relay` (`crates/bb_core/src/client.rs`) asks something nearer first when it was given one
(`Relay::with_near`, the trait `near::Near`): for blobs, and for the messages of channels. What
that does not take or does not have goes to the relay, so everything above a `Relay` -- the
transfer of trees, the live view, whatever uses a channel next -- is the same for both ways.

**The worker's server** (`worker/src/direct.rs`), when `Config::direct` says so: one listener for
each private address (`near::usable`: RFC 1918, 169.254/16, fc00::/7, and 100.64/10, where
Tailscale and its like live), looked at again every 15 seconds, on the port that was named or the
first free one from 7701 to 7709. `WorkerStatus` tells `lan`, `direct_port` and `direct_fp` (the
certificate's SHA-256). A client has to show the key `HKDF(pair key, "build-balancer/direct/v1")`
in the TLS 1.3 handshake; a wrong one is counted for its address, and after five the address is
shut out for ten minutes; the right one clears the count. Twelve connections for each address,
eight of them in their handshake for one client address, 5 seconds for all of a handshake, 17 MiB
for a request. It answers `/v1/info`, `/v1/blobs/has|put|get`, `POST /v1/ch/<its inbox>` and
`GET`/`DELETE` of its channels, in the relay's words, and nothing else.

**The store** (`worker/src/store.rs`, `<data>/direct`): a file for each pack that came, with a
table at its end. It holds half of the lent disk, at least 256 MiB and 20 GiB at most. What was
used in the last day never makes room for something new; then the new goes to the relay. Unused
files go after 14 days (after one when the way is switched off), all of them with the last
project. A worker looks for blobs there first and at the relay next, whichever way each of them
came: half a project here and half of it there is a whole one.

**The main machine** (`cli/src/direct.rs`) tries all addresses it was told at once, for 0.6
seconds at most (3 where one took the connection) and while it reads the project; only the
pinned certificate and the worker's own id count. One that does not answer is not asked again for
three minutes, unless the worker says something new or this machine's own addresses changed.

| What | Which way |
| --- | --- |
| A project's files | direct, when the job is for one worker (`-w`, or only one fits). A job several workers may take has them at the relay. |
| Outputs | they stay in the worker's store when the job says `near` and it listens (`Done::near`), and are fetched there |
| `bb files` | direct, both ways (`FilesReply::near`) |
| The live view | its orders and frames, while the main machine reads them there |
| Orders for jobs, job events, status | the relay: it keeps them while a side is away |

**What the relay needs after all.** Outputs that lie at a worker are brought to the relay by it
when the main machine did not say that it has them (`blobs` "taken"): a minute after it was last
heard, an hour after the job in any case, and after a restart (the file `near` in the job's
folder). A main machine that finds the way gone asks for it at once ("push") and fetches them
from the relay as they come.

**A channel** goes directly while its reader comes back within four seconds. Else the worker
sends what was not fetched to the relay, in its order, and everything after it; so it does when
4 MiB wait and nothing of it is taken for ten seconds. The reader goes
on there; messages it had already are known by their nonce. An order that came directly and
through the relay is done once, by its nonce, too.

`BB_DIRECT_LOOPBACK=1` (for tests on one machine) makes 127.0.0.1 a private address and the only
one that is listened at.

## Limits on a worker

- **Processors.** `Cores` deals the lent processors out as bit masks; a job's process is
  started while the worker's own affinity is set to the job's mask (Windows: the process's,
  Linux: the starting thread's), so the child and everything it starts inherit it. A job
  waits for processors of its own rather than share them. macOS has no call for this: jobs
  get the number as a hint there (`BB_CPUS` and the variables build tools read).
- **Priority.** The same way: below-normal class (Windows) or nice 10 (Linux) around the
  start of the job's process; on macOS the command is started through `/usr/bin/nice`. The
  worker itself keeps normal priority -- it has to answer.
- **Memory.** Each job's thread sums the resident memory of the job's process tree every two
  seconds (Windows: a process snapshot and working sets; Linux: `/proc/<pid>/status`; macOS:
  `proc_listallpids` and `proc_pidinfo`). The
  scheduler adds the jobs up and ends the one furthest above its reservation when the sum
  passes what is lent.
- **Disk.** Workspace sizes are recorded after every job. A sync first makes room by removing
  workspaces unused the longest; while a job runs, the volume's free space is watched and the
  workspace and the tools' cache measured when it shrank enough to matter. Whatever is lent,
  a job is ended when the volume's free space falls below a fiftieth of it (1 to 20 GiB,
  `job::reserve`).
- **Where a job writes** (`bb_exec::confine`, applied by the job's host to itself right
  before it starts the command, unless `Config::write_anywhere`): the workspace with its
  temporary folders, the tools' cache and the job's folder. Linux: Landlock (version 2 on;
  version 1 forbids every move of a file into another folder and would break builds) --
  the host gives up writing anywhere else, `no_new_privs` included, and what it starts
  inherits it; `/dev` and `/proc` stay writable. macOS: the command is started through
  `sandbox-exec` with a rule that denies writing elsewhere (paths under `/var`, `/tmp`, `/etc`
  also as `/private/...`). Windows: not held -- low integrity, the one way without
  privileges, stops the runtime of Git Bash, MSYS2 and Cygwin (it cannot make its objects in
  `\BaseNamedObjects`), and with it `bash`, `sh`, `make`, `perl`. There the temporary folder
  and the caches pointing into the counted folders, and the reserve, are what there is. The
  status says how (`limits_held_by.disk`: `landlock`, `sandbox` or `quota`). A held job that
  fails and whose output tells of a refused write gets a last line that says where it may
  write. Not held: a program left running (`leave_running` starts it through
  `plat::process::launch`, not through a host -- its owner allowed it), and truncation before
  Landlock 3 (Linux 6.2), which can cut a file short but takes no room.
- **Drives.** Besides the data folder (`Config::disk`) a worker can keep projects on other
  drives (`Config::stores`: a drive or folder and what is lent there), each in a folder of
  its own, `DRIVE/BuildBalancer/<worker id>/ws/`, and each with its own limit -- the limits
  above hold per place. A job's project stays in the place that holds its copy; a new one
  goes to the place with the most room. A drive that is not there is no place for the time
  being, and nothing waits for it: the project is a copy, and the next job sends it to a
  place that is there. A drive given up (`--store DRIVE=off`, the switch in the app) gets
  nothing new, and the running worker removes its copies one by one, each when no job runs
  in it (`cleanup::give_up`), then its folder on the drive; the entry goes from the settings
  once the drive holds nothing. The drives the app offers come from `bb_exec::sys::volumes`:
  the drive letters with a medium on Windows, what is mounted from a drive on Linux
  (`/proc/mounts`, without the system's own and network mounts), `/` and `/Volumes/*` on
  macOS.
- **The machine's load.** A thread of the worker looks at the machine as a task manager does
  (`bb_exec::LoadMeter`): every process with its name, its memory and the processor time it
  took, in the unit of the machine's own counters, so a share is the difference between two
  looks. Windows asks `NtQuerySystemInformation` (one call, and it tells of the processes a
  user may not open -- the virus scanner is often the busy one), Linux reads
  `/proc/<pid>/status` and `stat`, macOS `proc_pidinfo` (the user's own processes). The
  graphics processors: on Windows the system's counters "GPU Engine" and "GPU Adapter
  Memory" through pdh.dll, with names and memory from DXGI -- both loaded from the system
  folder when asked for, so the programs start on a Windows without them; an adapter that
  shares its name with another and has one kind of engine only is a virtual display's and
  left out. On Linux `nvidia-smi` and the amdgpu driver's files; on macOS nothing tells.
  The graphics processors are read on a thread of their own: asking them can take seconds
  (`nvidia-smi` is a program to run; one that fails is asked again ever more rarely), and
  neither what is lent nor the status waits -- they take the last reading. On Windows a
  processor is as busy as its busiest engine (the processes on one engine added up), and
  no engine reading at all means no reading, not "0 % busy".
  A process is its id together with when it started: ids are used again, and the system's
  list is no snapshot. So a share is taken only between two looks at the same process; one
  that started after everything known at the last look took all its time since; one that
  is older and was not listed then tells nothing until the next look.
  `load::Snapshot` puts every process of one name together, tells a job's apart (the process
  trees the job threads keep -- each id held to the process it was first seen as,
  `load::Owned` -- and what those started since), keeps the jobs' programs and of the
  others the ones that take the most, and goes into the status (`tasks`, `gpus`, `load_cpu`,
  `jobs_cpu`, `jobs_ram`). A look is taken every ten seconds; every two while the order
  `watch` is fresh (the main machine sends it while someone looks: `bb top`, the open view
  in the app) or the machine lends by itself. `bb-worker top` looks for itself; the worker
  that lends on the data folder leaves its process id there (`engine.pid`), so what that
  process started shows as its jobs.
- **Lending by itself** (`Config::auto`). What is lent is then not what is set but what
  `load::Auto` finds free: all processors less what everything but the jobs (and the worker
  itself) took at its peak in the last half minute, less the better part of one; all memory
  less the others' peak, less an eighth (1 to 4 GiB). `Worker::lent()` is the one place that
  says what is lent, set or measured; jobs are dealt from all processors then, since the
  number changes while they run. Shrinking never ends a job: it runs at low priority (always,
  in this mode), so the system gives the processors to the machine's own programs first, and
  only when less than a twentieth of the memory is free does the job furthest above what it
  asked for have to go. What the others take of the memory is what is used less what is
  the jobs' alone (the private working set, `RssAnon`): their resident sizes added up count
  a page that eight compilers share eight times, and would leave too little for the rest.
  And what is lent says what the jobs may hold together, not that it is there: a job starts
  only when what is free right now covers what it asks for, plus what running jobs asked
  for and have not taken yet, above that twentieth (`load::may_start`) -- and waits until
  then, rather than being refused. The status also tells what is set (`set_cpu`,
  `set_ram`): what the machine goes back to, and what the main machine's sliders show.
  The disk is not part of it.
- **Set from the main machine.** The order `offer.set` carries an `OfferChange`: what is
  to be lent from now on, each value written as `bb-worker config` takes it ("8", "50%",
  "16G", "E:/=off"; "" leaves it as it is), so a share is resolved on the machine it is a
  share of. The worker reads worker.json as it is on disk -- holding `worker.json.lock`, as
  `bb-worker config` and the app's page do from reading to writing, so that no change of the
  owner's is lost in between (`config::lock`) --, runs the change through the same
  `config::apply_options` as its command line (`config::change_options`: processors,
  memory, disk, drives, jobs at once, priority -- not `leave_running`, `terminal`, `direct`,
  the name, or the switch itself), writes the file, takes it over at once and puts the
  change's id and, when it refused it, the reason into its status (`offer_change`,
  `offer_error`). `bb limits`
  and the app wait for that. The change's id goes into `State::seen` like a job's: an order
  read again after a restart does not undo what was set on the machine since. Its status
  lists every place (`drives`: what is lent, used and free there) and `priority`, which the
  sliders on the main machine start from; a worker before 0.1.7 has no `drives` and is not
  sent the order. `Config::offer_locked` (`--main-may-set no`, the switch in the app) has
  the worker refuse every such change, and its status says so beforehand.
- **A picture of the screen** (`worker/src/shot.rs`, `bb_exec::screen`). The order
  `screenshot` names an id. The worker takes the picture on a thread of its own, one at a
  time (Windows: GDI over all screens, written as PNG by the worker itself; macOS:
  `screencapture`; Linux: the desktop's own way, below, or else the first screenshot
  program there is), puts it into
  `<data>/shots/screen.png`, uploads it as a tree of that one file -- sealed with the data
  key, as a job's outputs are -- deletes the file, and names the tree in its status
  (`shot`: id, time, width, height, or the error). The main machine (`ops::take_shot`)
  waits for that id in the status and fetches the tree. `Config::no_screenshots`
  (`--screenshots no`, the switch in the app) has the worker answer with an error instead,
  and its status says so beforehand (`shots`); a worker before 0.1.10 is not sent the
  order. Every picture taken, and every one refused, is noted in the worker's log.
- **The live view and remote control** (`worker/src/live.rs`, `bb_exec::screen`,
  `bb_exec::input`; main machine: `bb_main::live`, the app's `remote.rs`, `bb input`). The
  order `screen.live` names a session, the last frame the main machine has (`seen`), the
  steps of the mouse and keyboard (`Input`), the screen to show (`screen`) and `stop`. One
  view at a time on a thread of its own: it takes the steps first (Windows: SendInput;
  macOS: CoreGraphics events, after the "Accessibility" right; Linux: the desktop's own way,
  below), then looks at the screen every 100 ms from one look to the next while something
  happens there (300 ms where a system program takes each picture: macOS, a Linux tool; less
  often when nothing has for 3 s), compares it in tiles of 256 × 256 pixels and sends a
  `LiveFrame` -- its size, the ids of all tiles, the machine's screens and the one shown, how
  many steps it has taken and what failed -- into the main machine's channel
  `<main>/live/<worker>/in`. The tiles the last frame did not have travel in the frame's own
  message, sealed with it (`proto::live_message`; what does not fit into 900 KiB goes in
  parts before it): the relay writes one message to its channel file, not a file with an
  fsync for each tile, which had held a frame back for seconds. A main machine before 0.1.13
  does not ask for that (`inline`) and gets the tiles as blobs sealed with the data key, as
  before. It runs at most three frames ahead of `seen` and ends 20 s after the last order,
  so a main machine that vanished costs nothing for long. The main machine reads every
  message of a batch, keeps the tiles in place (a frame may name one again elsewhere),
  fetches from the relay only what neither brought, and answers the newest frame at once
  (and every 8 s) with an order; a frame whose tiles did not all come is read again. The
  screens (`LiveScreen`) come from the system: Windows' monitors, XINERAMA on X11, KWin's
  xdg-output; one of them is cut out of the picture of all of them. macOS takes one display a
  picture (`screencapture -D`), the main one unless another is asked for; GNOME's screen cast
  shows its main monitor only. Every picture carries where it lies (`screen::Place`: its
  corner and the full picture's size, on macOS its display), and each step names the screen
  of the picture it was made on (`Input::screen`): the worker maps it with the last picture
  of that screen it showed, so a click made just before another screen came still lands
  where it was aimed. A pointer step on a picture the view never showed, or showed before the
  screens changed, is passed over: every frame names the layout of the screens it was taken
  with (`LiveFrame::layout`, counted up in the view whenever they change), and every step the
  layout of its picture. A release still goes, where the pointer is, and a held button is let
  go where it was pressed. A main
  machine before 0.1.13 (no `inline` in its order) names no screen: its steps go with the
  picture shown last. Every
  frame names its view's `run`, a random number the worker draws when the view starts, and
  an order's steps are used only when it names that run: an order read again after the
  worker started anew uses nothing twice. The steps go one by one while the view is held, so
  none follows a stop the worker took, and a button the view holds down is let go at its
  end. `Config::no_control` (`--control no`, the switch in the app)
  has the worker refuse the steps and still show the screen, and its status says so
  beforehand (`control`); `no_screenshots` ends the view. A worker before 0.1.11 is not sent
  the order. Every view is noted in the worker's log: its start, its end with the number of
  pictures and steps, and the steps it refused.
- **A fluid live view** (`bb_exec::paint`, `worker/src/outbox.rs`). What the app asks for
  (`fluid` in the order; `bb input` does not, its picture is the screen to the pixel): as
  many pictures as the line carries, each as good as that allows. The picture is compared in
  blocks of 64 × 64 pixels with the one before. Blocks whose content only went up or down are
  copies (the rows of each column of blocks are looked for in the picture before, four at a
  time, and the shift most of them agree on is checked to the pixel): they take no bytes. The
  others become rectangles of at most 8 × 4 blocks, and each goes the way that is the
  smallest for it: lossless (text and plain surfaces, where that is smaller than a JPEG) or
  as a JPEG, all of them in the best of seven qualities and sizes the frame's budget holds.
  How many bytes a rectangle takes is known before it is packed, from the part of its pixels
  that differ from the one to their left (lossless) and from how far they differ (JPEG),
  corrected by what the last ones took. What went rough and rests for 250 ms follows sharp
  with what the budget has left. A few threads pack; they, the view's own and the one that
  sends go before those of the jobs (`sys::urgent`), and the frame waits for its pieces, not
  for a thread that has not started yet on a machine that builds. The outbox sends on a
  thread of its own while the next picture is taken, and measures the line on each message
  (its bytes over the time beyond the relay's answer): a frame's budget is what goes in
  80 ms, the answer included. At most eight frames are at the relay and not `seen`, and the
  budget is halved from five on (the main machine's own line is the narrow one then). Each
  frame builds on the one before: it says how many parts went before it (`parts`) and whether
  it is all of the picture (`whole`). One that did not reach the relay takes the one made
  meanwhile with it, and the next is a whole one; so it is when a frame is not answered for
  10 s. The main machine puts a frame in place at once when all of it is there and the one
  before it is in place, which a whole one does not need; else it shows nothing of it and asks
  for a whole one (`again`). There, one thread
  reads and unpacks, another answers, and the window takes the newest frame with the picture
  of that very frame. Main machines and workers before 0.1.14 do
  not know `fluid` and go on with the tiles above.
- **Text through the clipboards** (`worker/src/clip.rs`, `bb_exec::clip`,
  `bb_exec::desk::clip`; main machine: `bb_main::live`, the app's `clip.rs`, `bb input W
  paste|copy`). Two more kinds of `Input` in the order `screen.live`: `paste` carries the text
  with the keys, `copy` the keys alone. The worker answers each with a `ClipReply` on the view's
  channel (a message that begins with `CLIP_MARK`, sealed as a frame is); `Input::id` and
  `ClipReply::id` belong together, and the app drops an answer it did not ask for. Nothing else
  carries a clipboard, and nothing is kept in step. A paste puts the text into the clipboard
  first and presses the keys then; where that fails they are not pressed, and the steps after it
  in the same order are dropped, as they were meant for what it would have pasted. A copy notes
  the clipboard's number, presses the keys and waits on a thread of its own up to 2 s for
  another number: only then is the text read. Without keys (the button **Get text**, `bb input W
  copy`) the text in it now was asked for. Every paste says for how long the picture had the
  keyboard (`Input::age`): what was copied on the worker's screen since is newer than anything
  the main machine can have copied, so it is pasted as it is (`ClipReply::kept`), and a picture
  or a formatted text copied and pasted there keeps working. A pasted text goes out of the
  clipboard with the view (2.5 s after the paste at the earliest) and is marked for the lists of
  what was copied to leave it out (Windows' history and cloud clipboard, Klipper, the macOS
  convention). It is remote control: `Config::no_control` refuses both. The log has the number of
  characters only. The limit is `proto::CLIP_MAX` (256 KiB); an order ends after a paste, so
  that several fit under the relay's 1 MiB for a message. An older worker gets the keys as
  before, an older main machine sends neither kind.
- **The clipboard's ways.** Windows: the clipboard with a message-only window of the worker's
  while it writes. macOS: the Pasteboard Manager of Carbon, as the worker has no Objective-C.
  Linux (`desk/clip.rs`): a thread that owns the selection on a connection of its own as long as
  the view lasts -- X11's CLIPBOARD with INCR both ways, the data-control protocols on Wayland,
  on GNOME a second RemoteDesktop session of Mutter's without a picture. It opens with the first
  use in a view, not with looking at it. For tests on a machine someone works on, development
  builds (`build.rs` sets `bb_fake_desk`; a release has no trace of it) put the screen, the keys
  and the clipboard of a worker into files with `BB_FAKE_DESK=FOLDER` (`bb_exec::fake`).
- **A terminal** (`worker/src/shell.rs`, `bb_exec::pty`; main machine: `bb_main::shell`,
  `bb_exec::console`, `cli/src/terminal.rs`, the app's `term.rs` and `vt.rs`; what travels:
  `bb_core::shell`). The order `shell` (`ShellOrder`) names a session, one of eight numbers of
  the main machine's terminals on that worker (it holds the lock of a file for each), and with
  `open` -- its first order only -- starts the user's login shell (Windows: PowerShell, else
  cmd): on a pseudo terminal (ConPTY; `/dev/ptmx`; `posix_openpt`), or on pipes for a list of
  commands. The answers (`ShellOut` and the bytes behind it) go into the main machine's channel
  `<main>/shell/<worker>/<n>/in`; "/in" because the relay drops from such channels what was
  read. Typed and written bytes are two streams, each message says at which place of its stream
  it begins: one that comes twice changes nothing, a gap ends the session instead of leaving a
  hole. What is typed counts only with the `run` the worker drew for that shell, so an order
  read again after a restart types nothing, and starts no shell either (`State::seen`). The
  worker has 256 KiB on their way at most beyond what the main machine has taken (`seen`) and
  holds as much again; then the shell waits, as for a slow screen. Typed bytes go the other way with 64 KiB. After a Ctrl+C the worker reads on for
  three seconds whatever comes: a Windows console whose output is stuck hears no key. Four
  threads a session: send, read, write, so neither a shell that reads nothing nor a slow relay
  holds up the worker's inbox, and one that ends it and sends nothing, so a relay that never
  answers keeps no shell alive. It ends with the shell, with `stop`, 45 s after the last order
  (each side says something every 8 s), when `Config::terminal` is switched off and with the
  worker. On Windows a job object ends what was started in it; on Linux and macOS the shell
  leads a session of its own, whose processes get SIGHUP and, half a second later, SIGKILL --
  Linux also those that left the session, known by a variable all of them inherit
  (`BUILD_BALANCER_TERMINAL`). `Config::terminal` is off by default, told in the status
  (`terminal`), and no order changes it.
- **The app's screen of a terminal** (`gui/src/vt.rs`) is a model of its own, fed with bytes and
  asked for lines: JFLib's `ui.terminal` knows no cursor addressing. It leaves out on purpose
  what would give a program there a hold on this machine: setting the clipboard (OSC 52),
  reading back the title. A pasted text loses its control characters, so it cannot end the
  bracketed paste itself. `bb shell` gives the terminal it runs in what comes as it is, but for
  such strings: of `ESC ]` only titles, colours and links pass, `ESC P`, `X`, `^` and `_` never.
- **Files** (`worker/src/files.rs`, `bb_sync::named`; main machine: `bb_main::files`, the app's
  `files.rs`, `bb files`). The order `files` names an id, what to do (`list`, `put`, `get`,
  `mkdir`, `stop`) and a folder below the one the worker shares. Each is served on a thread of
  its own and answered on a channel of its own, `<main>/files/<worker>/<id>` (`FilesReply`): now
  and then how far it is, and at the end what came of it; the main machine deletes the channel
  then. Files travel as a project's do, as a tree of blobs sealed with the data key, so what the
  relay has already is not sent twice and each chunk is checked against its id. `Config::files`
  says what is shared: "" a folder "Build Balancer" in the downloads of the worker's user (in
  the data folder for a service without one), a path, "all" or "no"; the status tells it
  (`files`), and only the machine itself sets it. The shared folder is opened (it is no link
  itself) and everything below is reached from that handle (`bb_sync::place`), never through a
  link, also when one takes a folder's place while files travel (on Windows nobody can move or
  remove a folder as long as it is open here, and one that somebody holds to do so is not
  opened); with "all" there is no out, and links are followed on the way to a folder. A path to
  look into is taken apart and opened name by name, so it may have names only this system can
  have ("lab:old"); what is to be written has to have a plain relative path every system can
  have (`util::rel_ok`). `named::lay` writes: first it compares the tree with what is there, and
  another file of the same name stops all of it. The answer then names such files and a hash
  that stands for them as they are (`what`: their names and content); an order with that `what`
  writes over just those, if they still have that content, and one with `replace` over any. With
  `what` each file is read once more when the new one is complete, put aside, and only then is
  its name given to the new one: a file that changed while the new one was on its way stays, and
  the transfer ends. A link, or a file where a folder belongs, always stops it, and so do two
  names of the tree that are one in the folder they go to ("a" and "A" on Windows; asked of each
  folder by itself). What was picked in several folders of the main machine goes as one tree, so
  it is all or nothing also then. Nothing is ever removed -- a workspace is the program's own
  and `transfer::apply` makes room in it, this folder is somebody's. Each file is written beside
  its place and moved there when it is complete; to a free name in one step that fails where
  something came up meanwhile (`renameat2`, `renameatx_np`, `NtSetInformationFile`, or a hard
  link; where a file system has neither, such as exFAT on a Mac, nothing new can be brought
  there without `replace`). A transfer begins only when each disk it goes to (a folder below may
  be on another one) has room for it and 1 GiB more, with the program's other transfers on their
  way there counted (not what other programs write meanwhile); volumes that share their space
  (btrfs, APFS) count as one. Where one ends half way or is stopped, the files that are complete
  stay, and the answer says how many. While an order is served, a thread with a connection of
  its own says every 15 s that it still is: the main machine gives up after 90 s of silence. The
  relay keeps `--store-limit` of blobs and drops the oldest, so no more than half of that goes
  at once.
- **The screen of a Linux desktop** (`bb_exec::desk`). No program has to be installed for
  the pictures or the mouse and keyboard: the worker speaks what the desktop offers itself,
  each protocol written out by hand (the programs link no C library, so neither libdbus nor
  libpipewire): the session bus (`dbus.rs`), PipeWire's native protocol (`pw.rs`), the
  Wayland wire format (`wl.rs`), the X protocol (`x11.rs`). GNOME on Wayland: Mutter's
  RemoteDesktop with a ScreenCast of the main monitor (`gnome.rs`), its pictures taken by a
  PipeWire node of the worker's own with one video input in shared memory, linked to
  Mutter's stream, and the steps sent as its `Notify*` calls; the sign for a shared screen
  shows in GNOME's top bar while the session lasts, and its "Stop" ends the view (no new
  session until the next one, also when it comes while the session starts). KDE on
  Wayland: KWin's `ScreenShot2` (`CaptureWorkspace`, or `CaptureArea` of all screens on
  Plasma 5.27) and `org_kde_kwin_fake_input` (`kde.rs`), allowed by a desktop file the
  worker writes for its own program (with `org_kde_kwin_keystate`, Caps Lock and Num Lock)
  (`~/.local/share/applications/buildbalancer-remote-<program>.desktop`, removed by
  `leave --purge`). Text on both goes by the keyboard layout the compositor gives every
  Wayland program (`wl_keyboard.keymap`, read by `xkb.rs`): KWin gets the key and the
  modifiers its type wants (Shift, AltGr; with Caps Lock and Num Lock as they are), GNOME
  the keysym the layout has; a character no layout has is refused before a key goes. X11:
  `GetImage` of the root window and XTEST in the layout in use, with the cookie of
  `$XAUTHORITY` sent only to an X server of the user's or root's (`x11.rs`); a character
  the layout has not goes on a spare keycode, changed under a grab of the server and kept
  until the session ends. One session at
  a time, held for a live view and ended with it (`screen::release`); a single picture makes
  one for itself. Other Wayland compositors (sway, Hyprland) have none of these: there the
  tools are used as before (`grim`, `ydotool`) -- and on GNOME or KDE while they give no
  session (retried after 5 s; not after a "Stop"), the reason said beside the tools'.
  `tools/desk-test.sh` tries all three in the CI against desktops that run without a screen
  (Xvfb, Mutter, KWin), with the worker's PATH empty, and a window (`xev`, `wev`) that tells
  what reached it; text goes through their clipboards both ways, a second worker on the same
  desktop being the other program.

## Built on JFLib

The programs are `#![no_std]` and use JFLib's crates for everything below them: `rt`
(runtime), `plat` (files, sockets, threads, processes, services), `netio` (HTTP/1.1 server
and client, TLS 1.3, X.509), `crypto` (X25519, XChaCha20-Poly1305, BLAKE3, Argon2id, HKDF),
`compress` (LZ4, zstd), `base` (INI, glob), `agent_core` / `agent_io` (JSON, stdio framing).
They depend on those crates directly at one exact version instead of the facade crate
`jflib`, which would compile the whole GUI stack for three headless programs. Only the
desktop app adds `jflib-ui` (an immediate-mode UI that draws itself; no toolkit of the
system is linked) and the style `jflib-style-netlab`. Its texts are German in the source
and English through `gui/locales/ui.tsv`, the way JFLib's own apps do it.

The files with `unsafe`, and no others:

| File | For |
| --- | --- |
| `crates/bb_exec/src/sys.rs` | the handful of system calls for processor affinity, priority, free memory and the process list that `plat` has no use for, and for the screen and its mouse and keyboard (Windows: kernel32, ntdll, user32 and gdi32; Linux: system calls and `/proc`; macOS: libSystem, CoreGraphics, CoreFoundation and ApplicationServices) |
| `crates/bb_exec/src/clip.rs` | the clipboard (Windows: user32 and kernel32; macOS: ApplicationServices) |
| `crates/bb_exec/src/pty.rs`, `console.rs` | the terminal: a pseudo terminal on the worker, and the console `bb shell` runs in |
| `crates/bb_exec/src/dir.rs` | a folder's listing with size and time in one go |
| `crates/bb_exec/src/desk/unix.rs` | the Linux system calls of the desktop's own ways (Unix sockets with descriptors passed along, `poll`, `mmap` of shared memory, eventfd) |
| `crates/bb_sync/src/place.rs` | holds a folder and gives a new file its name in one step, over another file only where that is asked for (Windows: kernel32 and ntdll; Linux: system calls; macOS: libSystem) |
