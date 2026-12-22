# Runs a program on a pseudo terminal of its own and plays the person at it: terminal.sh tests
# `bb shell` with it, which behaves differently without a terminal.
#
#   python terminal.py STEP.. -- PROGRAM ARGS..
#
#   see TEXT        wait until the program has shown TEXT (behind what was seen last)
#   type TEXT       type it (\r Enter, \x03 Ctrl+C, \x1b Escape)
#   size COLSxROWS  another size of the terminal
#   echo N          type N letters, one after the other, each once the one before has shown up;
#                   prints how long that took
#   end [CODE]      wait until the program ended (with this exit code)
#   stamp           print the time
#   kill            end the program at once, as a crash would
#   wait SECONDS
#   raw BYTES       the program has written them (\x1b Escape), wherever
#   never BYTES     it has not, so far
#
# The exit code is 0 when all of it came true; otherwise it says what did not, and what the
# program showed.
import os
import re
import sys
import threading
import time

LIMIT = 40  # seconds a step may take
ANSI = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(\x07|\x1b\\)|\x1b[()].|\x1b[=>78DEHMc]")


class Screen:
    def __init__(self):
        self.raw = bytearray()
        self.text = bytearray()
        self.cut = b""  # the beginning of a sequence whose end has not come yet
        self.at = 0
        self.lock = threading.Condition()
        self.over = False

    def add(self, data):
        with self.lock:
            self.raw += data
            data = self.cut + data
            i = data.rfind(b"\x1b")
            end = len(data) if i < 0 or ANSI.match(data, i) or len(data) - i > 4096 else i
            self.cut = data[end:]
            self.text += ANSI.sub(b"", data[:end])
            self.lock.notify_all()

    def see(self, text, limit=LIMIT):
        end = time.time() + limit
        with self.lock:
            look = self.at
            while True:
                i = self.text.find(text, look)
                if i >= 0:
                    self.at = i + len(text)
                    return True
                look = max(look, len(self.text) - len(text))
                left = end - time.time()
                if left <= 0 or self.over:
                    return False
                self.lock.wait(min(left, 0.5))


if os.name == "nt":
    import ctypes
    import subprocess
    from ctypes import wintypes

    k = ctypes.WinDLL("kernel32", use_last_error=True)
    k.CreatePseudoConsole.argtypes = [wintypes.DWORD, wintypes.HANDLE, wintypes.HANDLE, wintypes.DWORD, ctypes.POINTER(ctypes.c_void_p)]
    k.CreatePseudoConsole.restype = ctypes.c_long
    k.ResizePseudoConsole.argtypes = [ctypes.c_void_p, wintypes.DWORD]
    k.UpdateProcThreadAttribute.argtypes = [ctypes.c_void_p, wintypes.DWORD, ctypes.c_size_t, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p, ctypes.c_void_p]
    k.InitializeProcThreadAttributeList.argtypes = [ctypes.c_void_p, wintypes.DWORD, wintypes.DWORD, ctypes.POINTER(ctypes.c_size_t)]
    k.ReadFile.argtypes = [wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD, ctypes.POINTER(wintypes.DWORD), ctypes.c_void_p]
    k.WriteFile.argtypes = [wintypes.HANDLE, ctypes.c_char_p, wintypes.DWORD, ctypes.POINTER(wintypes.DWORD), ctypes.c_void_p]

    class StartupInfo(ctypes.Structure):
        _fields_ = [("cb", wintypes.DWORD), ("p", ctypes.c_void_p * 3), ("n", wintypes.DWORD * 8), ("w", wintypes.WORD * 2), ("r", ctypes.c_void_p), ("std", wintypes.HANDLE * 3), ("attrs", ctypes.c_void_p)]

    class ProcessInfo(ctypes.Structure):
        _fields_ = [("process", wintypes.HANDLE), ("thread", wintypes.HANDLE), ("pid", wintypes.DWORD), ("tid", wintypes.DWORD)]

    class Program:
        def __init__(self, args, cols, rows, screen):
            in_r, self.in_w, self.out_r, out_w = (wintypes.HANDLE() for _ in range(4))
            k.CreatePipe(ctypes.byref(in_r), ctypes.byref(self.in_w), None, 0)
            k.CreatePipe(ctypes.byref(self.out_r), ctypes.byref(out_w), None, 0)
            self.pc = ctypes.c_void_p()
            if k.CreatePseudoConsole(cols | rows << 16, in_r, out_w, 0, ctypes.byref(self.pc)) != 0:
                raise OSError("no pseudo console")
            k.CloseHandle(in_r)
            k.CloseHandle(out_w)
            size = ctypes.c_size_t()
            k.InitializeProcThreadAttributeList(None, 1, 0, ctypes.byref(size))
            self.attrs = ctypes.create_string_buffer(size.value)
            k.InitializeProcThreadAttributeList(self.attrs, 1, 0, ctypes.byref(size))
            k.UpdateProcThreadAttribute(self.attrs, 0, 0x20016, self.pc, 8, None, None)
            si = StartupInfo()
            si.cb = ctypes.sizeof(si)
            si.n[7] = 0x100  # its standard handles are the console's, not this program's
            si.attrs = ctypes.cast(self.attrs, ctypes.c_void_p).value
            pi = ProcessInfo()
            line = ctypes.create_unicode_buffer(subprocess.list2cmdline(args))
            if not k.CreateProcessW(None, line, None, None, False, 0x80000, None, None, ctypes.byref(si), ctypes.byref(pi)):
                raise ctypes.WinError(ctypes.get_last_error())
            self.process = pi.process
            self.screen = screen
            threading.Thread(target=self.read, daemon=True).start()

        def read(self):
            buf = ctypes.create_string_buffer(65536)
            n = wintypes.DWORD()
            while k.ReadFile(self.out_r, buf, 65536, ctypes.byref(n), None) and n.value:
                data = buf.raw[: n.value]
                # (newer consoles ask what kind of terminal this is, and wait for the answer)
                if b"\x1b[c" in data:
                    self.type(b"\x1b[?62c")
                self.screen.add(data)

        def type(self, data):
            n = wintypes.DWORD()
            k.WriteFile(self.in_w, data, len(data), ctypes.byref(n), None)

        def size(self, cols, rows):
            k.ResizePseudoConsole(self.pc, cols | rows << 16)

        def code(self):
            code = wintypes.DWORD()
            if k.WaitForSingleObject(self.process, 0) != 0:
                return None
            k.GetExitCodeProcess(self.process, ctypes.byref(code))
            return code.value

        def kill(self):
            k.TerminateProcess(self.process, 99)

