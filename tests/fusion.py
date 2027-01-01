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
        with shell('dumb') as run:
            run()
            assert b'Running' in run(b'/bin/sleep 20 &\n')
            run(b'jobs --cancel\n')
            status(run, 0)
        direct(['-c', 'probe command'], 0, b'result:command\n')
        direct([], 0, b'result:stdin\n', b'probe stdin\n')
        program('@probe','echo ordinary')
        direct(['-c','probe hi | @x'],127)
        direct([],127,stdin=b'probe hi | @x\n')
        with shell('dumb') as run:
            run()
            assert b'ordinary' in run(b'probe hi | @probe\n')
            run(b'alias ax=@x\n')
            run(b'X=@x\n')
            for tail in (b"'@x'",b'"@x"',br'\@x',b'./@x',b'ax', b'$X', b'@@x'):
                run(b'probe hi | '+tail+b'\n')
                status(run,127)
            run(b'if true; then probe hi | @x; fi\n')
            run(b'probe $(probe hi | @x)\n')
            run(b'probe hi |\n@x\n')
        Path('@probe').unlink()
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
    # 等待下一次请求时逐条响应终端实际给出的选项。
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
        if match := re.search('确认请输入 '.encode()+rb'(yes\r?\n)', pending):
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
        first, _ = exchange(server, call('session_context', scope='last'), run)
        assert first[1:] == [dict(role='user', content=task)]
        assert all(x not in first[0]['content'] for x in (str(root), 'last_status', 'build_check'))
        context, _ = result(server, run, 'session_context', call('read_file', path=FILE))
        assert json.loads(context)['last'] == dict(command='./build_check', cwd=str(root), status=1)
        read, _ = result(server, run, 'read_file', call('replace_text', path=FILE, old='helo', new='hello'))
        assert json.loads(read) == [[1, 'helo']]
        edit, prompts = result(server, run, 'replace_text',
                               call('run_command', program='/usr/bin/wc', args=['-c'], stdin_file=FILE))
        assert edit == 'replaced' and '替换 目录='.encode() in prompts and FILE.encode() in prompts
        assert re.search(rb'yes', prompts)
        assert result(server, run, 'run_command')[0] == '6'
        assert b'accepted' in run()
        status(run, 0)
        assert Path(FILE).read_bytes() == b'hello\n' and not list(root.rglob('.rush-*'))

        os.write(run.fd, '@复验 ./build_check'.encode()+SHIFT*2+b'\n')
        _, warning = exchange(server, call('run_command', program=str(build), args=[]), run)
        assert b'yes\r\n' in warning and '任意程序'.encode() in warning
        report, _ = result(server, run, 'run_command')
        assert json.loads(report) == dict(exit=0, stdout='BUILD_OK\n', stderr='')
        assert b'accepted' in run()
        status(run, 0)

        os.write(run.fd, '@帮我进入刚才出错的模块目录'.encode()+SHIFT+b'\n')
        exchange(server, call('change_directory', path='mod_a'), run)
        registered, prompts = result(server, run, 'change_directory')
        assert 'Registered' in registered and str(module).encode() in prompts and b'yes\r\n' in prompts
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
        if sys.argv[2:] == ["agent_jobs"]:
            return agent_jobs(shell, server, cfg)
        ordinary(shell, server, cfg, slot)
        analysis_pipe(shell, server, cfg)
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
    for background, back in ((False, False), (False, True), (True, False)):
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
                    if back:
                        run(b'cd ..\n')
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
            pwd(run, root if background or back else other)

