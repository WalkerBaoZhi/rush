"""v0.9 离线融合验收，使用 editor.shell 的控制终端和 Rust Sandbox。"""
import ctypes
import json
import os
from pathlib import Path
import re
import select
import socket
import subprocess
import sys
import termios
import time

from session_context import event, install_inspector

RUSH = sys.argv[1]
DONE = event(dict(content='accepted'), 'stop')
SHIFT = b'\x1b[Z'
FILE = 'mod_a/src.txt'


def program(name, body):
    path = Path(name)
    path.write_text('#!/bin/sh\n' + body + '\n')
    path.chmod(0o700)
    return path.absolute()


def status(run, code):
    assert f'result:{code}\r\n'.encode() in run(b'probe $?\n')


def pwd(run, path):
    assert (str(path)+'\r\n').encode() in run(b'pwd\n')


def direct(args, code, stdout=b'', stdin=b''):
    p = subprocess.run([RUSH, *args], input=stdin, capture_output=True, timeout=3)
    assert (p.returncode, p.stdout) == (code, stdout), p
    assert bool(p.stderr) == (code in (2, 127)), p


def ordinary(shell, server, cfg, slot):
    libc = ctypes.CDLL(None)
    fd = libc.inotify_init1(os.O_CLOEXEC | os.O_NONBLOCK)
    assert fd >= 0
    try:
        for path in (cfg, slot):
            assert libc.inotify_add_watch(fd, os.fsencode(path), 0x21) >= 0
        program('sudo', r"""printf '%s\0' "$@" > args""")
        direct(['sudo', 'apt', 'update'], 0)
        assert Path('args').read_bytes() == b'apt\0update\0'
        direct(['--', '修一下'], 127)
        direct(['gti', 'status'], 127)
        direct(['中文'], 2)
        request = '帮我添加清华的软件源'
        direct(['-c', request], 127)
        direct([], 127, stdin=(request+'\n').encode())
        program('修一下', 'echo local')
        direct(['修一下'], 0, b'local\n')
        Path('修一下').unlink()
        direct(['-c', 'true | | false'], 2)
        direct(['/bin/false'], 1)
        direct(['-c', 'probe command'], 0, b'result:command\n')
        direct([], 0, b'result:stdin\n', b'probe stdin\n')
        install_inspector(Path.cwd(), strict=True)
        with shell() as run:
            run()
            assert b'isolated' in run(b'inspect_state\n')
            run((request+'\n').encode())
            status(run, 127)
            run(b'gti status\n')
            status(run, 127)
            run(b'false\n')
            status(run, 1)
        assert not select.select([server, fd], [], [], 0)[0]
    finally:
        os.close(fd)


def call(name, **args):
    tool = dict(index=0, id=name, type='function',
                function=dict(name=name, arguments=json.dumps(args)))
    return event(dict(tool_calls=[tool]), 'tool_calls')


def exchange(server, reply=DONE, run=None):
    # 等待下一次请求时逐条响应终端实际给出的挑战码。
    output = b''
    pending = b''
    end = time.monotonic() + 4
    while run:
        ready = select.select([server, run.fd], [], [], max(0, end-time.monotonic()))[0]
        assert ready, output
        if server in ready:
            break
        chunk = os.read(run.fd, 8192)
        output += chunk
        pending += chunk
        if match := re.search('确认请输入 '.encode()+rb'(yes \d+ [a-f0-9]{8}\r?\n)', pending):
            if '替换 目录='.encode() in pending:
                assert Path(FILE).read_bytes() == b'helo\n'
            os.write(run.fd, match[1].replace(b'\r', b''))
            pending = b''
    with server.accept()[0] as conn, conn.makefile('rb') as stream:
        conn.settimeout(3)
        assert stream.readline().startswith(b'POST ')
        headers = dict(line.lower().split(b': ', 1) for line in iter(stream.readline, b'\r\n'))
        raw = stream.read(int(headers[b'content-length']))
        assert b'fixture-819' not in raw
        if callable(reply):
            reply = reply()
        if reply:
            conn.sendall(reply)
        return json.loads(raw)['messages'], output


def result(server, run, name, reply=DONE):
    messages, output = exchange(server, reply, run)
    last = messages[-1]
    assert last['role'] == 'tool' and last['tool_call_id'] == name, last
    return last['content'], output


