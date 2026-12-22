# clip: text pasted and copied in the live view (worker/src/clip.rs, crates/bb_exec/src/clip.rs)
#
# On a worker of its own whose desktop is a folder (crates/bb_exec/src/fake.rs): its screen, its
# keys and its clipboard are files there, so nothing of the desktop of whoever runs this test is
# looked at, typed into or changed.  Development builds only: a release has no such stand-in, and
# this part is left out then.
clip_part() {
    desk="$work/clip-desk"
    log="$work/clip-worker/logs/worker.log"
    mkdir -p "$desk"
    clip_code() { grep "bb-worker join" "$work/clip-pair.out" 2>/dev/null | awk '{print $4}'; }
    "$bb" pair >"$work/clip-pair.out" 2>&1 &
    clip_pair_pid=$!
    code=$(wait_for 20 clip_code) || die "bb pair printed no code" "$work/clip-pair.out"
    "$bin/bb-worker$ext" join "127.0.0.1:$port" "$code" --data "$work/clip-worker" --name smoke-clip --no-run >"$work/clip-worker.out" 2>&1
    check "clip: a worker whose desktop is a folder" 0 $?
    wait "$clip_pair_pid" 2>/dev/null
    BB_FAKE_DESK="$desk" "$bin/bb-worker$ext" run --data "$work/clip-worker" >>"$work/clip-worker.out" 2>&1 &
    clip_pid=$!
    clip_winpid=""
    trap 'stop "$clip_pid" "$clip_winpid"; cleanup' EXIT
    clip_up() { "$bb" workers --json | grep -A2 '"name": "smoke-clip"' | grep '"online": true'; }
    wait_for 30 clip_up >/dev/null || die "the worker with the stand-in did not come online" "$work/clip-worker.out"
    clip_winpid=$(winpid "$clip_pid")
    in_desk() { cat "$desk/$1" 2>/dev/null; }
    gone() { [ ! -e "$desk/$1" ] && echo yes; }
    v="ctrl+v"
    [ "$(uname -s)" = Darwin ] && v="super+v"

    "$bb" input smoke-clip copy >"$work/clip.out" 2>&1
    check "clip: a clipboard without a text says so" "1 1" "$? $(grep -c "there is no text in the clipboard of \"smoke-clip\"" "$work/clip.out")"
    # paste: into the clipboard there first, then the keys
    "$bb" input smoke-clip paste "Grüße, 1 + 1" >"$work/clip.out" 2>&1
    check "clip: bb input W paste TEXT" "0 12 characters pasted on \"smoke-clip\"" "$? $(tr -d '\r' <"$work/clip.out")"
    check "clip: ... the program there pasted it" "Grüße, 1 + 1" "$(in_desk pasted)"
    check "clip: ... with the keys its system pastes with" "key $v" "$(in_desk steps)"
    check "clip: ... and it does not stay in the clipboard there" yes "$(wait_for 15 gone clipboard)"
    rm -f "$desk/pasted"
    printf 'one\ntwo "x"\\\n' | "$bb" input smoke-clip paste - --json >"$work/clip.json" 2>"$work/clip.out"
    check "clip: a text of several lines from standard input" "$(printf 'one\ntwo "x"\\')" "$(in_desk pasted)"
    check "clip: ... --json tells how much it was, not the text" "1 0" "$(grep -c '"chars": 13' "$work/clip.json") $(grep -c two "$work/clip.json")"
    # copy: the text there, and only on this word
    printf 'von dort: \303\244\nzwei' >"$desk/clipboard"
    check "clip: bb input W copy prints the text there" "$(printf 'von dort: \303\244\nzwei')" "$("$bb" input smoke-clip copy 2>&1 | tr -d '\r')"
    check "clip: ... a text of the other machine's own stays in its clipboard" "von dort: ä" "$(sleep 3; in_desk clipboard | head -n 1)"
    # what does not fit is said, and nothing is pasted instead
    rm -f "$desk/pasted" "$desk/clipboard"
    awk 'BEGIN { for (i = 0; i < 3000; i++) print "0123456789012345678901234567890123456789012345678901234567890123456789" }' >"$work/clip-large"
    "$bb" input smoke-clip paste - <"$work/clip-large" >"$work/clip.out" 2>&1
    check "clip: a text of 208 KB" "0 213000" "$? $(in_desk pasted | tr -d '\r' | wc -c | tr -d ' ')"
    cat "$work/clip-large" "$work/clip-large" | "$bb" input smoke-clip paste - >"$work/clip.out" 2>&1
    check "clip: ... and one that is too large names the limit" "1 1" "$? $(grep -c "larger than 256 KB" "$work/clip.out")"
    echo "old text" >"$desk/clipboard"
    echo "held by a test" >"$desk/refuse"
    rm -f "$desk/pasted" "$desk/steps"
    "$bb" input smoke-clip paste "new text" >"$work/clip.out" 2>&1
    check "clip: a clipboard that takes no text: said why" "1 1" "$? $(grep -c "held by a test" "$work/clip.out")"
    check "clip: ... and no key pastes what was in it before" "yes yes" "$(gone pasted) $(gone steps)"
    rm -f "$desk/refuse" "$desk/clipboard"

    # the window: the keys and the buttons, without a display.  The clipboard here is the
    # script's own (JFLib's headless runs), not the machine's.
    if [ -x "$bin/BuildBalancer$ext" ]; then
        rm -f "$desk/pasted" "$desk/steps"
        printf 'auf dem anderen Schirm' >"$desk/selection"
        cat >"$work/clip.uis" <<'UIS'
