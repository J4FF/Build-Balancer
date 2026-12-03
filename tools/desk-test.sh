#!/bin/sh
# The screen and its mouse and keyboard on Linux, with no program for them installed: a worker
# shows a desktop that runs here without a screen -- X11 (Xvfb), GNOME (Mutter) and KDE
# (KWin) -- with an empty PATH, so that only the desktop's own way (crates/bb_exec/src/desk/)
# can work: a picture of the screen, the pointer moved, a click, the wheel, keys and text, and
# the desktop's session gone again when the view ends.
#
#   BB_DESK_TEST=1 tools/desk-test.sh FOLDER_WITH_THE_PROGRAMS
#
# For a CI runner or a machine made for it: it starts desktops and moves their pointers.  It
# needs Xvfb, xauth, xdotool and xev (X11), dbus-daemon, dbus-send, pipewire and mutter
# (GNOME), kwin_wayland (KDE); a desktop whose programs are missing, or that does not start
# here, is skipped with what it said.  With wev, a window on GNOME and KDE tells what reached
# it: the click and the text.
set -u
[ "${BB_DESK_TEST:-}" = 1 ] || {
    echo "this test starts desktops and moves their pointers: set BB_DESK_TEST=1 on a machine made for it"
    exit 2
}
[ "$(uname -s)" = Linux ] || {
    echo "this test is for Linux"
    exit 2
}
bin=$(cd "${1:?the folder with the programs}" && pwd)
bb="$bin/bb"
port=${BB_DESK_PORT:-7792}
work=$(mktemp -d) || exit 1
[ -n "$work" ] && [ -d "$work" ] || {
    echo "no temporary folder could be made"
    exit 1
}
export BB_CONFIG="$work/main"
mkdir -p "$work/home" "$work/nothing"
fails=0
pids=""

