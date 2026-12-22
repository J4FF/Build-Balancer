# notify: what the app without a window tells the person at the main machine (gui/src/watch.rs,
# background.rs), and the address of their phone.  Nothing real is shown: JFLib prints what it
# would show (jfgui_TRAY_DRYRUN), and the phone is a small web server here.
n_app="$bin/BuildBalancer$ext"
n_log="$work/tray.out"
n_got="$work/hook.jsonl"
n_port=$((port + 1))
n_url="http://127.0.0.1:$n_port/smoke-secret-topic"
n_pid="" n_winpid="" n_hook="" n_hookwin=""

"$bb" notify --url "http://ntfy.example.org/smoke-secret-topic" >"$work/n.out" 2>&1
check "notify: an address on the internet needs https" 1 "$(grep -c "https://" "$work/n.out")"
check "... and what bb says does not repeat it" 0 "$(grep -c "smoke-secret-topic" "$work/n.out")"
"$bb" notify --test >"$work/n.out" 2>&1
check "bb notify --test without an address says so" 1 "$(grep -c "there is no address yet" "$work/n.out")"
"$bb" notify --url "$n_url" >"$work/n.out" 2>&1
check "bb notify --url" 0 $?
"$bb" notify --off >/dev/null 2>&1
echo "$n_url" | "$bb" notify --url - >>"$work/n.out" 2>&1
check "... from standard input, too" 0 $?
"$bb" notify --json >>"$work/n.out" 2>&1
"$bb" notify >>"$work/n.out" 2>&1
check "... which nothing prints" 0 "$(grep -c "smoke-secret-topic" "$work/n.out")"
check "... but that it is set" 1 "$(grep -c '"set": true' "$work/n.out")"
# (its file is its owner's alone, as main.json is)
[ "$win" = 1 ] || check "... in a file only its owner reads" "$(ls -l "$BB_CONFIG/main.json" | cut -c1-10)" "$(ls -l "$BB_CONFIG/notify.json" | cut -c1-10)"
# (said before anything is sent; no job comes of it, which the app would tell of further down)
"$bb" run -d -w no-such-worker --notify --no-sync --sh "echo x" >"$work/n.out" 2>&1
check "bb run --notify says when nobody would tell" 1 "$(grep -c "nobody tells you" "$work/n.out")"

# (a python that runs: on Windows "python3" can be the store's stand-in)
n_py=""
for p in python3 python py; do
    [ -z "$n_py" ] && "$p" -c "import http.server" >/dev/null 2>&1 && n_py=$p
done
if [ -n "$n_py" ]; then
    n_script="$root/tools/hook.py"
    [ "$win" = 1 ] && n_script=$(cygpath -m "$n_script")
    "$n_py" "$n_script" "$n_port" "$n_got" >/dev/null 2>&1 &
    n_hook=$!
    n_hookwin=$(winpid "$n_hook")
    # (also where the test is ended in the middle; the app ends by itself once its folder is gone)
    trap 'stop "$n_hook" "$n_hookwin"; cleanup' EXIT
    n_sent() { "$bb" notify --test >/dev/null 2>&1 && echo yes; }
    check "bb notify --test sends a message" yes "$(wait_for 20 n_sent)"
    check "... as text with a title, as ntfy takes it" 1 "$(grep '"title": "Build Balancer"' "$n_got" | grep -c '"type": "text/plain')"
    "$bb" notify --url "$n_url" --kind discord --test >/dev/null 2>&1
    check "... and as JSON for a Discord webhook" 1 "$(grep '"type": "application/json"' "$n_got" | grep -c 'content')"
    "$bb" notify --url "$n_url/gone" --test >"$work/n.out" 2>&1
    check "... and says why, where the service does not take it" 1 "$(grep -c "answer 404" "$work/n.out")"
    "$bb" notify --url "$n_url" >/dev/null 2>&1
else
    echo "      (no python here: nothing takes messages, what is sent is not looked at)"
fi

