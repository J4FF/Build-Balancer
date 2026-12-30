# A worker that answers the relay and does not get on: it says so itself, and where it is; the
# main machine sees it also of a worker that says nothing; the word to update starts it again,
# and no job is lost on the way.
# (read into tools/smoke.sh; a second worker is paired for a while.  BB_FAKE_HANG names a file:
# while it is there, a step of the worker whose name holds one of its lines does not get on.)

st_dir="$work/smoke-stuck"
st_log="$st_dir/logs/worker.log"
st_run() {
    BB_FAKE_HANG="$work/hang" BB_STUCK_SECS=6 BB_RELEASE_URL="http://127.0.0.1:9" "$bin/bb-worker$ext" run --data "$st_dir" >>"$work/smoke-stuck.out" 2>&1 &
    st_pid=$!
    st_winpid=$(winpid "$st_pid")
}
st_let_go() { # (Windows removes no file that is being read right now, and the worker reads it often)
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        rm -f "$work/hang" 2>/dev/null
        [ -e "$work/hang" ] || return 0
        sleep 1
    done
}
st_line() { "$bb" workers | grep "^smoke-stuck  "; }
st_online() { st_line | grep " online "; }
st_stuck() { st_line | grep " STUCK "; }
st_hint() { "$bb" workers | grep "^smoke-stuck: it answers"; }
st_logged() { # text, how often at least
    [ "$(grep -c "$1" "$st_log" 2>/dev/null)" -ge "$2" ] && echo yes
}
# the worker's own part of `bb workers --json`: from its name to the next one's
st_json() { "$bb" workers --json | awk '/^ *"name": "smoke-/ { on = /smoke-stuck/ } on' | grep "\"$1\"" | head -1 | tr -d '\r' | sed 's/^[^:]*: *//; s/,$//'; }
# a job that runs until it is let go (or for some minutes, should nobody do so)
if [ "$win" = 1 ]; then
    st_nap="(for /l %%i in (1,1,200) do @if not exist \"$work/st-go\" ping -n 2 127.0.0.1 >nul) & echo long-one"
else
    st_nap="i=0; while [ ! -e '$work/st-go' ] && [ \$i -lt 200 ]; do sleep 1; i=\$((i + 1)); done; echo long-one"
fi

join_as smoke-stuck
st_run
check "a second worker is there" yes "$(wait_for 40 st_online >/dev/null && echo yes)"
check "... and gets on" "0 \"\"" "$(st_json stuck_seconds) $(st_json stuck_at)"
"$bb" run -q --slot held -w smoke-stuck --sh "echo x" >/dev/null 2>&1
check "... and holds the project's files" 0 $?
st_long=$("$bb" run -d --json --no-sync --slot long -w smoke-stuck --sh "$st_nap" | job_of)
check "... with a job that runs" yes "$(wait_for 30 in_state "$st_long" running)"

printf 'looking at the projects in' >"$work/hang"
check "a worker that does not get on is no longer shown as online" yes "$(wait_for 60 st_stuck >/dev/null && echo yes)"
check "... with where it is, and what helps" 1 "$(st_hint | grep "it has been looking at the projects in " | grep -c "bb update -w smoke-stuck. starts it again")"
check "... also as JSON" "yes \"looking at" "$([ "$(st_json stuck_seconds)" -ge 6 ] && echo yes) $(st_json stuck_at | cut -c1-11)"
check "... and in its own log" yes "$(st_logged "does not get on, and starts no job: for .* it has been looking at the projects in " 1)"
"$bb" run -d --json --no-sync --slot waits -w smoke-stuck --sh "echo after-all" >"$work/st.out" 2>"$work/st.err"
st_waits=$(job_of <"$work/st.out")
check "a job for it is taken, and bb says that it waits" 1 "$(grep -c "note: smoke-stuck does not get on for .*: the job waits there" "$work/st.err")"
"$bb" run --each worker --no-sync --timeout 2m --sh "echo each" >"$work/st.out" 2>&1
check "a run on every worker leaves it out and says why" yes "$(grep -q "smoke-stuck.*does not get on for" "$work/st.out" && echo yes)"
check "a job for no worker in particular goes to one that gets on" smoke-worker "$("$bb" status "$("$bb" run -d --json --no-sync --light --sh "echo x" | job_of)" --json | grep '"worker"' | sed 's/.*: "\(.*\)".*/\1/')"
"$bb" run -d --no-sync --slot held --sh "echo x" >"$work/st.out" 2>&1
check "... one that needs the files that are there is refused, not left to wait" 1 "$(grep -c "are on smoke-stuck, which does not get on: send them along" "$work/st.out")"
check "... and the one that waits still does" queued "$(state_of "$st_waits")"

