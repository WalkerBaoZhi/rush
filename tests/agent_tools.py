"""生产 -a 的回环回归。用 PTY 回答本次挑战，stdout 与审批终端分离。"""
import errno
import json
import os
import pty
import re
import select
import signal
import socket
import sys
import tempfile
import time
from pathlib import Path

RUSH = os.path.abspath(sys.argv[1])
DONE = b'data: [DONE]\n\n'
HEADER = b'HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n'


def event(delta, finish=None):
    choice = dict(index=0, delta=delta, finish_reason=finish)
    return b'data: ' + json.dumps(dict(choices=[choice])).encode() + b'\n\n'


def calls(*batch):
    data = event(dict(content='not-final'))
    for index, (identifier, name, args) in reversed(list(enumerate(batch))):
        raw = args if isinstance(args, str) else json.dumps(args)
        fragment = dict(index=index, id=identifier, type='function',
                        function=dict(name=name, arguments=raw[:5]))
        data += event(dict(tool_calls=[fragment]))
        data += event(dict(tool_calls=[dict(index=index, function=dict(arguments=raw[5:]))]))
    return data + event({}, 'tool_calls') + DONE


def serve(listener, step, responses, task, history):
    with listener.accept()[0] as conn, conn.makefile('rb') as stream:
        conn.settimeout(3)
        assert stream.readline() == b'POST /v1/chat/completions HTTP/1.1\r\n'
        headers = {}
        while (line := stream.readline()) != b'\r\n':
            name, value = line.split(b':', 1)
            headers[name.lower()] = value.strip()
        assert headers[b'authorization'] == b'Bearer fixture-key'
        raw = stream.read(int(headers[b'content-length']))
        assert b'fixture-key' not in raw and b'not-final' not in raw
        body = json.loads(raw)
        assert body['stream'] and body['model'] == 'fixture'
        assert {t['function']['name'] for t in body['tools']} == {
            'read_file', 'search_text', 'replace_text', 'run_command'}
        messages = body['messages']
        assert messages[0]['role'] == 'system'
        assert messages[1] == dict(role='user', content=task)
        assert len(messages) == 2 + step + sum(map(len, history[:step]))
        offset = 2
        for turn in history[:step]:
            assistant = messages[offset]
            assert assistant['role'] == 'assistant' and assistant['content'] is None
            assert len(assistant['tool_calls']) == len(turn)
            offset += 1
            for call, (identifier, result) in zip(assistant['tool_calls'], turn):
                assert call['id'] == identifier
                assert messages[offset] == dict(role='tool', tool_call_id=identifier, content=result)
                offset += 1
        conn.sendall(HEADER + responses[step])