cleanup() {
    for p in $pids; do kill -9 "$p" 2>/dev/null; done
    wait 2>/dev/null
    # (a program a desktop started may still write into its runtime folder for a moment)
    for _ in 1 2 3 4 5; do
        rm -rf "$work" 2>/dev/null && return
        sleep 1
    done
    rm -rf "$work"
}
trap cleanup EXIT
started() { pids="$pids $1"; }
check() { # description, expected, got
    if [ "$2" = "$3" ]; then echo "ok    $1"; else
        echo "FAIL  $1: expected \"$2\", got \"$3\""
        fails=$((fails + 1))
    fi
}
ok() { # description, command...: it succeeds (what it said is shown when not)
    d=$1
    shift
    if "$@" >"$work/out" 2>&1; then echo "ok    $d"; else
        echo "FAIL  $d:"
        sed 's/^/      | /' "$work/out"
        fails=$((fails + 1))
    fi
}
wait_for() { # seconds, command... -> what it printed, once it printed something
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
die() { # what went wrong, the log that may say why
    echo "FAIL  $1"
    [ -f "$2" ] && sed 's/^/      | /' "$2"
    exit 1
}
skip() { # why, the log that may say more
    echo "skip  $1"
    [ -f "${2:-}" ] && tail -n 20 "$2" | sed 's/^/      | /'
    return 0
}
png_size() { # file -> WIDTHxHEIGHT, as its header says
    # shellcheck disable=SC2046 # (eight numbers)
    set -- $(od -An -tu1 -j16 -N8 "$1" 2>/dev/null)
    [ $# = 8 ] && echo "$((($1 << 24) | ($2 << 16) | ($3 << 8) | $4))x$((($5 << 24) | ($6 << 16) | ($7 << 8) | $8))"
}
differ() { cmp -s "$1" "$2" || echo yes; }
has() { for p in "$@"; do command -v "$p" >/dev/null 2>&1 || return 1; done; }

# the fleet: a relay, this main machine, a worker for each desktop (paired, started below)
"$bin/bb-relay" --listen "127.0.0.1:$port" --data "$work/relay" >"$work/relay.out" 2>&1 &
started $!
setup_key() { grep "bb setup" "$work/relay.out" 2>/dev/null | awk '{print $4}'; }
key=$(wait_for 20 setup_key) || die "the relay printed no setup key" "$work/relay.out"
"$bb" setup "127.0.0.1:$port" "$key" --name desk-main >"$work/setup.out" 2>&1 || die "bb setup failed" "$work/setup.out"
pair_code() { grep "bb-worker join" "$work/pair.out" 2>/dev/null | awk '{print $4}'; }
pair() { # name
    "$bb" pair >"$work/pair.out" 2>&1 &
    pair_pid=$!
    code=$(wait_for 20 pair_code) || die "bb pair printed no code" "$work/pair.out"
    "$bin/bb-worker" join "127.0.0.1:$port" "$code" --data "$work/$1" --name "$1" --no-run >"$work/join.out" 2>&1 || die "bb-worker join failed" "$work/join.out"
    wait "$pair_pid" 2>/dev/null
}
# The worker as a program of the desktop's session: the session's variables and no others,
# and no PATH -- no program for pictures or the mouse and keyboard is there to be found.
worker_in() { # name, the session's variables...
    name=$1
    shift
    pair "$name"
    env -i HOME="$work/home" LANG=C.UTF-8 PATH="$work/nothing" XDG_RUNTIME_DIR="$run" "$@" "$bin/bb-worker" run --data "$work/$name" >"$work/$name.out" 2>&1 &
    started $!
    worker_pid=$!
    up() { "$bb" workers --json | grep -A2 "\"name\": \"$name\"" | grep -q '"online": true' && echo yes; }
    wait_for 30 up >/dev/null || die "the worker on $name did not come online" "$work/$name.out"
}
worker_ends() {
    kill -9 "$worker_pid" 2>/dev/null
    wait "$worker_pid" 2>/dev/null
}
# a session bus of a desktop's own, in its runtime folder
session_bus() { # name
    run="$work/run-$1"
    mkdir -m 700 "$run"
    bus="unix:path=$run/bus"
    dbus-daemon --session --address="$bus" --nofork --nopidfile >"$work/$1-bus.out" 2>&1 &
    started $!
    bus_up() { [ -S "$run/bus" ] && echo yes; }
    wait_for 10 bus_up >/dev/null
}
owner() { # name on the bus -> yes when a program has it
    DBUS_SESSION_BUS_ADDRESS="$bus" dbus-send --session --print-reply --dest=org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus.NameHasOwner "string:$1" 2>/dev/null | grep -q "boolean true" && echo yes
}
# A window that tells what reaches it (wev), on the Wayland display $1 of the runtime folder
# $run; saw_in checks its output.
window() { # display, output file
    has wev stdbuf || return 1
    env -i HOME="$work/home" PATH="$PATH" XDG_RUNTIME_DIR="$run" WAYLAND_DISPLAY="$1" stdbuf -oL wev >"$2" 2>&1 &
    started $!
    # (the window is there once the compositor told it of a size)
    there() { grep -q configure "$1" 2>/dev/null && echo yes; }
    wait_for 10 there "$2" >/dev/null
}
saw_in() { grep -q -- "$2" "$1" && echo yes; }
# What a window saw: the click, and the text typed (H with Shift, and !), in that order.
window_saw() { # label, worker, wev's output
    ok "$1: a click on the window" "$bb" input "$2" click 400 300
    ok "$1: text into it" "$bb" input "$2" type 'H!'
    check "$1: ... the click reached it" yes "$(wait_for 5 saw_in "$3" "button: 272")"
    check "$1: ... and the text" "yes yes" "$(wait_for 5 saw_in "$3" "utf8: 'H'") $(wait_for 5 saw_in "$3" "utf8: '!'")"
}
# The steps every desktop takes: a picture, the pointer moved twice, a click, the wheel, a key
# with ctrl.  Where the pointer is drawn into the picture (GNOME, KDE; X11's GetImage leaves
# it out) the two pictures after the moves differ.  Text comes after, as each desktop tells
# of it differently.
steps() { # label, worker, the screen's size, whether the picture shows the pointer
    ok "$1: a picture of the screen" "$bb" screenshot "$2" -o "$work/$2-0.png"
    check "$1: ... of all of it" "$3" "$(png_size "$work/$2-0.png")"
    ok "$1: the pointer moved" "$bb" input "$2" move 100 100 -o "$work/$2-1.png"
    ok "$1: ... and moved again" "$bb" input "$2" move 400 300 -o "$work/$2-2.png"
    check "$1: ... the screen after each step" "$3 $3" "$(png_size "$work/$2-1.png") $(png_size "$work/$2-2.png")"
    if [ "$4" = yes ]; then
        check "$1: ... with the pointer where it went" yes "$(differ "$work/$2-1.png" "$work/$2-2.png")"
    fi
    ok "$1: a click" "$bb" input "$2" click 400 300
    ok "$1: the wheel" "$bb" input "$2" scroll 400 300 -2
    ok "$1: a key with ctrl" "$bb" input "$2" key ctrl+a
}

# --- X11: Xvfb with a cookie of its own (MIT-MAGIC-COOKIE-1), what reaches its root window
# as xev tells it
x11() {
    has Xvfb xauth xdotool xev stdbuf || {
        skip "X11: Xvfb, xauth, xdotool or xev is not installed"
        return
    }
    run="$work/run-x11"
    mkdir -m 700 "$run"
    xauth -f "$work/xauth" add :91 . "$(od -An -tx1 -N16 /dev/urandom | tr -d ' \n')" 2>/dev/null
    Xvfb :91 -screen 0 1024x768x24 -auth "$work/xauth" -nolisten tcp >"$work/xvfb.out" 2>&1 &
    started $!
    on_x() { DISPLAY=:91 XAUTHORITY="$work/xauth" "$@"; }
    pointer() { on_x xdotool getmouselocation 2>/dev/null | cut -d' ' -f1-2; }
    wait_for 20 pointer >/dev/null || {
        skip "X11: Xvfb did not start" "$work/xvfb.out"
        return
    }
    # (the root window gets the clicks and keys: no window manager, no other window)
    on_x stdbuf -oL xev -root -event button -event keyboard >"$work/xev.out" 2>&1 &
    started $!
    saw() { grep -q "$1" "$work/xev.out" && echo yes; }
    worker_in desk-x11 DISPLAY=:91 XAUTHORITY="$work/xauth" XDG_SESSION_TYPE=x11
    steps X11 desk-x11 1024x768 no
    check "X11: the pointer is where the last step put it" "x:400 y:300" "$(pointer)"
    check "X11: the click reached the screen" yes "$(wait_for 5 saw "button 1,")"
    check "X11: ... and the wheel, downwards" yes "$(wait_for 5 saw "button 5,")"
    check "X11: ... and the key with ctrl" "yes yes" "$(wait_for 5 saw "keysym 0xffe3, Control_L") $(wait_for 5 saw "keysym 0x61, a)")"
    ok "X11: text" "$bb" input desk-x11 type 'H!é'
    # (H and ! with Shift; é is not on the keyboard's map: it is put on a spare key)
    check "X11: ... with Shift where the layout needs it" "yes yes" "$(wait_for 5 saw "keysym 0x48, H)") $(wait_for 5 saw "keysym 0x21, exclam)")"
    check "X11: ... and a character the layout has not" yes "$(wait_for 5 saw "keysym 0xe9, eacute)")"
    worker_ends
}

