# The main machine's terminal on a worker: bb shell (worker/src/shell.rs, bb_exec's pty.rs and
# console.rs).  A person at a terminal is played by terminal.py, where there is a Python.

terminal_told() { [ "$("$bb" workers --json | grep -c '"terminal": true')" = "$1" ] && echo yes; }
wlog="$work/worker/logs/worker.log"

# --- the owner decides
check "a worker gives no terminal by itself" yes "$(terminal_told 0)"
"$bb" shell smoke-worker </dev/null >"$work/shell.out" 2>&1
code=$?
check "... and bb shell says who can allow it" "255 1" "$code $(grep -c "config --terminal yes" "$work/shell.out")"
"$bin/bb-worker$ext" config --data "$work/worker" --terminal yes >"$work/shell.out" 2>&1
check "bb-worker config --terminal yes" 1 "$(grep -c "terminal  *the main machine may open a terminal here" "$work/shell.out")"
check "... the main machine hears of it" yes "$(wait_for 30 terminal_told 1)"

# --- commands from a pipe: their output and nothing else, and the shell's exit code
if [ "$win" = 1 ]; then
    printf '"one-" + (40 + 2)\nexit 7\n' | "$bb" shell smoke-worker >"$work/shell.out" 2>"$work/shell.err"
else
    printf 'echo one-$((40 + 2))\nexit 7\n' | "$bb" shell smoke-worker >"$work/shell.out" 2>"$work/shell.err"
fi
code=$?
check "bb shell runs commands from a pipe" "one-42 7" "$(tr -d '\r' <"$work/shell.out" | tr '\n' ' ')$code"
[ "$code" = 7 ] || cat "$work/shell.err"
# (more than fits into what may be on its way: all of it comes, in its order)
if [ "$win" = 1 ]; then many='(1..200000) -join [char]10'; else many='seq 1 200000'; fi
echo "$many" | "$bb" shell smoke-worker 2>/dev/null | tr -d '\r' | awk '$1 != NR { bad = 1 } END { print NR, bad + 0 }' >"$work/shell.out"
check "... also a lot of output comes complete and in order" "200000 0" "$(cat "$work/shell.out")"

# --- a person at a terminal
terminal_py=""
for p in python3 python; do
    if "$p" -c "import sys; sys.exit(sys.version_info < (3, 6))" >/dev/null 2>&1; then
        terminal_py=$p
        break
    fi
done
here="$root/tools/smoke.d" shell_bb=$bb
[ "$win" = 1 ] && here=$(cygpath -m "$here") shell_bb=$(cygpath -m "$bb")
person() { # steps of terminal.py -> yes, or what went wrong
    "$terminal_py" "$here/terminal.py" "$@" -- "$shell_bb" shell smoke-worker >"$work/person.out" 2>&1 && echo yes || cat "$work/person.out"
}
if [ -z "$terminal_py" ]; then
    echo "left out: a person at a terminal (there is no Python here)"
elif [ "$win" = 1 ]; then
    # a program that would run on for an hour, beside the shell
    aside="cd \$env:TEMP; cmd /c 'start /b ping -n 3377 127.0.0.1 >nul'"
    asides() { [ "$(powershell -NoProfile -Command "@(Get-CimInstance Win32_Process -Filter \"Name='PING.EXE'\" | Where-Object CommandLine -like '*-n 3377 *').Count" | tr -d '\r')" = "$1" ] && echo yes; }
    check "a terminal: a command, its size, Ctrl+C, the exit code" yes "$(person \
        see 'To leave' see '> ' type '"two-" + (20 + 3)\r' see 'two-23' \
        size 77x21 wait 1 type '"size-" + $Host.UI.RawUI.WindowSize\r' see 'size-77,21' \
        type 'ping -t 127.0.0.1\r' see 'TTL=' type '\x03' see '> ' type '"after-" + (1 + 1)\r' see 'after-2' \
        type 'exit 5\r' end 5)"
    check "Enter ~ . leaves the terminal" yes "$(person see '> ' type "$aside\r" see '> ' type '"sure-" + (2 + 2)\r' see 'sure-4' type '\r~.' see 'leaving' end 0)"
else
    aside='nohup sleep 3377 >/dev/null 2>&1 &'
    asides() { [ "$(ps -A -o args 2>/dev/null | grep -c '^sleep 3377')" = "$1" ] && echo yes; }
    check "a terminal: a command, its size, Ctrl+C, the exit code" yes "$(person \
        see 'To leave' type 'echo two-$((20 + 3))\r' see 'two-23' \
        size 77x21 wait 1 type 'echo size-$(stty size)\r' see 'size-21 77' \
        type 'sleep 300\r' wait 1 type '\x03' type 'echo after-$((1 + 1))\r' see 'after-2' \
        type 'tty && echo term-$TERM\r' see 'term-xterm-256color' \
        type 'exit 5\r' end 5)"
    # (whole, and in two pieces: what a program there writes reaches the title, not the clipboard here)
    check "... a program there sets its title, and not the clipboard here" yes "$(person see 'To leave' \
        type 'printf "\\033]2;a-title\\007\\033]52;c;eA==\\007"; sleep 1; printf "\\033]5"; sleep 1; printf "2;c;eA==\\007"; echo told-$((4 + 4))\r' see 'told-8' \
        raw '\x1b]2;a-title\x07' never '\x1b]52' never '52;c;eA==\x07' type 'exit\r' end 0)"
    check "Enter ~ . leaves the terminal" yes "$(person see 'To leave' type "$aside\r" type 'echo sure-$((2 + 2))\r' see 'sure-4' type '\r~.' see 'leaving' end 0)"
    if command -v setsid >/dev/null 2>&1; then
        # (one that left the session, too: Linux knows it by what it inherited)
        check "... also with a program that made itself independent" yes "$(person see 'To leave' type 'setsid sleep 3377 >/dev/null 2>&1 &\r' type 'echo sure-$((2 + 2))\r' see 'sure-4' type '\r~.' see 'leaving' end 0)"
    fi
