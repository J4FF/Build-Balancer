# The shared queue, urgent jobs, and the projects' turns

## README

*(under "Working with it", after "What a job sees"; the row for `-w` in the table of options changes, too)*

Row for `-w NAME`: this worker; without it every worker that fits `--needs` is offered the job,
and the first with room for it runs it

New row `--urgent`: before every waiting job that is not urgent; it stops none that runs

### Who runs a job, and when

A job without `-w` waits at every worker that fits it, and the first one with room for it takes
it. So a job never waits behind one machine's queue while another stands idle:

```
$ bb status last
job j-7hn3v5xq2t: queued (waits for the first free of: laptop, tower)
```

As soon as a worker has it, that one's name stands there. Where several have room, the one
that already holds this project (and slot) comes first -- its build goes on from the last one
instead of starting cold --, then the one that gives the job more processors. The others give it
a head start of a few seconds and no more: nobody waits long for a machine that is busy.

`--no-sync` without `-w` runs where the project's files are: on the worker that has them, or will
have them once the job you sent before has run there.

On a worker, urgent jobs go first; then the projects take turns, so a project with one job does
not wait behind another one's hundred. Jobs of one project keep their order. A job that needs
more room than there is may be passed by smaller ones for two minutes; then room is kept for it.

```sh
bb run --urgent -- cargo test       # goes before the waiting jobs; stops none that runs
bb urgent JOB                       # the same for a job that waits already
```

`urgent = true` in a `[task.NAME]` does it for a task. What you start in the app is always
urgent: agents fill the queue, and you should not wait behind them. **Move ahead** on the page
**Jobs** moves one that waits.

Workers before 0.1.16 know none of this. Such a worker gets a job for itself, as before, when it
has room and none of the newer ones does, or less to do than each of them.

## ARCHITECTURE

*(after "What survives a restart")*

### A shared job

A job without a named worker is offered to every fitting worker that is online
(`cli/src/shared.rs`): the same `JobSpec`, with the candidates' ids in `shared`, sealed into the
inbox of each as the order `job.shared`. (Its files are sealed with the fleet's data key, so any
of them can fetch them.) A copy waits in the queue of each, as `offer.json` in the job's folder.

**Exactly one runs it.** A worker that has room for a shared job takes it at the relay first
(`bb_core::taken`): it stores a small note, "the worker X has job J", as a blob whose id follows
from the job's id, and reads that blob back. The relay keeps the content of a blob that is there,
looking and writing under one lock, and has done so since 0.1.0 -- so the first note stays, and
everyone who asks reads the same name:

| The note says | The worker |
| --- | --- |
| itself | runs the job, and tells the other candidates (`job.taken`, sealed with a key derived from the data key: workers share no pair key) |
| another one | drops its copy: no event, no error |
| nothing (the relay did not answer) | waits on and asks again: whether its note was written shows then |

A numbered message in a channel of the main machine would be atomic as well, but a worker may not
read that channel: after a lost answer it could not tell whether number 1 was its own. (That is no
rare case: the relay closes a kept connection after 30 seconds, and a POST is not repeated.) And
a channel that was removed counts from 1 again.

| What happens | Then |
| --- | --- |
| a worker ends before, while or right after it takes a job | the copy is on its disk; started again it asks, and runs the job or drops it |
| a worker ends for good after it took a job | the job is its own, like one sent with `-w`: `bb` shows its name, and `bb cancel` or a new job is up to the user |
| a worker comes back after days | it reads its inbox to the end before it starts a shared job, so it hears `job.taken` and `job.cancel` first; a job older than `SHARED_DAYS` (7) is not started at all, but ended with an error |
| `bb cancel` while nobody has it | the main machine takes the job itself: then no worker can. It writes the end into the job's channel under a key of its own, so everyone who follows the job sees it |
| the relay is away | nobody can take a job; what runs runs on |
| `bb` does not run | nothing depends on it |
| nobody ever has room | after 7 days one worker (or the main machine, when it looks) ends the job with an error |

The relay drops blobs only above its `--store-limit`, unused the longest first. Every worker asks
for the notes of the copies it still has twice a minute, which counts as use, and `job.taken`
lies in an inbox, which is never dropped: a worker that was away needs no note.

