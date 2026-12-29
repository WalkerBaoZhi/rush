"""Linux controlling-PTY checks. Invoked by cargo test in a temporary cwd."""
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
    for key in (b"\x03", b"\x1a"):
        send(b"true $(/bin/sleep 30) >cancelled\n")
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