else:
    import fcntl
    import pty
    import signal
    import struct
    import termios

    class Program:
        def __init__(self, args, cols, rows, screen):
            self.pid, self.fd = pty.fork()
            if self.pid == 0:
                fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
                os.execvp(args[0], args)
            self.screen = screen
            self.done = None
            threading.Thread(target=self.read, daemon=True).start()

        def read(self):
            while True:
                try:
                    data = os.read(self.fd, 65536)
                except OSError:
                    data = b""
                if not data:
                    break
                self.screen.add(data)

        def type(self, data):
            os.write(self.fd, data)

        def size(self, cols, rows):
            fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

        def code(self):
            if self.done is None:
                pid, status = os.waitpid(self.pid, os.WNOHANG)
                if pid:
                    self.done = status >> 8 if status & 127 == 0 else 128 + (status & 127)
            return self.done

        def kill(self):
            os.kill(self.pid, signal.SIGKILL)


def main():
    split = sys.argv.index("--")
    steps, args = sys.argv[1:split], sys.argv[split + 1 :]
    screen = Screen()
    program = Program(args, 100, 30, screen)
    failed = None
    while steps and failed is None:
        step = steps.pop(0)
        if step == "see":
            text = steps.pop(0)
            if not screen.see(text.encode()):
                failed = 'did not see "%s"' % text
        elif step == "type":
            program.type(steps.pop(0).encode().decode("unicode_escape").encode("latin-1"))
        elif step == "size":
            program.size(*(int(n) for n in steps.pop(0).split("x")))
        elif step == "wait":
            time.sleep(float(steps.pop(0)))
        elif step in ("raw", "never"):
            text = steps.pop(0)
            if (text.encode().decode("unicode_escape").encode("latin-1") in screen.raw) != (step == "raw"):
                failed = "%s: %s" % (step, text)
        elif step == "stamp":
            print("at %.3f" % time.time())
        elif step == "kill":
            program.kill()
        elif step == "echo":
            times = []
            for i in range(int(steps.pop(0))):
                letter = bytes([97 + i * 7 % 26])
                with screen.lock:
                    screen.at = len(screen.text)
                start = time.perf_counter()
                program.type(letter)
                if not screen.see(letter):
                    failed = "a letter did not show up"
                    break
                times.append((time.perf_counter() - start) * 1000)
                time.sleep(0.03)
            if times:
                times.sort()
                print("echo: %.1f ms in the middle, %.1f at least, %.1f at most (%d letters)" % (times[len(times) // 2], times[0], times[-1], len(times)))
        elif step == "end":
            want = int(steps.pop(0)) if steps and steps[0].isdigit() else None
            end = time.time() + LIMIT
            while program.code() is None and time.time() < end:
                time.sleep(0.05)
            code = program.code()
            if code is None or (want is not None and code != want):
                failed = "ended with %s instead of %s" % (code, want)
        else:
            failed = "unknown step " + step
    if failed is not None:
        print("FAILED: " + failed)
        print(repr(bytes(screen.raw[-3000:])))
    elif os.environ.get("TERMINAL_RAW"):
        print(repr(bytes(screen.raw)))
    if program.code() is None:
        program.kill()
    sys.stdout.flush()
    os._exit(1 if failed is not None else 0)


main()
