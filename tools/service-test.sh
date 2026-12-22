#!/bin/sh
# The programs as system services on Linux, end to end -- what tools/smoke.sh cannot check,
# because it needs root: a relay that was first started by hand and then installed as a service
# keeps its data folder and its setup line, the worker's service runs jobs as the person who
# installed it (not as root) with that person's PATH, a server is set up by one command -- and
# brought up to date by the same one: the install line run again starts the relay again.  And
# the same where there is nobody but root: the worker's jobs get a user made for them.  And a
# worker whose programs are root's comes to a new release all the same.
#
#   BB_SERVICE_TEST=1 tools/service-test.sh FOLDER_WITH_THE_PROGRAMS
#
# For a CI runner or a throwaway VM only: it needs systemd and sudo without a password, it
# installs and removes the two services and the user `buildbalancer`, and it removes Build
# Balancer's data folders of this user and of the system.  It refuses to run where such
# folders, or that user, exist already.
set -u
[ "${BB_SERVICE_TEST:-}" = 1 ] || {
    echo "this test installs services and removes Build Balancer's data folders: set BB_SERVICE_TEST=1 on a machine made for it"
    exit 2
}
[ "$(uname -s)" = Linux ] && [ -d /run/systemd/system ] || {
    echo "this test is for Linux with systemd"
    exit 2
}
root=$(cd "$(dirname "$0")/.." && pwd)
bin=$(cd "${1:?the folder with the programs}" && pwd)
me=$(id -un)
own="$HOME/.local/share/buildbalancer"
system=/var/lib/buildbalancer
account=buildbalancer
open=/opt/bb-service-test # programs in a place that every user can reach
roots=/srv/bb-service-test # folders where only root may write, on the way there as well
if id "$account" >/dev/null 2>&1 || [ -e "$open" ] || [ -e "$roots" ] || [ -e "$own" ] || sudo test -e "$system" || [ -e /etc/systemd/system/buildbalancer-relay.service ] || [ -e /etc/systemd/system/buildbalancer-worker.service ]; then
    echo "this machine has Build Balancer data or services already: not a place for this test"
    exit 2
fi
port=${BB_SERVICE_PORT:-7792}
web=${BB_SERVICE_WEB_PORT:-7791}
work=$(mktemp -d) || exit 1
[ -n "$work" ] && [ -d "$work" ] || {
    echo "no temporary folder could be made"
    exit 1
}
export BB_CONFIG="$work/main"
bb="$bin/bb"
fails=0
relay_pid=""
web_pid=""

cleanup() {
    [ -n "$relay_pid" ] && kill -9 "$relay_pid" 2>/dev/null
    [ -n "$web_pid" ] && kill -9 "$web_pid" 2>/dev/null
    sudo "$bin/bb-worker" service uninstall >/dev/null 2>&1
    sudo "$bin/bb-relay" service uninstall >/dev/null 2>&1
    sudo userdel -r "$account" >/dev/null 2>&1
    sudo rm -rf "$system" "$open" "$roots" /root/bb-service-test /etc/systemd/system/buildbalancer-worker.service.d /etc/systemd/system/buildbalancer-worker-update.service.d
    rm -rf "$own" "$work"
}
trap cleanup EXIT
check() { # description, expected, got
    if [ "$2" = "$3" ]; then echo "ok    $1"; else
        echo "FAIL  $1: expected \"$2\", got \"$3\""
        fails=$((fails + 1))
    fi
}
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
die() {
    echo "FAIL  $1"
    [ -f "$2" ] && sed 's/^/      | /' "$2"
    exit 1
}
key_in() { grep "bb setup" "$1" 2>/dev/null | head -1 | awk '{print $4}'; }
# What a job prints -- nothing when no worker ran it within two minutes.  (A job without a
# worker waits for one for as long as it takes; this test must not.)
says() { # the shell command
    said=$("$bb" run -d --json --no-sync --sh "$1" 2>/dev/null | grep '"job"' | sed 's/.*: "\(.*\)".*/\1/')
    [ -n "$said" ] || return 0
    "$bb" wait "$said" --timeout 2m >/dev/null 2>&1 || "$bb" cancel "$said" >/dev/null 2>&1
    "$bb" logs "$said" 2>/dev/null
}
online() { "$bb" workers --json | grep '"online": true'; }

