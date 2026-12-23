"""Run under the isolated HOME and PATH from tests/shell.rs."""
import json
import socket
import os
import pty
import select
import signal
import sys
import time
import termios
from pathlib import Path
from contextlib import contextmanager

home = Path.cwd()
config = home / 'config/rush/config'
history = home / 'state/rush/history'
config.parent.mkdir(parents=True)
(home / '中文 file').write_text('file contents\n')
probe = home / 'probe'
probe.write_text('#!/bin/sh\necho "result:$1"\n')
probe.chmod(0o700)


@contextmanager
def shell(term='xterm'):
    pid, fd = pty.fork()
    if not pid:
        os.environ.update(TERM=term, XDG_CONFIG_HOME=str(home / 'config'),
                          XDG_STATE_HOME=str(home / 'state'))
        os.execv(sys.argv[1], [sys.argv[1]])

    def run(keys=b'', prompt=b'rush> '):
        if keys:
            os.write(fd, keys)
        data = b''
        end = time.monotonic() + 1
        while not data.endswith(prompt):
            assert select.select([fd], [], [], max(0, end-time.monotonic()))[0], data
            data += os.read(fd, 4096)
        return data

    run.fd = fd
    run.pid = pid
    try:
        yield run
        os.write(fd, b'exit 0\n')
        assert os.waitpid(pid, 0)[1] == 0
        pid = 0
    finally:
        if pid:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            os.waitpid(pid, 0)
        os.close(fd)


with shell() as run:
    run()
    data = run(b'pro\t ac\x1b[Db\n')
    assert b'result:abc\r\n' in data and b'\x1b[3' in data, data
    assert b'result:abc\r\n' in run(b'\x1b[A\n')
    assert b'file contents\r\n' in run('/bin/cat 中\t\n'.encode())
    assert b'result:' not in run(b"probe 'aaa;\n", b'\r\n> ')
    assert b'result:aaa;\r\nbbb\r\n' in run(b"bbb'\n")
    assert b'result:aaa;\r\nbbb\r\n' in run(b'\x1b[A\n')
    run(b'probe "unfinished\n', b'\r\n> ')
    run(b'\x03')
    assert b'result:130' in run(b'probe $?\n')
    assert b'result:joined' in run(b'probe joi\\\nned\n')
    assert b'result:pipe' in run(b'probe pipe |\n/bin/cat\n')
    run(b"probe 'unfinished\n", b'\r\n> ')
    assert '单引号未闭合'.encode() in run(b'\x04')
    assert b'result:2' in run(b'probe $?\n')
    assert b'result:ok\r\n' in run(b'probe ok\n')
    assert 'result:你好'.encode() in run('probe 你错\x7f好\n'.encode())
    assert b'result:draft' in run(b'probe draft\x1b[A\x1b[B\n')
    assert b'result:ok' in run(b'probe ok | /bin/cat\n')
    os.write(run.fd, b'/bin/sleep 10\n')
    end = time.monotonic() + 1
    while os.tcgetpgrp(run.fd) == run.pid:
        assert time.monotonic() < end
        time.sleep(.01)
    flags = termios.tcgetattr(run.fd)[3]
    assert flags & termios.ECHO and flags & termios.ICANON
    run(b'\x1a')
    assert b'Stopped' in run(b'jobs\n')
    assert b'Running' in run(b'bg\n')
    os.write(run.fd, b'fg\n')
    end = time.monotonic() + 1
    while os.tcgetpgrp(run.fd) == run.pid:
        assert time.monotonic() < end
        time.sleep(.01)
    run(b'\x03')
    assert b'result:130' in run(b'probe $?\n')
    os.write(run.fd,b'probe cancel')
    time.sleep(.02)
    run(b'\x03')
    assert b'result:130' in run(b'probe $?\n')
assert not history.exists()

config.write_text('history=file\nhighlight=false\n')
with shell() as run:
    run()
    assert b'\x1b[3' not in run(b'probe saved\n')
    run(b' probe private\n')
    run(b'probe token=example\n')
assert history.read_text() == 'probe saved\n'
assert history.stat().st_mode & 0o077 == 0
with shell() as run:
    run()
    assert b'result:saved\r\n' in run(b'\x1b[A\n')
config.write_bytes(b'history=file\n\xff')
with shell() as run:
    assert b'config' in run()
    assert b'result:ok\r\n' in run(b'probe ok\n')
assert history.read_text() == 'probe saved\n'
config.write_text('history=off\ncompletion=false\n')
with shell() as run:
    run()
    run(b'probe ignored\n')
    assert b'result:' not in run(b'\x1b[A\n')
    assert b'result:' not in run(b'pro\t test\n')
history.chmod(0o644)
config.write_text('history=file\n')
with shell() as run:
    assert b'history' in run()
    assert b'result:ok' in run(b'probe ok\n')
assert history.read_text() == 'probe saved\n'

history.chmod(0o600)
with shell() as run:
    run()
    assert b'result:one\r\ntwo' in run(b'probe "one\ntwo"\n')
    assert b'rush: ' in run(b'probe bad ;\n')
    assert b'rush: ' in run(b'\x1b[A\n')
    run(b'probe "api_key\nhidden"\n')
