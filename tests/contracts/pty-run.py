"""Runs one command on a pseudo-terminal and types at it, for the paired contract suites.

    python3 pty-run.py '<json>'

The JSON is {"argv": [...], "env": {...}, "steps": [["expect", text] | ["send", text], ...],
"timeout": seconds}. A step "expect" waits until the output (so far) holds `text` after the last
match, "send" writes keys. Prints {"exit": code-or-null, "output": text, "timedOut": bool}: the
merged stdout and stderr exactly as the terminal showed them.
"""
import json
import os
import pty
import select
import signal
import sys
import time

cfg = json.loads(sys.argv[1])
argv = cfg["argv"]
deadline = time.monotonic() + cfg.get("timeout", 30)

pid, fd = pty.fork()
if pid == 0:
    os.execvpe(argv[0], argv, cfg["env"])

buf = b""
consumed = 0
steps = list(cfg["steps"])
timed_out = False
exit_code = None


def pump(wait):
    global buf
    r, _, _ = select.select([fd], [], [], wait)
    if not r:
        return True
    try:
        chunk = os.read(fd, 4096)
    except OSError:
        return False
    if not chunk:
        return False
    buf += chunk
    return True


alive = True
while alive:
    if time.monotonic() > deadline:
        timed_out = True
        os.kill(pid, signal.SIGKILL)
        break
    if steps:
        kind, text = steps[0]
        if kind == "send":
            os.write(fd, text.encode())
            steps.pop(0)
            continue
        found = buf.find(text.encode(), consumed)
        if found >= 0:
            consumed = found + len(text.encode())
            steps.pop(0)
            # A person types after the prompt is on screen, not in the same millisecond: give the
            # program the time it needs to switch the terminal to raw mode.
            time.sleep(cfg.get("settle", 0.3))
            continue
    alive = pump(0.05)

# Drain what is left after the child closed its end.
while True:
    try:
        r, _, _ = select.select([fd], [], [], 0.2)
        if not r:
            break
        chunk = os.read(fd, 4096)
        if not chunk:
            break
        buf += chunk
    except OSError:
        break

_, status = os.waitpid(pid, 0)
exit_code = os.waitstatus_to_exitcode(status)
print(json.dumps({"exit": exit_code, "output": buf.decode("utf-8", "replace"), "timedOut": timed_out}))
