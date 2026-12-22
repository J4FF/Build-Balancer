# The direct way between the main machine and a worker (worker/src/direct.rs, cli/src/direct.rs):
# off unless the worker's owner wants it, files that go that way and not through the relay, and
# nothing lost where the way is gone again.
#
# Both sides are told that this machine's own address will do (BB_DIRECT_LOOPBACK): the worker
# listens on 127.0.0.1 and nowhere else here.
near_port=$((port + 1))
way() { "$bb" workers --json 2>/dev/null | sed -n 's/.*"way": "\(.*\)".*/\1/p'; }
way_is() { [ "$(way)" = "$1" ] && echo yes; }
at_relay() { "$bb" relay --json | sed -n 's/.*"blob_bytes": \([0-9]*\).*/\1/p'; }
direct_is() { "$bin/bb-worker$ext" config --data "$work/worker" --direct "$1" >/dev/null 2>&1; }
restart_worker() { # with what is in the environment now
    exec 3>&2 2>/dev/null
    stop "$worker_pid" "$worker_winpid"
    wait "$worker_pid"
    exec 2>&3 3>&-
    offline() { "$bb" workers --json | grep -q '"online": false' && echo yes; }
    wait_for 60 offline >/dev/null
    start_worker
}
# (noise: nothing of it is at the relay from an earlier part, and it does not get smaller)
noise() { head -c "$2" /dev/urandom >"$1"; }

export BB_DIRECT_LOOPBACK=1
restart_worker
check "a worker opens no port by itself" "relay 0" "$(way) $(grep -c "connect to this worker directly: port" "$work/worker/logs/worker.log")"
direct_is maybe
check "... and bb-worker takes yes, no or a port" 1 "$?"
direct_is "$near_port"
check "the direct way works once its owner allows it" yes "$(wait_for 90 way_is direct)"
check "... and bb workers says where" 1 "$("$bb" workers | grep -c "way: *direct (127.0.0.1:$near_port)")"

mkdir -p "$work/proj/near"
noise "$work/proj/near/big.bin" 6000000
before=$(at_relay)
if [ "$win" = 1 ]; then turn='copy /b near\big.bin near\back.bin >nul & echo more>>near\back.bin'; else turn='cp near/big.bin near/back.bin; echo more >>near/back.bin'; fi
"$bb" run --out near/back.bin --sh "$turn" >"$work/near.out" 2>&1
check "a job runs with files that went there directly" "0 1" "$? $(grep -c "sent directly" "$work/near.out")"
check "... its outputs come back" "$(cksum <"$work/proj/near/big.bin")" "$(head -c 6000000 "$work/proj/near/back.bin" | cksum)"
check "... and the relay has seen none of it" yes "$([ $(($(at_relay) - before)) -lt 1000000 ] && echo yes)"

# outputs that lie at the worker when the way is closed: it brings them to the relay
left=$("$bb" run -d --json --no-fetch --out near/back.bin --sh "$turn" | job_of)
"$bb" wait "$left" --timeout 1m >/dev/null 2>&1
rm -f "$work/proj/near/back.bin"
direct_is no
check "switched off, everything goes through the relay again" yes "$(wait_for 90 way_is relay)"
"$bb" fetch "$left" >"$work/near.out" 2>&1
check "... also outputs that lay at the worker" "$(cksum <"$work/proj/near/big.bin")" "$(head -c 6000000 "$work/proj/near/back.bin" 2>/dev/null | cksum)"
[ -f "$work/proj/near/back.bin" ] || sed 's/^/      | /' "$work/near.out"

# files to the folder a worker shares, and back
mkdir -p "$work/near-shared" "$work/near-mine" "$work/near-got"
"$bin/bb-worker$ext" config --data "$work/worker" --files "$work/near-shared" --direct "$near_port" >/dev/null
wait_for 90 way_is direct >/dev/null || die "the direct way did not come back" "$work/worker.out"
noise "$work/near-mine/file.bin" 3000000
before=$(at_relay)
"$bb" files smoke-worker put "$work/near-mine/file.bin" >"$work/near.out" 2>&1
check "bb files put goes directly" "$(cksum <"$work/near-mine/file.bin")" "$(cksum <"$work/near-shared/file.bin")"
noise "$work/near-shared/other.bin" 3000000
"$bb" files smoke-worker get other.bin -o "$work/near-got" >"$work/near.out" 2>&1
check "... and bb files get" "$(cksum <"$work/near-shared/other.bin")" "$(cksum <"$work/near-got/other.bin")"
check "... past the relay" yes "$([ $(($(at_relay) - before)) -lt 1000000 ] && echo yes)"

# whoever has not the main machine's key gets nothing
curl -sk --max-time 10 "https://127.0.0.1:$near_port/v1/info" >"$work/near.out" 2>/dev/null
check "a stranger gets no answer" "0 1" "$(wc -c <"$work/near.out" | tr -d ' ') $(grep -c "127.0.0.1 tried to connect and is not the main machine" "$work/worker/logs/worker.log")"

# as it was found
"$bin/bb-worker$ext" config --data "$work/worker" --files no --direct no >/dev/null
rm -rf "$work/proj/near"
unset BB_DIRECT_LOOPBACK
restart_worker
