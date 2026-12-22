# queue -- jobs shared by several workers, urgent ones, and the projects' turns
# (read into tools/smoke.sh; two more workers of its own, which it ends and unpairs again)
#
#   BB_SMOKE_JOBS=300 BB_SMOKE_ONLY=queue tools/smoke.sh ..     the same with 300 shared jobs

q_b_pid="" q_b_win="" q_c_pid="" q_c_win=""
q_stop() { # without the shell's own note that a program was killed
    exec 3>&2 2>/dev/null
    stop "$1" "$2"
    wait "$1"
    exec 2>&3 3>&-
}
trap 'stop "$q_b_pid" "$q_b_win"; stop "$q_c_pid" "$q_c_win"; cleanup' EXIT

q_here() { "$bb" workers --json | tr -d ' \r\n' | grep -o "\"name\":\"$1\",\"id\":\"[^\"]*\",\"online\":true"; }
q_join() { # name: pair it and let it lend one processor
    "$bb" pair >"$work/pair.out" 2>&1 &
    q_pair=$!
    code=$(wait_for 20 pair_code) || die "bb pair printed no code" "$work/pair.out"
    "$bin/bb-worker$ext" join "127.0.0.1:$port" "$code" --data "$work/$1" --name "$1" --cpu 1 --ram 1G --disk 1G --priority normal >"$work/$1.out" 2>&1 &
    q_pid=$!
    wait "$q_pair" 2>/dev/null
    wait_for 30 q_here "$1" >/dev/null || die "the worker $1 did not come online" "$work/$1.out"
}
q_join q-b
q_b_pid=$q_pid q_b_win=$(winpid "$q_pid")
q_join q-c
q_c_pid=$q_pid q_c_win=$(winpid "$q_pid")

# (what a job notes goes into the tools' cache of its worker: Linux and macOS let it write nowhere
# else that is still there after it)
q_cache="ws/c-tools/shared"
if [ "$win" = 1 ]; then
    q_note='>> "%BB_CACHE%/q-ran.txt" echo %BB_JOB_ID%'
    q_say() { echo "echo $1>> \"%BB_CACHE%/q-turns.txt\""; }
    # (long enough for a busy machine: each of them is cancelled in the end)
    q_slow='ping -n 400 127.0.0.1 >nul'
else
    q_note='echo "$BB_JOB_ID" >> "$BB_CACHE/q-ran.txt"'
    q_say() { echo "echo $1 >> \"\$BB_CACHE/q-turns.txt\""; }
    q_slow='sleep 400'
