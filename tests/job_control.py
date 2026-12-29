"""Linux controlling-PTY checks. Invoked by cargo test in a temporary cwd."""
import ctypes
import os
import pty
import select
import signal
import sys
import termios
import time
from pathlib import Path

pid, tty = pty.fork()
if not pid:
    os.execv(sys.argv[1], [sys.argv[1]])


def until(test):
    end = time.monotonic() + 3
    while not test():
        assert time.monotonic() < end, test
        time.sleep(0.01)


def send(data):
    os.write(tty, data)


def prompt():
    data = b''
    end = time.monotonic() + 3
    while not data.endswith(b'rush> '):
        assert select.select([tty], [], [], max(0, end - time.monotonic()))[0], data
        data += os.read(tty, 4096)
    assert os.tcgetpgrp(tty) == pid, data
    return data


def children():
    return list(map(int, Path(f'/proc/{pid}/task/{pid}/children').read_text().split()))


def foreground():
    until(lambda: os.tcgetpgrp(tty) not in (0, pid))
    return os.tcgetpgrp(tty)


def restored():
    data = prompt()
    assert termios.tcgetattr(tty) == original, data
    return data


try:
    prompt()
    original = termios.tcgetattr(tty)
    Path("stdin7").write_bytes(b"explicit")
    send(b'/bin/echo "[$(/bin/cat)][$("/bin/cat" <stdin7)]"\n')
    assert b"[][explicit]" in restored()
    for key, expr in [(k, e) for k in (b"\x03", b"\x1a")
                      for e in (b"$(/bin/sleep 30)", b"${NONE:-$(/bin/sleep 30)}")]:
        send(b"true " + expr + b" >cancelled\n")
        until(lambda: children() and os.getpgid(children()[0]) != pid)
        assert os.tcgetpgrp(tty) == pid
        send(key)
        restored()
        send(b"/bin/echo status=$?; jobs; /bin/echo recovered\n")
        data = restored()
        assert b"Stopped" not in data and b"Running" not in data
        assert b"recovered\r\n" in data and not Path("cancelled").exists()
        if key == b"\x03":
            assert b"status=130" in data, data
    # 多层有穷分支让扫描持续到观察到打开的目录描述符。
    scan = Path("scan")
    scan.mkdir()
    for i in range(16):
        (scan / str(i)).symlink_to(".")
    send(b"true >marker | true scan/*/*/*/*/*/*/missing; true >after\n")
    def scanning():
        for fd in Path(f"/proc/{pid}/fd").iterdir():
            try:
                if os.readlink(fd) == str(scan.absolute()):
                    return True
            except FileNotFoundError:
                pass
        return False
    until(scanning)
    send(b"\x03")
    restored()
    assert not scanning() and not children()
    assert not Path("marker").exists() and not Path("after").exists()
    send(b"/bin/echo $?\n")
    assert b"\r\n130\r\n" in restored()
    send(b'/bin/sleep 20 | /bin/cat || /bin/echo wrong >marker; pwd >after\n')
    group = foreground()
    until(lambda: len(children()) == 2)
    assert all(os.getpgid(c) == group for c in children())
    send(b'\x03')
    restored()
    assert not children() and not Path("marker").exists()
    assert not Path("after").exists()
    send(b'/bin/echo $?\n')
    assert b'\r\n130\r\n' in restored()

    assert not Path('quiet').exists()
    Path('quiet').write_text('#!/bin/sh\n/bin/stty -echo\nexec /bin/sleep 20\n')
    Path('quiet').chmod(0o700)
    send(b'./quiet; pwd >after\n')
    group = foreground()
    until(lambda: not termios.tcgetattr(tty)[3] & termios.ECHO)
    send(b'\x1a')
    assert b'Stopped' in restored()
    assert not Path("after").exists()
    send(b'jobs\n')
    assert b'Stopped' in restored()
    send(b'/bin/echo "inner[$(jobs)]"\n')
    assert b"inner[]" in restored()
    assert os.getpgid(group) == group
    send(b'bg %1\n')
    assert b'Running' in restored()
    send(b'fg\n')
    assert foreground() == group
    until(lambda: not termios.tcgetattr(tty)[3] & termios.ECHO)
    send(b'\x03')
    restored()
    assert not children()

    send(b'/bin/cat &\n')
    assert b'[' in restored()
    until(lambda: children() and Path(f'/proc/{children()[0]}/stat').read_text().split()[2]=='T')
    send(b'jobs\n')
    assert b'Stopped' in restored()
    send(b'fg\n')
    foreground()
    send(b'\x03')
    restored()
    send(b'/bin/sleep 0.1 &\n')
    restored()
    until(lambda: not children())
    send(b'jobs\n')
    assert b'Done' in restored()
    send(b'/bin/sleep 20 | /bin/cat\n')
    group = foreground()
    send(b'\x1a')
    assert b'Stopped' in restored()
    send(b'fg\n')
    assert foreground() == group
    send(b'\x03')
    restored()
    assert not children()
    def streams():
        return [os.readlink(f"/proc/{pid}/fd/{n}") for n in range(3)]

    before = streams()
    for key in (b"\x03", b"\x1a"):
        send(b"for i in a b; do /bin/echo $i; /bin/sleep 0.6; pwd >marker; done <stdin7 >block 2>errors; pwd >after\n")
        until(lambda: Path("block").exists() and Path("block").read_bytes() == b"a\n")
        until(lambda: os.tcgetpgrp(tty) != pid and
              Path(f"/proc/{os.tcgetpgrp(tty)}/exe").resolve().name == "sleep")
        group = os.tcgetpgrp(tty)
        send(key)
        restored()
        assert streams() == before
        send(b"/bin/echo status=$?; jobs\n")
        data = restored()
        if key == b"\x1a":
            assert b"Stopped" in data, data
            send(b"fg\n")
            assert foreground() == group
            restored()
        else:
            assert b"status=130" in data, data
        assert not children() and streams() == before
        assert Path("block").read_bytes() == b"a\n"
        Path("block").unlink()
        assert not Path("marker").exists() and not Path("after").exists()

    os.mkfifo('fifo')
    send(b'pwd >fifo || /bin/echo wrong >marker; pwd >after\n')
    time.sleep(0.05)
    send(b'\x03')
    restored()
    assert not Path('marker').exists()
    assert not Path("after").exists()
    send(b'/bin/echo $?\n')
    assert b'\r\n130\r\n' in restored()
    send(b'pwd bad')
    time.sleep(0.05)
    send(b'\x03')
    restored()
    send(b'/bin/echo $?\n')
    assert b'\r\n130\r\n' in restored()
    send(b'/bin/sleep 20 &\n')
    restored()
    pending = children()
    assert pending
    send(b'exit 0\n')
    until(lambda: os.waitpid(pid, os.WNOHANG) == (pid, 0))
    pid = 0
    assert all(not Path(f'/proc/{c}').exists() for c in pending)
