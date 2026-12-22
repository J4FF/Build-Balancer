# clip: text copied and pasted in the remote control

Parts for README.md, docs/ARCHITECTURE.md and cli/src/guide.rs, to be put in when the branches
are merged.

## README

Under **Remote control**, after the paragraph that ends "a machine whose main machine went
quiet ends it by itself after 20 seconds)":

> **Text goes along with copy and paste.** Copy something here, press **Ctrl+V** over the
> picture, and it is pasted there; **Ctrl+C** or **Ctrl+X** over the picture puts what it copied
> there into the clipboard here (Shift+Insert, Ctrl+Insert and a terminal's Ctrl+Shift+C / V
> too; Command on a Mac). For what is copied and pasted with the mouse there are two buttons
> beside the keys, **Paste text** and **Get text**. The top of the window says what went: "212
> characters pasted". The clipboards are never kept the same in the background: yours is read
> at the moment you paste, the other one at the moment you copy there, and a text you pasted is
> taken out of the clipboard there again when the view ends. Text only, 256 KB at a time;
> pictures and files that were copied *there* can still be pasted there.

In the block of `bb input` examples:

> ```sh
> bb input tower paste "hello"                  # into the clipboard there, and pasted
> bb input tower paste - < notes.txt            # ... from a file; at most 256 KB
> bb input tower copy                           # prints the text in the clipboard there
> ```

In the paragraph "The machine notes every view in its log": add "and how many characters were
pasted or copied (never the text)"; the switch "... may control this screen remotely" covers the
clipboard, too.

In the paragraph that says "There is no sound and no clipboard": now "There is no sound, and only
text goes through the clipboard". A machine before 0.1.16 takes Ctrl+V as any other key: it pastes
what is in its own clipboard, and the two buttons are off.

In the table of systems, a sentence each:

> - Windows: a worker that runs as a service has no clipboard, as it has no screen.
> - macOS: the keys that copy and paste go as Command+C / X / V, whatever the main machine's
>   system is; to interrupt a program in a terminal use the button Ctrl+C.
> - Linux: nothing to install for GNOME, KDE, X11 desktops and Wayland desktops with
>   `ext_data_control` or `zwlr_data_control` (sway, Hyprland). On GNOME the sign for a shared
>   screen stands for the clipboard as well; its "Stop" ends both.

## ARCHITECTURE

After **A fluid live view**, a point of its own:

