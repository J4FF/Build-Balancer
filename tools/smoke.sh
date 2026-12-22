#!/bin/sh
# A whole fleet on one machine, end to end: relay, main machine, one worker, a few jobs.
# Run it after a build to see that the three programs still work together.
#
#   tools/smoke.sh [FOLDER WITH THE PROGRAMS]      default: dist/<this system>
#   BB_SMOKE_ONLY="NAME .." tools/smoke.sh ..      a fleet, and only these parts of tools/smoke.d
#   BB_SMOKE_SKIP="NAME .." tools/smoke.sh ..      everything but these parts (all: none of them)
#
# Works on Linux, on macOS and in Git Bash on Windows.  Everything it makes lies in one
# temporary folder; it ends the relay and the worker it started.
set -u
root=$(cd "$(dirname "$0")/.." && pwd)
case "$(uname -s)" in
MINGW* | MSYS* | CYGWIN*) sys=windows-x86_64 ext=.exe win=1 ;;
Darwin) sys=macos-$(uname -m | sed 's/arm64/aarch64/') ext="" win=0 ;;
*) sys=linux-$(uname -m) ext="" win=0 ;;
esac
bin=${1:-$root/dist/$sys}
# absolute: the test changes into its project folder further down
bin=$(cd "$bin" 2>/dev/null && pwd) || {
    echo "no folder with the programs: ${1:-$root/dist/$sys} (build first, or name the folder)"
    exit 2
}
export MSYS_NO_PATHCONV=1
port=${BB_SMOKE_PORT:-7791}
work=$(mktemp -d) || exit 1
[ -n "$work" ] && [ -d "$work" ] || {
    echo "no temporary folder could be made"
    exit 1
}
[ "$win" = 1 ] && work=$(cygpath -m "$work")
export BB_CONFIG="$work/main"
bb="$bin/bb$ext"
fails=0
relay_pid="" relay_winpid="" worker_pid="" worker_winpid=""