finally:
    if pid:
        for c in children() + [pid]:
            try:
                os.kill(c, signal.SIGKILL)
            except ProcessLookupError:
                pass
        os.waitpid(pid, 0)
    os.close(tty)

# Adopt any leaks so a failed assertion can still clean the entire fixture.
assert ctypes.CDLL(None).prctl(36, 1, 0, 0, 0) == 0


def kids(p):
    return list(map(int, Path(f'/proc/{p}/task/{p}/children').read_text().split()))


def tree(p):
    return [p] + [q for c in kids(p) for q in tree(c)]


block = b'for i in a b; do true $(/bin/sleep 30); done'
for mode in ['dumb', 'xterm', 'foreground', signal.SIGINT, signal.SIGTSTP,
             signal.SIGTERM, signal.SIGHUP]:
    pid, tty = pty.fork()
    if not pid:
        os.execve(sys.argv[1], [sys.argv[1]], dict(os.environ, TERM='xterm' if mode == 'xterm' else 'dumb'))
    try:
        prompt()
        if mode == 'dumb':
            send(b'for i in a; do /bin/sleep 30; done | /bin/cat\n')
            group = foreground()
            until(lambda: kids(group) and Path(f'/proc/{kids(group)[0]}/comm').read_text().strip() == 'sleep')
            child = kids(group)[0]
            os.killpg(group, signal.SIGTSTP)
            assert b'Stopped' in prompt()
            send(b'fg\n')
            assert foreground() == group
            until(lambda: Path(f'/proc/{child}/stat').read_text().split()[2] == 'S')
            os.kill(child, signal.SIGTERM)
            prompt()
            assert not children()
        send(block + b' &\n')
        prompt()
        until(lambda: len(tree(pid)) == 4)
        bg = children()[0]
        assert os.getpgid(tree(bg)[-1]) != bg
        if mode == 'foreground':
            os.killpg(bg, signal.SIGSTOP)
        if mode not in ('dumb', 'xterm'):
            send(block + b' | /bin/cat\n')
            until(lambda: len(tree(pid)) == 8)
        if isinstance(mode, int):
            group = os.tcgetpgrp(tty)
            assert group != pid
            gone = set(tree(pid)) - set(tree(bg)) - {pid}
            os.killpg(group, mode)
            prompt()
            until(lambda: all(not Path(f'/proc/{p}').exists() for p in gone
                              if mode != signal.SIGTSTP or p not in children()))
        os.close(tty)
        tty = None
        until(lambda: os.waitid(os.P_PID, pid, os.WEXITED | os.WNOHANG | os.WNOWAIT))
        status = os.waitpid(pid, 0)[1]
        assert os.waitstatus_to_exitcode(status) in (0, 1, 129, 130, 143, 148), status
        assert not kids(os.getpid()), (mode, kids(os.getpid()))
    finally:
        if tty is not None:
            os.close(tty)
        while pending := kids(os.getpid()):
            for p in pending:
                os.kill(p, signal.SIGKILL)
                os.waitpid(p, 0)
