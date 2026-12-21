## README

(after "### Set from the main machine")

### Another name for a machine

A machine is called what its host name was when it was paired. The pencil beside its name on
the page "Machines" gives it a better one -- Enter takes it, Esc leaves it --, and so does

```sh
bb rename desktop-4k7q2 "Office PC"
```

The name counts on your main machine at once, also for a machine that is switched off, and
the machine shows the same one as soon as it hears of it. Jobs, their logs and outputs stay as
they are and show the new name. A script, or a task in `buildbalancer.ini`, that still uses the
old name is told: `no worker "desktop-4k7q2"; it is called "Office PC" now`.

A name has 1 to 60 characters and differs from the others in more than capital letters. A name
set on the machine itself (`bb-worker config --name`) counts there -- in its window and for its
jobs --, not on the main machine.

## ARCHITECTURE

(in "## A job", after the paragraph that ends with how the list of paired workers is changed)

**Names.** Everything that is kept or sent goes by a worker's id; its name is for people and
command lines. The name that counts on the main machine is the one in its `workers.json`
(`PairedWorker::name`). The pairing starts it with what the worker calls itself (its host name or
`--name`); `bb rename` and the app change it there, under the list's lock, and then send the
order `name.set` (`{"id", "name"}`, from 0.1.16 on) into the worker's inbox. The worker writes the
name into `worker.json`, so its window, its status and `BB_WORKER` in its jobs say the same, and
notes it in its log. It keeps its own name where its owner keeps the settings to itself
(`offer_locked`), and a worker before 0.1.16 is not told: the name then counts on the main
machine only. `bb-worker config --name` afterwards changes what the machine calls itself, and
nothing on the main machine; the next rename there sets both again. The last ten names stay in
`PairedWorker::before`, only to say what a machine is called now. A job's record keeps the name of
its day; what is shown comes from the list, by the id. The relay's own list of devices
(`bb-relay status`) keeps the name of the pairing. The rules for a name are in
`bb_core::names`.

## guide

A worker's name can change: `no worker "x"; it is called "y" now` means the same machine -- use
the new name (its "id" in bb workers --json never changes and works with -w, too).  bb rename
WORKER NEW-NAME gives one another name; only when your person asks for it.

## Tested

`tools/smoke.d/rename.sh`: the new name on the main machine, on the worker (`worker.json`, its log,
`BB_WORKER`) and on jobs of before; the old name's message from `bb run` and `bb clean`; names that
are refused; a worker that hears it when it is back; the owner's own name and the owner who keeps
the settings. `gui/tests/demo.uis`: the pencil, Enter, Esc, a name another machine has.

## Known limits

- The relay's own list (`bb-relay status` on the server) shows the name a machine was paired with.
- A worker before 0.1.16 keeps its old name in its own window; rename it once more after its update.