stop() { # pid, Windows pid: end a program at once
    [ -n "$1" ] && kill -9 "$1" 2>/dev/null
    # (taskkill's options need the path conversion this script turns off for the programs)
    [ "$win" = 1 ] && [ -n "$2" ] && (unset MSYS_NO_PATHCONV && taskkill //F //PID "$2" >/dev/null 2>&1)
    return 0
}
cleanup() {
    stop "$relay_pid" "$relay_winpid"
    stop "$worker_pid" "$worker_winpid"
    rm -rf "$work"
}
trap cleanup EXIT
check() { # description, expected, got
    if [ "$2" = "$3" ]; then echo "ok    $1"; else
        echo "FAIL  $1: expected \"$2\", got \"$3\""
        fails=$((fails + 1))
    fi
}
winpid() { [ "$win" = 1 ] && cat "/proc/$1/winpid" 2>/dev/null; }
# Wait until a command prints something (at most SECONDS) -> what it printed.  The programs
# need a moment to start, and how long depends on the machine: nothing is read on a guess.
wait_for() { # seconds, command...
    # by the clock: on a busy machine every look takes its time, too
    end=$(($(date +%s) + $1))
    shift
    while :; do
        got=$("$@" 2>/dev/null)
        if [ -n "$got" ]; then
            printf '%s' "$got"
            return 0
        fi
        [ "$(date +%s)" -ge "$end" ] && return 1
        sleep 0.2
    done
}
job_of() { grep '"job"' | sed 's/.*: "\(.*\)".*/\1/'; }
die() { # what is missing, the log that may say why
    echo "FAIL  $1"
    [ -f "$2" ] && sed 's/^/      | /' "$2"
    exit 1
}
setup_key() { grep "bb setup" "$work/relay.out" 2>/dev/null | awk '{print $4}'; }
pair_code() { grep "bb-worker join" "$work/pair.out" 2>/dev/null | awk '{print $4}'; }
online() { "$bb" workers --json | grep '"online": true'; }
state_of() { "$bb" status "$1" --json | grep '"state"' | sed 's/.*: "\(.*\)".*/\1/'; }
in_state() { [ "$(state_of "$1")" = "$2" ] && echo yes; }
# (the projects kept in a place: not the tools' cache, c-tools, which every job there uses)
kept() { ls "$work/worker/ws" 2>/dev/null | grep -vx c-tools | wc -l | tr -d ' '; }
nothing_kept() { [ "$(kept)" = 0 ] && echo yes; }
start_worker() {
    if [ "$win" = 1 ]; then
        "$bin/bb-worker$ext" run --data "$work/worker" >>"$work/worker.out" 2>&1 &
    else
        # it ignores SIGTERM and SIGHUP, as a worker in the macOS app or under nohup does: its
        # jobs must not (sh hands what it ignores on to what it execs)
        sh -c 'trap "" TERM HUP; exec "$0" "$@"' "$bin/bb-worker" run --data "$work/worker" >>"$work/worker.out" 2>&1 &
    fi
    worker_pid=$!
    wait_for 30 online >/dev/null || die "the worker did not come online" "$work/worker.out"
    worker_winpid=$(winpid "$worker_pid")
}

start_relay() {
    "$bin/bb-relay$ext" --listen "127.0.0.1:$port" --data "$work/relay" >"$work/relay.out" 2>&1 &
    relay_pid=$!
    key=$(wait_for 20 setup_key) || die "the relay printed no setup key" "$work/relay.out"
    relay_winpid=$(winpid "$relay_pid")
}
start_relay
# the line someone copied must still work after the relay was restarted (a closed terminal, a
# service installed in between)
first_key=$key
exec 3>&2 2>/dev/null
stop "$relay_pid" "$relay_winpid"
wait "$relay_pid"
exec 2>&3 3>&-
start_relay
check "the setup key survives a restart of the relay" "$first_key" "$key"
check "bb-relay status shows the setup line again" 1 "$("$bin/bb-relay$ext" status --data "$work/relay" | grep -c "bb setup .* $key")"
# a key is random text: one that begins with "-" is still the key, not an option of bb
# (64 letters, as a real key has; this one names no certificate, which is what bb then says)
dash_key=$(printf '%s%063d' - 0 | tr 0 A)
check "a setup key that begins with a dash is taken as the key" 1 "$("$bb" setup "127.0.0.1:$port" "$dash_key" --config "$work/nobody" 2>&1 | grep -v "unknown option" | grep -c "fingerprint")"
"$bb" setup "127.0.0.1:$port" "$key" --name smoke-main >/dev/null
check "setup" 0 $?
check "a used setup key is not shown any more" 0 "$("$bin/bb-relay$ext" status --data "$work/relay" | grep -c "bb setup .* $key")"

"$bb" pair >"$work/pair.out" 2>&1 &
pair_pid=$!
code=$(wait_for 20 pair_code) || die "bb pair printed no code" "$work/pair.out"
# join pairs and goes on lending: a machine that joined is there without another command
"$bin/bb-worker$ext" join "127.0.0.1:$port" "$code" --data "$work/worker" --name smoke-worker --cpu 2 --ram 2G --disk 1G --priority normal >"$work/worker.out" 2>&1 &
worker_pid=$!
wait "$pair_pid" 2>/dev/null
check "pairing" 0 $?
wait_for 30 online >/dev/null || die "the worker did not come online after joining" "$work/worker.out"
worker_winpid=$(winpid "$worker_pid")
check "the machine lends right after joining" 1 "$(online | grep -c .)"

mkdir -p "$work/proj/src" "$work/proj/ignored"
cd "$work/proj" || exit 1
printf 'ignored/\n' >.gitignore
echo "hello" >src/in.txt
echo "no" >ignored/x.txt
"$bb" init --name smoke >/dev/null

if [ "$win" = 1 ]; then
    script='if exist ignored (echo ignored-was-sent) else (type src\in.txt > out.txt)'
    slow='ping -n 30 127.0.0.1 >nul'
else
    script='if [ -e ignored ]; then echo ignored-was-sent; else cat src/in.txt > out.txt; fi'
    slow='sleep 30'
fi
join_as() { # name, more options: pair another worker, in "$work/NAME"
    "$bb" pair >"$work/pair-$1.out" 2>&1 &
    pairing=$!
    code=$(wait_for 20 sed -n 's/.*bb-worker join [^ ]* \([^ ]*\).*/\1/p' "$work/pair-$1.out") || die "bb pair printed no code" "$work/pair-$1.out"
    "$bin/bb-worker$ext" join "127.0.0.1:$port" "$code" --data "$work/$1" --name "$1" --cpu 1 --ram 1G --disk 1G --priority normal --no-run >"$work/$1.out" 2>&1
    wait "$pairing" 2>/dev/null
}
# The parts in tools/smoke.d: checks of one feature each, read into this script (so they have its
# functions and this fleet: smoke-main, one worker smoke-worker, the project in "$work/proj").
# A part leaves the fleet as it found it.
parts() { # names, or nothing for all of them
    [ $# = 0 ] && set -- $(ls "$root/tools/smoke.d" 2>/dev/null | sed -n 's/\.sh$//p')
    for part in "$@"; do
        case " ${BB_SMOKE_SKIP:-} " in *" $part "* | *" all "*) continue ;; esac
        [ -f "$root/tools/smoke.d/$part.sh" ] || die "there is no tools/smoke.d/$part.sh" /dev/null
        cd "$work/proj" || exit 1
        . "$root/tools/smoke.d/$part.sh"
    done
    cd "$work/proj" || exit 1
}
finish() { # says how it went, and ends the test
    echo
    if [ "$fails" = 0 ]; then
        echo "all checks passed"
    else
        echo "$fails check(s) failed"
        echo "--- worker.log"
        tail -n 300 "$work/worker/logs/worker.log"
    fi
    exit "$fails"
}
if [ -n "${BB_SMOKE_ONLY:-}" ]; then
    # shellcheck disable=SC2086
    parts $BB_SMOKE_ONLY
    finish
fi

"$bb" run -q --out out.txt --sh "$script"
check "job runs" 0 $?
check "output came back" "hello" "$(tr -d '\r' <out.txt 2>/dev/null)"

"$bb" run -q --sh "exit 7" 2>/dev/null
check "exit code passes through" 7 $?

echo "changed" >src/in.txt
rm -f out.txt
"$bb" run -q --out out.txt --sh "$script"
check "changed file arrives" "changed" "$(tr -d '\r' <out.txt 2>/dev/null)"

"$bb" run -q -- no-such-program-here 2>/dev/null
check "missing program is an error" 1 $?

# a job writes into its own folders only -- its workspace, its temporary folder, the tools' cache
# -- and not into the home folder or anywhere else (Linux: Landlock, macOS: the sandbox).  A
# machine that cannot hold a job to its folders says "quota" (Windows: Git Bash's programs do not
# run at the one level that could); its jobs' temporary folder is in the workspace all the same.
held=$("$bb" workers --json | grep -A3 '"limits_held_by"' | grep '"disk"' | sed 's/.*: "\(.*\)".*/\1/')
if [ "$win" = 1 ]; then
    check "a job's temporary folder lies in its worker's folders" 1 "$("$bb" run -q --no-sync --sh 'echo %TEMP%' 2>/dev/null | grep -c "tmp.j-")"
elif [ -n "$held" ] && [ "$held" != quota ]; then
    outside="$HOME/bb-smoke-outside-$$"
    "$bb" run -q --no-sync --sh "echo x > '$outside'" >"$work/outside.out" 2>&1
    check "a job cannot write outside its folders ($held): it fails" 1 "$([ $? -ne 0 ] && echo 1 || echo 0)"
    check "... and the file is not there" no "$([ -e "$outside" ] && echo yes || echo no)"
    rm -f "$outside" 2>/dev/null
    check "... and the job is told where it may write" 1 "$(grep -c "may write only into its own folders" "$work/outside.out")"
    check "... but it writes into its workspace and its temporary folder" x "$("$bb" run -q --no-sync --sh 'echo x > inside.txt && echo y > "$TMPDIR/t" && cat inside.txt' 2>/dev/null | tr -d '\r ')"
else
    echo "(skipped: this machine cannot hold a job to its folders: \"$held\")"
fi

job=$("$bb" run -d --json --sh "$script" | grep '"job"' | sed 's/.*: "\(.*\)".*/\1/')
"$bb" wait "$job" >/dev/null
check "detached job, wait" 0 $?
check "job state as JSON" done "$(state_of "$job")"
# a detached job keeps what bb run said of its outputs: --no-fetch leaves them at the relay,
# --to writes them elsewhere -- also when bb wait fetches them later
rm -f out.txt
job=$("$bb" run -d --json --out out.txt --no-fetch --sh "$script" | grep '"job"' | sed 's/.*: "\(.*\)".*/\1/')
"$bb" wait "$job" --timeout 2m >/dev/null 2>&1
check "bb wait leaves the outputs of a job sent with --no-fetch at the relay" no "$([ -f out.txt ] && echo yes || echo no)"
job=$("$bb" run -d --json --out out.txt --to "$work/elsewhere" --sh "$script" | grep '"job"' | sed 's/.*: "\(.*\)".*/\1/')
"$bb" wait "$job" --timeout 2m >/dev/null 2>&1
check "... and writes those of a job sent with --to DIR there" changed "$(tr -d '\r' <"$work/elsewhere/out.txt" 2>/dev/null)"
check "... and not into the project" no "$([ -f out.txt ] && echo yes || echo no)"

# nothing stays behind: the main machine has the project removed, then the worker's owner does
check "the project is kept for the next job" 1 "$(kept)"
# (right after a job's end, which is told before its worker has measured what the job left:
# with many files that takes a moment, and the order comes in the middle of it)
if [ "$win" = 1 ]; then
    many='mkdir many && (for /L %%i in (1,1,700) do @type nul >many\%%i)'
else
    many='mkdir many && cd many && n=0 && while [ $n -lt 700 ]; do : >$n; n=$((n + 1)); done'
fi
"$bb" run -q --no-sync --sh "$many && echo filled" >"$work/many.out" 2>&1
check "a job that leaves many files" "0 1" "$? $(grep -c filled "$work/many.out")"
"$bb" clean --all >/dev/null
check "bb clean" 0 $?
check "removed on the main machine's word" yes "$(wait_for 20 nothing_kept)"
"$bb" run -q --sh "$script"
check "the project comes back with a job" 1 "$(kept)"
"$bin/bb-worker$ext" clean --all --data "$work/worker" >/dev/null
check "bb-worker clean (through the running worker)" 0 $?
check "removed on the worker" 0 "$(kept)"

# a worker that dies: the job that ran runs on in its host and the next worker takes it over,
# the one that waited runs after the restart
ran=$("$bb" run -d --json --sh "$slow" | grep '"job"' | sed 's/.*: "\(.*\)".*/\1/')
wait_for 30 in_state "$ran" running >/dev/null
waited=$("$bb" run -d --json --sh "$script" | grep '"job"' | sed 's/.*: "\(.*\)".*/\1/')
check "a second job waits its turn" yes "$(wait_for 30 in_state "$waited" queued)"
exec 3>&2 2>/dev/null # (the shell's own note that a program was killed is not a finding)
stop "$worker_pid" "$worker_winpid"
wait "$worker_pid"
exec 2>&3 3>&-
start_worker
"$bb" wait "$waited" >/dev/null
check "the job that waited runs after a restart" 0 $?
check "the job that ran when the worker died ran on, and its end is told" done "$(state_of "$ran")"
check "... by the worker that took it over" 1 "$(grep -c "$ran taken over" "$work/worker/logs/worker.log")"
if [ "$win" != 1 ] && command -v python3 >/dev/null 2>&1; then
    term=$("$bb" run -q --no-sync -- python3 -c "import signal; print(int(signal.getsignal(signal.SIGTERM)))" 2>/dev/null | tr -d '\r ')
    check "a job's SIGTERM is at its default, though the worker ignores it" 0 "$term"
fi

# what a job takes of the lent memory shows, also when it asked for none (python: a program that
# takes 600 MB and holds it; the check is passed over where there is no python -- one that
# runs: on Windows "python3" can be the store's stand-in, which only tells where to get it)
py=""
for p in python3 python; do
    if "$p" -c "" >/dev/null 2>&1; then
        py=$p
        break
    fi
done
if [ -n "$py" ]; then
    held() { "$bb" workers --json | grep '"held"' | head -1 | sed 's/[^0-9]//g'; }
    holds() { [ "$(held)" -ge 400000000 ] 2>/dev/null && echo yes; }
    hog=$("$bb" run -d --json --no-sync -- "$py" -c "import time; b = bytearray(600 << 20); b[::4096] = b'x' * len(b[::4096]); time.sleep(60)" | grep '"job"' | sed 's/.*: "\(.*\)".*/\1/')
    # (on a busy machine the job may take a while to get its memory: it holds it for a minute)
    seen=$(wait_for 60 holds)
    check "the memory a job takes counts against what is lent" yes "$seen"
    # (what became of the job: without that nobody can tell why)
    [ "$seen" = yes ] || "$bb" status "${hog:-none}"
    "$bb" cancel "$hog" >/dev/null 2>&1
    "$bb" wait "$hog" --timeout 1m >/dev/null 2>&1
fi

# another drive (here a folder of the test): projects are kept there, with a limit of its own; a
# drive that is not there is passed over; one that is given up is emptied by the running worker
drive="$work/extern"
mkdir -p "$drive"
wid=$(grep '"id"' "$work/worker/worker.json" | head -1 | sed 's/.*: "\(.*\)".*/\1/')
on_drive() { ls "$drive/BuildBalancer/$wid/ws" 2>/dev/null | grep -vx c-tools | wc -l | tr -d ' '; }
taken() { grep -c "settings taken over: .*$1" "$work/worker/logs/worker.log" 2>/dev/null; }
taken_over() { [ "$(taken "$1")" -gt "$2" ] && echo yes; }
"$bin/bb-worker$ext" drives --data "$work/worker" >"$work/drives.out" 2>&1
check "bb-worker drives lists the drives of this machine" 0 $?
check "... the data folder's among them" 1 "$(grep -c "the data folder" "$work/drives.out")"
"$bin/bb-worker$ext" config --data "$work/worker" --store "$work/no-such-drive=1G" >"$work/drive.out" 2>&1
check "a drive that is not there is refused" 1 "$(grep -c "is not there" "$work/drive.out")"
n=$(taken "1.0 GiB on")
"$bin/bb-worker$ext" config --data "$work/worker" --store "$drive=1G" --disk 0 >"$work/drive.out" 2>&1
check "bb-worker config --store DRIVE=SIZE" 0 $?
check "... names the drive" 1 "$(grep -c "drive .*extern.*1.0 GiB" "$work/drive.out")"
check "... the running worker takes it over" yes "$(wait_for 20 taken_over "1.0 GiB on" "$n")"
check "... and empties the data folder, which lends nothing now" yes "$(wait_for 20 nothing_kept)"
"$bb" run -q --out out.txt --sh "$script"
check "a job runs with its project on the other drive" "changed" "$(tr -d '\r' <out.txt 2>/dev/null)"
check "... which holds the project" 1 "$(on_drive)"
check "... and nothing in the data folder" 0 "$(kept)"
# unplugged: the next job takes the data folder (which lends again), and is sent the project anew
mv "$drive" "$drive.away"
n=$(taken "1.0 GiB disk")
"$bin/bb-worker$ext" config --data "$work/worker" --disk 1G >/dev/null
wait_for 20 taken_over "1.0 GiB disk" "$n" >/dev/null
"$bb" run -q --out out.txt --sh "$script"
check "a drive that is not there is passed over" 1 "$(kept)"
check "... and shown as such" 1 "$("$bin/bb-worker$ext" config --data "$work/worker" | grep -c "not there right now")"
# plugged in again and given up: the worker empties it, and it is gone from the settings
mv "$drive.away" "$drive"
"$bin/bb-worker$ext" config --data "$work/worker" --store "$drive=off" >/dev/null
check "bb-worker config --store DRIVE=off" 0 $?
gone() { [ ! -e "$drive/BuildBalancer" ] && echo yes; }
check "... the running worker empties the drive" yes "$(wait_for 20 gone)"
check "... and it is not named any more" 0 "$("$bin/bb-worker$ext" config --data "$work/worker" | grep -c "extern")"

# a light job starts at once beside a job that holds every lent processor
big=$("$bb" run -d --json --sh "$slow" | job_of)
wait_for 30 in_state "$big" running >/dev/null || die "the long job did not get to run" "$work/worker.out"
"$bb" run -q --light --no-sync --sh "echo light" >"$work/light.out" 2>&1
check "a light job runs at once beside a job that holds every processor" light "$(tr -d '\r ' <"$work/light.out")"
check "... while that one still runs" running "$(state_of "$big")"
if [ "$win" = 1 ]; then tools_jobs='echo %CARGO_BUILD_JOBS%'; else tools_jobs='echo $CARGO_BUILD_JOBS'; fi
check "... and tells build tools one processor, not none" 1 "$("$bb" run -q --light --no-sync --sh "$tools_jobs" 2>/dev/null | tr -d '\r ')"
# a program a job starts and leaves running: only where the worker's owner allows it
"$bb" run -q --leave-running --no-sync --sh "echo x" >"$work/leave.out" 2>&1
check "a program is left running only where the worker's owner allows it" 1 "$(grep -c -- "--leave-running yes" "$work/leave.out")"
"$bin/bb-worker$ext" config --data "$work/worker" --leave-running yes >/dev/null
allowed() { "$bb" workers --json | grep -q '"leave_running": true' && echo yes; }
wait_for 30 allowed >/dev/null || die "the worker did not say that it allows it" "$work/worker.out"
# (10 s: on a busy CI runner bb run itself took over 3 s to come back)
if [ "$win" = 1 ]; then later="ping -n 11 127.0.0.1 >nul & echo alive> \"$work/alive.txt\""; else later="sleep 10; echo alive > '$work/alive.txt'"; fi
"$bb" run -q --leave-running --no-sync --sh "$later" >"$work/leave.out" 2>&1
check "bb run --leave-running ends as soon as the program is handed over" 0 $?
check "... says so" 1 "$(grep -c "handed to the system to start and left running" "$work/leave.out")"
check "... before the program is through" no "$([ -f "$work/alive.txt" ] && echo yes || echo no)"
alive() { [ -f "$work/alive.txt" ] && echo yes; }
check "... which goes on after the job's end" yes "$(wait_for 30 alive)"
"$bb" cancel "$big" >/dev/null 2>&1
wait_for 30 in_state "$big" cancelled >/dev/null

# what a worker lends, set on the main machine: the worker checks it as its own command line,
# says whether it took it -- and its owner can keep that to themselves
"$bb" limits smoke-worker --cpu 1 --ram 512M --jobs 3 --priority normal >"$work/limits.out" 2>&1
check "bb limits sets what a worker lends" 0 $?
check "... the worker took it and says so" 1 "$(grep -c "jobs at once 3" "$work/limits.out")"
check "... into its own settings" 1 "$(grep -c '"jobs": 3' "$work/worker/worker.json")"
check "... and its log" 1 "$(grep -c "the main machine set what is lent: 1 processors, 512 MiB memory" "$work/worker/logs/worker.log")"
"$bb" limits smoke-worker --priority fast >"$work/limits.out" 2>&1
check "a value the worker does not take is refused, with its reason" 1 "$(grep -c "did not take the change: --priority takes low or normal" "$work/limits.out")"
"$bin/bb-worker$ext" config --data "$work/worker" --main-may-set no >/dev/null
locked() { "$bb" workers --json | grep -q '"main_may_set": false' && echo yes; }
wait_for 30 locked >/dev/null || die "the worker did not say that it keeps what it lends to itself" "$work/worker.out"
"$bb" limits smoke-worker --jobs 2 >"$work/limits.out" 2>&1
check "... and none where its owner keeps that to themselves" 1 "$(grep -c "keeps what it lends to itself" "$work/limits.out")"
check "... which lends what it did" 1 "$(grep -c '"jobs": 3' "$work/worker/worker.json")"
"$bin/bb-worker$ext" config --data "$work/worker" --main-may-set yes >/dev/null

# a picture of the worker's screen: there, or why not (a test machine may have no screen),
# nothing of it left on the worker -- and none where its owner said no
"$bb" screenshot smoke-worker -o "$work/screen.png" >"$work/shot.out" 2>&1
if [ $? = 0 ]; then
    check "bb screenshot brings a PNG file" PNG "$(head -c 4 "$work/screen.png" | tail -c 3)"
else
    check "bb screenshot says why there is no picture" 1 "$(grep -c "took no picture" "$work/shot.out")"
fi
rm -f "$work/screen.png"
check "... and leaves no picture on the worker" 0 "$(ls "$work/worker/shots" 2>/dev/null | wc -l | tr -d ' ')"
"$bin/bb-worker$ext" config --data "$work/worker" --screenshots no >/dev/null
no_shots() { "$bb" workers --json | grep -q '"screenshots": false' && echo yes; }
wait_for 30 no_shots >/dev/null || die "the worker did not say that it takes no pictures of its screen" "$work/worker.out"
"$bb" screenshot smoke-worker -o "$work/none.png" >"$work/shot.out" 2>&1
check "... none where its owner said no" 1 "$(grep -c "switched pictures of its screen off" "$work/shot.out")"
check "... and no file then" no "$([ -f "$work/none.png" ] && echo yes || echo no)"
"$bin/bb-worker$ext" config --data "$work/worker" --screenshots yes >/dev/null
shots_again() { "$bb" workers --json | grep -q '"screenshots": true' && echo yes; }
wait_for 30 shots_again >/dev/null || die "the worker did not say that it takes pictures of its screen again" "$work/worker.out"

# The live view with the mouse and keyboard: one step and the screen after it -- or why not (a
# test machine may have no screen; a Mac lets no program use them before its owner allowed
# it).  The pointer goes to where it is already: whoever sits at this machine sees nothing move.
# Where its place cannot be read here (Linux, macOS) the step is taken only in the CI, on a
# machine nobody sits at.
here_pointer() {
    if [ "$win" = 1 ]; then
        cat >"$work/pointer.ps1" <<'PS'
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class SmokePointer {
  [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr c);
  [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
  [DllImport("user32.dll")] public static extern int GetSystemMetrics(int i);
  public struct POINT { public int X; public int Y; }
}
"@
[SmokePointer]::SetThreadDpiAwarenessContext([IntPtr](-4)) | Out-Null
$p = New-Object SmokePointer+POINT
[SmokePointer]::GetCursorPos([ref]$p) | Out-Null
"{0} {1}" -f ($p.X - [SmokePointer]::GetSystemMetrics(76)), ($p.Y - [SmokePointer]::GetSystemMetrics(77))
PS
        powershell -NoProfile -ExecutionPolicy Bypass -File "$work/pointer.ps1" | tr -d '\r'
    else
        echo "10 10"
    fi
}
pointer=$(here_pointer)
if [ "$win" = 1 ] || [ -n "${CI:-}" ]; then
    # shellcheck disable=SC2086 # (x and y: two words)
    "$bb" input smoke-worker move $pointer -o "$work/after.png" >"$work/input.out" 2>&1
    if [ $? = 0 ]; then
        check "bb input brings the screen after the step" PNG "$(head -c 4 "$work/after.png" | tail -c 3)"
        # (only on a CI machine: at a desk someone may move the mouse meanwhile)
        if [ "$win" = 1 ] && [ -n "${CI:-}" ]; then
            check "... with the pointer where it was" "$pointer" "$(here_pointer)"
        fi
    else
        check "bb input says why the mouse and keyboard did nothing" 1 "$(grep -cE "did nothing|shows no picture" "$work/input.out")"
    fi
    rm -f "$work/after.png"
    check "... leaves no picture on the worker" 0 "$(ls "$work/worker/shots" 2>/dev/null | wc -l | tr -d ' ')"
    live_noted() { grep -q "watches this screen live" "$work/worker.out" && echo yes; }
    check "... and the worker notes the live view in its log" yes "$(wait_for 10 live_noted)"
else
    echo "skip  bb input with a step: the pointer's place cannot be read here, and it would move (the CI takes it)"
fi
"$bin/bb-worker$ext" config --data "$work/worker" --control no >/dev/null
no_control() { "$bb" workers --json | grep -q '"control": false' && echo yes; }
wait_for 30 no_control >/dev/null || die "the worker did not say that its mouse and keyboard are off" "$work/worker.out"
# shellcheck disable=SC2086
"$bb" input smoke-worker move $pointer >"$work/input.out" 2>&1
check "bb input is refused where the owner said no" 1 "$(grep -c "switched its mouse and keyboard off" "$work/input.out")"
"$bin/bb-worker$ext" config --data "$work/worker" --control yes >/dev/null

# The folder the worker shares (not the one in the downloads of whoever runs this): files there
# and back, nothing written over unasked, no way out of it.
mkdir -p "$work/shared" "$work/outside" "$work/mine/a folder/deep"
"$bin/bb-worker$ext" config --data "$work/worker" --files "$work/shared" >/dev/null
shares() { "$bb" workers --json | grep '"files"' | grep -q "/shared\"" && echo yes; }
wait_for 30 shares >/dev/null || die "the worker did not say that it shares a folder" "$work/worker.out"
head -c 5000000 /dev/urandom >"$work/mine/large.bin"
echo new >"$work/mine/small.txt"
echo deep >"$work/mine/a folder/deep/it.txt"
echo old >"$work/shared/small.txt"
"$bb" files smoke-worker put "$work/mine/large.bin" "$work/mine/a folder" >"$work/files.out" 2>&1
check "bb files put brings files and folders" 0 $?
check "... to the byte" same "$(cmp "$work/mine/large.bin" "$work/shared/large.bin" >/dev/null 2>&1 && echo same)"
check "... and the folder with what is in it" deep "$(cat "$work/shared/a folder/deep/it.txt" 2>/dev/null)"
check "bb files lists them" 2 "$("$bb" files smoke-worker | grep -c "large.bin\|a folder/")"
"$bb" files smoke-worker put "$work/mine/small.txt" >"$work/files.out" 2>&1
check "nothing is written over unasked" "1 old" "$(grep -c "nothing was written over" "$work/files.out") $(cat "$work/shared/small.txt")"
"$bb" files smoke-worker put "$work/mine/small.txt" --replace >/dev/null 2>&1
check "... with --replace it is" new "$(cat "$work/shared/small.txt")"
# (from two folders at once, one of them in the way: nothing of it, then all of it)
mkdir -p "$work/mine2"
echo second >"$work/mine2/second.txt"
echo newer >"$work/mine/small.txt"
"$bb" files smoke-worker put "$work/mine2/second.txt" "$work/mine/small.txt" >"$work/files.out" 2>&1
check "files from two folders: all or none" "new no" "$(cat "$work/shared/small.txt") $([ -e "$work/shared/second.txt" ] && echo yes || echo no)"
"$bb" files smoke-worker put "$work/mine2/second.txt" "$work/mine/small.txt" "$work/mine/small.txt" --replace >/dev/null 2>&1
check "... also when one is named twice" "0 newer second" "$? $(cat "$work/shared/small.txt") $(cat "$work/shared/second.txt" 2>/dev/null)"
"$bb" files smoke-worker get large.bin "a folder/deep/it.txt" -o "$work/back" >/dev/null 2>&1
check "bb files get brings them back" "same deep" "$(cmp "$work/mine/large.bin" "$work/back/large.bin" >/dev/null 2>&1 && echo same) $(cat "$work/back/it.txt" 2>/dev/null)"
"$bb" files smoke-worker put "$work/mine/small.txt" --to ../outside >"$work/files.out" 2>&1
check "no way out of the shared folder" "1 no" "$(grep -c "is no folder here" "$work/files.out") $([ -f "$work/outside/small.txt" ] && echo yes || echo no)"
if [ "$win" != 1 ]; then
    # (a folder of which nothing goes along goes as an empty one, and what stayed is said; a
    # program is one again where files may be replaced)
    mkdir -p "$work/shared/links" "$work/back2"
    ln -s "$work/outside" "$work/shared/links/out"
    "$bb" files smoke-worker get links -o "$work/back2" >"$work/files.out" 2>&1
    check "a folder with links only comes, without them" "yes 0 1" "$([ -d "$work/back2/links" ] && echo yes) $(ls -A "$work/back2/links" | wc -l | tr -d ' ') $(grep -c "were left out" "$work/files.out")"
    echo "echo hi" >"$work/mine/tool.sh"
    cp "$work/mine/tool.sh" "$work/shared/tool.sh"
    chmod 755 "$work/mine/tool.sh"
    chmod 644 "$work/shared/tool.sh"
    "$bb" files smoke-worker put "$work/mine/tool.sh" --replace >/dev/null 2>&1
    check "a program can be run there after --replace" yes "$([ -x "$work/shared/tool.sh" ] && echo yes || echo no)"
    mkdir -p "$work/shared/lab:old"
    echo odd >"$work/shared/lab:old/it.txt"
    check "a folder with a name only this system can have opens" 1 "$("$bb" files smoke-worker ls lab:old | grep -c it.txt)"
    # (names whose letters take six bytes each on their way: the list ends before it is more
    # than the relay takes)
    mkdir -p "$work/shared/odd"
    long=$(printf '%0200d' 0 | tr 0 '\001')
    n=1000
    while [ $n -lt 2500 ]; do
        : >"$work/shared/odd/$long$n"
        n=$((n + 1))
    done
    "$bb" files smoke-worker ls odd >"$work/files.out" 2>&1
    check "a folder with long odd names is listed as far as it goes" "0 yes" "$? $([ "$(wc -l <"$work/files.out")" -gt 300 ] && echo yes)"
    rm -rf "$work/shared/odd"
    # (a stick: exFAT has no links, and maybe no step that gives a free name and never takes one)
    if [ "$(uname -s)" = Darwin ] && mkdir -p "$work/shared/stick" &&
        hdiutil create -quiet -type SPARSE -size 2g -fs ExFAT -volname BBSMOKE "$work/stick" &&
        hdiutil attach -quiet -nobrowse -mountpoint "$work/shared/stick" "$work/stick.sparseimage"; then
        "$bb" files smoke-worker put "$work/mine/small.txt" --to stick >"$work/files.out" 2>&1
        if [ $? = 0 ]; then
            echo "      (exFAT gives a free name in one step)"
            check "a file comes to a stick" yes "$(cmp -s "$work/mine/small.txt" "$work/shared/stick/small.txt" && echo yes)"
        else
            echo "      (exFAT cannot give a free name in one step)"
            check "a stick that takes files only with --replace says so, and nothing is left there" "1 0" "$(grep -c "put FILE --replace" "$work/files.out") $(ls -A "$work/shared/stick" | grep -c "small" | tr -d ' ')$(ls -A "$work/shared/stick" | grep "part$")"
        fi
        "$bb" files smoke-worker put "$work/mine/small.txt" --to stick --replace >"$work/files.out" 2>&1
        check "... with --replace it comes" "0 yes" "$? $(cmp -s "$work/mine/small.txt" "$work/shared/stick/small.txt" && echo yes)"
        echo "by now another one" >"$work/shared/stick/small.txt"
        "$bb" files smoke-worker put "$work/mine/small.txt" --to stick --replace >"$work/files.out" 2>&1
        check "... also over one that is there, and nothing half is left" "0 yes 0" "$? $(cmp -s "$work/mine/small.txt" "$work/shared/stick/small.txt" && echo yes) $(ls -A "$work/shared/stick" | grep -c "part$")"
        hdiutil detach -quiet -force "$work/shared/stick"
    fi
    ln -s "$work/outside" "$work/shared/link"
    "$bb" files smoke-worker put "$work/mine/small.txt" --to link >/dev/null 2>&1
    "$bb" files smoke-worker mkdir link/folder >/dev/null 2>&1
    check "... also not through a link" 0 "$(ls -A "$work/outside" | wc -l | tr -d ' ')"
    # (the shared folder itself: a link in its place shares nothing)
    mv "$work/shared" "$work/shared.real"
    ln -s "$work/outside" "$work/shared"
    "$bb" files smoke-worker put "$work/mine/small.txt" >"$work/files.out" 2>&1
    check "... nor through one in its own place" "1 0" "$(grep -c "is a link or no folder" "$work/files.out") $(ls -A "$work/outside" | wc -l | tr -d ' ')"
    rm "$work/shared"
    mv "$work/shared.real" "$work/shared"
fi
if [ "$win" = 1 ]; then
    # (a junction is a link)
    powershell.exe -NoProfile -Command "New-Item -ItemType Junction -Path '$work/shared/link' -Target '$work/outside' | Out-Null"
    "$bb" files smoke-worker put "$work/mine/small.txt" --to link >/dev/null 2>&1
    "$bb" files smoke-worker mkdir link/folder >/dev/null 2>&1
    check "... also not through a junction" "1 0" "$(ls "$work/shared" | grep -c '^link$') $(ls -A "$work/outside" | wc -l | tr -d ' ')"
    powershell.exe -NoProfile -Command "(Get-Item '$work/shared/link').Delete()"
    # (a folder can be told to take "A" and "a" for two names: what counts is the one they go
    # to, not the one above it)
    tells_case() { fsutil.exe file setCaseSensitiveInfo "$(cygpath -w "$1")" "$2" >/dev/null 2>&1; }
    mkdir -p "$work/mine/two/sub" "$work/shared/apart"
    if tells_case "$work/mine/two/sub" enable && tells_case "$work/shared/apart" enable; then
        echo file >"$work/mine/two/sub/A"
        mkdir "$work/mine/two/sub/a" && mkdir -p "$work/shared/apart/two/sub"
        tells_case "$work/shared/apart/two/sub" disable
        "$bb" files smoke-worker put "$work/mine/two" --to apart >"$work/files.out" 2>&1
        check "names that are one in the folder they go to are refused" "1 0" "$(grep -c "are one name on this machine" "$work/files.out") $(ls -A "$work/shared/apart/two/sub" | wc -l | tr -d ' ')"
        tells_case "$work/shared/apart/two/sub" enable
        "$bb" files smoke-worker put "$work/mine/two" --to apart >/dev/null 2>&1
        check "... and arrive where they are two" 2 "$(ls -A "$work/shared/apart/two/sub" | wc -l | tr -d ' ')"
    fi
fi
# (another program puts files of the same names there at the same time, from the other end:
# whoever comes first, not one of them is written over)
mkdir -p "$work/mine/race" "$work/theirs"
n=100
while [ $n -lt 300 ]; do
    echo mine >"$work/mine/race/f$n"
    echo theirs >"$work/theirs/f$n"
    n=$((n + 1))
done
"$bb" files smoke-worker put "$work/mine/race" >"$work/files.out" 2>&1 &
put=$!
until=$(($(date +%s) + 30))
until [ -e "$work/shared/race/f100" ] || [ "$(date +%s)" -ge $until ]; do :; done
(cd "$work/theirs" && mv -f $(ls -r) "$work/shared/race/") 2>/dev/null
wait $put
# (Windows moves none onto a file that is just being closed)
[ -z "$(ls "$work/theirs")" ] || (cd "$work/theirs" && mv -f $(ls) "$work/shared/race/")
check "what another program puts there meanwhile stays" "200 0" "$(cat "$work/shared/race/"f* | grep -c theirs) $(ls -A "$work/shared/race" | grep -c part)"
# (a folder where a file is to go stays, with what is in it, whatever is asked for)
mkdir -p "$work/shared/mine.txt"
echo keep >"$work/shared/mine.txt/keep.txt"
echo file >"$work/mine/mine.txt"
"$bb" files smoke-worker put "$work/mine/mine.txt" --replace >"$work/files.out" 2>&1
check "a folder is never replaced by a file" "1 keep" "$(grep -c "is there and no file" "$work/files.out") $(cat "$work/shared/mine.txt/keep.txt")"
# (two names that differ in their case: both arrive, or -- where they are one name -- none)
mkdir -p "$work/mine/case"
echo upper >"$work/mine/case/A.txt"
echo lower >"$work/mine/case/a.txt"
if [ "$(ls "$work/mine/case" | wc -l | tr -d ' ')" = 2 ]; then
    "$bb" files smoke-worker put "$work/mine/case" >"$work/files.out" 2>&1
    check "names that differ in their case only arrive both" "upper lower" "$(cat "$work/shared/case/A.txt") $(cat "$work/shared/case/a.txt")"
fi
check "nothing half done is left" "" "$(find "$work/shared" "$work/outside" -name "*.part")"
if [ "$win" != 1 ]; then
    # (a backslash is a letter here, also the first one: below the folder one is in)
    here=$(pwd)
    mkdir "$work/"'\odd'
    (cd "$work" && "$(cd "$here" && cd "$bin" && pwd)/bb-worker$ext" config --data "$work/worker" --files '\odd') >"$work/files.out" 2>&1
    check "a folder whose name begins with a backslash is the one that is shared" 1 "$(grep -c "$work/.odd" "$work/files.out")"
fi
"$bin/bb-worker$ext" config --data "$work/worker" --files no >/dev/null
shares_none() { "$bb" workers --json | grep -q '"files": ""' && echo yes; }
wait_for 30 shares_none >/dev/null || die "the worker did not say that it shares no folder" "$work/worker.out"
"$bb" files smoke-worker >"$work/files.out" 2>&1
check "... and none where its owner said no" 1 "$(grep -c "shares no folder" "$work/files.out")"

# the worker's machine as a task manager shows it: its load and the programs that take the
# most -- a job's among them, told apart from everything else that runs there
if [ "$win" = 1 ]; then spin='for /l %%i in (0,0,1) do @rem'; else spin='while :; do :; done'; fi
busy=$("$bb" run -d --json --no-sync --sh "$spin" | job_of)
wait_for 30 in_state "$busy" running >/dev/null || die "the busy job did not get to run" "$work/worker.out"
job_seen() { "$bb" top smoke-worker --json 2>/dev/null | grep -q '"job": true' && echo yes; }
check "bb top shows a job's program among the busiest" yes "$(wait_for 60 job_seen)"
"$bb" top smoke-worker >"$work/top.out" 2>&1
check "... with the machine's load" 1 "$(grep -c "processors .* busy of" "$work/top.out")"
check "... and the program marked as a job's" yes "$(grep -q "(job)" "$work/top.out" && echo yes)"
"$bin/bb-worker$ext" top --data "$work/worker" >"$work/top-here.out" 2>&1
check "bb-worker top shows the same on the machine itself" 1 "$(grep -c "processors .* busy of" "$work/top-here.out")"
check "... and knows the job of the worker that lends there" yes "$(grep -q "(job)" "$work/top-here.out" && echo yes)"
"$bb" cancel "$busy" >/dev/null 2>&1
# (a job that went on would hold what the next steps need: said here, not as a timeout there)
wait_for 30 in_state "$busy" cancelled >/dev/null || die "the busy job did not end when it was cancelled" "$work/worker.out"
# lending by itself: what the machine has free, as it finds it -- and jobs still run
"$bb" limits smoke-worker --auto yes >"$work/limits.out" 2>&1
check "bb limits --auto yes has the worker lend by itself" 1 "$(grep -c "lends  *by itself" "$work/limits.out")"
by_itself() { "$bb" workers --json | grep -q '"auto": true' && echo yes; }
check "... which its status says" yes "$(wait_for 20 by_itself)"
measured() { [ "$(grep -c "lending by itself what the machine has free" "$work/worker/logs/worker.log" 2>/dev/null)" -ge 1 ] && echo yes; }
check "... once it has measured what is free" yes "$(wait_for 30 measured)"
auto=$("$bb" run -d --json --no-sync --sh "echo by-itself" | job_of)
"$bb" wait "$auto" --timeout 2m >/dev/null 2>&1
check "... and a job runs on it" by-itself "$("$bb" logs "$auto" 2>/dev/null | tr -d '\r ' | grep -m1 by-itself)"
"$bb" limits smoke-worker --auto no >"$work/limits.out" 2>&1
check "bb limits --auto no: back to what is set" 1 "$(grep -c "lends  *what is set" "$work/limits.out")"

# every part in tools/smoke.d
parts

# a list of workers that cannot be read is an error, not "no worker" (Linux, macOS: chmod;
# the Windows case -- a file an administrator wrote -- needs one to test)
if [ "$win" != 1 ] && [ "$(id -u)" != 0 ]; then
    chmod 000 "$BB_CONFIG/workers.json"
    "$bb" workers >"$work/unreadable.out" 2>&1
    check "a worker list that cannot be read is an error, not an empty list" 1 "$(grep -c "workers.json cannot be read" "$work/unreadable.out")"
    chmod 600 "$BB_CONFIG/workers.json"
fi

# a worker that the main machine removes says so -- once, not with every report
"$bb" unpair smoke-worker >/dev/null 2>&1
check "bb unpair" 0 $?
removed() { [ "$(grep -c "no longer admits this worker" "$work/worker/logs/worker.log" 2>/dev/null)" -ge 1 ] && echo yes; }
check "a worker that was removed on the main machine says so" yes "$(wait_for 40 removed)"
sleep 22
check "... once, not every ten seconds" 1 "$(grep -c "no longer admits this worker" "$work/worker/logs/worker.log")"

# a machine that only paired: the main machine says what is missing there
second_code() { grep "bb-worker join" "$work/pair2.out" 2>/dev/null | awk '{print $4}'; }
"$bb" pair >"$work/pair2.out" 2>&1 &
pair_pid=$!
code=$(wait_for 20 second_code) || die "bb pair printed no code" "$work/pair2.out"
"$bin/bb-worker$ext" join "127.0.0.1:$port" "$code" --data "$work/idle" --name smoke-idle --no-run >/dev/null
check "join --no-run pairs and ends" 0 $?
wait "$pair_pid" 2>/dev/null
check "a paired machine that never ran gets a hint" 1 "$("$bb" workers | grep -c "smoke-idle: paired, but it never came online")"
"$bb" limits smoke-idle --cpu 1 >"$work/limits.out" 2>&1
check "... and a change of what it lends waits for it" 1 "$(grep -c "is offline: it takes the change over when it is back" "$work/limits.out")"

finish
