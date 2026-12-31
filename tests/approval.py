"""为 Rust 审批测试建立控制终端，stdin 始终是独立管道。"""
import os
import pty
import re
import select
import signal
import subprocess
import sys
import time

command = [sys.argv[1], "--exact", "agent::approval::controlling_terminal"]


def child(case):
    return subprocess.Popen(command, env={"RUSH_B2_CHILD": case},
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, start_new_session=case == "none",
                            preexec_fn=os.setpgrp if case == "background" else None)


def check(case):
    proc = child(case)
    try:
        output, _ = proc.communicate(b"yes 1\n", timeout=4)
        assert proc.returncode == 0 and b"1 passed" in output, (case, output)
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()


check("none")
for case in ("accept", "deny", "stale", "wrong_code", "eof", "background", "cancel", "timeout", "short", "resume", "expired"):
    pid, master = pty.fork()
    if not pid:
        check(case)
        os._exit(0)
    try:
        end = time.monotonic() + 6
        buf = b""
        if case != "background":
            while not (match := re.search(rb"yes 1 [0-9a-f]{8}\r?\n", buf)):
                assert select.select([master], [], [], max(0, end-time.monotonic()))[0], (case, buf)
                buf += os.read(master, 4096)
            assert b"fake\\nyes 1" in buf
            answer = match.group().replace(b"\r", b"")
            if case in ("resume", "expired"):
                with open(f"/proc/{pid}/task/{pid}/children") as children:
                    target = int(children.read().strip())
                os.kill(target, signal.SIGSTOP)
                for _ in range(100):
                    with open(f"/proc/{target}/stat") as state:
                        if state.read().split()[2] == "T":
                            break
                    time.sleep(.001)
                else:
                    raise AssertionError("not stopped")
                time.sleep(.45)
                os.kill(target, signal.SIGCONT)
                if case == "resume":
                    buf = b""
                    while not (match := re.search(rb"yes 1 [0-9a-f]{8}\r?\n", buf)):
                        assert select.select([master], [], [], max(0, end-time.monotonic()))[0], buf
                        buf += os.read(master, 4096)
                    fresh = match.group().replace(b"\r", b"")
                    assert fresh != answer
                    os.write(master, fresh)
            elif case == "accept":
                os.write(master, answer)
            elif case == "stale":
                os.write(master, answer.replace(b"yes 1 ", b"yes 2 "))
            elif case == "wrong_code":
                # 保持动作号、长度和十六进制格式，只改随机码的第一位。
                prefix, code = answer.rsplit(b" ", 1)
                digit = b"1" if code.startswith(b"0") else b"0"
                os.write(master, prefix + b" " + digit + code[1:])
            elif case == "deny":
                os.write(master, b"\n")
            elif case == "eof":
                os.write(master, b"\x04")
        while True:
            done, status = os.waitpid(pid, os.WNOHANG)
            if done:
                pid = None
                assert status == 0, (case, status)
                break
            assert time.monotonic() < end, case
            time.sleep(0.01)
    finally:
        os.close(master)
        if pid is not None:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