fi
q_ran() { cat "$work"/*/"$q_cache"/q-ran.txt 2>/dev/null | tr -d '\r ' | sort; }
q_waiting() { "$bb" workers --json | tr -d ' \r\n' | grep -o '"queued":\[[^]]*\]' | grep -c '"id"'; }
q_none_waits() { [ "$(q_waiting)" = 0 ] && echo yes; }

# every job runs once, wherever there is room first
q_all=""
q_n=0
while [ $q_n -lt "${BB_SMOKE_JOBS:-9}" ]; do
    q_n=$((q_n + 1))
    "$bb" run -d --json --slot "q$((q_n % 3))" --sh "$q_note" >"$work/q.json" 2>/dev/null
    [ $q_n = 1 ] && q_first=$(cat "$work/q.json")
    q_all="$q_all $(job_of <"$work/q.json")"
done
check "a job without -w is offered to every worker that fits" 1 "$(echo "$q_first" | tr -d ' \r\n' | grep -c '"waits_for":\["[^]]*","[^]]*","[^]]*"\]')"
# shellcheck disable=SC2086
"$bb" wait $q_all --timeout $((2 + q_n / 20))m >/dev/null 2>&1
check "... all of them run" 0 $?
# shellcheck disable=SC2086
check "... each exactly once" "$(printf '%s\n' $q_all | sort)" "$(q_ran)"
check "... and the job says which worker had it" 1 "$("$bb" status "${q_all##* }" --json | grep -cE '"worker": "(smoke-worker|q-b|q-c)"')"
check "no copy stays behind at the other workers" yes "$(wait_for 45 q_none_waits)"

# without the files, a job runs where the one before it left them
"$bb" run -q --slot follow --sh "echo kept> left.txt" >/dev/null 2>&1
check "--no-sync finds the worker that holds the project" kept "$("$bb" run -q --no-sync --slot follow --sh "$([ "$win" = 1 ] && echo type || echo cat) left.txt" 2>/dev/null | tr -d '\r ')"

# all are busy: a job waits for the first free one, and can be cancelled before anyone has it
q_b_job=$("$bb" run -d --json -w q-b --slot busy --sh "$q_slow" | job_of)
q_c_job=$("$bb" run -d --json -w q-c --slot busy --sh "$q_slow" | job_of)
q_a_job=$("$bb" run -d --json -w smoke-worker --slot busy --sh "$q_slow" | job_of)
for q_j in $q_a_job $q_b_job $q_c_job; do wait_for 30 in_state "$q_j" running >/dev/null || die "a long job did not get to run" "$work/worker.out"; done
q_gone=$("$bb" run -d --json --slot q0 --sh "$q_note" | job_of)
check "bb status says what a job waits for" 1 "$("$bb" status "$q_gone" | head -1 | grep -c "waits for the first free of: .*,.*,")"
"$bb" cancel "$q_gone" >/dev/null 2>&1
check "a job nobody has yet is cancelled at once" cancelled "$(state_of "$q_gone")"
check "... and no worker keeps a copy" yes "$(wait_for 45 q_none_waits)"

# one that waits here and there: a worker that is killed meanwhile and comes back drops its copy
q_late=$("$bb" run -d --json --slot q0 --sh "$q_note" | job_of)
q_copy() { ls "$work/q-c/jobs/$q_late/offer.json" 2>/dev/null; }
check "a copy waits at each worker" 1 "$(wait_for 20 q_copy | grep -c offer)"
q_stop "$q_c_pid" "$q_c_win"
"$bb" cancel "$q_b_job" >/dev/null 2>&1
"$bb" wait "$q_late" --timeout 1m >/dev/null 2>&1
check "the first worker that is free runs it" 0 $?
"$bin/bb-worker$ext" run --data "$work/q-c" >>"$work/q-c.out" 2>&1 &
q_c_pid=$!
q_c_win=$(winpid "$q_c_pid")
q_dropped() { [ -e "$work/q-c/jobs/$q_late" ] || echo yes; }
check "a worker that was away drops its copy when it is back" yes "$(wait_for 45 q_dropped)"
check "... and the job ran once" 1 "$(q_ran | grep -c "$q_late")"
"$bb" cancel "$q_c_job" >/dev/null 2>&1
"$bb" wait "$q_c_job" --timeout 1m >/dev/null 2>&1

# whose turn it is: urgent jobs first, then the project that waited longest for a start
mkdir -p "$work/qproj"
(cd "$work/qproj" && echo x >in.txt && "$bb" init --name other >/dev/null)
q_1=$("$bb" run -d --json -w smoke-worker --sh "$(q_say first)" | job_of)
q_2=$("$bb" run -d --json -w smoke-worker --slot two --sh "$(q_say second)" | job_of)
q_3=$(cd "$work/qproj" && "$bb" run -d --json -w smoke-worker --sh "$(q_say other)" | job_of)
q_4=$("$bb" run -d --json --urgent -w smoke-worker --slot four --sh "$(q_say urgent)" | job_of)
check "bb urgent moves a job that waits" 1 "$("$bb" urgent "$q_2" | grep -c "goes before")"
check "... and bb status --json says so" 1 "$("$bb" status "$q_2" --json | grep -c '"urgent": true')"
"$bb" cancel "$q_a_job" >/dev/null 2>&1
"$bb" wait "$q_1" "$q_2" "$q_3" "$q_4" --timeout 1m >/dev/null 2>&1
check "urgent jobs go first, then the projects take turns" "second urgent other first" "$(tr -d '\r' <"$work/worker/$q_cache/q-turns.txt" | tr '\n' ' ' | sed 's/ *$//; s/  */ /g')"

"$bb" unpair q-b >/dev/null 2>&1
"$bb" unpair q-c >/dev/null 2>&1
q_stop "$q_b_pid" "$q_b_win"
q_stop "$q_c_pid" "$q_c_win"
q_b_pid="" q_b_win="" q_c_pid="" q_c_win=""
trap cleanup EXIT