assert history.read_bytes() == b'probe saved\nprobe "one\x1etwo"\nprobe bad ;\n'
with shell() as run:
    run()
    assert b'result:one\r\ntwo' in run(b'\x1b[A\x1b[A\n')
    assert b'result:bad\r\n' in run(b'\x1b[A\x1b[A\x7f\n')

with shell(term='dumb') as run:
    run()
    run(b'/bin/sleep 5 &\n')
    assert b'Running' in run(b'jobs\n')
    run(b"probe 'pending\n", b'\r\n> ')
    run(b'\x03')
    assert b'result:130\r\n' in run(b'probe $?\n')

with shell() as run:
    run()
    run(b"probe ${HO\\\n", b"\r\n> ")
    assert b"result:" + os.fsencode(os.environ["HOME"]) + b"\r\n" in run(b"ME}\n")

for term in ('xterm', 'dumb'):
    with shell(term) as run:
        run()
        run(b'probe fir\\\n', b'\r\n> ')
        run(b'\x04', b'\r\n> ')
        assert b'result:first\r\n' in run(b'st\n')
        run(b'probe next\\\n', b'\r\n> ')
        run(b'\x04', b'\r\n> ')
        run(b'\x03')
        assert b'result:130\r\n' in run(b'probe $?\n')

with shell() as run:
    run()
    run(b'probe "${HO\\\n', b'\r\n> ')
    assert b'result:' + os.fsencode(os.environ['HOME']) + b'\r\n' in run(b'ME}"\n')
    run(b"probe 'single\\\n", b'\r\n> ')
    assert b'result:single\\\r\nquoted\r\n' in run(b"quoted'\n")
    assert b'result:pair\\\r\n' in run(b'probe pair\\\\\n')

# 行首 @ 仅在主提示符生效。切换、删除、取消和下一行都不能遗留权限。
with shell() as run:
    assert b'SHELL MODE' in run()
    assert b'AUTO MODE' not in run(b'probe a@b\n')
    assert b'result:@next' in run(b"probe \\\n@next\n")
    assert b'result:ok' in run(b'@probe ok\x01\x04\n')
    assert b'result:ok' in run(b'\x1b[Zprobe ok\n')
    modes = run(b'@\x1b[Z\x1b[Z\x1b[Z\n')
    for label in (b'AUTO MODE', b'ASK MODE', b'FULL MODE', b'AUTO MODE', b'SHELL MODE'):
        assert label in modes, modes
        modes = modes.split(label, 1)[1]
    assert b'result:2' in run(b'probe $?\n')
    run(b"@\xff\n")
    assert b"result:2" in run(b"probe $?\n")

# 模型只收到去掉 @ 的任务原文。前台作业结束后恢复提示符和退出状态。
with socket.socket() as sock:
    sock.bind(('127.0.0.1', 0))
    sock.listen()
    sock.settimeout(3)
    (config.parent / 'config.toml').write_text(
        f'provider="openai-chat"\nmodel="fixture"\nbase_url="http://127.0.0.1:{sock.getsockname()[1]}/v1"\n')
    with shell() as run:
        run()
        task = "请原样解释 $HOME | probe 'hello"
        for keys, mode in [(b'', b'auto'), (b'\x1b[Z', b'ask')]:
            os.write(run.fd, b'@' + task.encode() + keys + b'\n')
            with sock.accept()[0] as conn, conn.makefile('rb') as stream:
                conn.settimeout(2)
                assert stream.readline().startswith(b'POST /v1/chat/completions ')
                headers = dict(line.lower().split(b': ', 1) for line in iter(stream.readline, b'\r\n'))
                body = json.loads(stream.read(int(headers[b'content-length'])))
                assert body['messages'] == [dict(role='user', content=task)]
                conn.sendall(b'HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n'
                             b'data: {"choices":[{"index":0,"delta":{"content":"agent_ok"},"finish_reason":"stop"}]}\n\n'
                             b'data: [DONE]\n\n')
            data = run()
            assert b'agent_ok' in data and b'SHELL MODE' in data and mode in data, data
            assert b'result:0' in run(b'probe $?\n')
        assert b'agent_ok' not in run(b'\x1b[A\n')
        os.write(run.fd, b'@stop\x1b[Z\x1b[Z\n')
        data = b''
        until = time.monotonic() + 3
        while b'yes 0 ' not in data:
            assert select.select([run.fd], [], [], max(0, until-time.monotonic()))[0], data
            data += os.read(run.fd, 4096)
        assert b'FULL MODE' in data
        assert b'SHELL MODE' in run(b'\n')
        assert b'result:1' in run(b'probe $?\n')
        os.write(run.fd, b'@cancel\n')
        with sock.accept()[0] as conn:
            conn.settimeout(2)
            assert conn.recv(1024).startswith(b'POST ')
            assert b'SHELL MODE' in run(b'\x03')
        assert b'result:130' in run(b'probe $?\n')
        assert task not in history.read_text()
        assert not select.select([sock], [], [], 0)[0]