# --- GNOME: Mutter without a screen (a virtual monitor), PipeWire for its screen cast
gnome() {
    has dbus-daemon dbus-send pipewire mutter || {
        skip "GNOME: dbus-daemon, dbus-send, pipewire or mutter is not installed"
        return
    }
    session_bus gnome || {
        skip "GNOME: no session bus" "$work/gnome-bus.out"
        return
    }
    in_gnome() { env -i HOME="$work/home" PATH="$PATH" XDG_RUNTIME_DIR="$run" DBUS_SESSION_BUS_ADDRESS="$bus" XDG_SESSION_TYPE=wayland "$@"; }
    in_gnome pipewire >"$work/pipewire.out" 2>&1 &
    started $!
    if has wireplumber; then
        in_gnome wireplumber >"$work/wireplumber.out" 2>&1 &
        started $!
    fi
    in_gnome mutter --headless --wayland --no-x11 --virtual-monitor 1280x720 >"$work/mutter.out" 2>&1 &
    started $!
    display() { ls "$run" | grep -E '^wayland-[0-9]+$' | head -n 1; }
    gnome_up() { [ "$(owner org.gnome.Mutter.RemoteDesktop)$(owner org.gnome.Mutter.ScreenCast)" = yesyes ] && [ -S "$run/pipewire-0" ] && display; }
    wait_for 60 gnome_up >/dev/null || {
        skip "GNOME: Mutter did not start" "$work/mutter.out"
        return
    }
    worker_in desk-gnome DBUS_SESSION_BUS_ADDRESS="$bus" WAYLAND_DISPLAY="$(display)" XDG_SESSION_TYPE=wayland
    steps GNOME desk-gnome 1280x720 yes
    ok "GNOME: text" "$bb" input desk-gnome type 'H!'
    # (é is not on the layout GNOME has here: said, and nothing typed)
    "$bb" input desk-gnome type 'aé' >"$work/out" 2>&1
    check "GNOME: a character the layout has not is refused" 1 "$(grep -c "have no 'é'" "$work/out")"
    if window "$(display)" "$work/wev-gnome.out"; then
        window_saw GNOME desk-gnome "$work/wev-gnome.out"
    else
        skip "GNOME: what reaches a window (wev is not installed, or its window did not come)" "$work/wev-gnome.out"
    fi
    # the view is over: its remote desktop session ends with it (the sharing sign goes) -- only
    # an answer of Mutter's counts
    sessions() {
        in_gnome dbus-send --session --print-reply --dest=org.gnome.Mutter.RemoteDesktop /org/gnome/Mutter/RemoteDesktop/Session org.freedesktop.DBus.Introspectable.Introspect >"$work/introspect.out" 2>&1 || return 1
        grep -c '<node name=' "$work/introspect.out"
    }
    none_left() { [ "$(sessions)" = 0 ] && echo yes; }
    check "GNOME: the remote desktop session ends with the view" yes "$(wait_for 15 none_left)"
    if [ "$fails" != 0 ]; then
        echo "      what the worker, Mutter, PipeWire and the window said:"
        tail -n 30 "$work/desk-gnome.out" "$work/mutter.out" "$work/pipewire.out" "$work/wev-gnome.out" 2>/dev/null | sed 's/^/      | /'
        echo "      what reached the window, in short:"
        grep -E "capabilities|enter|leave|button: |utf8: '.+'" "$work/wev-gnome.out" 2>/dev/null | head -n 40 | sed 's/^/      | /'
    fi
    worker_ends
}