def run(case, root, listener, env):
    file = root / 'test.in'
    file.write_bytes(b'fixture-key\n' if case == 'key' else b'helo\n')
    if case == 'sensitive':
        file.write_bytes(b'helo\nAuthorization: Bearer private\n')
    before = file.read_bytes()
    task = f'阅读{file}，修正并用 wc -c 统计'
    read = ('r', 'read_file', dict(path=str(file), range=[1, 1]))
    search = ('s', 'search_text', dict(path='test.in', literal='hel'))
    edit = ('e', 'replace_text', dict(path='test.in', old='helo', new='hello'))
    count = ('c', 'run_command', dict(program='/usr/bin/wc', args=['-c'], stdin_file='test.in'))
    answer = event(dict(content='verified'), 'stop') + DONE
    responses = [calls(read, search), calls(edit), calls(count), answer]
    history = [[('r', '[[1,"helo"]]'), ('s', '[[1,"helo"]]')], [('e', 'replaced')], [('c', '6')]]
    requests, approvals, status = {
        'ok': (4, 6, 0), 'late': (4, 6, 1), 'deny': (1, 1, 1), 'cancel': (1, 1, 130),
        'replay': (2, 2, 1), 'deny_write': (2, 3, 1), 'deny_command': (3, 5, 1),
        'no_tty': (1, 0, 1), 'early': (1, 0, 1), 'key': (1, 0, 1),
        'sensitive': (1, 0, 1), 'partial': (3, 4, 1), 'truncated': (1, 0, 1), 'extra': (1, 0, 1), 'duplicate': (1, 0, 1),
        'escape': (1, 0, 1), 'unlisted': (1, 0, 1), 'executable': (1, 0, 1),
    }[case]
    invalid = {
        'extra': ('s', 'read_file', dict(path='test.in', extra=True)),
        'duplicate': ('s', 'read_file', '{"path":"test.in","path":"test.in"}'),
        'escape': ('s', 'read_file', dict(path='../test.in')),
        'unlisted': ('s', 'read_file', dict(path='other.txt')),
        'executable': ('s', 'run_command', dict(program='/bin/sh', args=['-c'])),
    }
    if case in invalid:
        responses[0] = calls(read, invalid[case])
    if case == 'replay':
        responses[1] = calls(read)
    if case == 'partial':
        responses[2] = answer
    if case == 'early':
        responses[0] = answer
    if case == 'truncated':
        responses[0] = responses[0][:-len(DONE)]
    with tempfile.TemporaryFile() as output:
        pid, tty = pty.fork()
        if not pid:
            if case == 'no_tty':
                import fcntl
                import termios
                signal.signal(signal.SIGHUP, signal.SIG_IGN)
                fcntl.ioctl(1, termios.TIOCNOTTY)
            os.chdir(root)
            os.dup2(output.fileno(), 1)
            os.execve(RUSH, [RUSH, '-a', task], env)
        try:
            start = time.monotonic()
            buf = b''
            step = answered = 0
            while True:
                assert time.monotonic() - start < 6, (case, step, answered)
                ready = select.select([tty, listener], [], [], .1)[0]
                if listener in ready:
                    assert step < requests, case
                    serve(listener, step, responses, task, history)
                    step += 1
                if tty not in ready:
                    continue
                try:
                    chunk = os.read(tty, 8192)
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
                    break
                if not chunk:
                    break
                buf += chunk
                matches = re.findall('默认拒绝，确认请输入 '.encode() + rb'(yes [0-9]+ [0-9a-f]{8}\r?\n)', buf)
                if len(matches) > answered:
                    answered += 1
                    assert answered <= approvals, case
                    if case == 'late' and answered == 6:
                        file.write_bytes(b'hullo\n')
                    deny = case.startswith('deny') and answered == approvals
                    reply = b'\n' if deny else matches[-1].replace(b'\r', b'')
                    os.write(tty, b'\x03' if case == 'cancel' else reply)
            _, result = os.waitpid(pid, 0)
            pid = None
            assert (step, answered, os.waitstatus_to_exitcode(result)) == (requests, approvals, status), case
            assert b'fixture-key' not in buf and b'not-final' not in buf
            output.seek(0)
            assert output.read() == (b'verified' if case == 'ok' else b''), case
            expected = {'partial': b'hello\n', 'ok': b'hello\n', 'late': b'hullo\n', 'deny_command': b'hello\n'}
            assert file.read_bytes() == expected.get(case, before), case
            assert not select.select([listener], [], [], 0)[0]
        finally:
            if pid is not None:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
            os.close(tty)


with tempfile.TemporaryDirectory() as tmp, socket.socket() as sock:
    root = Path(tmp)
    sock.bind(('127.0.0.1', 0))
    sock.listen()
    (root / 'rush').mkdir()
    (root / 'other.txt').write_text('not allowed')
    (root / 'rush/config.toml').write_text(
        "provider='openai-chat'\nmodel='fixture'\napi_key_env='TEST_KEY'\n"
        f"base_url='http://127.0.0.1:{sock.getsockname()[1]}/v1'\n")
    env = dict(HOME=tmp, XDG_CONFIG_HOME=tmp, TEST_KEY='fixture-key', PATH='/usr/bin:/bin')
    for case in ('ok', 'early', 'deny', 'cancel', 'deny_write', 'deny_command', 'late', 'no_tty',
                 'key', 'sensitive', 'partial', 'replay', 'duplicate', 'extra', 'escape', 'unlisted', 'executable', 'truncated'):
        run(case, root, sock, env)
