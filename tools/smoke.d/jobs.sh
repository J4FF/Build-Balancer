# jobs -- the job list: its cache, what `bb jobs` shows, and old jobs that go by themselves
# (a part of tools/smoke.sh, which says what is there already)
#
# Everything here works on a copy of the main machine's folder, with made-up jobs in it: a job
# of this fleet under other names.

many_main="$work/many"
many_jobs="$many_main/jobs"
mbb() { "$bb" "$@" --config "$many_main"; }
# made-up jobs FROM..TO like the real one, in a STATE, sent at a TIME (seconds since 1970), of a
# WORKER; their files are from the first of January 2026
made() { # from, to, state, time, worker
    awk -v a="$1" -v b="$2" -v state="$3" -v at="$4" -v by="$5" -v job="$real" -v dir="$many_jobs" '
        { text = text $0 "\n" }
        END {
            gsub(/"state": "[a-z]*"/, "\"state\": \"" state "\"", text)
            gsub(/"created": [0-9]*/, "\"created\": " at, text)
            gsub(/"ended": [0-9]*/, "\"ended\": " at, text)
            gsub(/"worker_id": "[^"]*"/, "\"worker_id\": \"" by "\"", text)
            for (n = a; n <= b; n++) {
                id = sprintf("j-made%05d", n)
                t = text
                gsub(job, id, t)
                printf "%s", t >(dir "/" id ".json"); close(dir "/" id ".json")
                printf "output of %s\n", id >(dir "/" id ".log"); close(dir "/" id ".log")
                printf "" >(dir "/" id ".lock"); close(dir "/" id ".lock")
            }
        }' "$work/main/jobs/$real.json"
    touch -t 202601010000 "$many_jobs"/j-made*
}
listed() { mbb jobs --all --json "$@" | grep -c '"job": "j-made'; }
files_of() { ls "$many_jobs" | grep -c "^j-made0*$1\."; }

real=$("$bb" run -d --json --no-sync --sh "echo listed" | job_of)
"$bb" wait "$real" --timeout 2m >/dev/null 2>&1
check "a job for the list" done "$(state_of "$real")"
check "the lock of a finished job is gone" no "$([ -f "$work/main/jobs/$real.lock" ] && echo yes || echo no)"
check "finished jobs are kept for 30 days" 1 "$("$bb" jobs --json | grep -c '"keep_days": 30')"

mkdir -p "$many_jobs"
cp "$work/main/main.json" "$work/main/workers.json" "$many_main/"
made 1 30 done 1767200000 w-nobody
made 31 35 failed 1767200100 w-nobody
made 36 37 running 1767200200 w-nobody
# (0: none goes by itself; and the look at all of them, once a day, is due again)
mbb jobs --keep-days 0 >/dev/null
check "bb jobs --keep-days" 0 $?
check "bb jobs --all lists every job" 37 "$(listed)"
check "... and keeps what it read" yes "$([ -s "$many_main/jobs.cache" ] && echo yes || echo no)"
check "... the same from there" 37 "$(listed)"
check "bb jobs shows the newest" "20 17" "$(mbb jobs --json >"$work/jobs.out"; echo "$(grep -c '"job"' "$work/jobs.out") $(sed -n 's/.*"more": \([0-9]*\).*/\1/p' "$work/jobs.out")")"
check "bb jobs -n" 3 "$(mbb jobs -n 3 --json | grep -c '"job"')"
check "bb jobs --state" "5 2" "$(listed --state failed) $(listed --state open)"
check "bb jobs --project" "37 0" "$(listed --project SMOKE) $(listed --project other)"
mbb jobs --state no-such-state >"$work/jobs.out" 2>&1
check "a state that no job can have is an error" "1 1" "$? $(grep -c "the states are" "$work/jobs.out")"
locks_gone() { mbb jobs >/dev/null; [ "$(ls "$many_jobs" | grep -c 'lock$')" = 2 ] && echo yes; }
check "the locks of finished jobs go, those of the other two stay" yes "$(wait_for 180 locks_gone)"