# what holds it up is still there when it is asked to start again: nobody waits for that
"$bb" update -w smoke-stuck >/dev/null 2>&1
check "asked to update, it starts again, though the releases cannot be reached" yes "$(wait_for 60 st_logged "version .* started" 2)"
check "... and says why" yes "$(st_logged "starting again: for .* this worker has been" 1)"
check "... the job that ran goes on" running "$(state_of "$st_long")"
: >"$work/st-go"
st_let_go
check "once nothing holds it up, it is online again" yes "$(wait_for 60 st_online >/dev/null && echo yes)"
check "... with nothing more to say about it" "0 \"\" 0" "$(st_json stuck_seconds) $(st_json stuck_at) $(st_hint | grep -c .)"
"$bb" wait "$st_waits" "$st_long" --timeout 2m >/dev/null 2>&1
check "... the job that waited ran" "done after-all" "$(state_of "$st_waits") $("$bb" logs "$st_waits" | tr -d '\r')"
check "... and the long one, over the restart" "done 1" "$(state_of "$st_long") $("$bb" logs "$st_long" | grep -c "long-one")"

# held up for a while only: it gets on by itself, and says that, too
printf 'choosing the next job' >"$work/hang"
wait_for 60 st_stuck >/dev/null
check "held up somewhere else, it says that" 1 "$(st_hint | grep -c "it has been choosing the next job")"
st_let_go
check "... and gets on by itself when it can" yes "$(wait_for 40 st_online >/dev/null && wait_for 10 st_logged "this worker gets on again" 1)"

# It gets on in the very moment its watcher says that it does not, and is at a long removal right
# after: what was true before must not stay, neither at the relay nor for the app on this machine.
st_before=$(grep -c "does not get on, and starts no job" "$st_log")
st_again=$(grep -c "this worker gets on again" "$st_log")
st_here() { grep -c "looking at the projects in" "$st_dir/status.json"; }
printf 'looking at the projects in\ntelling the main machine in its place\n' >"$work/hang"
wait_for 60 st_logged "does not get on, and starts no job" "$((st_before + 1))" >/dev/null
check "the watcher holds back what it is to say" "1 0" "$(st_online | grep -c .) $(st_here)"
st_seen=$(date +%s)
st_fresh() { st_age=$(st_json status_age_seconds) && [ "${st_age:-999}" -le "$(($(date +%s) - st_seen))" ] && echo yes; }
sleep 1
printf 'removing projects it was asked to remove\ntelling the main machine in its place\n' >"$work/hang"
check "... the worker gets on, and says so itself" yes "$(wait_for 40 st_fresh)"
sleep 10 # (it looks for something to remove every three seconds, and is silent six later)
printf 'removing projects it was asked to remove\n' >"$work/hang"
check "... then the watcher has its say" yes "$(wait_for 40 st_logged "this worker gets on again" "$((st_again + 1))")"
check "... and what stays is that it gets on, at the relay and here" "1 0 0" "$(st_online | grep -c .) $(st_json stuck_seconds) $(st_here)"
st_let_go

st_end() { # the worker, also one that started again by itself
    st_now=$(cat "$st_dir/engine.pid")
    exec 3>&2 2>/dev/null
    if [ "$win" = 1 ]; then stop "" "$st_now"; else stop "$st_now" ""; fi
    stop "$st_pid" "$st_winpid"
    wait "$st_pid"
    exec 2>&3 3>&-
}
# A worker that says nothing of it (before 0.1.18): the relay hears from it, and gets no status.
# (played by one that was ended: for a minute it still counts as online)
st_end
sleep 7
check "a worker that only just went quiet is online" 1 "$(st_online | grep -c .)"
check "... and one that sends no status for long is not" 1 "$(BB_SILENT_SECS=5 "$bb" workers | grep -c "^smoke-stuck  *STUCK ")"
check "... with what is known of it" 1 "$(BB_SILENT_SECS=5 "$bb" workers | grep "^smoke-stuck: it answers" | grep -c "has sent no status for .* Start Build Balancer on .* again")"