def analysis_pipe(shell, server, cfg):
    master, slave = os.openpty()
    try:
        os.write(master, b'probe hi | @check\nexit\n')
        result = subprocess.run([RUSH], stdin=slave, start_new_session=True,
                                capture_output=True, timeout=3)
        assert result.returncode == 1, result
    finally:
        os.close(master)
        os.close(slave)
    program('echo', 'echo "$@"')
    program('@x', 'exec /bin/cat')
    cfg.with_suffix('').write_text('history=file\n')
    with shell() as run:
        run()
        run(b'echo hi | @x\n')
        status(run, 0)
        os.write(run.fd, b'echo hi | @check\n')
        preview = b''
        while not re.search(rb'yes\r?\n', preview):
            preview += run(prompt=b'\n')
        run(b'no\n')
        status(run, 1)
        for keys in (b'\x1b', b'y\ny\n', b'\x1b[B\n'):
            preview = run(b'echo hi | @check\n', prompt=b'yes\r\n')
            assert b'\x1b[7mcancel' in preview and b'remember' not in preview
            os.write(run.fd, keys)
            if keys == b'\x1b[B\n':
                messages, _ = exchange(server)
                assert 'hi' in messages[-1]['content']
                assert b'accepted' in run()
                status(run, 0)
            else:
                run()
                status(run, 1)
                assert not select.select([server], [], [], 0)[0]
        run(b'/bin/true | @privatepipe\n')
        status(run, 1)
    history = Path('state/rush/history').read_bytes()
    assert b'privatepipe' not in history and b'@check' not in history
    assert b'echo hi | @x' in history, history
    cfg.with_suffix('').unlink()
    # 超过行数限制后仍持有写端，避免只验证 yes 自行收到 SIGPIPE 的情形。
    program('linger', 'printf "' + 'x\\n' * 513 + '"; exec /bin/sleep 20')
    program('broken', 'echo failure >&2; exit 9')
    program('started', ': > launched; echo hi')
    with shell('dumb') as run:
        run()
        saved = termios.tcgetattr(run.fd)
        proc = Path('/proc') / str(run.pid)
        initial = len(list((proc/'fd').iterdir()))
        for tail in (b'@check &', b'@one | @two', b'A=b @check', b'@', b'@\xff'):
            run(b'started | '+tail+b'\n')
            status(run, 2)
            assert not Path('launched').exists()
        for data in (b'', b' ', b'x\0', b'\xff', b'pass' + b'word=hidden', b'fixture-819',
                     b'sk-' + b'testsecret1234', b'KEY=' + b'sk-' + b'abcd1234',
                     b'sk-' + b'proj-abc123', b'pwd' + b'=hidden',
                     b'dbpwd' + b'=hidden', b'old pwd' + b'=hidden', b'log pwd ' + b'=hidden', b'log sk-' + b'1234567890abcdef'):
            Path('sample').write_bytes(data)
            output = run(b'/bin/cat sample | @check\n')
            assert b'fixture-819' not in output and b'hidden' not in output
            status(run, 1)
            assert b'yes\r\n' not in output and not select.select([server], [], [], 0)[0]
        for word, task in ((b'task-list', b'check'), (b'disk-0', b'check'),
                           (b'risk-high', b'ask-mode'), (b'oldpwd=/tmp', b'check')):
            os.write(run.fd, b'echo '+word+b' | @'+task+b'\n')
            messages, preview = exchange(server, run=run)
            assert re.search(rb'yes\r?\n', preview)
            content = messages[-1]['content'].encode()
            assert word in content and task in content
            assert b'accepted' in run()
            status(run, 0)
        run(b"echo hi | @check | /bin/sh -c '/bin/sleep 0.3; /bin/cat'\n", prompt=b'yes\r\n')
        run(b'no\n')
        result = run(b'probe $?\n')
        assert b'result:0\r\n' in result, result
        run(b'echo hi | @check | /usr/bin/wc -l\n', prompt=b'yes\r\n')
        run(b'no\n')
        status(run, 0)
        run(b'/usr/bin/yes | @check\n', prompt=b'yes\r\n')
        run(b'no\n')
        status(run, 1)
        run(b'linger | @check\n', prompt=b'yes\r\n')
        run(b'no\n')
        status(run, 1)
        run(b"linger | @check | /bin/sh -c '/bin/cat; exit 7'\n", prompt=b'yes\r\n')
        run(b'no\n')
        status(run, 7)
        assert not (proc/'task'/str(run.pid)/'children').read_text()
        run(b'/bin/true | @check | /usr/bin/wc -l\n')
        status(run, 0)
        run(b'probe hi | @check\n', prompt=b'yes\r\n')
        run(b'no\n')
        status(run, 1)
        assert not select.select([server], [], [], 0)[0]
        start = time.monotonic()
        timeout = run(b'probe hi | @check\n', timeout=65)
        assert b'yes\r\n' in timeout and time.monotonic() - start >= 59
        status(run, 1)
        assert not select.select([server], [], [], 0)[0]
        for data, expected, cut in [(b'a'*32768,32768,False),(b'a'*32769,32768,True),
                                     (b'x\n'*512,1024,False),(None,1024,True)]:
            Path('sample').write_bytes(data or b'')
            os.write(run.fd, (b'/bin/cat sample' if data else b'/usr/bin/yes x')+b' | @check\n')
            messages, preview = exchange(server, run=run)
            assert ('已截断' if cut else '未截断').encode() in preview
            assert len(messages[-1]['content'].split('：\n')[-1]) == expected
            assert b'accepted' in run()
            status(run, 0)
        os.write(run.fd,b'broken 2>&1 | @check more | /usr/bin/wc -l\n')
        messages,_=exchange(server, event(dict(content='reply\n'), 'stop'), run)
        assert 'failure' in messages[-1]['content']
        assert b'1\r\n' in run()
        status(run,0)
        os.write(run.fd, b'probe hi | @check | /usr/bin/head -c 1\n')
        exchange(server, event(dict(content='abcdef'), 'stop'), run)
        assert b'a' in run()
        status(run, 0)
        os.write(run.fd,b'probe hi | @check\n')
        exchange(server,call('run_command',program='started'),run)
        run()
        status(run,1)
        assert not Path('launched').exists()
        run(b'/usr/bin/yes | @check | /usr/bin/head -n 0\n')
        status(run,0)
        os.write(run.fd, b'probe hi | @check | /bin/cat\n')

        def interrupt_pipe():
            run(b'\x03')

        exchange(server, interrupt_pipe, run)
        status(run, 130)
        os.write(run.fd,b'/bin/sleep 20 | @check | /bin/cat\n')
        for _ in range(100):
            if os.tcgetpgrp(run.fd)!=run.pid:
                break
            time.sleep(.01)
        run(b'\x03')
        status(run,130)
        assert not (proc/'task'/str(run.pid)/'children').read_text()
        assert len(list((proc/'fd').iterdir()))==initial
        assert os.tcgetpgrp(run.fd)==run.pid and termios.tcgetattr(run.fd)==saved
        pwd(run, Path.cwd())
        run(b'X=parent\n')
        os.write(run.fd, b'X=child probe ok | @check > reply\n')
        exchange(server, run=run)
        run()
        assert Path('reply').read_bytes() == b'accepted'
        assert b'result:parent' in run(b'probe $X\n')
    original=cfg.read_text()
    cfg.write_text(original+'\n[permissions.auto]\ndeny=["send_results"]\n')
    with shell('dumb') as run:
        run()
        run(b'probe hi | @check\n')
        status(run,1)
    cfg.write_text(original)
    assert not select.select([server], [], [], 0)[0]


