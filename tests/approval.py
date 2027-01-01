"""为 Rust 审批测试建立控制终端，stdin 始终是独立管道。"""
import errno
import os
import pty
import re
import select
import signal
import subprocess
import sys
import time
import termios

command = [sys.argv[1], "--exact", "agent::approval::controlling_terminal"]


jobs = ("resume", "expired", "bg", "arrow_resume")


def child(case):
    return subprocess.Popen(command, env={"RUSH_B2_CHILD": case, "TERM": "xterm" if case.startswith("arrow") else "dumb"},
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, start_new_session=case == "none",
                            process_group=0 if case in (*jobs, "background") else -1)


def check(case):
    if case in jobs:
        # libtest 主线程继承屏蔽字，只有审批线程解除屏蔽。
        signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGCONT})
    saved = termios.tcgetattr(0) if case != "none" else None
    proc = child(case)
    try:
        if case in jobs:
            signal.signal(signal.SIGTTOU, signal.SIG_IGN)
            os.tcsetpgrp(0, proc.pid)
            proc.stdin.write(b"G")
            proc.stdin.flush()
            # 由直接父进程确认整个作业已停，避免只看到 libtest 主线程停止。
            def stopped(sig):
                _, status = os.waitpid(proc.pid, os.WUNTRACED)
                if not os.WIFSTOPPED(status):
                    proc.returncode = os.waitstatus_to_exitcode(status)
                    raise AssertionError((case, status, proc.stdout.read()))
                assert os.WSTOPSIG(status) == sig, (case, status)

            stopped(signal.SIGSTOP)
            if case == "bg":
                os.tcsetpgrp(0, os.getpgrp())
                os.kill(proc.pid, signal.SIGCONT)
                stopped(signal.SIGTTIN)
                os.tcsetpgrp(0, proc.pid)
            else:
                time.sleep(.45)
            os.kill(proc.pid, signal.SIGCONT)
        output, _ = proc.communicate(b"yes 1\n", timeout=6)
        if saved:
            assert saved == termios.tcgetattr(0), case
            assert os.tcgetpgrp(0) == (proc.pid if case in jobs else os.getpgrp()), case
        assert proc.returncode == 0 and b"1 passed" in output, (case, proc.returncode, output)
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()


def read_master():
    global pid
    assert select.select([master], [], [], max(0, end-time.monotonic()))[0], (case, buf)
    try:
        data = os.read(master, 4096)
        if data:
            return data
    except OSError as exc:
        if exc.errno != errno.EIO:
            raise
    while time.monotonic() < end:
        done, status = os.waitpid(pid, os.WNOHANG)
        if done:
            pid = None
            raise AssertionError((case, "PTY closed", os.waitstatus_to_exitcode(status), buf))
        time.sleep(.01)
    raise AssertionError((case, "PTY closed without exit", buf))


check("none")
for case in ("accept", "arrow_yes", "arrow_no", "arrow_esc", "preinput", "deny", "stale", "unknown", "eof", "background", "cancel", "timeout", "short", *jobs):
    pid, master = pty.fork()
    if not pid:
        check(case)
        os._exit(0)
    try:
        end = time.monotonic() + 6
        buf = b""
        offset = 0
        if case == "preinput":
            os.write(master, b"y\n")
        if case != "background":
            while not (match := re.search(rb"yes\r?\n", buf[offset:])):
                buf += read_master()
            assert b"fake\\nyes 1" in buf
            answer = match.group().replace(b"\r", b"")
            if case in jobs:
                with open(f"/proc/{pid}/task/{pid}/children") as children:
                    target = int(children.read().strip())
                if case == "arrow_resume":
                    os.write(master, b"\x1b[B")
                    while b"\x1b[7myes" not in buf:
                        buf += read_master()
                os.kill(target, signal.SIGSTOP)
                if case != "expired":
                    offset = len(buf)
                    while not (match := re.search(rb"yes\r?\n", buf[offset:])):
                        buf += read_master()
                    os.write(master, b"\n" if case == "arrow_resume" else b"y\n")
            elif case.startswith("arrow"):
                assert b"\x1b[7mcancel" in buf
                os.write(master, b"\x1b[B"+{"arrow_yes":b"\n","arrow_no":b"\x1b[A\n","arrow_esc":b"\x1b"}[case])
            elif case == "preinput":
                time.sleep(.1)
                os.write(master, b"\n")
            elif case == "accept":
                os.write(master, answer)
            elif case == "stale":
                os.write(master, b"y\ny\n")
            elif case == "unknown":
                os.write(master, b"unknown\n")
            elif case == "deny":
                os.write(master, b"\n")
            elif case == "eof":
                os.write(master, b"\x04")
        while True:
            done, status = os.waitpid(pid, os.WNOHANG)
            if done:
                pid = None
                if status:
                    while select.select([master], [], [], 0)[0]:
                        try:
                            data = os.read(master, 4096)
                        except OSError:
                            break
                        if not data:
                            break
                        buf += data
                    raise AssertionError((case, status, buf))
                break
            assert time.monotonic() < end, case
            time.sleep(0.01)
    finally:
        os.close(master)
        if pid is not None:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