> - **Text through the clipboards** (`worker/src/clip.rs`, `bb_exec::clip`,
>   `bb_exec::desk::clip`; main machine: `bb_main::live`, the app's `clip.rs`,
>   `bb input W paste|copy`). Two more kinds of `Input` in the order `screen.live`: `paste`
>   carries the text with the keys, `copy` the keys alone. The worker answers each with a
>   `ClipReply` on the view's channel (a message that begins with `CLIP_MARK`, sealed as a
>   frame is); `Input::id` and `ClipReply::id` belong together, and the app drops an answer it
>   did not ask for. Nothing else carries a clipboard, and nothing is kept in step. A paste
>   puts the text into the clipboard first and presses the keys then; where that fails they are
>   not pressed, and the steps after it in the same order are dropped, as they were meant for
>   what it would have pasted. A copy notes the clipboard's number, presses the keys and waits
>   on a thread of its own up to 2 s for another number: only then is the text read. Without
>   keys (the button "Text holen", `bb input W copy`) the text in it now was asked for.
>   Every paste says for how long the picture had the keyboard (`Input::age`): what was copied
>   on the worker's screen since is newer than anything the main machine can have copied, so it
>   is pasted as it is (`ClipReply::kept`), and a picture or a formatted text copied and pasted
>   there keeps working. A pasted text goes out of the clipboard with the view (2.5 s after the
>   paste at the earliest) and is marked for the lists of what was copied to leave it out
>   (Windows' history and cloud clipboard, Klipper, the macOS convention). It is remote control:
>   `Config::no_control` refuses both. The log has the number of characters only. The limit is
>   `proto::CLIP_MAX` (256 KiB); an order ends after a paste, so that several fit under the
>   relay's 1 MiB for a message. From 0.1.16 on (`WorkerStatus::knows_clip`): an older worker
>   gets the keys as before, an older main machine sends neither kind.
> - **The clipboard's ways.** Windows: the clipboard with a message-only window of the worker's
>   while it writes. macOS: the Pasteboard Manager of Carbon, as the worker has no
>   Objective-C. Linux (`desk/clip.rs`): a thread that owns the selection on a connection of
>   its own as long as the view lasts -- X11's CLIPBOARD with INCR both ways, the data-control
>   protocols on Wayland, on GNOME a second RemoteDesktop session of Mutter's without a
>   picture. It opens with the first use of a view, not with looking at it.
> - **A desktop in a folder** (`bb_exec::fake`). In development builds only (`build.rs` sets
>   `bb_fake_desk`; a release has no trace of it) the environment variable
>   `BB_FAKE_DESK=FOLDER` puts the screen, the keys and the clipboard of a worker into files,
>   for tests on a machine that someone works on: `tools/smoke.d/clip.sh`.

In "The places with `unsafe`": add `crates/bb_exec/src/clip.rs` (Windows: user32 and kernel32;
macOS: ApplicationServices) and `crates/bb_exec/src/desk/clip.rs`, if the list is to name each file.

## guide

After the lines about `bb input NAME STEP`:

> bb input NAME paste TEXT (or - for standard input, 256 KB at most) puts TEXT into its
> clipboard and pastes it where its keyboard is; bb input NAME copy prints the text in its
> clipboard.  That can be a password of whoever uses the machine: copy only when your person
> asks for it, and do not repeat what it printed unasked.

## Tested

On Windows 11, with development builds:

- The whole way (the app's window without a display, the main machine, the relay, a worker) with
  a stand-in for the worker's screen, keys and clipboard: `tools/smoke.d/clip.sh`. Paste and
  copy with the keys and the buttons, `bb input` both ways, several lines, 208 KB, a text that is
  too large, a clipboard that takes no text (no key is pressed then), the owner's "no", the log.
- The Windows clipboard itself in a window station of its own, so not the one of the desktop in
  use: read and written, line ends, characters beyond 16 bits, the mark for the clipboard
  history, gone after the view, 230 KB, too large.

Checked by the compiler only, not run: Linux and macOS. `tools/desk-test.sh` has checks for X11,
GNOME and KDE (one worker finds what another one pasted, 230 KB, the app gets what was copied
there), and `tools/smoke.d/clip.sh` uses the system's clipboard on the CI's Windows and macOS
runners: they run for the first time when the CI does.

Not tried: a paste into a real program on a real desktop, the clipboard of a locked machine, a
main machine or worker of 0.1.15 against this version (by reading the code: an old worker gets
plain keys as before, an old main machine never asks).

## Known limits

- Text only, 256 KB at a time. Pictures, files and a text's looks do not go from one machine to
  the other.
- A pasted text replaces what was in the clipboard of the other machine, and is taken out again
  when the view ends: what was in there before does not come back.
- On a Mac as the worker Ctrl+C over the picture copies (as Command+C): a program in a terminal
  is interrupted with the button **Ctrl+C**. Elsewhere Ctrl+C in a terminal interrupts as
  always, and nothing is copied unless the clipboard there changes.
- A program that takes longer than 2 seconds to copy is not waited for: **Get text** fetches it.
- Wayland desktops without a data-control protocol, and GNOME before its remote desktop had a
  clipboard, cannot do it: the window says so.
- The reasons a worker gives are in English, as those of the mouse and keyboard are.
- `BB_FAKE_DESK` is in development builds only; the smoke part is left out for a release.