def agent_jobs(shell, server, cfg):
    Path('sub').mkdir()
    with shell('dumb') as run:
        run()
        proc = Path(f'/proc/{run.pid}')
        modes = termios.tcgetattr(run.fd)
        count = len(list((proc/'fd').iterdir()))

        def clean():
            assert b'result:ok' in run(b'probe ok\n')
            assert not (proc/'task'/str(run.pid)/'children').read_text()
            assert os.tcgetpgrp(run.fd) == run.pid and termios.tcgetattr(run.fd) == modes
            assert len(list((proc/'fd').iterdir())) == count
            assert not select.select([server], [], [], 0)[0]

        def stop():
            assert b'Stopped @agent' in run(b'\x1a')
            listing = run(b'jobs\n')
            assert b'Stopped @agent' in listing and b'/proc' not in listing and b'positive' not in listing

        def background():
            stop()
            assert b'Running @agent' in run(b'bg\n')
            return call('change_directory', path='sub')

        for allow in (False, True):
            os.write(run.fd, b'@positive &\n')
            messages, _ = exchange(server, background, run)
            assert messages[-1]['content'] == 'positive &'
            for _ in range(100):
                listing = run(b'jobs\n')
                assert b'yes ' not in listing and b'approved=' not in listing
                if b'Stopped @agent' in listing:
                    assert '前台审批'.encode() in listing
                    break
                time.sleep(.01)
            else:
                raise AssertionError(listing)
            assert b'result:ok' in run(b'probe ok\n')
            os.write(run.fd, b'fg\n')
            if allow:
                result(server, run, 'change_directory')
                assert b'accepted' in run()
                pwd(run, Path.cwd()/'sub')
                run(b'cd ..\n')
            else:
                def challenge():
                    data = b''
                    while not (match := re.search(rb'yes(?=\r?\n)', data)):
                        assert select.select([run.fd], [], [], 3)[0], data
                        data += os.read(run.fd, 4096)
                    return match[0]
                challenge()
                stop()
                os.write(run.fd, b'fg\n')
                challenge()
                run(b'\n')
                status(run, 1)
                pwd(run, Path.cwd())
            clean()

        os.write(run.fd, b'@positive\n')

        def switch():
            stop()
            run(b'bg\n')
            os.write(run.fd, b'@@models --session next\n')
            with server.accept()[0] as conn:
                conn.settimeout(3)
                assert conn.recv(8192).startswith(b'GET /v1/models ')
                conn.sendall(b'HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{"data":[{"id":"next"}]}')
            assert b'next' in run()
            assert b'@agent' not in run(b'jobs\n')
            assert b'next' in run(b'@@models --current\n')
            run(b'@@models --reset\n')
            return None

        exchange(server, switch, run)
        clean()
        for action in (b'jobs --cancel', b'bg; jobs --cancel', b'fg', b'export NEW=value'):
            os.write(run.fd, b'@positive\n')

            def cancel():
                stop()
                if action == b'fg':
                    os.write(run.fd, b'fg\n')
                    for _ in range(100):
                        if os.tcgetpgrp(run.fd) != run.pid:
                            break
                        time.sleep(.01)
                    run(b'\x03')
                    status(run, 130)
                else:
                    run(action+b'\n')
                    status(run, 0)
                return None

            exchange(server, cancel, run)
            clean()
        line = run(b'/bin/sleep 20 &\n')
        number = re.search(rb'\[(\d+)\]', line)[1]
        for line in (b'true | jobs --cancel', b'probe $(jobs --cancel)'):
            assert '只能在父会话'.encode() in run(line+b'\n')
        run(b'jobs --cancel %'+number+b'\n')
        status(run, 0)
        run(b'jobs --cancel\n')
        status(run, 1)
        run(b'jobs --cancel bad\n')
        status(run, 2)
        clean()

    worker = program('worker', '/bin/sleep 20 &\nwait')
    for interrupt in (False, True):
        with shell() as run:
            run()
            modes = termios.tcgetattr(run.fd)
            os.write(run.fd, b'@run_command'+SHIFT*2+b'\n')
            exchange(server, call('run_command', program=str(worker), args=[]), run)
            agent = os.tcgetpgrp(run.fd)

            def first_child(pid):
                path = Path(f'/proc/{pid}/task/{pid}/children')
                for _ in range(150):
                    children = path.read_text().split()
                    if children:
                        return children[0]
                    time.sleep(.01)
                raise AssertionError('child did not start')

            child = first_child(agent)
            grandchild = first_child(child)
            assert b'Stopped @agent' in run(b'\x1a')
            for pid in (child, grandchild):
                for _ in range(100):
                    if Path(f'/proc/{pid}/stat').read_text().split()[2] == 'T':
                        break
                    time.sleep(.01)
                else:
                    raise AssertionError('command still running')
            if interrupt:
                os.write(run.fd, b'fg\n')
                for _ in range(100):
                    if os.tcgetpgrp(run.fd) == agent:
                        break
                    time.sleep(.01)
                run(b'\x03')
                status(run, 130)
            else:
                run(b'bg\n')
                run(b'jobs --cancel 1\n')
                status(run, 0)
            for pid in (agent, child, grandchild):
                assert not Path(f'/proc/{pid}').exists(), pid
            assert os.tcgetpgrp(run.fd) == run.pid and termios.tcgetattr(run.fd) == modes

    with shell('dumb') as run:
        run()
        os.write(run.fd, b'@positive\n')

        def replace_config():
            stop()
            updated = cfg.with_suffix('.new')
            updated.write_text(cfg.read_text().replace('fixture', 'changed'))
            updated.chmod(0o600)
            updated.replace(cfg)
            run(b'fg\n')
            status(run, 1)
            assert b'@agent' not in run(b'jobs\n')
            assert b'changed' in run(b'@@models --current\n')
            return None

        exchange(server, replace_config, run)
        assert not select.select([server], [], [], 0)[0]
