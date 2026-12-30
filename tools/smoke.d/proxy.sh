# A network that lets nothing out but through its http proxy (HTTPS_PROXY): the relay has a name
# here that no DNS knows, so only the proxy (tools/proxy.py) finds it.  A fleet of its own for
# it, as for the relay on port 443.  (An address of this machine itself never goes through a
# proxy, which is why the other parts say nothing about it.)
x_dir="$work/proxied"
x_name=relay.invalid:7700
x_relay="" x_relaywin="" x_worker="" x_workerwin="" x_proxy="" x_proxywin="" x_wrong="" x_wrongwin=""
x_stop() {
    stop "$x_worker" "$x_workerwin"
    stop "$x_relay" "$x_relaywin"
    stop "$x_proxy" "$x_proxywin"
    stop "$x_wrong" "$x_wrongwin"
}
x_clean="env -u https_proxy -u all_proxy -u ALL_PROXY -u no_proxy -u NO_PROXY"
x_through="$x_clean HTTPS_PROXY=http://smoke:proxy-secret@127.0.0.1:$((port + 3))"
x_py=""
for p in python3 python py; do
    [ -z "$x_py" ] && "$p" -c "import http.server" >/dev/null 2>&1 && x_py=$p
done
if [ -n "$x_py" ]; then
    mkdir -p "$x_dir"
    trap 'x_stop; cleanup' EXIT
    x_script="$root/tools/proxy.py"
    [ "$win" = 1 ] && x_script=$(cygpath -m "$x_script")
    "$bin/bb-relay$ext" run --listen "127.0.0.1:$((port + 2))" --data "$x_dir/relay" >"$x_dir/relay.out" 2>&1 &
    x_relay=$!
    "$x_py" "$x_script" "$((port + 3))" "$((port + 2))" "$x_dir/asked" >"$x_dir/proxy.out" 2>&1 &
    x_proxy=$!
    # (this one leads to the relay of the other parts)
    "$x_py" "$x_script" "$((port + 4))" "$port" "$x_dir/wrong" >"$x_dir/wrong.out" 2>&1 &
    x_wrong=$!
    x_key() { tr -d '\r' <"$x_dir/relay.out" | sed -n 's/^ *bb setup [^ ]* \(.*\)$/\1/p' | head -n 1; }
    key=$(wait_for 10 x_key) || die "the relay for the proxy printed no key" "$x_dir/relay.out"
    x_up() { "$x_py" -c "import socket; [socket.create_connection(('127.0.0.1', p), 1).close() for p in ($((port + 3)), $((port + 4)))]" && echo yes; }
    wait_for 20 x_up >/dev/null || die "the proxies did not start" "$x_dir/proxy.out"
    x_relaywin=$(winpid "$x_relay") x_proxywin=$(winpid "$x_proxy") x_wrongwin=$(winpid "$x_wrong")

    $x_clean "$bb" setup "$x_name" "$key" --config "$x_dir/main" >"$x_dir/setup.out" 2>&1
    check "proxy: without it the relay is out of reach" "1 0" "$(grep -c "cannot be reached" "$x_dir/setup.out") $(grep -c "through the proxy" "$x_dir/setup.out")"
    $x_through "$bb" setup "closed.$x_name" "$key" --config "$x_dir/main" >"$x_dir/setup.out" 2>&1
    check "... a proxy that refuses is named, without its password" "1 0" "$(grep -c "through the proxy 127.0.0.1:$((port + 3)): .*503" "$x_dir/setup.out") $(grep -c "proxy-secret" "$x_dir/setup.out")"
    $x_through "$bb" setup "$x_name" "$key" --config "$x_dir/main" >"$x_dir/setup.out" 2>&1
    check "... bb setup goes through it" 0 $?
    check "... which gets its credentials" yes "$(grep -q "^$x_name smoke:proxy-secret" "$x_dir/asked" && echo yes)"
    $x_through NO_PROXY=relay.invalid "$bb" relay --config "$x_dir/main" >"$x_dir/no.out" 2>&1
    check "... but not where NO_PROXY names the relay" "1 0" "$? $(grep -c "through the proxy" "$x_dir/no.out")"
    # the tunnel ends at another relay: its certificate is not the one that was set up
    $x_clean HTTPS_PROXY="http://127.0.0.1:$((port + 4))" "$bb" relay --config "$x_dir/main" >"$x_dir/other.out" 2>&1
    check "... a proxy that leads to another relay is found out" "1 1 yes" "$? $(grep -c "certificate not pinned" "$x_dir/other.out") $([ -s "$x_dir/wrong" ] && echo yes)"

    $x_through "$bb" pair --config "$x_dir/main" >"$x_dir/pair.out" 2>&1 &
    pairing=$!
    code=$(wait_for 20 sed -n "s/.*bb-worker join $x_name \([^ ]*\).*/\1/p" "$x_dir/pair.out") || die "bb pair printed no code" "$x_dir/pair.out"
    $x_through "$bin/bb-worker$ext" join "$x_name" "$(printf '%s' "$code" | tr -d '\r')" --data "$x_dir/worker" --name proxied --cpu 1 --ram 1G --disk 1G --no-run >"$x_dir/join.out" 2>&1
    check "... a worker pairs through it" 0 $?
    wait "$pairing" 2>/dev/null
    $x_through "$bin/bb-worker$ext" run --data "$x_dir/worker" >"$x_dir/worker.out" 2>&1 &
    x_worker=$!
    x_online() { $x_through "$bb" workers --json --config "$x_dir/main" | grep -q '"online": true' && echo yes; }
    check "... and comes online" yes "$(wait_for 30 x_online)"
    x_workerwin=$(winpid "$x_worker")
    check "... a job runs there" "by proxy" "$($x_through "$bb" run -q --light --no-sync --config "$x_dir/main" --sh "echo by proxy" 2>/dev/null | tr -d '\r')"
    exec 3>&2 2>/dev/null
    x_stop
    wait "$x_worker" "$x_relay" "$x_proxy" "$x_wrong"
    exec 2>&3 3>&-
    trap cleanup EXIT
    rm -rf "$x_dir"
else
    echo "skip  the way through a proxy: no python here to play one"
fi
