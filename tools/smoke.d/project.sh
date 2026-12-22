# A project that sets itself up on a worker ([setup]), and one command on several machines at
# once (--each).  Read by tools/smoke.sh.

ini="$work/proj/buildbalancer.ini"
cp "$ini" "$work/project.ini"
# the setup of these checks writes a little program into the tools' cache, and into a file there
# a line when it starts and one when it ends; NUMBER makes it another setup, SECONDS lets it take a while
setup_ini() { # number, seconds [, more lines of the section]
    cp "$work/project.ini" "$ini"
    if [ "$win" = 1 ]; then
        printf '\n[setup]\nsh = echo start-%s>>"%%BB_CACHE%%\\ran.txt" && ping -n %s 127.0.0.1 >nul && echo @echo set-up-%s>"%%BB_CACHE%%\\bin\\bbhello.cmd" && echo run-%s>>"%%BB_CACHE%%\\ran.txt"\n' "$1" "$(($2 + 1))" "$1" "$1" >>"$ini"
    else
        printf '\n[setup]\nsh = echo start-%s >>"$BB_CACHE/ran.txt"; sleep %s; printf "#!/bin/sh\\necho set-up-%s\\n" >"$BB_CACHE/bin/bbhello"; chmod +x "$BB_CACHE/bin/bbhello"; echo run-%s >>"$BB_CACHE/ran.txt"\n' "$1" "$2" "$1" "$1" >>"$ini"
    fi
    [ -z "${3:-}" ] || printf '%s\n' "$3" >>"$ini"
}
cache="$work/worker/ws/c-tools/shared"
ran() { cat "$cache/ran.txt" 2>/dev/null | grep -c "^run-$1"; } # how often setup NUMBER ran
says() { "$bb" logs "$1" 2>/dev/null | tr -d '\r' | grep -c "$2"; }

# ---- the setup

"$bb" run -q --needs tool=bbhello -- bbhello >/dev/null 2>&1
check "without a setup a tool that no worker has is a reason against it" 1 $?
# a check that says "it is all there" passes it over
setup_ini 3 0 "check = exit 0"
"$bb" run -q --sh "exit 0" >/dev/null 2>&1
check "a setup whose check finds everything does not run" "0 0" "$? $(ran 3)"
setup_ini 1 0
got=$("$bb" run -q --needs tool=bbhello -- bbhello 2>/dev/null | tr -d '\r' | grep -c '^set-up-1')
check "a project's setup brings the tool its first job needs" 1 "$got"
"$bb" run -q -- bbhello >/dev/null 2>&1
check "the job after it finds the tool as well" 0 $?
check "the setup ran once" 1 "$(ran 1)"

# another setup, and two jobs that arrive together, each in its own copy of the project (its
# check may know the old needs only: what had to be set up here once is set up anew)
# (long enough to be seen on a machine that is busy)
setup_ini 2 12 "check = exit 0"
a=$("$bb" run -d --cpu 1 --slot one --json -- bbhello 2>/dev/null | job_of)
b=$("$bb" run -d --cpu 1 --slot two --json -- bbhello 2>/dev/null | job_of)
check "a job whose project is being set up says so" yes "$(wait_for 30 in_state "$a" setup)"
"$bb" wait "$a" "$b" --timeout 2m >/dev/null 2>&1
check "both jobs that came together ran" 0 $?
check "a changed setup runs again, once for both" 1 "$(ran 2)"
check "its tool is the new one" 1 "$(says "$b" '^set-up-2')"

# a setup that fails is the job's error, and the job does not run
cp "$work/project.ini" "$ini"
printf '\n[setup]\nsh = echo no-such-luck && exit 3\n' >>"$ini"
"$bb" run -q --json --sh "echo the-job-ran" >"$work/setup.json" 2>/dev/null
check "a setup that fails ends the job with an error" 1 $?
check "the error names the setup and its exit code" 1 "$(grep -c '"error": "the project.s setup failed on this machine (exit code 3)' "$work/setup.json")"
check "its output is in the job's log, the job's own is not there" "1 0" "$(grep -c 'no-such-luck *["\\]' "$work/setup.json") $(grep '"log_tail"' "$work/setup.json" | grep -c the-job-ran)"