if [ -f "$n_app" ]; then
    # lending was stopped in the symbol's menu: the window that is opened later leaves it so
    # (else the symbol would go, and with it the way to go on)
    mkdir -p "$work/paused/worker"
    cp "$work/worker/worker.json" "$work/paused/worker/"
    printf '[worker]\nlend=0\npaused=1\nautostart=0\n[update]\ncheck=0\n' >"$work/paused/app.ini"
    echo "wait real 1000" >"$work/paused/look.uis"
    "$n_app" --config "$work/paused" --data "$work/paused/worker" --script "$work/paused/look.uis" >"$work/n.out" 2>&1
    check "a pause made in the symbol's menu outlives the window" "0 1 1" "$? $(grep -cE '^lend *= *0' "$work/paused/app.ini") $(grep -cE '^paused *= *1' "$work/paused/app.ini")"
    n_start() {
        jfgui_TRAY_DRYRUN=1 BB_NOTIFY_STEP_SECS=1 "$n_app" --background --config "$BB_CONFIG" --data "$work/no-worker" --lang en >>"$n_log" 2>&1 &
        n_pid=$!
        n_winpid=$(winpid "$n_pid")
    }
    n_says() { grep -E "$1" "$n_log" 2>/dev/null | head -1; }
    n_count() { grep -cE "$1" "$n_log"; }
    n_told() { # what to look for, its description
        check "$2" yes "$(wait_for 40 n_says "$1" >/dev/null && echo yes)"
    }
    n_ended() { # (a child that ended still takes signals until the shell asked for its end)
        kill -0 "$n_pid" 2>/dev/null || { echo yes; return; }
        [ "$win" = 1 ] || case "$(ps -o stat= -p "$n_pid" 2>/dev/null)" in '' | Z*) echo yes ;; esac
    }
    n_click() { # (in one step: the app looks at the file while it is written)
        echo "$1" >"$BB_CONFIG/tray.click.new" && mv "$BB_CONFIG/tray.click.new" "$BB_CONFIG/tray.click"
    }

    # switched off, as it is until somebody switches it on: a main machine keeps nothing running
    jfgui_TRAY_DRYRUN=1 "$n_app" --background --config "$BB_CONFIG" --data "$work/no-worker" >"$n_log" 2>&1
    check "notify: without its switch the app does not stay in the background" 0 "$(n_count .)"

    # (the switch in the app's settings; the address stays)
    sed 's/"background": false/"background": true/' "$BB_CONFIG/notify.json" >"$work/n.json" && cat "$work/n.json" >"$BB_CONFIG/notify.json"
    # (two machines: a job that names none waits at both, and its record does not say who took it)
    join_as smoke-tell
    "$bin/bb-worker$ext" run --data "$work/smoke-tell" >>"$work/smoke-tell.out" 2>&1 &
    n_second=$!
    n_both() { [ "$(online | grep -c .)" = 2 ] && echo yes; }
    check "... beside a second worker" yes "$(wait_for 30 n_both)"
    n_secondwin=$(winpid "$n_second")
    n_start
    n_told "set icon=.*No jobs on their way" "with it, it shows its symbol and what goes on"
    jfgui_TRAY_DRYRUN=1 "$n_app" --background --config "$BB_CONFIG" --data "$work/no-worker" >"$work/n.out" 2>&1
    check "... once: a second start ends" 0 "$(grep -c "tray:" "$work/n.out")"
    n_quiet=$("$bb" run -d --json --no-sync --label not-asked-for --sh "echo x" | job_of)
    "$bb" run -d --notify --no-sync --label asked-for --sh "echo smoke-secret-output" >/dev/null 2>&1
    n_told "notify 1 title=Done: smoke .*asked-for" "a job sent with --notify is told when it ended, though no bb waits for it"
    wait_for 30 in_state "$n_quiet" done >/dev/null
    n_click "note 1"
    n_told "open jobs:j-" "a click on the message opens the app at that job"
    "$bb" run --notify --no-sync --label breaks --sh "exit 3" >/dev/null 2>&1
    n_told "title=Failed: smoke .*breaks body=.*exit code 3" "one that failed says so"
    # (the window says which job it shows while it has the keyboard)
    n_nap='sleep 3'
    [ "$win" = 1 ] && n_nap='ping -n 4 127.0.0.1 >nul'
    n_seen=$("$bb" run -d --json --notify --no-sync --label looked-at --sh "$n_nap" | job_of)
    echo "{\"pid\": 1, \"time\": $(($(date +%s) + 20)), \"job\": \"$n_seen\"}" >"$BB_CONFIG/window.json"
    n_passed() { grep -q "$n_seen" "$BB_CONFIG/notify-state.json" && [ "$(state_of "$n_seen")" = done ] && echo yes; }
    wait_for 40 n_passed >/dev/null
    sleep 3
    check "one the person looks at in the window is not told" 0 "$(n_count "looked-at")"
    rm -f "$BB_CONFIG/window.json"
    check "... and no other job is told" 0 "$(n_count "not-asked-for|$n_quiet")"
    check "... none of them twice" 2 "$(n_count "tray: notify")"
    if [ -n "$n_py" ]; then
        n_phone() { grep "asked-for" "$n_got"; }
        check "the phone gets it, too" 1 "$(wait_for 20 n_phone | grep -c .)"
        check "... without the command or its output" 0 "$(grep -cE "smoke-secret-output|echo|exit 3" "$n_got")"
    fi
    check "... and the log knows nothing of the address" 0 "$(n_count smoke-secret-topic)"
    n_click "menu 5"
    n_told "5=Notifications[^*]*$" "the symbol's menu mutes it"
    n_click "menu 6"
    check "... and ends it" yes "$(wait_for 20 n_ended)"
    check "... and the symbol goes" 1 "$(n_count "tray: remove")"
    # what was told stays told when it starts again
    sed 's/"muted": true/"muted": false/' "$BB_CONFIG/notify.json" >"$work/n.json" && cat "$work/n.json" >"$BB_CONFIG/notify.json"
    n_start
    n_again() { [ "$(n_count "set icon=.*No jobs on their way")" -ge 2 ] && echo yes; }
    wait_for 20 n_again >/dev/null
    sleep 3
    check "started again, it tells nothing twice" 2 "$(n_count "tray: notify")"
    n_click "menu 6"
    wait_for 20 n_ended >/dev/null || stop "$n_pid" "$n_winpid"
    exec 3>&2 2>/dev/null
    stop "$n_second" "$n_secondwin"
    wait "$n_second"
    exec 2>&3 3>&-
    "$bb" unpair smoke-tell >/dev/null 2>&1
else
    echo "      (no $n_app: the app is not looked at)"
fi

"$bb" notify --off >/dev/null 2>&1
check "bb notify --off forgets the address" 0 "$(grep -c "smoke-secret-topic" "$BB_CONFIG/notify.json")"
if [ -n "$n_hook" ]; then
    exec 3>&2 2>/dev/null # (the shell's note that a program was killed)
    stop "$n_hook" "$n_hookwin"
    wait "$n_hook"
    exec 2>&3 3>&-
    trap cleanup EXIT
fi
rm -f "$BB_CONFIG/notify.json" "$BB_CONFIG/notify-state.json" "$BB_CONFIG/quit.request"