# --- a relay first started by hand, as this user, then installed as a service with sudo
"$bin/bb-relay" --listen "127.0.0.1:$port" >"$work/relay.out" 2>&1 &
relay_pid=$!
key=$(wait_for 20 key_in "$work/relay.out") || die "the relay printed no setup key" "$work/relay.out"
kill -9 "$relay_pid" 2>/dev/null
wait "$relay_pid" 2>/dev/null
relay_pid=""
sudo "$bin/bb-relay" service install --listen "127.0.0.1:$port" >"$work/install.out" 2>&1
check "bb-relay service install" 0 $?
check "the service keeps the relay that was started by hand (same setup line)" "$key" "$(key_in "$work/install.out")"
check "... in the same data folder" 1 "$(grep -c "data folder *$own/relay" "$work/install.out")"
check "... and runs as its owner" "User=$me" "$(grep '^User=' /etc/systemd/system/buildbalancer-relay.service)"
check "the relay's service is running" active "$(systemctl is-active buildbalancer-relay)"
check "no second relay was made for root" no "$(sudo test -e "$system/relay" && echo yes || echo no)"
"$bb" setup "127.0.0.1:$port" "$key" --name service-main >/dev/null
check "the copied line still sets the main machine up" 0 $?

# --- the same command once more, as the install line gives it when it is run again to update
# a server: nothing is installed twice, the relay that runs is started again with the program
# that is there now, and it is still the relay it was
entered() { systemctl show -p ActiveEnterTimestampMonotonic --value buildbalancer-relay; }
was=$(entered)
sudo "$bin/bb-relay" service install --listen "127.0.0.1:$port" >"$work/again.out" 2>&1
check "bb-relay service install on a relay that has its service" 0 $?
check "... says that it was there" 1 "$(grep -c "was installed already" "$work/again.out")"
check "... has started the relay again" yes "$([ "$(entered)" != "$was" ] && echo yes)"
check "... which says what it runs now" 1 "$(grep -c "^It runs version " "$work/again.out")"
check "... and is the relay it was: its main machine is still admitted" 1 "$(grep -c "device(s) admitted" "$work/again.out")"

# --- the worker: paired as this user, installed with sudo, runs jobs as this user
code_in() { grep "bb-worker join" "$work/pair.out" 2>/dev/null | awk '{print $4}'; }
"$bb" pair >"$work/pair.out" 2>&1 &
pair_pid=$!
code=$(wait_for 20 code_in) || die "bb pair printed no code" "$work/pair.out"
"$bin/bb-worker" join "127.0.0.1:$port" "$code" --name service-worker --cpu 2 --priority normal --no-run >"$work/join.out" 2>&1
check "pairing as this user" 0 $?
wait "$pair_pid" 2>/dev/null
check "... says how to lend always, also where this user may not use sudo" 1 "$(grep -c "as root: .* service install --user $me" "$work/join.out")"
"$bin/bb-worker" service install >"$work/noroot.out" 2>&1
check "without root's rights the service is not installed" 1 $?
check "... and the line that does it is there" 1 "$(grep -c "^    sudo .*/bb-worker service install$" "$work/noroot.out")"
sudo "$bin/bb-worker" service install >"$work/worker.out" 2>&1
check "bb-worker service install" 0 $?
check "the worker's service runs as the one who installed it" "User=$me" "$(grep '^User=' /etc/systemd/system/buildbalancer-worker.service)"
wait_for 40 online >/dev/null || die "the worker's service did not come online" "$work/worker.out"
mkdir -p "$work/proj" && cd "$work/proj" || exit 1
check "jobs run as that user, not as root" "$me" "$(says 'id -un')"
check "... with that user's own tools on the PATH" 1 "$(says 'echo "$PATH"' | grep -c "$HOME/.cargo/bin")"
check "... in that user's data folder" 1 "$(ls -d "$own/worker/ws" 2>/dev/null | wc -l | tr -d ' ')"
cd "$work" || exit 1
sudo "$bin/bb-worker" service install >"$work/wagain.out" 2>&1
check "bb-worker service install on a worker that has its service" 0 $?
check "... stops nothing: a worker comes to new programs by itself" 1 "$(grep -c "is installed already and running" "$work/wagain.out")"
sudo systemctl disable --quiet buildbalancer-worker
sudo "$bin/bb-worker" service install >"$work/wagain.out" 2>&1
check "... and has one that was installed halfway start with the machine" enabled "$(systemctl is-enabled buildbalancer-worker)"