def project(shell, server):
    root = Path.cwd()
    module = root / 'mod_a'
    module.mkdir()
    Path(FILE).write_bytes(b'helo\n')
    build = program('build_check', """
if printf 'hello\\n' | /usr/bin/cmp -s - mod_a/src.txt; then
    echo BUILD_OK
else
    echo BUILD_ERROR >&2
    exit 1
fi""")
    with shell() as run:
        run()
        assert b'BUILD_ERROR' in run(b'./build_check\n')
        task = '修一下 ./mod_a/src.txt'
        os.write(run.fd, ('@'+task).encode()+SHIFT+b'\n')
        first, _ = exchange(server, call('session_context'), run)
        assert first[1:] == [dict(role='user', content=task)]
        assert all(x not in first[0]['content'] for x in (str(root), 'last_status', 'build_check'))
        context, _ = result(server, run, 'session_context', call('read_file', path=FILE))
        assert json.loads(context) == dict(cwd=str(root), last_status=1, recent_commands=[
            dict(command='./build_check', cwd=str(root), status=1)])
        read, _ = result(server, run, 'read_file', call('replace_text', path=FILE, old='helo', new='hello'))
        assert json.loads(read) == [[1, 'helo']]
        edit, prompts = result(server, run, 'replace_text',
                               call('run_command', program='/usr/bin/wc', args=['-c'], stdin_file=FILE))
        assert edit == 'replaced' and '替换 目录='.encode() in prompts and FILE.encode() in prompts
        assert re.search(rb'yes \d+ [a-f0-9]{8}', prompts)
        assert result(server, run, 'run_command')[0] == '6'
        assert b'accepted' in run()
        status(run, 0)
        assert Path(FILE).read_bytes() == b'hello\n' and not list(root.rglob('.rush-*'))

        os.write(run.fd, '@复验 ./build_check'.encode()+SHIFT*2+b'\n')
        _, warning = exchange(server, call('run_command', program=str(build), args=[]), run)
        assert b'yes 0 ' in warning and '任意程序'.encode() in warning
        report, _ = result(server, run, 'run_command')
        assert json.loads(report) == dict(exit=0, stdout='BUILD_OK\n', stderr='')
        assert b'accepted' in run()
        status(run, 0)

        os.write(run.fd, '@帮我进入刚才出错的模块目录'.encode()+SHIFT+b'\n')
        exchange(server, call('change_directory', path='mod_a'), run)
        registered, prompts = result(server, run, 'change_directory')
        assert 'Registered' in registered and str(module).encode() in prompts and b'yes ' in prompts
        assert b'accepted' in run()
        pwd(run, module)
        assert (str(root)+'\r\n').encode() in run(b'cd -\n')
        pwd(run, root)
        assert b'isolated' in run(b'inspect_state\n')


def check_fusion(shell, cfg):
    os.environ.update(XDG_CONFIG_HOME=str(cfg.parent.parent), XDG_STATE_HOME=str(Path.cwd()/'state'))
    cfg.parent.chmod(0o700)
    version = '1'*32
    slot = cfg.parent / f'credential-chosen-{version}'
    slot.write_text('fixture-819')
    slot.chmod(0o600)
    with socket.socket() as server:
        server.bind(('127.0.0.1', 0))
        server.listen()
        server.settimeout(4)
        cfg.write_text(f'''version=2
[agent]
provider="chosen"
model="fixture"
[providers.chosen]
protocol="openai-chat"
base_url="http://127.0.0.1:{server.getsockname()[1]}/v1"
credential="file:{version}"
''')
        cfg.chmod(0o600)
        ordinary(shell, server, cfg, slot)
        project(shell, server)
        recovery(shell, server, cfg)
        suspended(shell, server, cfg)
        assert not select.select([server], [], [], 0)[0]


def recovery(shell, server, cfg):
    for args in [['帮我添加清华的软件源'], ['-a', '检查状态']]:
        p = subprocess.Popen([RUSH, *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            messages, _ = exchange(server)
            assert messages[-1] == dict(role='user', content=args[-1])
            out, err = p.communicate(timeout=3)
            assert p.returncode == 0 and out.strip() == b'accepted' and b'fixture' in err, (out, err)
            assert not select.select([server], [], [], 0)[0]
        finally:
            p.kill()
            p.wait()
    with shell() as run:
        run()
        saved = termios.tcgetattr(run.fd)
        for keys, label in zip([b'@', SHIFT, SHIFT, SHIFT], [b'AUTO', b'ASK', b'FULL', b'AUTO']):
            assert label+b' MODE' in run(keys, b'\x1b[7C')
        os.write(run.fd, b'cancel\n')

        def interrupt():
            assert b'SHELL MODE' in run(b'\x03')
            assert os.tcgetpgrp(run.fd) == run.pid
            assert termios.tcgetattr(run.fd) == saved

        exchange(server, interrupt)
        status(run, 130)
        status(run, 0)
    backup = cfg.rename(cfg.with_suffix('.saved'))
    try:
        p = subprocess.run([RUSH, '-a', '检查状态'], capture_output=True, timeout=3)
        assert p.returncode == 1 and b'config.toml' in p.stderr and '请提供普通文件'.encode() in p.stderr, p
        direct(['probe', 'ok'], 0, b'result:ok\n')
        with shell() as run:
            run()
            run('@检查状态\n'.encode())
            status(run, 1)
            status(run, 0)
    finally:
        backup.rename(cfg)


def suspended(shell, server, cfg):
    root = Path.cwd()
    other = root / 'other'
    other.mkdir()
    with cfg.open('a') as f:
        f.write(f'''
[permissions.auto]
workspace="{root}"
endpoint="http://127.0.0.1:{server.getsockname()[1]}/v1"
model="fixture"
allow=["change_directory"]
send_results=["change_directory"]
fallback="deny"
''')
    for background in (False, True):
        with shell('dumb') as run:
            run()
            os.write(run.fd, '@进入 mod_a\n'.encode())
            exchange(server, call('change_directory', path='mod_a'))

            def finish():
                # 在已登记切换、最终响应尚未返回时停止任务。
                assert b'Stopped' in run(b'\x1a')
                if background:
                    run(b'bg\n')
                else:
                    run(b'cd other\n')
                    os.write(run.fd, b'fg\n')
                return DONE

            messages, _ = exchange(server, finish)
            assert 'Registered' in messages[-1]['content']
            if background:
                data = b''
                while b'accepted' not in data:
                    assert select.select([run.fd], [], [], 3)[0], data
                    data += os.read(run.fd, 4096)
                for _ in range(100):
                    if b'Done' in run(b'jobs\n'):
                        break
                    time.sleep(0.01)
                else:
                    raise AssertionError('background job did not finish')
            else:
                output = run()
                assert b'accepted' in output and '过期'.encode() in output
                status(run, 0)
            pwd(run, root if background else other)
