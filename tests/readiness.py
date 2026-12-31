"""Run with timeout 120 /usr/bin/python3 tests/readiness.py target/release/rush."""
import ctypes
import os
from pathlib import Path
import pty
import select
import socket
import statistics
import subprocess
import sys
import tempfile
import time

rush = str(Path(sys.argv[1]).resolve())
libc = ctypes.CDLL(None)


def command(args, out=b'', code=0, err=b'', name=rush, data=b'', environment=None):
    p = subprocess.run([name, *args], executable=rush, env=env if environment is None else environment,
                       input=data, capture_output=True, timeout=4)
    assert (p.returncode, p.stdout, p.stderr) == (code, out, err), p


def session(stress=False, rescue=False, flags=()):
    pid, fd = pty.fork()
    if not pid:
        if stress:
            os.execve('/bin/bash', ['bash', '--noprofile', '--norc', '-c',
                                    'exec -a -rush "$0"', rush], env)
        os.execve(rush, [rush, *flags], env)

    def prompt(line=b''):
        if line:
            os.write(fd, line + b'\n')
        buf = b''
        while not buf.endswith(b'rush> '):
            assert select.select([fd], [], [], 4)[0], buf
            buf += os.read(fd, 8192)
        assert fixture not in buf
        return buf

    def sample():
        root = Path(f'/proc/{pid}')
        assert not (root / f'task/{pid}/children').read_text().strip()
        rss = (root / 'status').read_text().split('VmRSS:')[1].splitlines()[0].strip()
        return len(list((root / 'fd').iterdir())), rss

    try:
        prompt()
        if rescue:
            assert b'RESCUE\r\n' in prompt(b"cd / && /bin/sh -c 'echo RESCUE'")
        if stress:
            before = sample()
            for _ in range(200):
                assert b'OK\r\n' in prompt(
                    b'true && x=OK; if true; then localok "${x:-bad}" | cat; fi')
                assert b'SUB\r\n' in prompt(b'echo "$(echo SUB)"')
                assert b'rush:' in prompt(b'true && ;')
                assert b'2\r\n' in prompt(b'echo $?')
                assert b'[' in prompt(b'/bin/true &')
                for _ in range(50):
                    if b'Done' in prompt(b'jobs'):
                        break
                    time.sleep(.002)
                sample()
            after = sample()
            print('fd/RSS', before, after)
            assert before[0] == after[0]
            assert b'RESCUE\r\n' in prompt(b"cd / && /bin/sh -c 'echo RESCUE'")
        os.write(fd, b'\x04')
        _, status = os.waitpid(pid, 0)
        pid = 0
        assert status == 0
    finally:
        os.close(fd)
        if pid:
            os.waitpid(pid, 0)


def bench(label, action):
    samples = []
    for _ in range(30):
        start = time.perf_counter_ns()
        action()
        samples.append((time.perf_counter_ns() - start) / 1e6)
    print(label, *(round(f(samples), 3) for f in (min, statistics.median, max)))


with tempfile.TemporaryDirectory() as home, socket.socket() as server:
    os.chdir(home)
    os.umask(0o077)
    env = dict(HOME=home, XDG_CONFIG_HOME=home, XDG_STATE_HOME=home, TERM='dumb', PATH='/bin')
    for rc in ('.profile', '.bashrc'):
        Path(rc).write_text('echo BAD > marker\n')
    directory = Path('rush')
    directory.mkdir()
    cfg = directory / 'config.toml'
    version = 'a' * 32
    slot = directory / ('credential-alpha-' + version)
    fixture = b'fixture-offline-81'
    slot.write_bytes(fixture)
    server.bind(('127.0.0.1', 0))
    server.listen()
    server.settimeout(4)
    config = f'''version=2
[agent]
provider="alpha"
model="demo"
[providers.alpha]
protocol="openai-chat"
base_url="http://127.0.0.1:{server.getsockname()[1]}"
credential="file:{version}"
'''
    cfg.write_text(config)
    watch = libc.inotify_init1(os.O_CLOEXEC | os.O_NONBLOCK)
    for path in (cfg, slot):
        assert libc.inotify_add_watch(watch, os.fsencode(path), 0x21) >= 0

    def idle():
        assert not select.select([watch, server], [], [], 0)[0]
        assert not Path('marker').exists()

    for name in ('rush', '-rush', '-/usr/local/bin/rush'):
        for flags in ([], ['-l'], ['--login']):
            command(flags + ['-c', 'echo out; echo err >&2; exit 37'],
                    b'out\n', 37, b'err\n', name)
            command(flags, b'ok\n', name=name, data=b'echo ok\nexit\n')
    bench('true', lambda: command(['--', '/bin/true']))
    bench(':', lambda: command(['-c', ':']))
    bench('echo', lambda: command(['-c', 'echo ok'], b'ok\n'))
    bench('PTY EOF', session)
    functions = directory / 'functions.toml'
    functions.write_text('version=1\n[functions.localok]\nparams=["arg"]\ndescription=""\nbody="echo $arg"\n')
    session(True)
    idle()
    cfg.write_text('[')
    assert len(os.read(watch, 4096)) == 16  # fixture writer IN_OPEN
    bench('bad config true', lambda: command(['--', '/bin/true']))
    functions.write_text('[')
    (directory / 'config').write_text('[')
    for flags in ([], ['-l']):
        for environment in (env, dict(PATH='/bin'), dict(PATH='/bin', HOME='/dev/null/no')):
            command(flags, b'ok\n', data=b"cd / && /bin/sh -c 'echo ok'\nexit\n",
                    environment=environment)
    for flags in ([], ['-l']):
        env['TERM'] = 'xterm'
        session(rescue=True, flags=flags)
        del env['TERM']
        session(rescue=True, flags=flags)
    env['TERM'] = 'dumb'
    idle()
    cfg.write_text(config)
    assert len(os.read(watch, 4096)) == 16
    with subprocess.Popen([rush, '-a', 'hello'], env=env, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, stdin=subprocess.DEVNULL) as child:
        with server.accept()[0] as conn:
            conn.settimeout(4)
            assert fixture in conn.recv(16384)
            conn.sendall(b'HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n')
        assert fixture not in b''.join(child.communicate(timeout=5))
    events = os.read(watch, 4096)
    assert len({events[i:i+4] for i in range(0, len(events), 16)}) == 2
    os.close(watch)
    print('idle and positive controls passed')
