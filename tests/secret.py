"""Exercise the private Rust test driver without adding a Rush command."""
import fcntl
import os
import pty
import re
import select
import signal
import subprocess
import sys
import termios
import time

cmd = [sys.argv[1], '--ignored', '--exact', 'editor::secret::tests::driver', '--nocapture']


def check(keys, expected):
    master, slave = pty.openpty()
    saved = termios.tcgetattr(slave)

    def setup():
        os.setsid()
        if keys is not None:
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    with subprocess.Popen(cmd, stdin=slave, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          preexec_fn=setup) as proc:
        try:
            if keys is not None:
                deadline = time.monotonic()+2
                while termios.tcgetattr(slave)[3] & (termios.ECHO | termios.ICANON):
                    assert time.monotonic() < deadline and proc.poll() is None
                    time.sleep(.002)
                if keys == 'signal':
                    os.kill(proc.pid, signal.SIGINT)
                else:
                    os.write(master, keys)
            out, err = proc.communicate(timeout=3)
            assert proc.returncode == 0 and err == expected
            assert re.sub(rb'\d+\.\d+s', b'', out) == baseline
            assert not select.select([master], [], [], 0)[0]
            assert termios.tcgetattr(slave) == saved
        finally:
            if proc.poll() is None:
                proc.kill()
            os.close(master)
            os.close(slave)


p = subprocess.run(cmd, input=b'QXZ\n', capture_output=True, timeout=3)
assert p.returncode == 0 and p.stderr == b'refused' and b'QXZ' not in p.stdout
baseline = re.sub(rb'\d+\.\d+s', b'', p.stdout)
check(None, b'refused')
check(b'X'*1024+b'\r', b'limit')
check('QXZ误\x7f对\r'.encode(), b'exact')
check(b'QXZ\x1b', b'cancel')
check(b'QXZ\x03', b'interrupt')
check('signal', b'interrupt')
check(b'QXZ\x04', b'eof')
for bad in (b'\r', b'QXZ\x01\r', b'QXZ\xff\r', b'QXZ\nmore\r', b'QXZ'*400+b'\r'):
    check(bad, b'invalid')