# where jobs are held to their folders: a setup does not reach the files the job's own process is
# started from; the job may write into that folder as before
place=$("$bb" workers --json | grep -A3 '"limits_held_by"' | grep '"disk"' | sed 's/.*: "\(.*\)".*/\1/')
if [ "$win" != 1 ] && [ -n "$place" ] && [ "$place" != quota ]; then
    cp "$work/project.ini" "$ini"
    into="$work/worker/jobs/\$BB_JOB_ID"
    printf '\n[setup]\nsh = echo x >"%s/by-setup" || echo held-one; echo x >"%s/setup/going" || echo held-two; echo setup-%s\n' "$into" "$into" "went-on" >>"$ini"
    "$bb" run -q --sh "[ ! -e \"$into/by-setup\" ] && echo x >\"$into/by-job\" && echo the-job-may" >/dev/null 2>&1
    check "a setup writes nothing into the job's own folder ($place), the job does" "1 1 1 1" "$(says last '^held-one') $(says last '^held-two') $(says last '^setup-went-on') $(says last '^the-job-may')"
fi

# a check that still finds nothing afterwards is an error
setup_ini 4 0 "check = exit 1"
"$bb" run -q --sh "exit 0" >"$work/check.out" 2>&1
check "a setup that does not bring what its check looks for is an error" "1 1" "$? $(grep -c 'its check still does not find' "$work/check.out")"

# a light job is answered now: it starts no setup
setup_ini 5 0
"$bb" run -q --light --sh "exit 0" >/dev/null 2>&1
check "a light job starts no setup" "0 0" "$? $(ran 5)"

# removed with the project's copy, and with the tools' cache
"$bb" run -q -- bbhello >/dev/null 2>&1
"$bb" clean -w smoke-worker >/dev/null 2>&1
wait_for 30 nothing_kept >/dev/null
"$bb" run -q -- bbhello >/dev/null 2>&1
check "after bb clean the project is set up again" 2 "$(ran 5)"
[ -n "$work" ] && [ -d "$cache/bin" ] && rm -rf "$work/worker/ws/c-tools"
"$bb" run -q -- bbhello >/dev/null 2>&1
check "without the tools' cache it is set up again" "0 1" "$? $(ran 5)"

# a worker that is ended hard in the middle of it begins anew when it is back
setup_ini 6 6
a=$("$bb" run -d --json -- bbhello 2>/dev/null | job_of)
wait_for 30 in_state "$a" setup >/dev/null
exec 3>&2 2>/dev/null
stop "$worker_pid" "$worker_winpid"
wait "$worker_pid"
exec 2>&3 3>&-
sleep 1
start_worker
"$bb" wait "$a" --timeout 1m >/dev/null 2>&1
check "a job whose setup was cut off runs after all" "0 1" "$? $(says "$a" '^set-up-6')"
# (on a slow machine the first one may have come to its end before the worker was back)
check "the setup that was cut off did not run on beside the new one" 0 "$(tr -d ' \r' <"$cache/ran.txt" | tr '\n' ' ' | grep -c 'start-6 start-6 run-6 run-6')"
# (... but not one that was cancelled just before: the word is in the job's folder)
setup_ini 7 6
a=$("$bb" run -d --json -- bbhello 2>/dev/null | job_of)
wait_for 30 in_state "$a" setup >/dev/null
exec 3>&2 2>/dev/null
stop "$worker_pid" "$worker_winpid"
wait "$worker_pid"
exec 2>&3 3>&-
sleep 1
echo 1 >"$work/worker/jobs/$a/cancel"
start_worker
"$bb" wait "$a" --timeout 1m >/dev/null 2>&1
check "a job cancelled while its setup was cut off does not run" "yes 0" "$(in_state "$a" cancelled) $(says "$a" '^set-up-7')"
cp "$work/project.ini" "$ini"

# ---- one command on several machines: a second worker, and one of another system that is never there

