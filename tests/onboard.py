"""D6 uses only a loopback listener and disposable XDG roots."""
from session_config import accept_local
import json
import os
from pathlib import Path
import pty
import re
import select
import socket
import subprocess
import sys
import termios
import tomllib


def check_onboard(shell, history):
    for var in ('DBUS_SESSION_BUS_ADDRESS', 'DISPLAY', 'WAYLAND_DISPLAY'):
        os.environ.pop(var, None)
    key = b'd6-hidden-fixture'
    os.environ['D6_ENV'] = 'fixture-env'
    root = Path.cwd() / 'first'
    cfg = root / 'rush/config.toml'
    master, slave = pty.openpty()
    try:
        with subprocess.Popen([sys.argv[1]], stdin=slave, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, start_new_session=True,
                              env=dict(os.environ, XDG_CONFIG_HOME=str(root))) as p:
            os.write(master, b'@@onboard\n@@providers remove local\n@@connect\n@@logout local\nexit\n')
            try:
                _, err = p.communicate(timeout=3)
            finally:
                p.kill()
            assert p.returncode == 1 and err.count('前台控制终端'.encode()) == 4
    finally:
        os.close(slave)
        os.close(master)

    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        sock.listen()
        sock.settimeout(2)
        url = f'http://127.0.0.1:{sock.getsockname()[1]}'
        prompt = b'] > '

        def status(code):
            assert f'result:{code}\r\n'.encode() in run(b'probe $?\n')
            assert termios.tcgetattr(run.fd) == saved

        def begin(method=6, edit=False, name=b'local', endpoint=url, command=b'@@onboard'):
            menu = b'Esc' if enhanced else prompt
            if command is not None:
                assert b'DeepSeek' in run(command+b'\n', menu)

            def pick(n, stop):
                if not enhanced:
                    return run(f'{n}\n'.encode(), stop)
                for _ in range(n - 1):
                    run(b'\x1b[B', menu)
                return run(b'\n', stop)

            pick(3 if edit else 2, prompt)
            if not edit:
                run(name+b'\n', prompt)
            run(endpoint.encode()+b'\n', menu)
            if method == 2:
                assert '密钥环不可用'.encode() in pick(2, menu)
                method = 5
            if method in (4, 5):
                pick(method, b' > ')
                assert not termios.tcgetattr(run.fd)[3] & termios.ECHO
                result = run(key+b'\n', prompt)
            elif method == 1:
                pick(1, prompt)
                result = run(b'D6_ENV\n', prompt)
            else:
                result = pick(method, prompt)
            assert key not in result and endpoint.encode()+b'/models' in result, result
            assert not select.select([sock], [], [], 0)[0]

        def request(auth=None, code=200, body=b'{"data":[{"id":"first"},{"id":"chosen"}]}',
                    chat=False, command=b'yes\n', path=b''):
            os.write(run.fd, command)
            with accept_local(run, sock)[0] as conn, conn.makefile('rb') as stream:
                conn.settimeout(2)
                method = b'POST /chat/completions' if chat else b'GET '+path+b'/models'
                assert stream.readline().startswith(method+b' ')
                headers = dict(line.split(b': ', 1) for line in iter(stream.readline, b'\r\n'))
                assert headers.get(b'authorization') == (b' '.join([b'Bearer', auth]) + b'\r\n' if auth else None)
                child = os.tcgetpgrp(run.fd)
                assert child != run.pid
                for pid in (child, run.pid):
                    proc = Path(f'/proc/{pid}')
                    for field in ('cmdline', 'environ'):
                        assert key not in (proc/field).read_bytes()
                    assert not any('credential-' in os.readlink(f) for f in (proc/'fd').iterdir())
                if chat:
                    assert json.loads(stream.read(int(headers[b'content-length'])))['model'] == 'chosen'
                    conn.sendall(b'HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n'
                                 b'data: {"choices":[{"index":0,"delta":{"content":"d6-ok"},"finish_reason":"stop"}]}\n\n'
                                 b'data: [DONE]\n\n')
                elif code:
                    conn.sendall(f'HTTP/1.1 {code} Test\r\nContent-Length: {len(body)}\r\n\r\n'.encode()+body)
                else:
                    assert '超时'.encode() in run(timeout=8)

        def select_model():
            data = run(prompt=b'Esc' if enhanced else prompt)
            assert b'chosen' in data and key not in data, data
            result = run(b'chos\n' if enhanced else b'2\n', prompt)
            assert b'openai-chat' in result and key not in result

        for enhanced in (False, True):
            for method, auth in [(6, None), (1, b'fixture-env'), (4, key), (2, key)]:
                root = Path.cwd() / f'd6-{enhanced}-{method}'
                cfg = root / 'rush/config.toml'
                with shell('xterm' if enhanced else 'dumb', root) as run:
                    run()
                    saved = termios.tcgetattr(run.fd)
                    assert b'@@onboard' in run(b'@@status\n')
                    run(b'@@onboard extra\n')
                    status(2)
                    begin(method)
                    assert not root.exists()
                    request(auth)
                    select_model()
                    assert not root.exists()
                    assert key not in run(b'yes\n')
                    status(0)
                    assert cfg.stat().st_mode & 0o777 == 0o600
                    assert cfg.parent.stat().st_mode & 0o777 == 0o700
                    assert key not in cfg.read_bytes()
                    data = tomllib.loads(cfg.read_text())
                    assert data['version'] == 2 and data['agent']['model'] == 'chosen'
                    assert data["permissions"]["mode"] == "auto"
                    files = list(cfg.parent.glob('credential-*'))
                    assert len(files) == int(method == 4)
                    if files:
                        assert files[0].stat().st_mode & 0o777 == 0o600 and files[0].read_bytes() == key
                    for cmd in (b'@@status\n', b'@@models --current\n'):
                        assert b'chosen' in run(cmd)
                    if enhanced:
                        assert b'AUTO MODE - chosen' in run(b'@x\x7f\x7f\n')
                    request(auth, chat=True, command=b'@hello\n')
                    output = run()
                    assert key not in output and b'd6-ok' in output
                    if method == 2:
                        begin(7, edit=True)
                        request(key)
                        select_model()
                        run(b'yes\n')
                        status(0)
                        cfg.write_text(cfg.read_text() + f'\n[providers.second]\nprotocol="openai-chat"\nbase_url="{url}"\n')
                        request(command=b'@@providers use second first\n')
                        run()
                        status(0)
                        # 外部重写配置后，不再向原实例交付失效的会话临时凭据。
                        denied = run(b'@@provider use local chosen\n')
                        assert key not in denied and not select.select([sock], [], [], 0)[0]
                        status(1)
                        request(command=b'@@providers use second chosen\n')
                        run()
                        status(0)
                        old = cfg.read_bytes()
                        run(b'@@providers remove local\n', prompt)
                        run(b'yes\n')
                        status(0)
                        cfg.write_bytes(old)
                        assert key not in run(b'@@providers use local first\n')
                        status(1)
                        assert not select.select([sock], [], [], 0)[0]
                    if method == 4:
                        begin(edit=True)
                        request()
                        select_model()
                        run(b'yes\n')
                        status(0)
                        assert not files[0].exists()

        for enhanced in (False, True):
            root = Path.cwd() / f'd11-{enhanced}'
            cfg = root / 'rush/config.toml'
            menu = b'Esc' if enhanced else prompt

            def choose(query, number, stop):
                if not enhanced:
                    return run(f'{number}\n'.encode(), stop)
                for ch in query:
                    run(ch.encode(), menu)
                return run(b'\n', stop)
            with shell('xterm' if enhanced else 'dumb', root) as run:
                run()
                saved = termios.tcgetattr(run.fd)
                for cmd in (b'@@login missing', b'@@logout', b'@@connect missing'):
                    run(cmd+b'\n')
                    status(1)
                for cmd in (b'@@connect --help', b'@@login x y', b'@@logout $HOME',
                            b'@@disconnect a/b', b'@@connect x > unexpected'):
                    run(cmd+b'\n')
                    status(2)
                assert not root.exists() and not Path('unexpected').exists()
                begin(4, command=b'@@login')
                request(key)
                select_model()
                assert key not in run(b'yes\n')
                status(0)
                original = cfg.read_bytes()
                file, = cfg.parent.glob('credential-*')
                assert file.read_bytes() == key and key not in original
                request(key, chat=True, command=b'@hello\n')
                assert b'd6-ok' in run()
                assert run(b'@@models --capabilities\n').count('已验证'.encode()) == 2
                ref = tomllib.loads(original.decode())['providers']['local']['credential']
                cfg.write_bytes(original.replace(ref.encode(), b'file:'+b'7'*32))
                assert run(b'@@model --capabilities\n').count('未知'.encode()) == 6
                assert '暂无'.encode() in run(b'@@models --recent\n')
                cfg.write_bytes(original)
                assert run(b'@@model --capabilities\n').count('未知'.encode()) == 6
                unavailable = original.replace(b'file:', b'keyring:')
                ref = tomllib.loads(unavailable.decode())['providers']['local']['credential']
                assert ref.startswith('keyring:')
                cfg.write_bytes(unavailable)
                run(b'@@disconnect local\n', prompt)
                diagnostic = run(b'yes\n')
                status(1)
                assert cfg.read_bytes() == unavailable
                assert '密钥环不可用'.encode() in diagnostic, diagnostic.decode()
                run(b'@@models\n')
                status(1)
                assert not select.select([sock], [], [], 0)[0]
                cfg.write_bytes(original)
                for cancel in (b'no\n', b'bad\n', b'\x1b', b'\x04', b'\x03'):
                    assert key not in run(b'@@disconnect\n', prompt)
                    run(cancel)
                    status(130 if cancel == b'\x03' else 0)
                    assert file.exists() and cfg.read_bytes() == original
                run(b'@@logout local\n', prompt)
                cfg.write_bytes(original+b'\n')
                run(b'yes\n')
                status(1)
                assert file.exists()
                request(key, command=b'@@models --session first\n')
                run()
                assert b'first' in run(b'@@models --current\n')
                run(b'@@logout local\n', prompt)
                run(b'yes\n')
                status(0)
                assert not file.exists() and cfg.read_bytes() == original+b'\n'
                assert "暂无".encode() in run(b"@@model --recent\n")
                assert b'chosen' in run(b'@@models --current\n')
                run(b'@@models\n')
                status(1)
                assert not select.select([sock], [], [], 0)[0]
                run(b'@@connect local\n', menu)
                choose('会话临时', 5, b' > ')
                assert not termios.tcgetattr(run.fd)[3] & termios.ECHO
                assert key not in run(key+b'\n', prompt)
                request(key)
                run(prompt=prompt)
                assert key not in run(b'yes\n')
                status(0)
                request(key, command=b'@@models --session first\n')
                run()
                request(key, command=b'@@doctor\n')
                info = run()
                assert key not in info and '会话临时覆盖'.encode() in info
                status(0)
                run(b'@@disconnect local\n', prompt)
                run(b'yes\n')
                run(b'@@models\n')
                status(1)
                assert not select.select([sock], [], [], 0)[0]
                run(b'@@connect\n', menu)
                run(b'\x1b')
                status(0)

                before = cfg.read_bytes()
                run(b'@@connect\n', menu)
                choose('新建', 1, menu)
                choose('自定义', 2, prompt)
                assert '实例已存在'.encode() in run(b'local\n')
                status(1)
                assert cfg.read_bytes() == before
                assert not select.select([sock], [], [], 0)[0]

                run(b'@@connect\n', menu)
                assert b'DeepSeek' in choose('新建', 1, menu)
                begin(name=b'second', command=None)
                request()
                select_model()
                run(b'yes\n')
                status(0)
                data = tomllib.loads(cfg.read_text())
                assert data['agent'] == dict(provider='second', model='chosen')
                local = tomllib.loads(before.decode())['providers']['local']
                assert data['providers']['local'] == local

                run(b'@@connect\n', menu)
                choose('更新', 2, menu)
                choose('second', 2, menu)
                choose('环境变量', 1, prompt)
                run(b'D6_ENV\n', prompt)
                request(b'fixture-env', body=b'{"data":[{"id":"first"},{"id":"replacement"}]}')
                assert '原默认模型不在列表中'.encode() in run(prompt=menu)
                choose('replacement', 2, prompt)
                run(b'yes\n')
                status(0)
                data = tomllib.loads(cfg.read_text())
                assert data['agent'] == dict(provider='second', model='replacement')
                assert data['providers']['second']['api_key_env'] == 'D6_ENV'
                assert data['providers']['local'] == local

                run(b'@@disconnect\n', menu)
                choose('second', 2, prompt)
                run(b'yes\n')
                status(0)
                disconnected = tomllib.loads(cfg.read_text())
                del data['providers']['second']['api_key_env']
                assert disconnected == data
                assert not select.select([sock], [], [], 0)[0]

        enhanced = False
        with shell('dumb', root) as run:
            run()
            saved = termios.tcgetattr(run.fd)
            legacy = f'provider="openai-chat"\nmodel="chosen"\nbase_url="{url}"\napi_key_env="D6_ENV"\n'
            cfg.write_text(legacy.replace(url, 'https://example.invalid'))
            assert b'@@providers remove' in run(b'@@logout\n')
            status(1)
            cfg.write_text(legacy)
            run(b'@@disconnect\n', prompt)
            run(b'yes\n')
            status(0)
            backup, = cfg.parent.glob('*.bak')
            assert backup.read_text() == legacy and backup.stat().st_mode & 0o777 == 0o600
            assert 'D6_ENV' not in cfg.read_text()
            stamp = cfg.stat().st_ino
            run(b'@@disconnect\n')
            status(0)
            assert cfg.stat().st_ino == stamp
            cfg.write_text(cfg.read_text()+f'\n[providers.spare]\nprotocol="openai-chat"\nbase_url="{url}"\n')
            request(command=b'@@models --session first\n')
            run()
            run(b'@@connect\n', prompt)
            run(b'2\n', prompt)
            run(b'2\n', prompt)
            run(b'1\n', prompt)
            run(b'D6_ENV\n', prompt)
            request(b'fixture-env', code=404)
            run(prompt=prompt)
            run(b'yes\n', prompt)
            run(b'yes\n')
            status(0)
            assert tomllib.loads(cfg.read_text())['agent'] == dict(provider='default', model='chosen')
            assert b'first' in run(b'@@models --current\n')
            run(b'@@logout\n', prompt)
            run(b'2\n', prompt)
            run(b'yes\n')
            status(0)
            assert b'first' in run(b'@@models --current\n')
            assert not select.select([sock], [], [], 0)[0]

        # Both transactions start without an explicit trust table.
        for disconnect in (True, False):
            auth = 'api_key_env="D6_ENV"' if disconnect else ''
            cfg.write_text(f'''version=2
[agent]
provider="default"
model="chosen"
[providers.default]
protocol="openai-chat"
base_url="{url}"
{auth}
[providers.spare]
protocol="openai-chat"
base_url="{url}"
[permissions]
mode="auto"
[permissions.auto]
workspace="{Path.cwd()}"
endpoint="{url}"
model="chosen"
deny=["run_command"]
''')
            with shell('dumb', root) as run:
                run()
                saved = termios.tcgetattr(run.fd)
                expected = tomllib.loads(cfg.read_text())
                assert 'trust' not in expected['permissions']
                request(command=b'@@models --session spare/first\n')
                run()
                status(0)
                if disconnect:
                    run(b'@@disconnect default\n', prompt)
                    del expected['providers']['default']['api_key_env']
                else:
                    run(b'@@connect default\n', prompt)
                    run(b'1\n', prompt)
                    run(b'D6_ENV\n', prompt)
                    request(b'fixture-env')
                    run(prompt=prompt)
                    expected['providers']['default']['api_key_env'] = 'D6_ENV'
                result = run(b'yes\n')
                expected['permissions']['trust'] = {}
                assert tomllib.loads(cfg.read_text()) == expected
                assert '配置已变更'.encode() not in result, result
                status(0)
                current = run(b'@@models --current\n')
                assert b'spare' in current and b'first' in current, current

        enhanced = False
        unsafe = Path.cwd() / 'd6-unsafe'
        unsafe.mkdir()
        alias = Path.cwd() / 'd6-alias'
        alias.symlink_to(unsafe)
        for directory in (alias, unsafe):
            if directory == unsafe:
                unsafe.chmod(0o777)
            with shell('dumb', directory) as run:
                run()
                saved = termios.tcgetattr(run.fd)
                assert '不安全'.encode() in run(b'@@onboard\n')
                status(1)
                assert not list(unsafe.iterdir())
        root = Path.cwd() / 'd6-negative'
        cfg = root / 'rush/config.toml'
        with shell('dumb', root) as run:
            run()
            saved = termios.tcgetattr(run.fd)
            for cmd in (b'@@onboard --help', b'@@onboard $HOME > unexpected', b'@@unknown'):
                run(cmd+b'\n')
                status(2)
            assert not Path('unexpected').exists()
            assert b'result:ordinary' in run(b'probe ordinary | /bin/cat\n')
            for args, data in [(['-c', '@@onboard'], b''), ([], b'@@onboard\n'),
                               (['-c', '@@connect'], b''), ([], b'@@logout\n')]:
                result = subprocess.run([sys.argv[1], *args], input=data, capture_output=True,
                                        env=dict(os.environ, XDG_CONFIG_HOME=str(root)), timeout=2,
                                        start_new_session=True)
                assert result.returncode == 127 and b'DeepSeek' not in result.stderr
            run(b'@@onboard\n', prompt)
            assert b'deepseek' in run(b'1\n', prompt)
            assert b'https://api.deepseek.com' in run(b'\n', prompt)
            assert '无认证'.encode() not in run(b'\n', prompt)
            run(b'\x04')
            status(0)
            for invalid in (b'http://localhost', b'https://name@host', b'https://host?q',
                            b'https://host#part', b'https://host\\path'):
                run(b'@@onboard\n', prompt)
                run(b'2\n', prompt)
                run(b'local\n', prompt)
                run(invalid+b'\n')
                status(1)
            assert not root.exists() and not select.select([sock], [], [], 0)[0]
            for cancel in (b'\x1b', b'\x04', b'\x03', b'no\n'):
                begin(4)
                request(key)
                select_model()
                run(cancel)
                status(130 if cancel == b'\x03' else 0)
                assert not root.exists()
            for code in (401, 403, 429, 302, 200, 0):
                begin()
                request(code=code, body=key)
                if code:
                    msg = run()
                    assert key not in msg and (code == 200 or str(code).encode() in msg)
                status(1 if code else 124)
                assert not root.exists()
            begin()
            os.write(run.fd, b'yes\n')
            with accept_local(run, sock)[0]:
                run(b'\x03')
            status(130)
            begin(endpoint=url.replace('http:', 'https:'))
            os.write(run.fd, b'yes\n')
            with accept_local(run, sock)[0] as conn:
                conn.settimeout(2)
                assert conn.recv(4096).startswith(b'\x16')
                conn.sendall(b'HTTP/1.1 200 OK\r\n\r\n')
            assert b'TLS' in run()
            status(1)
            begin(4)
            request(key, 404)
            assert b'404' in run(prompt=prompt)
            run(b'manual\n', prompt)
            run(b'yes\n', prompt)
            cfg.parent.mkdir(parents=True)
            cfg.write_text('concurrent')
            assert '冲突'.encode() in run(b'yes\n')
            status(1)
            assert cfg.read_text() == 'concurrent' and list(cfg.parent.iterdir()) == [cfg]
            cfg.unlink()
            begin()
            request(code=404)
            run(prompt=prompt)
            run(b'manual\n', prompt)
            run(b'yes\n', prompt)
            run(b'yes\n')
            status(0)
            assert tomllib.loads(cfg.read_text())['agent']['model'] == 'manual'
            request(command=b'@@models --session first\n')
            run()
            assert b'first' in run(b'@@models --current\n')
            begin(edit=True)
            request()
            select_model()
            run(b'yes\n')
            status(0)
            assert b'chosen' in run(b'@@models --current\n')
            legacy = f'provider="openai-chat"\nmodel="old"\nbase_url="{url}"\napi_key_env="D6_ENV"\n'
            cfg.write_text(legacy)
            begin(7, True, endpoint=url+'/alternate')
            run(b'no\n')
            status(0)
            assert cfg.read_text() == legacy
            begin(7, True, endpoint=url+'/v1')
            request(b'fixture-env', path=b'/v1')
            select_model()
            run(b'yes\n')
            status(0)
            backup, = cfg.parent.glob('*.bak')
            assert backup.read_text() == legacy and backup.stat().st_mode & 0o777 == 0o600
            before = tomllib.loads(cfg.read_text())['providers']
            rules = f'''[permissions]
mode="auto"
[permissions.auto]
workspace="{Path.cwd()}"
endpoint="{url}/v1"
model="chosen"
allow=["replace_text"]
[permissions.auto.reviewer]
model="first"
endpoint="{url}"
policy="check"
actions=["run_command"]
'''
            original = cfg.read_text()+'\n'+rules
            for decision in (b'self', b'esc', b'cancel', b'ask', b'yes'):
                cfg.write_text(original)
                begin()
                request()
                run(prompt=prompt)
                if decision == b'self':
                    assert '独立审查器'.encode() in run(b'1\n')
                    status(1)
                    continue
                os.write(run.fd, b'2\n')
                data = b''
                while not (match := re.search(rb'yes 0 ([0-9a-f]{8})\r\n', data)):
                    assert select.select([run.fd], [], [], 2)[0], data
                    data += os.read(run.fd, 4096)
                if decision == b'esc':
                    run(b'\x1b')
                    status(0)
                    assert cfg.read_text() == original
                    continue
                if decision == b'cancel':
                    run(b'cancel\n')
                    assert cfg.read_text() == original
                    continue
                run(decision+b' 0 '+match[1]+b'\n', prompt)
                run(b'yes\n')
                status(0)
                data = tomllib.loads(cfg.read_text())
                assert data['providers']['default'] == before['default']
                assert data['permissions']['auto']['allow'] == ['replace_text']
                assert len(data['permissions']['trust']) == (2 if decision == b'yes' else 1)
            # Reusing the same variable still requires a new authorization decision.
            legacy = legacy.replace('model="old"', 'model="chosen"')
            cfg.write_text(legacy+'\n'+rules.replace(url+'/v1', url))
            run(b'@@connect default\n', prompt)
            run(b'1\n', prompt)
            assert '无法感知'.encode() in run(b'D6_ENV\n', prompt)
            request(b'fixture-env')
            data = b''
            while not (match := re.search(rb'yes 0 ([0-9a-f]{8})\r\n', data)):
                assert select.select([run.fd], [], [], 2)[0], data
                data += os.read(run.fd, 4096)
            run(b'ask 0 '+match[1]+b'\n', prompt)
            run(b'yes\n')
            status(0)
            assert tomllib.loads(cfg.read_text())['permissions']['trust'] == {}
            cfg.write_text(legacy)
            run(b'@@login default\n', prompt)
            run(b'4\n', b' > ')
            run(key+b'\n', prompt)
            request(key, body=b'{"data":[{"id":"replacement"}]}')
            assert b'replacement' in run(prompt=prompt)
            run(b'1\n', prompt)
            cfg.write_text(legacy+'\n')
            run(b'yes\n')
            status(1)
            assert cfg.read_text() == legacy+'\n' and not list(cfg.parent.glob('credential-*'))
            assert not select.select([sock], [], [], 0)[0]
        if history.exists():
            assert key not in history.read_bytes() and b'@@' not in history.read_bytes()