# what the cache says is taken only for a record that is still the one it read
sed 's/"state": "done"/"state": "killed"/' "$many_jobs/j-made00007.json" >"$work/one.json"
cp "$work/one.json" "$many_jobs/j-made00007.json"
check "a record written anew shows as it is" 1 "$(listed --state killed)"
sed 's/"state": "killed"/"state": "failed"/' "$work/one.json" >"$many_jobs/j-made00007.json"
check "... and again a moment later, with the same size" "0 6" "$(listed --state killed) $(listed --state failed)"
rm -f "$many_jobs/j-made00008.json" "$many_jobs/j-made00008.log"
check "a record that is gone is not listed" 36 "$(listed)"
sed 's/failed/done/' "$many_main/jobs.cache" >"$work/cache" && cp "$work/cache" "$many_main/jobs.cache"
check "a damaged cache is made anew" 6 "$(listed --state failed)"
head -c 2000 "$work/cache" >"$many_main/jobs.cache"
check "... and one that ends too early" 36 "$(listed)"

# a job by the start of its id, and by "last"
check "a job is found by the start of its id" 1 "$(mbb status made00012 --json | grep -c '"job": "j-made00012"')"
mbb status made000 >"$work/jobs.out" 2>&1
check "a start that fits many names some of them" 1 "$(grep -c 'fits 36 jobs: .* \.\.\.' "$work/jobs.out")"

# no document is cut off: 3 MB of output as one JSON text
awk 'BEGIN { for (i = 0; i < 30000; i++) printf "%s\n", "a line of a hundred characters, as a long build writes them, one after the other, for quite a while" }' >"$many_jobs/j-made00012.log"
mbb logs made00012 --json >"$work/jobs.out"
check "a long log comes whole as JSON" "0 yes" "$? $([ "$(wc -c <"$work/jobs.out" | tr -d ' ')" -gt 3000000 ] && echo yes || echo no)"

# old jobs go by themselves: not one that never ended, nor one whose outputs wait at the relay,
# nor a young one
made 41 42 done "$(date +%s)" w-nobody
check "the newest one is \"last\"" 1 "$(mbb status last --json | grep -c '"job": "j-made00042"')"
sed 's/"files": 0/"files": 1/; s/"chunks": \[\]/"chunks": ["00"]/' "$many_jobs/j-made00020.json" >"$work/one.json"
grep -q '"00"' "$work/one.json" || die "the made-up job has no outputs" "$work/one.json"
cp "$work/one.json" "$many_jobs/j-made00020.json"
echo "nobody's" >"$many_jobs/j-made00099.log"
touch -t 202601010000 "$many_jobs/j-made00020.json" "$many_jobs/j-made00099.log"
mbb jobs --keep-days 30 --json >"$work/jobs.out"
check "bb jobs --keep-days says what holds from now on" 1 "$(grep -c '"keep_days": 30' "$work/jobs.out")"
old_gone() { # (each command takes some of them)
    [ "$(listed)" = 5 ] && echo yes
}
check "old jobs go by themselves" yes "$(wait_for 180 old_gone)"
check "... but not one that never ended, one that waits to be fetched, a young one" "3 3 2 2" "$(files_of 36) $(files_of 37) $(files_of 20) $(files_of 41)"
nothing_left() { mbb jobs >/dev/null; [ "$(files_of 99) $(files_of 12) $(files_of 31)" = "0 0 0" ] && echo yes; }
check "... with their logs and locks, and what a job without a record left" yes "$(wait_for 180 nothing_left)"
check "bb forget --done drops the finished ones" "1 2" "$(mbb forget --done --json | grep -c '"dropped": 3') $(listed)"
rm -rf "$many_main"

# the app's list holds the newest 60: one that is opened there, as a click on a notification
# does, shows however old it is
if [ -x "$bin/BuildBalancer$ext" ]; then
    many_main="$work/many-app" many_jobs="$work/many-app/jobs"
    mkdir -p "$many_jobs"
    cp "$work/main/main.json" "$work/main/workers.json" "$many_main/"
    mbb jobs --keep-days 0 >/dev/null
    made 1 1 done 1767200000 w-nobody
    made 2 90 done 1767300000 w-nobody
    printf 'size 1200 1600\nwait real 5000\nexpect #4005 text "output of j-made00001"\n' >"$work/many.uis"
    "$bin/BuildBalancer$ext" --config "$many_main" --data "$work/many-worker" --open jobs:j-made00001 --script "$work/many.uis" >"$work/many.out" 2>&1
    r=$?
    check "the app shows a job that is older than its list goes back" 0 $r
    [ "$r" = 0 ] || sed 's/^/      | /' "$work/many.out"
    rm -rf "$many_main"
fi