# --- an update never stops the service: the worker sees that another file took its program's
# place (here a copy of itself), ends with an error once no job runs, and systemd starts it
starts() {
    n=$(grep -c "version .* started" "$own/worker/logs/worker.log" 2>/dev/null)
    echo "${n:-0}"
}
# (counted from here: a start before this one says nothing about the replacing)
before=$(starts)
started_again() { [ "$(starts)" -gt "$before" ] && echo yes; }
cp "$bin/bb-worker" "$bin/bb-worker.next" && mv "$bin/bb-worker.next" "$bin/bb-worker"
check "the worker's service starts again by itself when its program is replaced" yes "$(wait_for 60 started_again)"
wait_for 40 online >/dev/null
check "... and runs jobs again" "$me" "$(cd "$work/proj" && says 'id -un')"

sudo "$bin/bb-worker" service uninstall >/dev/null
check "bb-worker service uninstall" 0 $?

# --- a server where there is nobody but root (ssh root@...): root is not asked whom jobs run
# as.  (The programs lie where every user can reach them, as install.sh puts root's.)
sudo mkdir -p "$open" && sudo cp "$bin/bb-worker" "$open/" && sudo chmod 755 "$open" "$open/bb-worker"
as_root() { sudo env -u SUDO_USER "$open/bb-worker" "$@"; }
runs_as() { grep '^User=' /etc/systemd/system/buildbalancer-worker.service 2>/dev/null; }
new_code() { # a code of `bb pair`, which waits behind it
    rm -f "$work/pair.out"
    "$bb" pair >"$work/pair.out" 2>&1 &
    pair_pid=$!
    code=$(wait_for 20 code_in) || die "bb pair printed no code" "$work/pair.out"
}
paired() { # `bb pair` is through: a moment after the other side, or never when that failed
    wait_for 15 pair_ended >/dev/null || kill "$pair_pid" 2>/dev/null
    wait "$pair_pid" 2>/dev/null
}
pair_ended() { grep -E '^(Paired|bb): ' "$work/pair.out"; }
theirs="/home/$account/.local/share/buildbalancer/worker"
owner() { sudo stat -c %U "$theirs/worker.json" 2>/dev/null; }

# the user who paired this machine is the one, whoever types the command -- but root has to say
# so before it asks about another user's worker that is no service of this machine
as_root status >"$work/alone.out" 2>&1
check "root alone takes no other user's worker for its own" "1 1" "$? $(grep -c "add  --user $me " "$work/alone.out")"
check "... and means it when it says so" 1 "$(as_root status --user "$me" 2>&1 | grep -c '^worker "service-worker"')"
as_root service install >"$work/root.out" 2>&1
check "root installs the service for the user who paired the machine" 0 $?
check "... to run as that user" "User=$me" "$(runs_as)"
as_root leave --purge >"$work/leave0.out" 2>&1
check "root's leave ends that worker, service and all" 0 $?
check "... and nothing of it is left" "no no" "$([ -n "$(runs_as)" ] && echo yes || echo no) $([ -e "$own/worker/worker.json" ] || [ -e "$own/worker/ws" ] && echo yes || echo no)"
"$bb" unpair service-worker >/dev/null

# one command as root: paired, a service, and the jobs run as a user of their own
new_code
as_root join "127.0.0.1:$port" "$code" --name root-worker --cpu 2 --priority normal >"$work/rjoin.out" 2>&1
check "bb-worker join as root" 0 $?
paired
check "... installs the service for a user made for the jobs" "User=$account" "$(runs_as)"
check "... says so" 1 "$(grep -c "Jobs run as $account, a user made for them" "$work/rjoin.out")"
check "... and that the terminal can be closed" 1 "$(grep -c "it can be closed" "$work/rjoin.out")"
check "the pairing is that user's" "$account" "$(owner)"
check "... and root has none" no "$(sudo test -e "$system/worker/worker.json" && echo yes || echo no)"
check "nobody can log in to that account" L "$(sudo passwd -S "$account" | awk '{ print substr($2, 1, 1) }')"
wait_for 40 online >/dev/null || die "root's worker did not come online" "$work/rjoin.out"
check "jobs run as that user" "$account" "$(cd "$work/proj" && says 'id -un')"

# root's commands are about that worker, and what they write stays that user's
check "bb-worker status as root shows that worker" 1 "$(as_root status 2>&1 | grep -c '^worker "root-worker"')"
as_root config --cpu 1 >"$work/rconfig.out" 2>&1
check "bb-worker config as root" 0 $?
check "... changes what that worker lends" 1 "$(as_root config | grep -c "processors *1 of ")"
check "... and leaves the file that user's" "$account" "$(owner)"
check "any other user is told whose the worker is" 1 "$("$bin/bb-worker" status 2>&1 | grep -c "runs as $account: ask about it with sudo")"
check "bb on a machine that lends says where it belongs" 1 "$(BB_CONFIG="$work/none" "$bb" workers 2>&1 | grep -c "it is not the main machine")"

