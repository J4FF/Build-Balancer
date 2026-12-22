# notify: the symbol in the notification area, and what is told

## README

(A new section `### It tells you` after "### Lending by itself", before "### Nothing is left
behind"; and the known limit "there is no tray icon yet" goes, see the end of this part.)

### It tells you

Switch on **Keep running in the background and notify me** in the app's settings, and Build
Balancer goes on without its window on your main machine: a symbol in the notification area,
and a message when

- **a job ended** -- those you started in the app, and those sent with `bb run --notify` or
  `bb task --notify`. (An agent sends hundreds of jobs a day; you may choose *all failed ones,
  too*, or *all*.) Many that end shortly after one another become one message: "12 jobs done, 2
  failed".
- **a machine is gone** for longer than ten minutes, and when it is back.
- **the room on a machine** is nearly full: what it lends for projects, or its drive.

A click on a message opens the app at that job. While you look at a job in the window there is
no message about it.

The symbol's menu says what goes on right now, opens the window, mutes the messages and ends the
app. A machine that lends shows the symbol, too: there it pauses lending and goes on with it --
at once, or when the running jobs are done. Its owner gets no messages about your jobs.

**On your phone, too:** enter the address of an [ntfy](https://ntfy.sh) topic or of a Discord
webhook in the settings, or with

```
bb notify --url https://ntfy.sh/a-topic-nobody-guesses
bb notify --test          send a message now
bb notify --off           forget the address
bb notify                 what is told, and where
```

These messages leave your machines. They hold the project, the task's name or the job's number,
the machine's name and how it ended -- never the command, its output, paths, environment
variables, the relay's address or keys. The address itself is a secret: whoever has it can read
along. It is kept like your keys, and `bb` does not print it.

(In "Known limits and plans" the item "The app lends in the background from the login on, but
there is no tray icon yet ..." becomes:)

- The app lends from the login on. Use the service for machines that should help before anyone
  logs in. A desktop without a notification area (GNOME without an extension) shows no symbol;
  everything else works as elsewhere.

## ARCHITECTURE

(After the paragraph about `BuildBalancer --background` in "The parts".)

**The symbol and what is told.** `BuildBalancer --background` (`gui/src/background.rs`) is the
one process of a person that goes on without a window. It lends where `app.ini` and `worker.json`
say so (the engine has a thread of its own there), and on a main machine whose `notify.json`
says `background` it watches (`gui/src/watch.rs`, another thread). The symbol belongs to its
main thread and never to the window's process, so there is one: whoever holds
`background.lock` in the config folder is the one, a second start ends. The window only starts
the process where it is wanted and `background.lock` is free. It follows the files every two
seconds and ends when neither is wanted any more.

Its menu writes what the window's switches write: `[worker] lend=0` with `paused=1` (the symbol
stays, to go on with it), `muted` in `notify.json`. "When the running jobs are done" is
`engine::drain`: the engine starts nothing new and ends with its last job. "Quit" leaves
`quit.request` for a window that is open. A click starts the program again with `--open PAGE`;
a window that is open gets these words (`AF_SINGLE_INSTANCE`, `UIC_OPEN`).

| File in the config folder | |
| --- | --- |
| `notify.json` | the settings and the phone's address; only its owner may read it, like `main.json` |
| `notify-state.json` | what was told: open jobs, ended ones (the newest 400), machines gone, places full |
| `window.json` | which job the window shows while it has the keyboard; older than half a minute it says nothing |

*Jobs.* The watcher looks at the job folder's time and at the records of jobs that have not
ended -- not at all records. A `bb` that follows a job writes the end into its record. Only when
a job's worker does not list it any more at two looks at the fleet and the record still says
nothing does the watcher read the job's events itself (`jobs::pump`, under the job's lock, and
not waiting for it). `JobRec.notify` marks the jobs somebody asked for (the app's own, `bb run
--notify`, `bb task --notify`, `notify` of the MCP tools). It stays on the main machine: no
worker and no relay is told, so nothing here needs a newer version of them.

A job of the shared queue that no machine has taken yet has no worker in its record: it is waited
for, and a message about one that ended that way names no machine.

*The fleet* is asked for every 10 seconds while such a job is open and once a minute otherwise
(the app's window asks every few seconds). A machine is gone after ten minutes without a word
seen by this process; when the watcher itself was cut off (sleep, relay away) the time starts anew.
What ended more than ten minutes before the start is not told.

*The phone.* A thread of its own sends one message after the other: 5 seconds to connect, 8 for
the answer, three tries within 20 seconds, then the message is dropped and the reason is shown
in the settings. ntfy gets the text with a `Title` header (RFC 2047 where it is not ASCII),
Discord `{"content": ...}` with `allowed_mentions` empty, so a project's name calls nobody. An
address outside one's own network has to be https. No error or log line holds the address.

For tests: `jfgui_TRAY_DRYRUN=1` or `--tray-dry-run` (which a window run from a script passes
on) prints the symbol and the messages instead of showing them, and lines in `tray.click`
(`menu 5`, `note 1`, `symbol`) are clicks; `BB_NOTIFY_STEP_SECS` and `BB_NOTIFY_GONE_SECS`
shorten the times.

## guide

(For `cli/src/guide.rs`, beside `bb run -d`.)

```
bb run --notify, bb task --notify: the person is told (on their screen, and on their phone if
they set that up) when this job ended. For a job they wait for -- a long build, the release --
not for every one. Needs their switch in the app; bb says so when nobody would be told.
bb notify shows what is told and where; the phone's address is a secret, do not ask for it.
```

## Tested

(For the README's "What is tested".)

- What is told, `tools/smoke.d/notify.sh`: with the switch off nothing stays in the background;
  with it on a job sent with `--notify` is told when it ended though no `bb` waits for it, one
  that failed says its exit code, others are not told, none twice, also not after a restart of
  the app, and none while the window shows that job; a click opens the app at the job; the
  menu mutes and ends it; a second start ends. The phone is a small web server of the test
  (`tools/hook.py`): text with a title for ntfy, JSON for Discord, neither the command nor its
  output, and the address in no output, no log and no `--json`.
- `gui/tests/demo.uis`: the card in the settings.

By hand on Windows, headless, with a relay, a main machine and a worker of the test: many
jobs at once, a worker that was killed (gone, and back), a full place, a phone service that
answers 503 first, the app as main machine and worker in one (one symbol; pause at once, pause
after the running job, go on, quit after the running job), a window that starts the process and
takes the word "quit", no login entry with folders of its own, no process left. With 12,000
records in the job folder the process took 1.6 s of processor time in its first 209 s, the first
look at them included, and 13 MB of memory.

## Known limits

- The real symbol, its menu, real messages and a click on one have not been looked at on any
  desktop yet: the tests print them. Nor has a message gone to the real ntfy.sh or Discord. On
  Linux and macOS the code is only compiled so far.
- macOS shows messages only for the app bundle (a program without one gets none); the symbol
  sits in the menu bar, and the process gives its Dock icon back (`bb_exec::sys::no_dock_icon`).
- A click on a message that Windows moved into its notification centre may do nothing: JFLib
  tells of clicks on messages of a running process only.
- A machine is told of as gone about eleven minutes after its last word: the relay counts it as
  online for the first minute.