fi
[ -z "$terminal_py" ] || check "... and what was started in it ends with it" yes "$(wait_for 20 asides 0)"

# --- switched off here, it ends at once, whatever its other end does: the relay takes nothing
# while a program in it writes on and on
hold_relay() { # stop | go on
    if [ "$win" = 1 ]; then
        "$terminal_py" -c 'import ctypes, sys
h = ctypes.windll.kernel32.OpenProcess(0x800, 0, int(sys.argv[2]))
n = ctypes.windll.ntdll
(n.NtSuspendProcess if sys.argv[1] == "stop" else n.NtResumeProcess)(ctypes.c_void_p(h))' "$1" "$relay_winpid"
    elif [ "$1" = stop ]; then kill -STOP "$relay_pid"; else kill -CONT "$relay_pid"; fi
}
if [ -n "$terminal_py" ]; then
    if [ "$win" = 1 ]; then flood='while ($true) { "flood-" + (3 + 4) }'; else flood='while :; do echo flood-$((3 + 4)); done'; fi
    "$terminal_py" "$here/terminal.py" see 'To leave' wait 2 type "$aside\r" wait 1 type "$flood\r" see 'flood-7' wait 120 -- "$shell_bb" shell smoke-worker >"$work/flood.out" 2>&1 &
    flood_pid=$!
    wait_for 40 asides 1 >/dev/null || cat "$work/flood.out"
    flood_winpid=$(winpid "$flood_pid")
    sleep 4
    hold_relay stop
    # (until the worker waits for it with what it says of itself every few seconds, too)
    sleep 12
    "$bin/bb-worker$ext" config --data "$work/worker" --terminal no >/dev/null
    ended_off() { grep "terminal here ended after" "$wlog" | grep "switched off here"; }
    check "switched off, a terminal ends though the relay takes nothing" yes "$([ -n "$(wait_for 20 ended_off)" ] && echo yes)"
    check "... with what was started in it" yes "$(wait_for 20 asides 0)"
    hold_relay go
    exec 3>&2 2>/dev/null
    stop "$flood_pid" "$flood_winpid"
    wait "$flood_pid"
    exec 2>&3 3>&-
fi

# --- the worker's log says that, not what
check "each terminal is in the worker's log, with its start and its end" yes "$([ "$(grep -c "opened a terminal here" "$wlog")" -ge 2 ] && [ "$(grep -c "terminal here ended after" "$wlog")" -ge 2 ] && echo yes)"
check "... and nothing of what was typed or shown" 0 "$(grep -c "one-\|two-\|sure-\|flood-" "$wlog")"
# (the order that opened one starts no second shell when the relay brings it again after a restart)
check "the worker's file knows the terminals there were" yes "$(grep -q '"t-' "$work/worker/state.json" && echo yes)"
"$bin/bb-worker$ext" config --data "$work/worker" --terminal no >/dev/null
check "switched off again, the main machine hears of it" yes "$(wait_for 60 terminal_told 0)"