as_root leave --purge --user "$me" >"$work/whose.out" 2>&1
check "leave for another user than the service's ends nothing" "1 User=$account $account" "$? $(runs_as) $(owner)"
as_root leave --user no-such-user >>"$work/whose.out" 2>&1
check "... nor for one who is not there" "1 User=$account $account" "$? $(runs_as) $(owner)"

# the line once more with a new code: a good pairing stays, one that was removed on the main
# machine is made anew, with what the machine was set to lend
new_code
as_root join "127.0.0.1:$port" "$code" >"$work/rtwice.out" 2>&1
check "join on a machine that is paired changes nothing" 1 $?
check "... and says with whom, on lines of their own" 1 "$(grep -c '^bb-worker: this machine is paired already, with "service-main" as "root-worker"' "$work/rtwice.out")"
"$bb" unpair root-worker >/dev/null
# (Ctrl+C or a lost connection while it waits for the main machine, which is not there: what
# root started as that user must not go on and pair with nobody there to start the service)
kill -9 "$pair_pid" 2>/dev/null
wait "$pair_pid" 2>/dev/null
as_root join "127.0.0.1:$port" "$code" >"$work/rcut.out" 2>&1 &
joining() { pgrep -u "$account" -f 'bb-worker joi[n]'; }
ended() { joining >/dev/null || echo yes; }
waits() { joining >/dev/null && grep "waiting for the main machine" "$work/rcut.out"; }
check "join as root waits for the main machine" 1 "$(wait_for 30 waits | grep -c .)"
sudo pkill -9 -u root -x bb-worker
check "... and ends with root's command" yes "$(wait_for 10 ended)"
new_code
as_root join "127.0.0.1:$port" "$code" >"$work/ragain.out" 2>&1
check "join on a machine the main machine removed pairs it anew" 0 $?
paired
check "... under its name" 1 "$("$bb" workers --json | grep -c '"name": "root-worker"')"
check "... with what it was set to lend" 1 "$(as_root config | grep -c "processors *1 of ")"
wait_for 40 online >/dev/null
check "... and its service works with the new pairing" "$account" "$(cd "$work/proj" && says 'id -un')"
# a worker that still ran while the machine was paired anew may have written down how far it
# had read the old orders: that hides none of the new ones
sudo systemctl stop buildbalancer-worker
sudo python3 - "$theirs/state.json" <<'EOF'
import json, sys
with open(sys.argv[1], "r+") as f:
    state = json.load(f)
    state.update(worker="w-before", inbox_after=state["inbox_after"] + 1000)
    f.seek(0)
    json.dump(state, f)
    f.truncate()
EOF
sudo systemctl start buildbalancer-worker
check "where the old pairing's orders were read to hides no new one" "$account" "$(cd "$work/proj" && says 'id -un')"
as_root leave --purge >"$work/leave.out" 2>&1
check "bb-worker leave --purge as root" 0 $?
check "... removes the service" "" "$(runs_as)"
check "... and the pairing" no "$(sudo test -e "$theirs/worker.json" && echo yes || echo no)"
check "... and the projects' files" no "$(sudo test -e "$theirs/ws" && echo yes || echo no)"
check "... and says how the user goes" 1 "$(grep -c "userdel -r $account" "$work/leave.out")"
"$bb" unpair root-worker >/dev/null

