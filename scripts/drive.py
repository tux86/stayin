#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["pyte"]
# ///
"""Run a TUI in a pseudo-terminal, send it keys, and print what the screen shows.

usage: drive.py COLSxROWS STEP... -- command...
A step is `wait:SECONDS`, `key:TEXT`, `snap:LABEL`, or a named key (enter, esc, up, down, space, backspace).
"""
import os, pty, select, struct, sys, time, fcntl, termios
import pyte

NAMED = {"enter": "\r", "esc": "\x1b", "up": "\x1b[A", "down": "\x1b[B", "left": "\x1b[D", "right": "\x1b[C",
         "space": " ", "backspace": "\x7f"}

def main():
    size, rest = sys.argv[1], sys.argv[2:]
    split = rest.index("--")
    steps, command = rest[:split], rest[split + 1:]
    cols, rows = (int(n) for n in size.split("x"))
    screen = pyte.Screen(cols, rows)
    stream = pyte.ByteStream(screen)

    pid, fd = pty.fork()
    if pid == 0:
        os.execvpe(command[0], command, dict(os.environ, TERM="xterm-256color"))
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    def pump(seconds):
        end = time.time() + seconds
        while time.time() < end:
            ready, _, _ = select.select([fd], [], [], 0.05)
            if ready:
                try:
                    data = os.read(fd, 65536)
                except OSError:
                    return False
                if not data:
                    return False
                stream.feed(data)
        return True

    alive = pump(0.6)
    for step in steps:
        if step.startswith("wait:"):
            alive = pump(float(step[5:]))
        elif step.startswith("snap:"):
            print(f"=== {step[5:]} ===")
            print("\n".join(line.rstrip() for line in screen.display).rstrip())
        else:
            os.write(fd, (step[4:] if step.startswith("key:") else NAMED[step]).encode())
            alive = pump(0.4)
    pump(0.3)
    try:
        _, status = os.waitpid(pid, os.WNOHANG)
        print(f"=== process {'exited ' + str(os.waitstatus_to_exitcode(status)) if _ else 'still running'} ===")
        if not _:
            os.kill(pid, 15)
    except ChildProcessError:
        pass

main()
