# terminal: what belongs into the documents

## README

(a section of its own after "### Remote control", before "### Files to a machine and back";
"The desktop app" may name **Terminal** beside **Remote control**)

### A terminal

**Terminal ...** in a machine's card opens a command line there in a window of its own -- also
on a server without a screen. It is a real terminal: `top`, `nano`, `vim`, `less` and `apt`
work in it, with colours, the mouse and the window's size. The mouse marks text (a double click
a word; hold Shift where a program takes the mouse), **Ctrl+Shift+C** copies and
**Ctrl+Shift+V** pastes, the wheel looks at what went up, Ctrl + wheel changes the size of the
text. Closing the window ends the terminal, and everything that was started in it.

```sh
bb shell tower                                # this terminal is the machine's; exit, or Enter ~ . leaves
echo uptime | bb shell tower                  # commands from a pipe: their output, the shell's exit code
```

**It is off until the machine's owner allows it there**: a job is held to its folders, a
terminal may do all the user may as whom the worker runs. The switch "... may open a terminal
here" on the page **This machine**, or

```sh
bb-worker config --terminal yes               # on the machine itself; --terminal no ends open ones, too
```

The main machine cannot switch it on. The machine notes each terminal in its log with its start
and its end, never what is typed or shown; the relay sees neither. The shell is the user's own
(Windows: PowerShell; needs Windows 10 version 1809 or later). A worker that runs as a service
has the rights of the service's user, root only where the worker itself runs as root. A machine
whose main machine went quiet ends the terminal by itself after 45 seconds, and an update of the
worker waits while a terminal is in use. A machine before 0.1.16 has none.

(under "## Security", to "Who trusts whom")

A terminal (`bb shell`) is held to nothing but the worker's user, which is why each machine's
owner has to allow it there first.

## ARCHITECTURE

(after "A fluid live view", as an entry of the same list)

- **A terminal** (`worker/src/shell.rs`, `bb_exec::pty`; main machine: `bb_main::shell`,
  `bb_exec::console`, `cli/src/terminal.rs`, the app's `term.rs` and `vt.rs`; what travels:
  `bb_core::shell`). The order `shell` (`ShellOrder`) names a session, one of eight numbers of
  the main machine's terminals on that worker (it holds the lock of a file for each), and with
  `open` -- its first order only -- starts the user's login shell: on a pseudo terminal (ConPTY;
  `/dev/ptmx`; `posix_openpt`), or on pipes for a list of commands. The answers (`ShellOut` and
  the bytes behind it) go into the main machine's channel `<main>/shell/<worker>/<n>/in`; "/in"
  because the relay drops from such channels what was read. Typed and written bytes are two
  streams, each message says at which place of its stream it begins: one that comes twice (its
  answer got lost) changes nothing, a gap ends the session instead of leaving a hole. What is
  typed counts only with the `run` the worker drew for that shell, so an order read again after
  a restart types nothing. The worker has 256 KiB on their way at most beyond what the main
  machine has taken (`seen`) and holds as much again; then the shell waits, as for a slow screen.
  Typed bytes go the other way with 64 KiB. After a Ctrl+C the worker reads on for three seconds
  whatever comes: a Windows console whose output is stuck hears no key. Three threads a session
  (send, read, write), so neither a shell that reads nothing nor a slow relay holds up the
  worker's inbox. It ends with the shell, with `stop`, 45 s after the last order (each side says
  something every 8 s), when `Config::terminal` is switched off and with the worker. On Windows
  a job object ends what was started in it; on Linux and macOS the shell leads a session of its
  own, whose processes get SIGHUP and, half a second later, SIGKILL -- Linux also those that left
  the session, known by a variable all of them inherit (`BUILD_BALANCER_TERMINAL`).
  `Config::terminal` is off by default, told in the status (`terminal`), and no order changes it.
- **The app's screen of a terminal** (`gui/src/vt.rs`) is a model of its own, fed with bytes and
  asked for lines: JFLib's `ui.terminal` knows no cursor addressing. It leaves out on purpose
  what would give a program there a hold on this machine: setting the clipboard (OSC 52),
  reading back the title. A pasted text loses its control characters, so it cannot end the
  bracketed paste itself.

(under "## Limits on a worker" or where `unsafe` is counted: `bb_exec` has two more files with
`unsafe`, `pty.rs` and `console.rs`)

## guide

(after the lines about bb input)

bb shell NAME runs commands from its standard input in the login shell of that machine's user:
echo uptime | bb shell NAME -- their output comes back, the exit code is the shell's.  It is
held to no folder and no limit, so use it only when your person asks for something on that
machine itself; builds and tests belong into bb run.  Where its owner did not allow it
(\"terminal\": false in bb workers --json) it is refused.

## Tested

- `tools/smoke.d/terminal.sh` (CI: Windows, Linux, macOS): off by default and who can allow it,
  commands from a pipe with their exit code, 200000 lines complete and in order, a person at a
  pseudo terminal (played by `terminal.py`, which needs a Python): a command, the size, Ctrl+C,
  the exit code, Enter ~ ., a program in the background that ends with the terminal, the
  worker's log.
- The app, `gui/tests/demo.uis`: the button (and the machine that allows none), the window,
  typing, marking, copying, pasting.

## Known limits

- Windows has no such terminal before Windows 10 version 1809; commands from a pipe work there.
- `bb shell` in a terminal without a Windows console behind it (mintty, as Git Bash has it when
  its pseudo consoles are switched off) counts as a pipe: no prompt, line by line.
- A narrower window cuts the lines the app's terminal shows, it does not wrap them anew.
- One terminal per machine in the app (as many as eight with `bb shell` beside it).
- macOS: a program that left the session *and* its parent (a daemon) goes on when the terminal
  ends. Linux finds such programs by a variable they inherit.
- A worker that is killed (not stopped) on Linux or macOS leaves programs of the terminal that
  ignore the hangup; on Windows the job object ends them with it.
- Nothing starts a terminal again after the relay was away for more than 45 seconds.