join_as smoke-two
"$bin/bb-worker$ext" run --data "$work/smoke-two" >>"$work/smoke-two.out" 2>&1 &
two_pid=$!
both() { [ "$(online | grep -c .)" = 2 ] && echo yes; }
check "a second worker is there" yes "$(wait_for 30 both)"
two_winpid=$(winpid "$two_pid")
join_as smoke-away
case "$sys" in windows*) here=windows other=macos ;; macos*) here=macos other=linux ;; *) here=linux other=macos ;; esac

if [ "$win" = 1 ]; then who='echo %BB_WORKER%>who.txt'; else who='echo $BB_WORKER >who.txt'; fi
printf '\n[task.who]\neach = worker\nsh = exit 9\nsh.%s = %s\noutputs = who.txt\n' "$here" "$who" >>"$ini"
"$bb" task who >"$work/each.out" 2>&1
check "a task runs on every machine that fits" 0 $?
check "the outputs of each are in a folder of its own" "smoke-worker smoke-two" "$(cat bb-out/smoke-worker/who.txt bb-out/smoke-two/who.txt 2>/dev/null | tr -d ' \r' | tr '\n' ' ' | sed 's/ $//')"
check "the table has a line for each, also for the one that is not there" 3 "$(grep -cE "^bb: ($here|$other) +smoke-(worker|two|away) +(done|left out) " "$work/each.out")"
"$bb" run -q --needs os="$here" --each os --out who.txt --sh "$who" >/dev/null 2>&1
check "one machine of one system" "0 yes" "$? $([ -f "bb-out/$here/who.txt" ] && echo yes)"
check "bb-out is no part of the project" 0 "$("$bb" run -q --sh "$([ "$win" = 1 ] && echo 'dir /b /s bb-out' || echo 'find bb-out -type f')" 2>/dev/null | grep -c who.txt)"

# (the pairing says which system a worker runs that has not reported yet)
py_os() { sed "/\"name\": \"smoke-away\"/,/}/s/\"os\": \"[a-z]*\"/\"os\": \"$other\"/" "$BB_CONFIG/workers.json"; }
py_os >"$work/workers.json" && cp "$work/workers.json" "$BB_CONFIG/workers.json"
: >"$work/a-file"
"$bb" run --needs os="$here" --each os --out who.txt --to "$work/a-file" --sh "$who" >"$work/each.out" 2>&1
check "a run whose outputs cannot be brought here says why" "1 1" "$? $(grep -c "the outputs could not be fetched" "$work/each.out")"
"$bb" run -q --each os --json --sh "exit 0" >"$work/each.json" 2>/dev/null
check "a system whose machines are not there makes the run fail, and is named" "1 1" "$? $(grep -A4 "\"system\": \"$other\"" "$work/each.json" | grep -c '"missing": true')"
printf '\n[task.fails]\neach = os\nneeds = os=%s\nsh = echo the-reason && exit 5\n' "$here" >>"$ini"
"$bb" task fails -d >"$work/each.out" 2>&1
a=$(sed -n 's/^job \(j-[a-z0-9]*\) sent to .*/\1/p' "$work/each.out")
check "-d says how to wait for them" 1 "$(grep -c "bb wait $a" "$work/each.out")"
b=$("$bb" run -d --json --sh "exit 0" 2>/dev/null | job_of)
"$bb" wait "$a" "$b" --timeout 1m >"$work/each.out" 2>&1
check "bb wait of several ends with their first failure and the table" "5 1 1" "$? $(grep -cE "^fails +$here +[a-z-]+ +failed +5 " "$work/each.out") $(grep -c '| the-reason' "$work/each.out")"

exec 3>&2 2>/dev/null
stop "$two_pid" "$two_winpid"
wait "$two_pid"
exec 2>&3 3>&-
"$bb" unpair smoke-two >/dev/null 2>&1
"$bb" unpair smoke-away >/dev/null 2>&1
"$bb" clean -w smoke-worker >/dev/null 2>&1
wait_for 30 nothing_kept >/dev/null
rm -rf "$work/proj/bb-out"
cp "$work/project.ini" "$ini"
