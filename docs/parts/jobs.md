## README

(after "## Working with it": the line `bb jobs / status JOB ...` of the code block, then this
paragraph below the options)

```sh
bb jobs --state open / --project NAME / -n 50   # the job list, only what you look for
```

Finished jobs go by themselves after 30 days, their output with them: `bb jobs --keep-days 14`
(or the settings of the app) says otherwise, 0 keeps them all. A job that has not ended, or whose
files still wait at the relay to be fetched, stays.

## ARCHITECTURE

(to the main machine's files)

- `jobs/<id>.json`, `.log`: a job's record and output. `<id>.lock` is held by whoever reads the
  job's channel or fetches its outputs; its file goes with the job's end.
- `jobs.cache`: what the records said when they were last read, one line per job behind the
  record's size and time. A list reads the folder once (on Windows the listing itself holds size
  and time, `bb_exec::dir`) and opens only records that are not in the cache as they are now. The
  records stay the truth: who writes one knows nothing of the cache, so older versions and any
  number of programs can write at once. A record younger than 3 s is not cached: written again
  within a tick of the clock it could keep size and time. The first line holds the
  format's number and a sum over the rest; whatever does not match is made anew. A line keeps the
  members its writer does not know, so programs of two versions share the file.
- `jobs.json`: after how many days finished jobs go, and when all were looked at last. `jobs.lock`
  is held meanwhile. `records::tidy` runs after the answer of `bb run`, `task`, `sync`, `wait` and
  `jobs`, in `bb mcp` and in the app: once a day it goes through all jobs, about a tenth of a second
  at a time; what is left is the next command's. The age is the time the record was last written on
  this machine. It takes the job's lock and reads the record once more before anything is removed;
  the record goes last, so a job whose output is in use is there tomorrow.

What is read has limits (`j::big`), what is written has none: a document that is cut off is no
document. A record that will be read again is written with `j::file_text`, which refuses what
`j::load` would not take.

## guide

Jobs.  bb jobs --json shows the newest 20 (`more`: how many older ones there are); -n COUNT or --all,
  --project NAME, --state failed (or open: every job that has not ended) choose others.
  Finished jobs and their logs go after 30 days (bb jobs --keep-days N, 0: never).

## Tested

On Windows 11 with made-up jobs, 12,000 finished and 3 running (dev build; the machine was busy with
other builds, so both columns are the shortest of several runs, one after the other):

| | before | now |
|---|---|---|
| the program starts (`--version`) | 36 ms | 36 ms |
| `bb jobs` | 2.2 s | 0.38 s |
| `bb status last` | 2.6 s | 0.16 s |
| `bb status` with the start of an id | 2.7 s | 0.09 s |
| `bb jobs --all` | 2.2 s | 0.53 s |
| `bb jobs --all --json` | an empty line, exit code 0 | 0.64 s, 9.8 MB |

- The first list without a cache: 8.9 s, once.
- The same with the final build on a busier machine, where the bare start took 237 ms at best:
  `bb jobs` 0.44 s, `last` 0.17 s, `--all --json` 0.71 s; before, `bb jobs` 3.6 s, `last` 6.7 s.
- `bb forget --done` with 12,000 jobs: 61 s, before 74 s. Deleting the files takes nearly all of it.
- 40 s of lists while other processes wrote records without a pause: no list was behind or lost a job.
- Old jobs: of 2,889 jobs the 1,867 old finished ones went, over 78 commands; 982 young and 40 open ones
  stayed. A job whose lock
  another program held stayed, so did one whose log could not be deleted, one with outputs not
  fetched, and one whose worker's clock said it ended today. Who was reading a log read it to its end.
- The app: the setting in the demo script, and without --demo on a main machine made for the test.
- `tools/smoke.sh`: all 128 checks, those of `tools/smoke.d/jobs.sh` among them.
- Linux and macOS: compiled, not run here. Their listing asks for size and time per file.

## Known limits

- The first list after the update opens every record once: seconds with thousands of jobs. So does
  the first one after `jobs.cache` was removed or damaged.
- Jobs whose outputs were never fetched, and never said to be unwanted (`--no-fetch`), stay for good:
  `bb fetch`, `bb forget JOB` or `bb forget --done` end that.
- The age is this machine's clock. Set far into the future, it makes finished jobs look old.
- A large backlog goes over many commands, about a tenth of a second each, not all at once.
- `bb forget --done` asks nobody: it also drops finished jobs whose outputs were not fetched, as before.