# a machine that was paired as root before (0.1.14 and older left it at that): the pairing
# goes to the user the jobs run as.  And what it lends of a disk is a share of that disk,
# also where its folder is yet to be made.  It keeps projects in a second place, too, where
# only root may write.
sudo rm -rf "$system/worker"
drive="$roots/drive"
loose="$roots/open/drive" # (root's as well, but anybody can put another folder in its place)
sudo mkdir -p "$drive" "$loose" && sudo chmod 777 "$roots/open"
on_drive() { sudo find "$drive" -mindepth 2 -maxdepth 2 -printf '%u
'; }
new_code
as_root join "127.0.0.1:$port" "$code" --name old-worker --disk 10% --store "$drive=1G" --no-run >"$work/old.out" 2>&1
check "join --no-run as root only pairs" "0 yes" "$? $(sudo test -e "$system/worker/worker.json" && echo yes)"
paired
check "a share of the disk is one of the disk the folder will be on" 0 "$(grep -c "disk  *256 MiB" "$work/old.out")"
sudo mkdir -p /root/bb-service-test && sudo cp "$bin/bb-worker" /root/bb-service-test/ && sudo chmod 700 /root/bb-service-test
sudo env -u SUDO_USER /root/bb-service-test/bb-worker service install >"$work/closed.out" 2>&1
check "a program that user cannot start is no service" 1 $?
check "... with the way out" 1 "$(grep -c "cp .* /usr/local/bin/ && " "$work/closed.out")"
check "... and the pairing is where it was" yes "$(sudo test -e "$system/worker/worker.json" && echo yes || echo no)"
# where no systemd runs (here: hidden from this one command) there is no service to install, and
# nothing is made or handed over for one
sudo unshare -m sh -c 'mount -t tmpfs none /run/systemd && exec env -u SUDO_USER "$0" service install' "$open/bb-worker" >"$work/nosystemd.out" 2>&1
check "without systemd no service is installed" "1 1" "$? $(grep -c "does not run systemd" "$work/nosystemd.out")"
check "... and the pairing is where it was" "yes no" "$(sudo test -e "$system/worker/worker.json" && echo yes || echo no) $(sudo test -e "$theirs/worker.json" && echo yes || echo no)"
as_root service install >"$work/takes.out" 2>&1
check "service install takes a pairing over that was made as root" 0 $?
check "... for the user the jobs run as" "User=$account $account" "$(runs_as) $(owner)"
check "... with a folder of its own in the other place" "$account" "$(on_drive)"
check "... and leaves none with root" no "$(sudo test -e "$system/worker/worker.json" && echo yes || echo no)"
wait_for 40 online >/dev/null || die "the worker that was taken over did not come online" "$work/takes.out"
check "... whose jobs run" "$account" "$(cd "$work/proj" && says 'id -un')"
as_root config --store "$loose=1G" >"$work/loose.out" 2>&1
check "root gives no folder away where others could lead it elsewhere" "1 no" "$(grep -c "has no folder on $loose" "$work/loose.out") $([ -e "$loose/BuildBalancer" ] && echo yes || echo no)"
as_root config --store "$loose=off" >>"$work/loose.out" 2>&1
as_root leave --purge >"$work/leave2.out" 2>&1
check "... until it leaves" "0 " "$? $(runs_as)"
check "... with nothing left in either place" "no " "$(sudo test -e "$theirs/worker.json" && echo yes || echo no) $(on_drive)"
"$bb" unpair old-worker >/dev/null

# the same line typed with sudo: the jobs run as who typed it
new_code
sudo "$open/bb-worker" join "127.0.0.1:$port" "$code" --name sudo-worker >"$work/sjoin.out" 2>&1
check "bb-worker join with sudo" 0 $?
paired
check "... installs the service for the one who called sudo" "User=$me $me" "$(runs_as) $(stat -c %U "$own/worker/worker.json" 2>/dev/null)"
wait_for 40 online >/dev/null || die "the worker paired with sudo did not come online" "$work/sjoin.out"
check "... whose jobs run as that user" "$me" "$(cd "$work/proj" && says 'id -un')"
sudo "$open/bb-worker" leave --purge >"$work/leave3.out" 2>&1
check "... and it leaves the same way" "0 " "$? $(runs_as)"
"$bb" unpair sudo-worker >/dev/null

# a worker that is to run as root, in a folder of its own: root's commands find it there
new_code
as_root join "127.0.0.1:$port" "$code" --name rooted --data "$roots/worker" --no-run >"$work/rooted.out" 2>&1
paired
as_root service install --as-root --data "$roots/worker" >>"$work/rooted.out" 2>&1
check "a service that runs as root, on request" "0 1" "$? $(grep -c -- "--data $roots/worker" /etc/systemd/system/buildbalancer-worker.service)"
check "... is the one root's commands are about" 1 "$(as_root status 2>&1 | grep -c '^worker "rooted"')"
as_root leave --purge >"$work/leave4.out" 2>&1
check "... and root's leave ends it" "0 no no" "$? $([ -e /etc/systemd/system/buildbalancer-worker.service ] && echo yes || echo no) $(sudo test -e "$roots/worker/worker.json" && echo yes || echo no)"
"$bb" unpair rooted >/dev/null
sudo "$bin/bb-relay" service uninstall >/dev/null
check "bb-relay service uninstall" 0 $?
rm -rf "$own"

# --- a server from nothing: one command installs the relay, starts it and prints the line.
# (From a folder of its own: the install line below replaces the programs in it as root.)
prog="$work/programs"
mkdir -p "$prog" "$work/pack" "$work/release"
for p in bb bb-worker bb-relay BuildBalancer; do
    cp "$bin/$p" "$prog/"
    cp "$bin/$p" "$work/pack/"
done
sudo "$prog/bb-relay" service install --listen "127.0.0.1:$port" >"$work/fresh.out" 2>&1
check "one command sets a server up" 0 $?
key=$(key_in "$work/fresh.out")
check "... and prints the line for the main machine" 1 "$([ -n "$key" ] && echo 1 || echo 0)"
check "... which bb-relay status shows again" "$key" "$(sudo "$prog/bb-relay" status | grep "bb setup" | head -1 | awk '{print $4}')"
check "asked without sudo, the relay is not simply missing" 1 "$("$prog/bb-relay" status 2>&1 | grep -c "$system/relay: run this command with sudo")"

# --- the install line run again on that server, to update it: it fetches a release (here one
# packed from the programs under test), replaces the programs and ends in `bb-relay service
# install` -- which finds the service there, and must leave the relay running what was fetched
python3 - "$work" "$(uname -m)" <<'EOF'
import hashlib, os, shutil, sys
work, arch = sys.argv[1:3]
made = shutil.make_archive(os.path.join(work, "release", "buildbalancer-linux-" + arch), "gztar", os.path.join(work, "pack"))
with open(made, "rb") as f:
    digest = hashlib.sha256(f.read()).hexdigest()
with open(os.path.join(work, "release", "SHA256SUMS"), "w", newline="\n") as f:
    f.write("%s  %s\n" % (digest, os.path.basename(made)))
EOF
python3 "$root/tools/serve.py" "$web" "$work/release" >/dev/null 2>&1 &
web_pid=$!
served() { python3 -c "import sys, urllib.request; urllib.request.urlopen(sys.argv[1], timeout=3).read()" "http://127.0.0.1:$web/SHA256SUMS" >/dev/null 2>&1 && echo yes; }
wait_for 60 served >/dev/null || die "the test's own web server did not come up" /dev/null
line() { sudo env BB_RELEASE_URL="http://127.0.0.1:$web" BB_INSTALL_DIR="$prog" sh "$root/install.sh" "$@"; }
was=$(entered)
line relay --listen "127.0.0.1:$port" >"$work/line.out" 2>&1
check "the install line run again on a server ends well" 0 $?
check "... has replaced the programs" 1 "$(grep -c "^Installed into $prog" "$work/line.out")"
check "... and started the relay again with them" yes "$([ "$(entered)" != "$was" ] && echo yes)"
check "... which says what it runs now" 1 "$(grep -c "^It runs version " "$work/line.out")"
check "... and shows the line for the main machine as before" "$key" "$(key_in "$work/line.out")"
# the line that only fetches the programs must not leave the old relay running, either
was=$(entered)
line >"$work/plain.out" 2>&1
check "the plain install line ends well on a server" 0 $?
check "... and starts its relay again, too" yes "$([ "$(entered)" != "$was" ] && echo yes)"

# --- a worker whose programs are root's, as install.sh puts them into /usr/local/bin: its user
# cannot replace them, so the system does when the main machine asks.  (Both look for the
# release at the test's own place.)
units=/etc/systemd/system
for u in buildbalancer-worker buildbalancer-worker-update; do
    sudo mkdir -p "$units/$u.service.d"
    printf '[Service]\nEnvironment=BB_RELEASE_URL=http://127.0.0.1:%s\n' "$web" | sudo tee "$units/$u.service.d/test.conf" >/dev/null
done
echo "99.0.0" >"$work/release/VERSION"
archive=$(ls "$work"/release/buildbalancer-*)
export BB_CONFIG="$work/main2"
"$bb" setup "127.0.0.1:$port" "$key" --name update-main >/dev/null || die "the main machine for the updates could not be set up" "$work/line.out"
rlog() { sudo grep -c "$1" "$theirs/logs/worker.log" 2>/dev/null; }
watches() { systemctl is-active buildbalancer-worker-update.path; }
not_updated() { "$bb" workers | grep "its update did not work"; }
put_programs() { # the folder, root's
    sudo mkdir -p "$1" && sudo cp "$work"/pack/* "$1/" && sudo chmod 755 "$1" "$1"/*
}

# where somebody else could put another program in that place, root starts none unattended:
# the worker says what there is to do instead
sudo mkdir -p "$roots/open" && sudo chmod 777 "$roots/open"
put_programs "$roots/open/bin"
new_code
sudo env -u SUDO_USER "$roots/open/bin/bb-worker" join "127.0.0.1:$port" "$code" --name roots-worker --cpu 2 --priority normal >"$work/ujoin.out" 2>&1
check "a worker with root's programs in a place that is not root's alone" 0 $?
paired
check "... is not updated by the system" "1 no" "$(grep -c "cannot be updated from the main machine: others than root can write to" "$work/ujoin.out") $([ -e "$units/buildbalancer-worker-update.path" ] && echo yes || echo no)"
wait_for 40 online >/dev/null || die "the worker with root's programs did not come online" "$work/ujoin.out"
"$bb" update -w roots-worker >/dev/null
check "... and says so when it is asked to, with what to do" 1 "$(wait_for 60 not_updated | grep -c "Once, on that machine:  sudo $roots/open/bin/bb-worker update")"
sudo "$roots/open/bin/bb-worker" service uninstall >/dev/null

put_programs "$roots/bin"
sudo env -u SUDO_USER "$roots/bin/bb-worker" service install >"$work/uinstall.out" 2>&1
check "with root's programs where only root can write" 0 $?
check "... the system replaces them, and says so" "1 active" "$(grep -c "so the system does (buildbalancer-worker-update.service)" "$work/uinstall.out") $(watches)"
check "... for a worker that has no rights itself" "User=$account" "$(runs_as)"
wait_for 40 online >/dev/null || die "the worker with root's programs did not come online" "$work/uinstall.out"

# (the release holds the same programs: what shows that they were replaced is their time)
: >"$work/before"
sleep 1.1
new_programs() { [ "$roots/bin/bb-worker" -nt "$work/before" ] && [ "$roots/bin/bb" -nt "$work/before" ] && echo yes; }
state_of() { "$bb" status "$1" --json | grep '"state"' | sed 's/.*: "\(.*\)".*/\1/'; }
in_state() { [ "$(state_of "$1")" = "$2" ] && echo yes; }
long=$(cd "$work/proj" && "$bb" run -d --json --no-sync --sh "sleep 20" | grep '"job"' | sed 's/.*: "\(.*\)".*/\1/')
wait_for 30 in_state "$long" running >/dev/null || die "the job did not get to run before the update was asked for" "$work/uinstall.out"
"$bb" update -w roots-worker >/dev/null
check "the main machine's word replaces programs that are root's" yes "$(wait_for 90 new_programs)"
check "... which stay root's" "root 755" "$(stat -c '%U %a' "$roots/bin/bb-worker")"
taken() { [ "$(rlog "$long taken over")" = 1 ] && echo yes; }
check "... and the worker starts again with them, a running job runs on" yes "$(wait_for 60 taken)"
(cd "$work/proj" && "$bb" wait "$long" --timeout 2m >/dev/null 2>&1)
check "... to its end" done "$(state_of "$long")"
wait_for 40 online >/dev/null
check "... and the next one runs" "$account" "$(cd "$work/proj" && says 'id -un')"
check "... with nothing to complain about" "" "$(not_updated)"

# what goes wrong there reaches the main machine
starts() { rlog "worker: version .* started"; }
started=$(starts)
cp "$archive" "$work/good"
echo x >>"$archive"
: >"$work/before"
sleep 1.1
"$bb" update -w roots-worker >/dev/null
check "why the system could not do it is said on the main machine" 1 "$(wait_for 60 not_updated | grep -c "does not match the release's checksum")"
check "... and the programs stay as they were" "" "$(new_programs)"
cp "$work/good" "$archive"
check "... until the next try, a minute later, can" yes "$(wait_for 120 new_programs)"
# (over is an update only when the worker runs the new programs: one asked for before that is
# forgotten by the worker that starts)
settled() { [ "$(starts)" -gt "$started" ] && [ -z "$(not_updated)" ] && online >/dev/null && echo yes; }
check "... and nothing is said any more" yes "$(wait_for 60 settled)"

# others can write on the way to the programs by now, and nobody has told the system: it looks
# itself before it starts what lies there
started=$(starts)
sudo chmod 777 "$roots"
: >"$work/before"
sleep 1.1
"$bb" update -w roots-worker >/dev/null
check "a program others could have replaced by now is not started as root" 1 "$(wait_for 60 not_updated | grep -c "$roots is not root's alone")"
check "... so nothing is replaced" "" "$(new_programs)"
sudo chmod 755 "$roots"
check "... until that place is root's alone again" yes "$(wait_for 120 new_programs)"
check "... and nothing is said any more" yes "$(wait_for 60 settled)"

# a service from before this could be: the install line, run again as root, adds it and stops nothing
sudo systemctl disable --quiet --now buildbalancer-worker-update.path
sudo rm -f "$units/buildbalancer-worker-update.path" "$units/buildbalancer-worker-update.service"
sudo systemctl daemon-reload
sudo env BB_RELEASE_URL="http://127.0.0.1:$web" BB_INSTALL_DIR="$roots/bin" sh "$root/install.sh" >"$work/adds.out" 2>&1
check "the install line run again on a worker's server" 0 $?
check "... has the system update it from then on" "active 1" "$(watches) $(grep -c "so the system does (buildbalancer-worker-update.service)" "$work/adds.out")"
wait_for 60 online >/dev/null

# root starts nothing there any more once others can put a program in that place: another user
# in a folder on the way, or the worker's own in the programs' folder
no_units() { [ ! -e "$units/buildbalancer-worker-update.path" ] && [ ! -e "$units/buildbalancer-worker-update.service" ] && [ "$(watches)" != active ] && echo yes; }
sudo chmod 777 "$roots"
sudo env BB_RELEASE_URL="http://127.0.0.1:$web" BB_INSTALL_DIR="$roots/bin" sh "$root/install.sh" >"$work/lost.out" 2>&1
check "a way there that is open to others by now ends that" "0 yes" "$? $(no_units)"
check "... and the install line says why, and what to do" "1 1" "$(grep -c "cannot be updated from the main machine: others than root can write to" "$work/lost.out") $(grep -c "To update it here:  sudo $roots/bin/bb-worker update" "$work/lost.out")"
sudo chmod 755 "$roots"
sudo env -u SUDO_USER "$roots/bin/bb-worker" service install >"$work/back.out" 2>&1
check "... until it is closed again" active "$(watches)"
sudo chmod 777 "$roots/bin"
sudo env -u SUDO_USER "$roots/bin/bb-worker" service install >>"$work/back.out" 2>&1
check "programs the worker can replace itself are not the system's to replace" yes "$(no_units)"
sudo chmod 755 "$roots/bin"
sudo env -u SUDO_USER "$roots/bin/bb-worker" service install >>"$work/back.out" 2>&1

# units that could not be started are not left behind as if they were installed: the next try
# is a whole one again (systemctl is one that fails there, for this one command)
sudo systemctl disable --quiet --now buildbalancer-worker-update.path
sudo rm -f "$units/buildbalancer-worker-update.path" "$units/buildbalancer-worker-update.service"
sudo systemctl daemon-reload
mkdir -p "$work/fails"
{
    echo '#!/bin/sh'
    echo '[ "$1" = restart ] && { echo "not today"; exit 1; }'
    echo "exec $(command -v systemctl) \"\$@\""
} >"$work/fails/systemctl"
chmod 755 "$work/fails" "$work/fails/systemctl"
sudo env -u SUDO_USER "PATH=$work/fails:$PATH" "$roots/bin/bb-worker" service install >"$work/half.out" 2>&1
check "units that cannot be started are not left there" "1 yes" "$(grep -c "cannot be updated from the main machine: .*not today" "$work/half.out") $(no_units)"
sudo env -u SUDO_USER "$roots/bin/bb-worker" service install >>"$work/half.out" 2>&1
check "... and the next try is a whole one" active "$(watches)"
wait_for 60 online >/dev/null
sudo tail -60 "$theirs/logs/worker.log" >"$work/roots-worker.log" 2>/dev/null
sudo env -u SUDO_USER "$roots/bin/bb-worker" leave --purge >"$work/leave5.out" 2>&1
check "a worker that leaves takes that along" "0 no no" "$? $([ -e "$units/buildbalancer-worker-update.path" ] && echo yes || echo no) $([ -e "$units/buildbalancer-worker-update.service" ] && echo yes || echo no)"

echo
if [ "$fails" = 0 ]; then echo "all service checks passed"; else
    echo "$fails service check(s) failed"
    for f in install.out again.out join.out noroot.out worker.out wagain.out alone.out root.out leave0.out rjoin.out rconfig.out whose.out rtwice.out rcut.out ragain.out leave.out old.out closed.out nosystemd.out takes.out loose.out leave2.out sjoin.out leave3.out rooted.out leave4.out fresh.out line.out plain.out ujoin.out uinstall.out adds.out lost.out back.out half.out leave5.out roots-worker.log; do
        echo "--- $f"
        cat "$work/$f" 2>/dev/null
    done
    echo "--- what the system said about the updates"
    sudo journalctl -u buildbalancer-worker-update.service -u buildbalancer-worker-update.path -n 40 --no-pager 2>/dev/null
fi
exit "$fails"