# what the app without a window tells of it
st_app="$bin/BuildBalancer$ext"
if [ -f "$st_app" ]; then
    printf '{"background": true}' >"$BB_CONFIG/notify.json"
    st_tells() { grep "title=smoke-stuck does not get on" "$work/st-app.log"; }
    st_works() { grep "title=smoke-stuck works again" "$work/st-app.log"; }
    # (15 s: a worker reports every ten.  With less it counts as silent in between, and an app
    # that looks every five may always meet it then)
    jfgui_TRAY_DRYRUN=1 BB_NOTIFY_STEP_SECS=1 BB_NOTIFY_GONE_SECS=2 BB_SILENT_SECS=15 "$st_app" --background --config "$BB_CONFIG" --data "$work/no-worker" --lang en >"$work/st-app.log" 2>&1 &
    st_apppid=$!
    st_appwin=$(winpid "$st_apppid")
    check "the app tells of it" 1 "$(wait_for 40 st_tells | grep -c "has started no job for")"
    # (this time the app lends there, in the background)
    mkdir -p "$work/st-conf"
    printf '[worker]\nlend=1\nautostart=0\n[update]\ncheck=0\n' >"$work/st-conf/app.ini"
    jfgui_TRAY_DRYRUN=1 BB_FAKE_HANG="$work/hang" BB_STUCK_SECS=6 BB_RELEASE_URL="http://127.0.0.1:9" "$st_app" --background --config "$work/st-conf" --data "$st_dir" --lang en >"$work/st-lend.log" 2>&1 &
    st_pid=$!
    st_winpid=$(winpid "$st_pid")
    check "... and that it works again" yes "$(wait_for 60 st_works >/dev/null && echo yes)"
    check "... once each" "1 1" "$(st_tells | grep -c .) $(st_works | grep -c .)"
    exec 3>&2 2>/dev/null
    stop "$st_apppid" "$st_appwin"
    wait "$st_apppid"
    exec 2>&3 3>&-
    st_before=$(grep -c "version .* started" "$st_log")
    printf 'looking at the projects in' >"$work/hang"
    check "an app that lends and does not get on is seen, too" yes "$(wait_for 60 st_stuck >/dev/null && echo yes)"
    "$bb" update -w smoke-stuck >/dev/null 2>&1
    check "... and starts again when it is asked to update" yes "$(wait_for 60 st_logged "version .* started" "$((st_before + 1))")"
    st_let_go
    check "... and is online again" yes "$(wait_for 60 st_online >/dev/null && echo yes)"
    st_end
    # a window that lends itself: the worker in it hangs from the start, and the window goes on
    # and says so once that took too long (without a display: a script looks at it)
    printf 'looking at the projects in' >"$work/hang"
    cat >"$work/st.uis" <<'UIS'
size 1040 1600
wait real 2000
expect "Leistung verleihen" checked
# (207: the bar that warns of it)
expect #207 missing
wait real 8000
expect #207 exists
UIS
    BB_LEND_IN_WINDOW=1 BB_FAKE_HANG="$work/hang" BB_STUCK_SECS=6 BB_RELEASE_URL="http://127.0.0.1:9" "$st_app" --config "$work/st-conf" --data "$st_dir" --script "$work/st.uis" >"$work/st-window.out" 2>&1
    st_r=$?
    check "a window that lends itself says that its worker does not get on" 0 $st_r
    [ "$st_r" = 0 ] || tail -n 20 "$work/st-window.out" | sed 's/^/      | /'
    st_let_go
    rm -f "$BB_CONFIG/notify.json" "$BB_CONFIG/notify-state.json"
else
    echo "      (no $st_app: the app is not looked at)"
fi
"$bb" unpair smoke-stuck >/dev/null 2>&1

# one that never sent a status since it was paired: it hangs before the first, and is too old to
# say so (here: it would only after a quarter of an hour)
printf 'removing projects it was asked to remove' >"$work/hang"
join_as smoke-mute
BB_FAKE_HANG="$work/hang" BB_STUCK_SECS=900 "$bin/bb-worker$ext" run --data "$work/smoke-mute" >>"$work/smoke-stuck.out" 2>&1 &
st_pid=$!
st_winpid=$(winpid "$st_pid")
st_dir="$work/smoke-mute"
st_mute() { BB_SILENT_SECS=3 "$bb" workers | grep "^smoke-mute  *STUCK "; }
check "a worker that hung before its first status is seen, too" yes "$(wait_for 40 st_mute >/dev/null && echo yes)"
check "... and for less time than that it only has not reported" 0 "$("$bb" workers | grep -c "^smoke-mute  *STUCK ")"
st_let_go
st_muteson() { "$bb" workers --json | awk '/^ *"name": "smoke-/ { on = /smoke-mute/ } on' | grep '"version"'; }
check "... until it reports" yes "$(wait_for 40 st_muteson >/dev/null && [ -z "$(st_mute)" ] && echo yes)"
st_end
"$bb" unpair smoke-mute >/dev/null 2>&1
rm -rf "$work/smoke-stuck"
rm -rf "$st_dir"
