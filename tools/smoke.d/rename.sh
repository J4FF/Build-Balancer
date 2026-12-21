# Another name for a worker, given on the main machine (bb rename): it counts there at once, the
# worker takes it over, jobs of before follow, and whoever uses the old name is told the new one.
# (read into tools/smoke.sh; a second worker is paired for a while)

rn_two="$work/rename-two"
# what a worker calls itself, when that is NAME
rn_named() { grep -E "\"name\": ?\"$2\"" "$1/worker.json"; }
rn_locked() { "$bb" workers --json | grep '"main_may_set": false'; }
rn_open() { "$bb" workers --json | grep '"main_may_set": true'; }
rn_worker() { "$bb" status "$1" --json | grep '"worker"' | sed 's/.*: "\(.*\)".*/\1/'; }
if [ "$win" = 1 ]; then rn_say='echo I am %BB_WORKER%'; else rn_say='echo "I am $BB_WORKER"'; fi

rn_job=$("$bb" run -d --json --no-sync --light -w smoke-worker --sh "$rn_say" | job_of)
"$bb" wait "$rn_job" >/dev/null 2>&1
"$bb" rename smoke-worker "Office PC" >"$work/rename.out" 2>&1
check "bb rename" "0 1" "$? $(grep -c '"smoke-worker" is called "Office PC" now.  It is told' "$work/rename.out")"
check "the name counts on the main machine" 1 "$("$bb" workers --json | grep -c '"name": "Office PC"')"
check "the worker takes it over" yes "$([ -n "$(wait_for 30 rn_named "$work/worker" "Office PC")" ] && echo yes)"
check "... and notes it in its log" 1 "$(grep -c 'calls this machine "Office PC" now (before: "smoke-worker")' "$work/worker/logs/worker.log")"
check "a job there knows it (and case does not count)" "I am Office PC" "$("$bb" run -q --no-sync --light -w "office pc" --sh "$rn_say" 2>/dev/null | tr -d '\r')"
check "a job of before shows the new name" "Office PC" "$(rn_worker "$rn_job")"
check "... and its output is still there" 1 "$("$bb" logs "$rn_job" | grep -c "I am smoke-worker")"
check "the old name is told the new one: bb run" 1 "$("$bb" run -q --no-sync --light -w smoke-worker --sh "$rn_say" 2>&1 | grep -c 'no worker "smoke-worker"; it is called "Office PC" now')"
check "... bb clean" 1 "$("$bb" clean -w smoke-worker 2>&1 | grep -c 'it is called "Office PC" now')"
"$bb" clean -w "Office PC" >/dev/null 2>&1
check "bb clean -w with the new name" 0 $?

rn_long=$(printf '%061d' 0)
rn_kept=0
for rn_bad in "" "  " auto All -x "$(printf 'a\tb')" "$rn_long"; do
    "$bb" rename "Office PC" "$rn_bad" >/dev/null 2>&1 || rn_kept=$((rn_kept + 1))
done
check "what cannot be a name is refused" 7 "$rn_kept"
check "... and changed nothing" 1 "$("$bb" workers --json | grep -c '"name": "Office PC"')"

# a second worker, which never ran yet: its new name waits for it
"$bb" pair >"$work/rename-pair.out" 2>&1 &
rn_pair=$!
rn_code() { grep "bb-worker join" "$work/rename-pair.out" | awk '{print $4}'; }
"$bin/bb-worker$ext" join "127.0.0.1:$port" "$(wait_for 20 rn_code)" --data "$rn_two" --name second --no-run >"$work/rename-two.out" 2>&1
wait "$rn_pair"
check "a second worker is paired" 0 $?
"$bb" rename second Attic >"$work/rename.out" 2>&1
check "a worker that is away gets a name, too" "0 1" "$? $(grep -c "hears it when it is back" "$work/rename.out")"
check "... and hears it later" 1 "$(rn_named "$rn_two" second | wc -l | tr -d ' ')"
check "a name another worker has is refused" 1 "$("$bb" rename "Office PC" ATTIC 2>&1 | grep -c 'another worker is called "Attic" already')"
"$bin/bb-worker$ext" run --data "$rn_two" >>"$work/rename-two.out" 2>&1 &
rn_pid=$!
check "once it runs, it takes the name over" yes "$([ -n "$(wait_for 40 rn_named "$rn_two" Attic)" ] && echo yes)"
rn_winpid=$(winpid "$rn_pid")
exec 3>&2 2>/dev/null
stop "$rn_pid" "$rn_winpid"
wait "$rn_pid"
exec 2>&3 3>&-
"$bb" unpair attic >/dev/null
check "... and is unpaired by it" 0 $?

# its owner's own name counts there; where the owner keeps the settings, it stays
"$bin/bb-worker$ext" config --name mine --data "$work/worker" >"$work/rename.out" 2>&1
check "bb-worker config --name says where it counts" 1 "$(grep -c 'goes on calling it by the name it has there' "$work/rename.out")"
check "... and the main machine keeps its name" 1 "$("$bb" workers --json | grep -c '"name": "Office PC"')"
"$bin/bb-worker$ext" config --main-may-set no --data "$work/worker" >/dev/null
wait_for 40 rn_locked >/dev/null
"$bb" rename "Office PC" other >"$work/rename.out" 2>&1
check "an owner who keeps the settings keeps the name there" "0 1 1" "$? $(grep -c 'its owner keeps its settings to itself' "$work/rename.out") $(rn_named "$work/worker" mine | wc -l | tr -d ' ')"
"$bin/bb-worker$ext" config --main-may-set yes --data "$work/worker" >/dev/null
wait_for 40 rn_open >/dev/null

"$bb" rename other smoke-worker >/dev/null
check "the first name again" yes "$([ -n "$(wait_for 30 rn_named "$work/worker" smoke-worker)" ] && echo yes)"
"$bb" forget "$rn_job" >/dev/null 2>&1
rm -rf "$rn_two"
