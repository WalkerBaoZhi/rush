"""D18–D21. The Rust Sandbox supplies a private HOME, PATH and outer timeout."""
from session_config import accept_local
import json
import os
from pathlib import Path
import re
import select
import socket
import subprocess
import sys
import termios


def check_offline_acceptance(shell, cfg, history):
    values = (b'fixture-alpha-81', b'fixture-beta-72')
    version = 'a'*32
    slot = cfg.parent / f'credential-alpha-{version}'
    slot.touch(mode=0o600)
    slot.write_bytes(values[0])
    os.utime(slot, (1, 1))
    cfg.touch(mode=0o600)
    with socket.socket() as a, socket.socket() as b:
        endpoints = (a, b)
        urls = []
        for listener in endpoints:
            listener.bind(('127.0.0.1', 0))
            listener.listen()
            listener.settimeout(2)
            urls.append(f'http://127.0.0.1:{listener.getsockname()[1]}')
        base = f'''version=2
[agent]
provider="alpha"
model="demo"
[providers.alpha]
protocol="openai-chat"
base_url="{urls[0]}"
credential="file:{version}"
[providers.beta]
protocol="openai-chat"
base_url="{urls[1]}"
api_key_env="D18_B"
'''
        cfg.write_text(base)
        requests = []

        def clean(data):
            assert all(value not in data for value in values)
            return data.decode()

        def idle():
            # No acceptor runs in the background. Even a closed connection queues.
            assert not select.select(endpoints, [], [], 0)[0]

        def receive(index=0, chat=False):
            listener = endpoints[index]
            conn, _ = accept_local(run, listener)
            conn.settimeout(2)
            with conn.makefile('rb') as stream:
                path = b'POST /chat/completions' if chat else b'GET /models'
                assert stream.readline().startswith(path+b' HTTP/')
                headers = dict(line.split(b': ', 1) for line in iter(stream.readline, b'\r\n'))
                assert headers[b'authorization'] == b' '.join((b'Bearer', values[index]))+b'\r\n'
                if chat:
                    body = stream.read(int(headers[b'content-length']))
                    assert json.loads(clean(body))['model'] == 'demo'
            requests.append((index, chat))
            children = Path(f'/proc/{run.pid}/task/{run.pid}/children').read_text().split()
            assert children
            for pid in children:
                clean(Path(f'/proc/{pid}/cmdline').read_bytes())
            return conn

        def reply(index=0, chat=False, code=200):
            body = json.dumps({'data': [{'id': 'demo'}, {'id': f'only-{index}'}]}).encode()
            if chat:
                body = b'data: {"choices":[{"index":0,"delta":{"content":"OK"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n'
            if code != 200:
                body = values[0]
            with receive(index, chat) as conn:
                conn.sendall(f'HTTP/1.1 {code} Test\r\nLocation: {urls[1]}/trap\r\n'
                             f'Connection: close\r\nContent-Type: text/event-stream\r\n'
                             f'Content-Length: {len(body)}\r\n\r\n'.encode()+body)

        def signal_state():
            return [line for line in Path(f'/proc/{run.pid}/status').read_text().splitlines()
                    if line.startswith(('SigIgn:', 'SigCgt:'))]

        def status(n):
            assert os.tcgetpgrp(run.fd) == run.pid and termios.tcgetattr(run.fd) == modes
            data = clean(run(b'probe $?\n'))
            assert f'result:{n}\r\n' in data, data
            idle()

        def command(line, stop=b'rush> '):
            if term == 'xterm':
                for i, byte in enumerate(line, 7):
                    run(bytes([byte]), f'\x1b[{i}C'.encode())
                line = b''
            return clean(run(line+b'\n', stop))

        sudo = Path('sudo')
        sudo.write_text('#!/bin/sh\n/bin/echo "$@"\n')
        sudo.chmod(0o700)
        script = Path('fixture.sh')
        script.write_text('#!/bin/sh\n/bin/echo @@doctor\n')
        script.chmod(0o700)
        for args, stdin in [(['-c', '@@doctor'], b''), ([], b'@task\n@@models\n'),
                            (['./fixture.sh'], b'')]:
            result = subprocess.run([sys.argv[1], *args], input=stdin, capture_output=True,
                                    timeout=3, env=dict(os.environ, XDG_CONFIG_HOME=str(cfg.parent.parent)))
            assert result.returncode == (0 if args == ['./fixture.sh'] else 127)
            clean(result.stdout+result.stderr)
        for term in ('dumb', 'xterm'):
            with shell(term) as run:
                run()
                modes = termios.tcgetattr(run.fd)
                for line, code in [(b'/bin/echo ok | /bin/cat >out', 0), (b'/bin/false', 1),
                                   (b'mispelled', 127), (b'sudo apt update', 0),
                                   (b'@@bad', 2), (b'@@status extra', 2)]:
                    data = command(line)
                    if line.startswith(b'sudo'):
                        assert 'apt update\r\n' in data
                    status(code)
                assert Path('out').read_bytes() == b'ok\n'
                for suffix in (b'@task', b'@@doctor'):
                    run(b'probe "first\n', b'\r\n> ')
                    assert b'first\r\n'+suffix in run(suffix+b'"\n')
                    status(0)
                for args in ('help', 'status', 'models --current', 'models --recent',
                             'models --capabilities', 'permissions show', 'settings show'):
                    data = command(b'@@'+args.encode())
                    if args.endswith('capabilities'):
                        assert data.count('未知') == 6
                    status(0)
                if term == 'dumb':
                    for line in (b'@@', b'@@providers'):
                        command(line)
                        status(0)
                for key, code in [(b'\x1b', 0), (b'\x03', 130)]:
                    if term == 'xterm':
                        for line in (b'@@', b'@@providers', b'@@permissions', b'@@settings'):
                            command(line, b'Esc')
                            if line == b'@@':
                                for char in '当前':
                                    data = clean(run(char.encode(), b'Esc'))
                                assert '@@models --current' in data
                                for columns in (20, 96):
                                    termios.tcsetwinsize(run.fd, (12, columns))
                                    frame = clean(run(prompt=b'Esc'))
                                    assert '当前' in frame and '\ufffd' not in frame
                                assert '@@models --current' in frame
                            clean(run(key))
                            status(code)
                    for line in (b'@@settings set theme plain', b'@@permissions mode full'):
                        command(line, b'[] > ' if b'permissions' in line else b'[yes/N] > ')
                        clean(run(key))
                        status(code)
                if term == 'xterm':
                    for i, byte in enumerate(b'@@st', 7):
                        run(bytes([byte]), f'\x1b[{i}C'.encode())
                    assert b'@@status' in run(b'\t', b'\x1b[14C')
                    run(b'\x03')
                assert cfg.read_text() == base
                assert slot.stat().st_atime_ns == 10**9
                idle()
        assert not requests
        for term in ('dumb', 'xterm'):
            with shell(term) as run:
                run()
                modes = termios.tcgetattr(run.fd)
                dispositions = signal_state()
                for key, code in [(b'\x1b', 0), (b'\x03', 130)]:
                    command(b'@@connect alpha', b'Esc' if term == 'xterm' else b'] > ')
                    if term == 'xterm':
                        for char in '会话临时':
                            clean(run(char.encode(), b'Esc'))
                        run(b'\n', b' > ')
                    else:
                        run(b'5\n', b' > ')
                    assert not termios.tcgetattr(run.fd)[3] & termios.ECHO
                    clean(run(values[0]+key))
                    status(code)
                    for cmd in (b'@@models', b'@@doctor', b'@@doctor --full'):
                        os.write(run.fd, cmd+b'\n')
                        chat = cmd.endswith(b'full')
                        if chat:
                            reply()
                            clean(run(prompt=b'[yes/N] > '))
                            os.write(run.fd, b'yes\n')
                        with receive(chat=chat) as pending:
                            termios.tcsetwinsize(run.fd, (24, 91 + len(cmd) + code))
                            os.write(run.fd, b"\x1b[A")
                            assert not select.select([pending], [], [], 0.16)[0], cmd
                            clean(run(key))
                            status(code)
                            assert signal_state() == dispositions
                    if term == 'xterm':
                        os.write(run.fd, b'@@models\n')
                        reply()
                        clean(run(prompt=b'Esc'))
                        clean(run(key))
                        status(code)
                        os.write(run.fd, b'@@models --session demo\n')
                        reply()
                        clean(run())
                        status(0)
                        command(b'@@models --recent', b'Esc')
                        clean(run(key))
                        status(code)
                for http in (301, 302, 401, 403):
                    os.write(run.fd, b'@@doctor\n')
                    reply(code=http)
                    clean(run())
                    status(1)
                    assert cfg.read_text() == base
                for bad in ('[', 'unknown=true\n'+base, None, 'link'):
                    saved = cfg.with_suffix('.saved')
                    cfg.rename(saved)
                    if bad == 'link':
                        cfg.symlink_to(saved)
                    else:
                        cfg.write_text(bad or base)
                        cfg.chmod(0o600 if bad else 0o666)
                    clean(run(b'@@doctor\n'))
                    status(1)
                    cfg.unlink()
                    saved.rename(cfg)
                    assert cfg.read_text() == base
                command(b'@@settings set theme plain', b'[yes/N] > ')
                staged = cfg.with_suffix('.new')
                staged.write_text(base+'# concurrent\n')
                staged.chmod(0o600)
                staged.replace(cfg)
                clean(run(b'yes\n'))
                status(1)
                assert cfg.read_text() == base+'# concurrent\n'
                cfg.write_text(base)
                clean(run(b'/usr/bin/printenv\n'))
                status(0)
                os.write(run.fd, b'@@doctor\n')
                reply()
                clean(run())
                status(0)
        assert slot.stat().st_atime_ns != 10**9
        interrupted = [(0, False)]*3 + [(0, True)]
        faults_and_recovery = [(0, False)]*5
        assert requests == (interrupted*2 + faults_and_recovery
                            + (interrupted + [(0, False)]*2)*2 + faults_and_recovery)

        rules = f'''[permissions]
mode="auto"
[permissions.auto]
workspace="{Path.cwd()}"
endpoint="{urls[0]}"
model="demo"
allow=["replace_text"]
[permissions.auto.reviewer]
model="judge"
endpoint="{urls[1]}"
policy="check"
actions=["run_command"]
'''
        cfg.write_text(base+rules)
        os.environ['D18_B'] = values[1].decode()
        term = 'dumb'
        with shell(term) as run:
            run()
            modes = termios.tcgetattr(run.fd)
            os.write(run.fd, b'@@doctor --full\n')
            reply()
            clean(run(prompt=b'[yes/N] > '))
            os.write(run.fd, b'yes\n')
            reply(chat=True)
            clean(run())
            status(0)
            caps = b'@@models --capabilities'
            assert command(caps).count('已验证') == 2
            os.write(run.fd, b'@@models\n')
            reply()
            assert 'only-0' in clean(run())
            status(0)
            for choice in (b'cancel', b'ask', b'yes'):
                os.write(run.fd, b'@@models --session beta/demo\n')
                reply(1)
                data = b''
                while not (match := re.search(rb'yes 0 [a-f0-9]{8}', data)):
                    assert select.select([run.fd], [], [], 2)[0]
                    data += os.read(run.fd, 4096)
                assert '信任并记住' in clean(data)
                answer = choice if choice == b'cancel' else match.group().replace(b'yes', choice)
                clean(run(answer+b'\n'))
                status(int(choice == b'cancel'))
                if choice == b'cancel':
                    assert 'alpha' in command(b'@@models --current')
                    continue
                info = command(b'@@models --current')
                assert 'beta' in info and ('仅人工审批' in info) == (choice == b'ask')
                assert command(caps).count('未知') == 6
                os.write(run.fd, b'@@models\n')
                reply(1)
                listing = clean(run())
                assert 'only-1' in listing and 'only-0' not in listing
                status(0)
                command(b'@@models --reset')
                assert command(caps).count('已验证') == 2
            trusted = cfg.read_text()
            for changed in (trusted.replace(version, 'c'*32), trusted.replace('base_url = "'+urls[0], 'base_url = "'+urls[0]+'/v2')):
                cfg.write_text(trusted)
                os.write(run.fd, b'@@doctor --full\n')
                reply()
                clean(run(prompt=b'[yes/N] > '))
                os.write(run.fd, b'yes\n')
                reply(chat=True)
                clean(run())
                status(0)
                assert command(caps).count('已验证') == 2
                assert changed != trusted
                cfg.write_text(changed)
                assert command(caps).count('未知') == 6
                assert '仅人工审批' in command(b'@@models --current')
                idle()
            cfg.write_text((base+rules).replace('model="judge"', 'model="demo"'))
            os.write(run.fd, b'@@models --session beta/demo\n')
            reply(1)
            data = b''
            while not re.search(rb'yes 0 [a-f0-9]{8}', data):
                assert select.select([run.fd], [], [], 2)[0], data
                data += os.read(run.fd, 4096)
            assert '信任并记住' in clean(data)
            clean(run(b'cancel\n'))
            status(1)
            clean(history.read_bytes())

        cfg.write_text(base)
        with shell(term) as run:
            run()
            modes = termios.tcgetattr(run.fd)
            command(b'@@connect alpha', b'] > ')
            run(b'5\n', b' > ')
            clean(run(values[0]+b'\n', b'] > '))
            os.write(run.fd, b'yes\n')
            reply()
            clean(run(prompt=b'] > '))
            clean(run(b'yes\n'))
            status(0)
            assert 'session:' in clean(cfg.read_bytes())
            for index, line in [(0, b'@@doctor'), (1, b'@@models --session beta/demo'),
                                (1, b'@@doctor'), (0, b'@@doctor')]:
                os.write(run.fd, line+b'\n')
                reply(index)
                clean(run())
                status(0)
                if index and line == b'@@doctor':
                    command(b'@@models --reset')
            assert values[0] not in run(b'/usr/bin/printenv\n')
            status(0)
            command(b'@@models --recent')
            command(caps)
            clean(history.read_bytes())