# --- KDE: KWin without a screen (its virtual backend); the worker's desktop file in a data
# folder of the test's own
kde() {
    has dbus-daemon dbus-send kwin_wayland || {
        skip "KDE: dbus-daemon, dbus-send or kwin_wayland is not installed"
        return
    }
    session_bus kde || {
        skip "KDE: no session bus" "$work/kde-bus.out"
        return
    }
    kde_vars="DBUS_SESSION_BUS_ADDRESS=$bus XDG_DATA_HOME=$work/kde-data XDG_CONFIG_HOME=$work/kde-config XDG_CACHE_HOME=$work/kde-cache XDG_SESSION_TYPE=wayland"
    # (Qt writes to the journal when it may: here to the file)
    # shellcheck disable=SC2086 # (the variables: one word each)
    env -i HOME="$work/home" PATH="$PATH" XDG_RUNTIME_DIR="$run" QT_FORCE_STDERR_LOGGING=1 $kde_vars kwin_wayland --virtual --no-lockscreen --no-global-shortcuts --socket wayland-desk --width 1280 --height 720 >"$work/kwin.out" 2>&1 &
    started $!
    kwin_pid=$!
    shots_there() { DBUS_SESSION_BUS_ADDRESS="$bus" dbus-send --session --print-reply --dest=org.kde.KWin /org/kde/KWin/ScreenShot2 org.freedesktop.DBus.Properties.Get string:org.kde.KWin.ScreenShot2 string:Version 2>/dev/null | grep -q uint32 && echo yes; }
    kde_up() { [ -S "$run/wayland-desk" ] && [ "$(owner org.kde.KWin)" = yes ] && shots_there; }
    wait_for 60 kde_up >/dev/null || {
        # (which of it is missing)
        alive=no
        kill -0 "$kwin_pid" 2>/dev/null && alive=yes
        skip "KDE: KWin did not start, or has no ScreenShot2 (it needs OpenGL): running $alive, display $([ -S "$run/wayland-desk" ] && echo yes || echo no), on the bus $(owner org.kde.KWin || echo no), ScreenShot2 $(shots_there || echo no)" "$work/kwin.out"
        return
    }
    # shellcheck disable=SC2086
    worker_in desk-kde WAYLAND_DISPLAY=wayland-desk $kde_vars
    steps KDE desk-kde 1280x720 yes
    check "KDE: the worker wrote the desktop file that lets it" 1 "$(ls "$work/kde-data/applications" 2>/dev/null | grep -c '^buildbalancer-remote-bb-worker\.desktop$')"
    ok "KDE: text" "$bb" input desk-kde type 'H!'
    # (é is not on the layout KWin has here: said, and nothing typed)
    "$bb" input desk-kde type 'aé' >"$work/out" 2>&1
    check "KDE: a character the layout has not is refused" 1 "$(grep -c "has no 'é'" "$work/out")"
    if window wayland-desk "$work/wev-kde.out"; then
        window_saw KDE desk-kde "$work/wev-kde.out"
    else
        skip "KDE: what reaches a window (wev is not installed, or its window did not come)" "$work/wev-kde.out"
    fi
    if [ "$fails" != 0 ]; then
        echo "      what the worker, KWin and the window said:"
        tail -n 30 "$work/desk-kde.out" "$work/kwin.out" "$work/wev-kde.out" 2>/dev/null | sed 's/^/      | /'
        echo "      what reached the window, in short:"
        grep -E "capabilities|enter|leave|button: |utf8: '.+'" "$work/wev-kde.out" 2>/dev/null | head -n 40 | sed 's/^/      | /'
    fi
    worker_ends
}

x11
gnome
kde

echo
if [ "$fails" = 0 ]; then echo "all checks passed"; else
    echo "$fails check(s) failed"
    exit 1
fi