**Who comes first** is a head start each worker keeps to by itself (`JobSpec::head`,
`head_cold`): 4 seconds for one that does not hold the project and slot while another one does --
counted anew whenever it gets room --, up to 3 seconds for one that lends less of the processors
the job asks for, 0.2 seconds for each better one.

**`--no-sync`** goes to one worker. The main machine notes the last job of every project and slot
(`projects/<id>/last-<slot>`); where that one is still nobody's, it writes the note in the name
of the least busy candidate, and both go there, in their order.

### Whose turn it is

`worker/src/turns.rs`: urgent jobs, then the project whose last job started the longest ago, then
the order of arrival. Jobs of a slot never pass each other (an urgent one with files of its own
passes those that are not urgent; an urgent one without takes the jobs before it along). A job
that lacks room is passed by others for `PASS_MS` (2 minutes) from the first one on, an urgent
one not at all; then nothing behind it starts until it has. A job whose workspace is in use, or
that would not fit if everything else ended, keeps nothing free. Light jobs hold nothing and
start past all of them.

A status names 200 waiting jobs at most (`queued_more`: how many there are besides): the relay
takes 256 KiB, and shared copies wait at every worker.

*(In the table of what a job's folder holds: `offer.json` -- when a copy of a shared job arrives
-- it is nobody's yet; `spec.json` is written when this worker has it.)*

*(In "Keys": the data key also gives the key of the notes and of `job.taken`.)*

## guide

*(replaces the lines under "(no -w)")*

  (no -w)               every worker that fits --needs is offered the job; the first with room
                        for it runs it (one that holds the project's files already goes first).
                        Better than naming one, unless you need that machine: a job sent with -w
                        waits there even when another one is idle.  Until a worker has it,
                        \"worker\" is \"\" and \"waits_for\" names the candidates.

*(after "Light jobs")*

Order.  On a worker the projects take turns, and jobs of one project keep their order.  --urgent
goes before every waiting job that is not urgent, bb urgent JOB moves one that waits.  Use both
only when a person is waiting for that result: everybody's jobs share the queue.

--no-sync without -w runs where the project's files (this slot) are: after bb run -d ..., a
bb run --no-sync ... follows that job to its worker.

## Tested

`tools/smoke.d/queue.sh` checks sharing, cancelling, a killed worker, `--no-sync`, urgent jobs and
the turns (`BB_SMOKE_JOBS=300`: a stress test). **It has not run to its end yet**: the machine it
was written on was too busy (see the report). Drop this paragraph's second half once it has.

By hand, with a relay and three workers of 4, 2 and 1 processors on one Windows machine:

- idle and busy fleet: the strongest free worker takes a job; one that holds the slot goes before
  a stronger one that does not; when it is busy, another one starts after the head start
- a job cancelled while nobody has it; while one of its workers is off (that one comes back and
  drops its copy); a worker killed after it took a job (its job runs on or is reported, once)
- the relay away while a job waits: it starts when the relay is back
- every fifth answer of the relay cut off: 20 jobs, none ran twice, no copy left behind (one ended
  with an error, because its files could not be fetched)
- `--no-sync` behind a job that still waits, urgent ones in the same slot, turns of three projects,
  a job of 4 processors among a steady stream of small ones (it was passed for two minutes, then
  started as soon as there was room)
- copies older than seven days: one worker ends the job with an error, none starts it
- a real 0.1.15 worker in the fleet, and the `bb` of 0.1.15 with new workers
- the app, headless, against a real relay: the Jobs page, "Vorziehen", a job started from it

## Known limits

- A worker that takes a shared job and is then switched off for good keeps it: no other worker
  runs it (it may have started). `bb jobs` shows the worker's name; cancel it and run it again.
- Who comes first is decided by what the workers lend and hold, not by how long the project's
  jobs took on each of them before.
- A worker that is offline when a job is sent is not offered it.
- Jobs of one slot keep their order on a worker. One that brings its own files may run on another
  worker at the same time, as before: only `--no-sync` ties it to the one before it.
- Whose turn it is starts anew when a worker is restarted.
- The notes about who has a job are small blobs at the relay and go when it makes room
  (`--store-limit`), one file each.
- A relay that is not honest could drop a note, and a shared job could then run twice. It can read
  or change nothing.