size 1040 1600
wait real 2500
click #21
wait real 3000
expect text:"smoke-clip" exists
click #1198
wait real 4000
window 9000
expect "Text einfügen" enabled
# a text in the clipboard here goes nowhere by itself: the worker's log counts below
clip text "Grüße von hier"
click #9011
wait real 1000
key ctrl+v
wait real 2500
expect text:"Zuletzt: 14 Zeichen eingefügt" exists
# copied there: it is in the clipboard here, and pasted there again as it was
key ctrl+c
wait real 3000
expect text:"Zuletzt: 22 Zeichen geholt" exists
clip expect text
key ctrl+v
wait real 2500
expect text:"Zuletzt: eingefügt, was dort zuletzt kopiert wurde" exists
click #9030
key ctrl+v
expect #9030 text "auf dem anderen Schirm"
key ctrl+a
key delete
# copied in another program here since: that is the newer one
click #9011
system focus out
clip text "neuer"
system focus in
key shift+insert
wait real 2500
expect text:"Zuletzt: 5 Zeichen eingefügt" exists
# the buttons
clip text "Knopf!"
click #221186
wait real 2500
expect text:"Zuletzt: 6 Zeichen eingefügt" exists
clip clear
click #221187
wait real 2500
expect text:"Zuletzt: 6 Zeichen geholt" exists
clip expect text
clip clear
expect #221184 missing
click #221186
# (the bar that says there is no text to paste)
expect #221184 exists
UIS
        before=$(grep -c "pasted a text of" "$log")
        "$bin/BuildBalancer$ext" --config "$BB_CONFIG" --data "$work/clip-app" --script "$work/clip.uis" >"$work/clip-app.out" 2>&1
        r=$?
        check "clip: the window pastes and copies" 0 $r
        [ "$r" = 0 ] || tail -n 20 "$work/clip-app.out" | sed 's/^/      | /'
        check "clip: ... what the program there got" "Grüße von hierauf dem anderen SchirmneuerKnopf!" "$(in_desk pasted)"
        check "clip: ... a text went there three times, each time one was pasted" 3 $(($(grep -c "pasted a text of" "$log") - before))
    fi

    # the log tells of it, not what it was; the owner's word ends it
    check "clip: the worker's log says how much, never the text" "1 0" "$(grep -c "pasted a text of 213000 characters here" "$log") $(grep -cE "Grüße|von dort|01234567890|old text|new text|neuer|Schirm" "$log")"
    "$bin/bb-worker$ext" config --control no --data "$work/clip-worker" >/dev/null
    refused() { "$bb" input smoke-clip copy 2>&1 | grep "switched its mouse and keyboard off"; }
    check "clip: where the owner said no, nothing is copied" 1 "$(wait_for 30 refused | grep -c .)"
    "$bb" input smoke-clip paste x >"$work/clip.out" 2>&1
    check "clip: ... and nothing pasted" "1 1" "$? $(grep -c "switched its mouse and keyboard off" "$work/clip.out")"

    # A machine made for tests has a clipboard nobody needs: the system's own, with the screen
    # and the keys still in the folder (Linux: tools/desk-test.sh).
    if [ -n "${CI:-}" ] && [ "$(uname -s)" != Linux ]; then
        "$bin/bb-worker$ext" config --control yes --data "$work/clip-worker" >/dev/null
        : >"$desk/real-clipboard"
        if [ "$win" = 1 ]; then
            clip_put() { powershell.exe -NoProfile -Command "Set-Clipboard -Value '$1'"; }
            clip_there() { powershell.exe -NoProfile -Command "Get-Clipboard" | tr -d '\r'; }
        else
            clip_put() { printf '%s' "$1" | pbcopy; }
            clip_there() { pbpaste; }
        fi
        clip_put "from the system"
        copied() { [ "$("$bb" input smoke-clip copy 2>"$work/clip.out" | tr -d '\r')" = "from the system" ] && echo yes; }
        check "clip: the system's own clipboard is read" yes "$(wait_for 30 copied)"
        # (it stays for a moment only: looked at while the paste is on its way, too)
        : >"$work/clip-seen"
        (for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16; do clip_there >>"$work/clip-seen" 2>/dev/null; sleep 0.4; done) &
        looks=$!
        "$bb" input smoke-clip paste "from the main machine" >"$work/clip.out" 2>&1
        check "clip: ... and written" 0 $?
        sed 's/^/      | /' "$work/clip.out"
        wait "$looks"
        check "clip: ... another program found the text in it" yes "$(grep -q "from the main machine" "$work/clip-seen" && echo yes)"
        check "clip: ... and it is gone after the view" "" "$(clip_there)"
    fi
    exec 3>&2 2>/dev/null # (the shell's own note that a program was killed is not a finding)
    stop "$clip_pid" "$clip_winpid"
    wait "$clip_pid"
    exec 2>&3 3>&-
    trap cleanup EXIT
    "$bb" unpair smoke-clip >/dev/null 2>&1
}
if grep -q BB_FAKE_DESK "$bin/bb-worker$ext"; then
    clip_part
else
    echo "skip  clip: this build has no stand-in for the desktop (a release), and the real one is left alone"
fi
