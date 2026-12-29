"""Adopt orphan fixtures ourselves, including the writer that escapes the group."""
import ctypes
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

assert ctypes.CDLL(None).prctl(36, 1, 0, 0, 0) == 0  # PR_SET_CHILD_SUBREAPER
Path("writer.py").write_text("""
import os, signal, sys, time
from pathlib import Path
if sys.argv[1] == "stop":
    os.kill(os.getppid(), signal.SIGSTOP)
else:
    if os.fork():
        os._exit(0)
    if sys.argv[1] == "escape":
        os.setsid()
        os.close(2)  # Only stdout belongs to the capture being tested.
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    Path("writer").write_text(str(os.getpid()))
time.sleep(20)
""")
children = Path(f"/proc/{os.getpid()}/task/{os.getpid()}/children")
for mode in ["ignore", "escape", "stop"]:
    try:
        run = subprocess.run([sys.argv[1], "-c", f"true $(/usr/bin/python3 writer.py {mode}) >marker"],
                             capture_output=True, timeout=2)
        assert run.returncode == 1 and not Path("marker").exists(), run
        if mode != "stop":
            pid = int(Path("writer").read_text())
            if mode == "ignore":
                end = time.monotonic() + 0.5
                while not os.waitpid(pid, os.WNOHANG)[0]:
                    assert time.monotonic() < end
                    time.sleep(0.01)
            else:
                assert os.getpgid(pid) == pid
            Path("writer").unlink()
    finally:
        while ids := children.read_text().split():
            for child in map(int, ids):
                try:
                    os.kill(child, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                os.waitpid(child, 0)
