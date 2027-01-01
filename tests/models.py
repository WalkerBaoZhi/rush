"""D5 and D7 in the isolated editor PTY fixture."""
from session_config import accept_local
import fcntl
import struct
import json
import os
from pathlib import Path
import re
import select
import tomllib
import socket
import ssl
import subprocess
import sys
import termios


def check_models(shell, cfg, history):
    token = 'fixture-token-001'
    os.environ['D5_KEY'] = token
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        sock.listen()
        sock.settimeout(2)
        host = '127.0.0.1:%d' % sock.getsockname()[1]
        for var in ('DBUS_SESSION_BUS_ADDRESS', 'DISPLAY', 'WAYLAND_DISPLAY'):
            os.environ.pop(var, None)

        def configure(path='', scheme='http', key='D5_KEY', multi=False):
            header = ('version=2\n[agent]\nprovider="office"\nmodel="local-id"\n'
                      '[providers.other]\nprotocol="openai-chat"\nbase_url="http://127.0.0.1"\n'
                      'api_key_env="MISSING"\n[providers.office]\nprotocol="openai-chat"\n'
                      if multi else 'provider="openai-chat"\nmodel="local-id"\n')
            reference = f'api_key_env="{key}"\n' if key else ''
            cfg.write_text(header + f'base_url="{scheme}://{host}{path}"\n' + reference)

        def status(code):
            assert f'result:{code}\r\n'.encode() in run(b'probe $?\n')
            assert len(list(Path(f'/proc/{run.pid}/task').iterdir())) == 1

        def start(cmd='@@models', path='/models', authenticated=True):
            os.write(run.fd, cmd.encode()+b'\n')
            conn = accept_local(run, sock)[0]
            conn.settimeout(2)
            with conn.makefile('rb') as stream:
                assert stream.readline().startswith(f'GET {path} HTTP/'.encode())
                headers = dict(line.split(b': ', 1) for line in iter(stream.readline, b'\r\n'))
                if authenticated:
                    assert headers[b'authorization'] == f'Bearer {token}\r\n'.encode()
                else:
                    assert b'authorization' not in headers
            assert len(list(Path(f'/proc/{run.pid}/task').iterdir())) == 1
            return conn

        def send(conn, body, code=200):
            with conn:
                conn.sendall(f'HTTP/1.1 {code} Test\r\nLocation: /other\r\n'
                             f'Content-Length: {len(body)}\r\n\r\n'.encode()+body)

        def reply(conn, body, code=200, keys=None):
            send(conn, body, code)
            if keys is not None:
                data = (run(prompt=b'Esc')+run(keys)).decode()
            else:
                data = run().decode()
            assert all(x not in data.lower() for x in (token, 'authorization', 'private'))
            return data

        def type_line(line):
            for i, byte in enumerate(line, 7):
                run(bytes([byte]), f'\x1b[{i}C'.encode())

        def tab(line, suffix=b'', shown=b''):
            type_line(line)
            expected = line + suffix
            data = run(b'\t', f'\x1b[{6+len(expected)}C'.encode())
            assert b'rush> ' + expected + b'\r' in data, data
            assert not any(x in data for x in (token.encode(), host.encode(), b'rush:')), data
            if not shown:
                assert b"CONFIG MODE" not in data, data
            if shown:
                assert shown in data and b'CONFIG MODE' in data.split(shown)[-1], data
            run(b'\x03')
            return data

        configure(multi=True)
        with shell('dumb') as run:
            run()
            data = run(b'@@st\t\n')
            assert b'@@status' not in data and b'CONFIG MODE' not in data, data
        with shell() as run:
            run()
            before = history.read_bytes()
            for line in (b'@pro', b'@@st'):
                type_line(line)
                if line.startswith(b'@@'):
                    run(b'\x1b[D', b'\x1b[9C')
                os.write(run.fd, b'\t')
                assert not select.select([run.fd], [], [], .05)[0]
                run(b'\x03')
            tab(b'@@se', b'ttings')
            tab(b'@@conf', b'ig')
            tab(b'@@config sh', b'ow')
            tab(b'@@settings set lang', b'uage')
            tab(b'@@config set theme p', b'lain')
            tab(b'@@per', b'missions')
            tab(b'@@permissions sh', b'ow')
            tab(b'@@permissions mode f', b'ull')
            tab(b'@@permissions revoke of', b'fice')
            tab(b'@@permissions revoke a', b'll')
            tab(b'@@st', b'atus')
            tab(b"@@doc", b"tor")
            tab(b"@@doctor --", b"full")
            tab(b'@@pro', b'vider')
            tab(b'@@providers sh', b'ow')
            tab(b'@@model --r', b'e')
            tab(b'@@model --re', shown=b'--refresh  --reset')
            tab(b'@@models --c', shown=b'--capabilities  --current')
            tab(b'@@models --cu', b'rrent')
            tab(b'@@model --ca', b'pabilities')
            tab(b'@@models --rec', b'ent')
            tab(b'@@models --recent ')
            tab(b'@@model --capabilities ')
            tab(b'@@provider remove ot', b'her')
            tab(b'@@providers show of', b'fice')
            tab(b'@@providers use o', shown=b'office  other')
            for alias in (b'connect', b'login', b'disconnect', b'logout'):
                tab(b'@@'+alias+b' of', b'fice')
            tab(b'@@models ot', b'her/')
            tab(b'@@model --session of', b'fice/')
            for line in (b'@@model --session --', b'@@help pro', b'@@unknown pro',
                         b'@@login $o', b'@@providers use office li'):
                tab(line)
            fcntl.ioctl(run.fd, termios.TIOCSWINSZ, struct.pack('HHHH', 5, 16, 0, 0))
            tab(b'@@', shown=b'@@connect  @@disconnect  @@doctor')
            fcntl.ioctl(run.fd, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 80, 0, 0))
            type_line(b'@@he')
            run(b'\t', b'@@help\r\x1b[12C')
            assert b'Tab' in run(b'\n')
            assert history.read_bytes() == before
            configure()
            tab(b'@@permissions revoke d', b'efault')
            tab(b'@@login d', b'efault')
            tab(b'@@model d', b'efault/')
            cfg.chmod(0o666)
            tab(b'@@login d')
            cfg.chmod(0o600)
            with cfg.open('a') as out:
                out.write('#' * 65537)
            tab(b'@@login d')
            cfg.write_text('invalid = [')
            tab(b'@@login d')
            configure()
            backup = cfg.with_suffix('.saved')
            cfg.rename(backup)
            tab(b'@@login d')
            cfg.symlink_to(backup)
            tab(b'@@login d')
            cfg.unlink()
            backup.rename(cfg)
            assert not select.select([sock], [], [], 0)[0]

            configure(multi=True)
            cfg.write_text(cfg.read_text().replace('"http://127.0.0.1"', f'"http://{host}/target"')
                           .replace('MISSING', 'D5_KEY'))
            type_line(b'@@models')
            conn = start('')
            ids = ['listed', 'li$bad', 'li\u202ebad', 'li\x1bbad', '--reset', 'https://example.invalid']
            reply(conn, json.dumps(dict(data=[dict(id=i) for i in ids])).encode(), keys=b'\x1b')
            tab(b'@@models li', b'sted')
            tab(b'@@model --session li', b'sted')
            tab(b'@@model --session --')
            tab(b'@@provider use office li', b'sted')
            tab(b'@@providers use other li')
            tab(b'@@model ht')
            assert not select.select([sock], [], [], 0)[0]
            type_line(b'@@model --session other/next')
            reply(start('', '/target/models'), b'{"data":[{"id":"next"}]}')
            tab(b'@@model li')
            tab(b'@@providers use office li', b'sted')
            type_line(b'@@model --reset')
            run(b'\n')
            tab(b'@@model li', b'sted')
            with cfg.open('a') as out:
                out.write('# changed\n')
            tab(b'@@model li')
            tab(b'@@providers use office li')
            assert not select.select([sock], [], [], 0)[0]
            assert history.read_bytes() == before

        for term, multi in [('dumb', False), ('xterm', False), ('xterm', True)]:
            configure(key='MISSING', multi=multi)
            with shell(term) as run:
                run()
                name = b"office" if multi else b"default"
                for alias in (b"@@providers", b"@@provider"):
                    detail = run(alias + b" show " + name + b"\n")
                    assert b"openai-chat" in detail and host.encode() in detail, detail
                    status(0)
                if multi:
                    before = cfg.stat(), cfg.read_bytes()
                    info = run(b'@@status\n')
                    assert all(item in info for item in (b'office', b'local-id', b'HTTP (loopback)', b'Ask'))
                    assert host.encode() not in info and b'MISSING' not in info
                    assert b'AUTO MODE - local-id' in run(b'@x\x7f\x7f\n')
                for alias in ('@@models', '@@model'):
                    data = run((alias+' --current\n').encode())
                    assert b'local-id' in data, data
                    status(0)
                if multi:
                    for args, stdin in [(['/bin/echo', 'ok'], b''), (['-c', '/bin/echo ok'], b''),
                                        ([], b'/bin/echo ok\n')]:
                        proc = subprocess.run([sys.argv[1], *args], input=stdin, capture_output=True,
                                              env=dict(os.environ, XDG_CONFIG_HOME=str(cfg.parent.parent)),
                                              timeout=3)
                        assert (proc.returncode, proc.stdout, proc.stderr) == (0, b'ok\n', b'')
                    assert before[0].st_ctime_ns == cfg.stat().st_ctime_ns and before[1] == cfg.read_bytes()
                    assert not select.select([sock], [], [], 0)[0]
                assert b'api_key_env' in run(b'@@models\n')
                status(1)
                if multi:
                    version = '2' * 32
                    for kind in ('session', 'keyring', 'file'):
                        configure(key=None, multi=True)
                        with cfg.open('a') as out:
                            out.write(f'credential="{kind}:{version}"\n')
                        assert b'office' in run(b'@@status\n')
                        assert b'local-id' in run(b'@@models --current\n')
                        assert b'AUTO MODE - local-id' in run(b'@x\x7f\x7f\n')
                        assert not select.select([sock], [], [], 0)[0]
                    slot = cfg.parent / f'credential-office-{version}'
                    slot.touch(mode=0o600)
                    slot.write_text(token)
                    os.utime(slot, (1, 1))
                    tab(b"@@login of", b"fice")
                    assert token.encode() not in run(b'@@status\n')
                    assert b'local-id' in run(b'@@models --current\n')
                    assert b'AUTO MODE - local-id' in run(b'@x\x7f\x7f\n')
                    assert token.encode() not in run(b'@@provider show office\n')
                    for key, code in [(b'\x1b', 0), (b'\x04', 0), (b'\x03', 130)]:
                        menu = run(b'@@providers\n', b'Esc')
                        assert b'office' in menu and b'other' in menu and host.encode() not in menu
                        run(key)
                        status(code)
                    assert "暂无".encode() in run(b"@@models --recent\n")
                    assert run(b"@@model --capabilities\n").count("未知".encode()) == 6
                    assert slot.stat().st_atime_ns == 10**9
                    assert '命中' in reply(start('@@doctor'), b'{"data":[{"id":"local-id"}]}')
                    status(0)
                    slot.chmod(0o644)
                    run(b'@@doctor --full\n')
                    status(1)
                    assert not select.select([sock], [], [], 0)[0]
                    slot.chmod(0o600)
                    for cmd in ('@@models', '@@models --refresh'):
                        assert 'listed' in reply(start(cmd), b'{"data":[{"id":"listed"}]}', keys=b'\x1b')
                    slot.unlink()
                configure(multi=multi)
                if term == 'xterm':
                    modes = termios.tcgetattr(run.fd)
                    for keys, expected in [
                        (b'\x1b[F\x1b[A', b'local-id'),
                        (b'\x1b[6~\x1b[5~\x1b[B', '配置可用'.encode()),
                        (b'\x1b[F\x1b[H\t', '配置可用'.encode()),
                        (b'\x1b[Z\x1b[Z', b'local-id'),
                        (b'STaT', '配置可用'.encode()),
                        ('当前错\x7f'.encode(), b'local-id'),
                    ]:
                        before = history.read_bytes()
                        run(b'@@\n', b'Esc')
                        assert expected in run(keys+b'\n')
                        assert history.read_bytes() == before
                        assert termios.tcgetattr(run.fd) == modes
                        status(0)
                    for key, code in [(b'\x1b', 0), (b'\x03', 130), (b'\x04', 0)]:
                        run(b'@@\n', b'Esc')
                        for byte in b'xyz\n':
                            data = run(bytes([byte]), b'Esc')
                        assert '无匹配项'.encode() in data
                        assert len(list(Path(f'/proc/{run.pid}/task').iterdir())) == 1
                        for _ in range(3):
                            data = run(b'\x7f', b'Esc')
                        assert b'> @@help' in data
                        run(key)
                        status(code)
                        assert termios.tcgetattr(run.fd) == modes
                    assert b'AFTER_OK\r\n' in run(b'/bin/echo AFTER_OK\n')
                for cmd in ((b'@@', b'@@help') if term == 'dumb' else (b'@@help',)):
                    help_text = run(cmd+b'\n')
                    assert all(x in help_text for x in
                               (b'@@models --refresh', b'@@models --current', b'@@model '))
                run(b'@@status\n')
                if term == 'xterm':
                    for key, code in [(b'\x1b', 0), (b'\x04', 0), (b'\x03', 130), (b'\n', 0),
                                      (b'neW\n', 0)]:
                        old = cfg.stat().st_ino
                        reply(start('@@model --refresh'), b'{"data":[{"id":"new"}]}', keys=key)
                        status(code)
                        assert termios.tcgetattr(run.fd) == modes
                        assert (old == cfg.stat().st_ino) == (key != b'neW\n')
                    assert b'new' in run(b'@@status\n')
                    configure(multi=multi)
                run(b'@@model --reset\n')
                status(0)
                original = cfg.read_bytes()
                for args in ('--session vendor/model', 'vendor/model'):
                    previous_history = history.read_bytes()
                    assert 'vendor/model' in reply(start('@@models '+args), b'{"data":[{"id":"vendor/model"}]}')
                    assert previous_history == history.read_bytes()
                    status(0)
                    info = run(b'@@models --current\n')
                    assert b'vendor/model' in info
                    if args.startswith('--'):
                        assert '会话临时覆盖'.encode() in info and original == cfg.read_bytes()
                    else:
                        assert '持久默认'.encode() in info
                        assert tomllib.loads(cfg.read_text())['agent']['model'] == 'vendor/model'
                        if not multi:
                            assert any(p.read_bytes() == original for p in cfg.parent.glob('config.toml.v1.*.bak'))
                    assert b'vendor/model' in run(b'@@status\n')
                    if term == 'xterm':
                        assert b'AUTO MODE - vendor/model' in run(b'@x\x7f\x7f\n')
                configure(multi=multi)
                for arg in ('extra id', '--session', '--reset x', '--unknown', '>marker',
                            '--current extra', '--refresh $D5_KEY', '--session --current',
                            '--current --session model', '--reset --session', 'bad\u202e', '--session  '):
                    before = history.read_bytes()
                    data = run(f'@@models {arg}\n'.encode()).split(b'rush: ')[-1]
                    assert '--current'.encode() in data and arg.encode() not in data
                    assert token.encode() not in data and before == history.read_bytes()
                    status(2)
                assert not Path('marker').exists()
                run(b'probe "first\n', b'\r\n> ')
                assert b'first\r\n@@models' in run(b'@@models"\n')
                run(b'misspelled\n')
                if term == 'xterm':
                    os.write(run.fd, b'@@models')
                    assert not select.select([sock], [], [], .05)[0]
                    run(b'\x03')
                for args, stdin in [(['-c', '@@model --recent'], b''), ([], b'@@models --capabilities\n'), (['-c', '@@models'], b''), ([], b'@@models\n'),
                                    (['-c', '@@providers use office next'], b''),
                                    ([], b'@@provider use office next\n')]:
                    p = subprocess.run([sys.argv[1], *args], input=stdin, capture_output=True,
                                       start_new_session=True, timeout=3,
                                       env=dict(os.environ, XDG_CONFIG_HOME=str(cfg.parent.parent)))
                    assert p.returncode == 127
                assert not select.select([sock], [], [], 0)[0]
                if term == 'xterm':
                    for steps, label in [([b'\x1b[F'], b'> @@models --refresh'),
                                         ([b'\t', b'\t'], b'> @@models  ')]:
                        run(b'@@\n', b'Esc')
                        for step in steps:
                            data = run(step, b'Esc')
                        assert label in data
                        assert not select.select([sock], [], [], 0)[0]
                        reply(start(''), b'{}', 500)
                        status(1)
                for path, cmd in zip(('/', '/v1', '/v1/chat/completions', '/v1/models'),
                                     ('@@models', '@@model', '@@models --refresh', '@@model --refresh')):
                    configure(path, multi=multi)
                    before = history.read_bytes(), cfg.read_bytes()
                    ids = ['second', 'local-id', 'second', '', token, 'bad\x1b[31m',
                           'bad\r\n', 'bad\u202e', 'bad\u200b', 'Authorization: Bearer']
                    body = json.dumps(dict(data=[dict(id=i) for i in ids], has_more=True)).encode()
                    url = '/v1/models' if path != '/' else '/models'
                    data = reply(start(cmd, url), body, keys=b'\x04' if term == 'xterm' else None)
                    data = data[data.index("列表不完整 · "):] if term == "xterm" else data.split("当前模型：", 1)[1]
                    assert data.index('local-id') < data.index('second')
                    assert data.count('second') == data.count('local-id') == 1
                    assert 'bad' not in data and '不完整' in data
                    assert before == (history.read_bytes(), cfg.read_bytes())
                    status(0)
                configure(multi=multi)
                modes = termios.tcgetattr(run.fd)
                for partial in (b'', b'HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\n{'):
                    with start() as conn:
                        conn.sendall(partial)
                        run(b'\x03')
                        try:
                            assert conn.recv(1) == b""
                        except ConnectionResetError:
                            pass  # 取消时仍有未读正文，内核可发送 RST。
                    assert os.tcgetpgrp(run.fd) == run.pid and termios.tcgetattr(run.fd) == modes
                    status(130)
                assert not select.select([sock], [], [], 0)[0]

        def pair():
            configure(multi=True)
            cfg.write_text(cfg.read_text().replace('http://127.0.0.1"', f'http://{host}/target"')
                           .replace('MISSING', 'D5_KEY'))

        prompt = b'] > '
        found = b'{"data":[{"id":"next"}]}'
        pair()
        cfg.chmod(0o600)
        with shell() as run:
            run()
            modes = termios.tcgetattr(run.fd)
            before = history.read_bytes()

            def recent_menu(query=b''):
                type_line(b'@@model --recent')
                data = run(b'\n', b'Esc')
                for byte in query:
                    data = run(bytes([byte]), b'Esc')
                return data

            reply(start('@@models --session other/next', '/target/models'), found)
            for key in (b'\x1b', b'\x04', b'\x03', b'\n'):
                assert b'other / next' in recent_menu()
                run(key)
                assert termios.tcgetattr(run.fd) == modes
                assert not select.select([sock], [], [], 0)[0]
            assert history.read_bytes() == before
            recent_menu()
            run(b'\x03')
            status(130)
            run(b'@@models --reset\n')
            assert b'other / next' in recent_menu(b'next')
            reply(start('', '/target/models'), found)
            status(0)
            assert tomllib.loads(cfg.read_text())['agent']['provider'] == 'other'
            assert not select.select([sock], [], [], 0)[0]

        configure()
        with shell('dumb') as run:
            run()
            for i in [*range(12), 5]:
                reply(start(f'@@model --session m{i}'), json.dumps(dict(data=[dict(id=f'm{i}')])).encode())
            data = run(b'@@models --recent\n').decode()
            assert re.findall(r'default / m(\d+)', data) == '5 11 10 9 8 7 6 4 3 2'.split()
            data = reply(start(), b'{"data":[{"id":"a"},{"id":"m3"},{"id":"m11"},{"id":"m3"},{"id":"b"}]}')
            assert data.index('m5') < data.index('m11 最近使用') < data.index('m3 最近使用') < data.index('  a')
            assert data.count('m3') == 1
            for args in ('--recent x', '--recent --current', '--session --recent', '--capabilities | x', '--refresh --capabilities'):
                run(f'@@models {args}\n'.encode())
                status(2)
            fcntl.ioctl(run.fd, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 14, 0, 0))
            assert b'default / m5' in run(b'@@models --capabilities\n')
            assert "当前 default /".encode() in run(b"@@models --recent\n")
            configure('/changed')
            assert '暂无'.encode() in run(b'@@model --recent\n')
            status(0)
            assert not select.select([sock], [], [], 0)[0]

        pair()
        cfg.chmod(0o600)
        with shell() as run:
            run()
            before = history.read_bytes()
            run(b'@@\n', b'Esc')
            for c in b'providers':
                run(bytes([c]), b'Esc')
            assert b'office' in run(b'\n', b'Esc')
            assert b'> other' in run(b'\t', b'Esc')
            assert host.encode() in run(b'\n', b'Esc')
            send(start('', '/target/models'), found)
            assert b'next' in run(prompt=b'Esc')
            run(b'\n')
            assert history.read_bytes() == before
            status(0)
            assert b'AUTO MODE - next' in run(b'@x\x7f\x7f\n')
            assert b'other' in run(b'@@status\n')

        with shell('dumb') as run:
            run()
            modes = termios.tcgetattr(run.fd)
            cfg.unlink()
            assert b'@@onboard' in run(b'@@provider\n')
            status(1)
            configure()
            assert b'default' in run(b'@@providers\n')
            run(b'@@provider remove default\n')
            status(1)
            original = cfg.read_bytes()
            backups = set(cfg.parent.glob('config.toml.v1*.bak'))
            reply(start('@@provider use default next'), found)
            status(0)
            backup, = set(cfg.parent.glob('config.toml.v1*.bak')) - backups
            assert backup.read_bytes() == original and backup.stat().st_mode & 0o777 == 0o600
            pair()
            original = cfg.read_bytes()
            run(b'probe "first\n', b'\r\n> ')
            assert b'first\r\n@@providers' in run(b'@@providers use other next"\n')
            run(b'@@unknown use other next\n')
            status(2)
            assert b'local\r\n' in run(b'/bin/echo local | /bin/cat\n')
            for args in ('bad', 'show', 'remove', 'use', 'show a b', 'remove a b',
                         'use office a b', 'show ../x', 'use office $x', 'use office >bad',
                         'remove a;echo', 'use a/b', 'show a\tb'):
                run(f'@@providers {args}\n'.encode())
                status(2)
            for args in ('show missing', 'remove missing', 'use missing', 'remove office'):
                run(f'@@provider {args}\n'.encode())
                status(1)
            assert cfg.read_bytes() == original and not select.select([sock], [], [], 0)[0]
            reply(start('@@model --session other/next', '/target/models'), found)
            data = run(b'@@providers\n')
            assert all(label.encode() in data for label in ('持久默认', '会话临时覆盖', 'office', 'other'))
            assert host.encode() not in data
            assert '会话临时覆盖'.encode() in run(b'@@providers show other\n')
            for cmd in (b'@@provider use office\n', b'@@providers use office local-id\n'):
                run(cmd)
                status(0)
                assert b'local-id' in run(b'@@models --current\n')
            assert cfg.read_bytes() == original and not select.select([sock], [], [], 0)[0]
            miss = reply(start('@@providers use other NEXT', '/target/models'), found)
            assert '没有此模型' in miss and 'next' in miss
            status(1)
            reply(start('@@models --session next'), found)
            send(start('@@providers use other', '/target/models'), found)
            run(prompt=prompt)
            run(b'1\n')
            status(0)
            info = run(b'@@models --current\n')
            assert b'other' in info and '持久默认'.encode() in info
            send(start('@@provider use office'), b'', 404)
            run(prompt=prompt)
            run(b'manual\n', prompt)
            run(b'yes\n')
            status(0)
            assert b'manual' in run(b'@@status\n')
            reply(start('@@models --session other/next', '/target/models'), found)
            original = cfg.read_bytes()
            for key, code in [(b'no\n', 0), (b'bad\n', 0), (b'\x1b', 0), (b'\x04', 0), (b'\x03', 130)]:
                data = run(b'@@provider remove other\n', prompt)
                assert host.encode() in data and token.encode() not in data and b'openai-chat' in data
                run(key)
                status(code)
                assert termios.tcgetattr(run.fd) == modes and cfg.read_bytes() == original
            run(b'@@providers remove other\n', prompt)
            run(b'yes\n')
            status(0)
            assert b'manual' in run(b'@@models --current\n')
            assert 'other' not in tomllib.loads(cfg.read_text())['providers']
            recent = run(b"@@models --recent\n")
            assert b"other / next" not in recent and b"office / manual" in recent
            reply(start(), found)  # The retained instance still uses the same environment variable.
            status(0)
            pair()
            version = 'b' * 32
            slot = cfg.parent / f'credential-other-{version}'
            slot.touch(mode=0o600)
            slot.write_text(token)
            field = 'credential'
            cfg.write_text(cfg.read_text().replace('api_key_env="D5_KEY"', f'{field}="file:{version}"', 1))
            reply(start('@@models --session next'), found)
            run(b'@@provider remove other\n', prompt)
            raced = cfg.read_bytes()+b'# external\n'
            cfg.write_bytes(raced)
            assert '冲突'.encode() in run(b'yes\n')
            status(1)
            assert slot.read_text() == token and cfg.read_bytes() == raced
            run(b'@@model --reset\n')
            reply(start('@@models --session next'), found)
            run(b'@@provider remove other\n', prompt)
            run(b'yes\n')
            status(0)
            assert not slot.exists() and not select.select([sock], [], [], 0)[0]
            assert b'next' in run(b'@@models --current\n')

        with shell('dumb') as run:
            run()
            configure(multi=True)
            # Same name as a declared provider, but the current catalog contains the full ID.
            slash = b'{"data":[{"id":"other/model"}]}'
            reply(start(), slash)
            reply(start('@@model --session other/model'), slash)
            status(0)
            info = run(b'@@model --current\n')
            assert b'office' in info and b'other/model' in info
            for _ in range(2):
                run(b'@@models --reset\n')
                status(0)
            assert b'local-id' in run(b'@@model --current\n')
            assert not select.select([sock], [], [], 0)[0]

            def answer(choice, reason):
                data = b''
                while not (match := re.search(rb'yes 0 [a-f0-9]{8}', data)):
                    assert select.select([run.fd], [], [], 2)[0], data
                    data += os.read(run.fd, 4096)
                assert reason.encode() in data and token.encode() not in data
                keys = match.group().replace(b'yes', choice) if choice != b'cancel' else choice
                return run(keys+b'\n')

            found = b'{"data":[{"id":"next"}]}'
            original = cfg.read_bytes()
            miss = reply(start('@@models NEXT'), found)
            assert '没有此模型' in miss and 'next' in miss
            status(1)
            for code in (401, 403, 429, 302):
                assert str(code) in reply(start('@@models next'), b'private', code)
                status(1)
            for code in (200, 404, 405, 501):
                send(start('@@models next'), b'{"data":[],"has_more":true}', code)
                answer(b'cancel', '列表不完整' if code == 200 else '不支持')
                status(1)
            for code in (200, 404, 405, 501):
                send(start('@@providers use office next'), b'{"data":[],"has_more":true}', code)
                answer(b'cancel', '列表不完整' if code == 200 else '不支持')
                status(1)
            assert original == cfg.read_bytes()
            truncated = json.dumps(dict(data=[dict(id=str(i)) for i in range(1025)])).encode()
            send(start('@@models --session 1024'), truncated)
            answer(b'yes', '不完整')
            status(0)
            assert b'1024' in run(b'@@models --current\n')
            run(b'@@models --reset\n')
            send(start('@@models --session next'), b'{}', 404)
            answer(b'yes', '无法在线校验')
            status(0)
            assert b'next' in run(b'@@models --current\n')
            run(b'@@models --reset\n')
            conn = start('@@models next')
            cfg.write_bytes(original+b'# race\n')
            assert '重试' in reply(conn, found)
            status(1)
            assert cfg.read_bytes() == original+b'# race\n'

            rules = f"""[permissions]
mode="auto"
[permissions.auto]
workspace="{Path.cwd()}"
endpoint="http://{host}"
model="local-id"
allow=["replace_text"]
[permissions.auto.reviewer]
model="judge"
endpoint="http://{host}"
policy="check"
actions=["run_command"]
"""
            for cmd, temporary in [('@@models other/next', False),
                                   ('@@models --session other/next', True),
                                   ('@@providers use other next', False)]:
                for choice in (b'cancel', b'ask', b'yes'):
                    pair()
                    text = cfg.read_text()+rules
                    cfg.write_text(text)
                    send(start('@@model judge'), b'{"data":[{"id":"judge"}]}')
                    answer(b'cancel', '信任并记住')
                    status(1)
                    assert not select.select([sock], [], [], 0)[0]
                    if cmd.startswith('@@providers'):
                        send(start('@@providers use other judge', '/target/models'), b'{"data":[{"id":"judge"}]}')
                        answer(b'cancel', '信任并记住')
                        status(1)
                        assert not select.select([sock], [], [], 0)[0]
                    send(start(cmd, '/target/models'), found)
                    answer(choice, '信任并记住')
                    status(int(choice == b'cancel'))
                    info = run(b'@@models --current\n')
                    saved = tomllib.loads(cfg.read_text())
                    if choice == b'cancel':
                        assert cfg.read_text() == text and b'local-id' in info
                        continue
                    assert b'other' in info and b'next' in info
                    assert ('仅人工审批'.encode() in info) == (choice == b'ask')
                    if temporary:
                        assert saved['agent'] == dict(provider='office', model='local-id')
                        if choice == b'ask':
                            assert cfg.read_text() == text
                            info = run(b'@@status\n').decode()
                            assert '仅人工审批' in info and '默认权限 Auto' in info
                            data = reply(start('@@doctor', '/target/models'), found)
                            assert '会话临时覆盖' in data and '仅人工审批' in data
                            status(0)
                        run(b'@@models --reset\n')
                    else:
                        assert saved['agent'] == dict(provider='other', model='next')
                    if choice == b'yes' or not temporary:
                        assert len(saved['permissions']['trust']) == (2 if choice == b'yes' else 1)
            configure(key=None)
            assert '无认证' in reply(start('@@doctor', authenticated=False), b'{"data":[{"id":"local-id"}]}')
            status(0)
            data = reply(start(authenticated=False), b'{"data":[{"id":"one"}],"has_more":true}')
            assert '不完整' in data and '当前模型未出现' in data
            status(0)
            configure()
            for code, label in [(401, '认证'), (403, '权限'), (429, '限流'), (302, '重定向'),
                                (404, '不支持'), (405, '不支持'), (501, '不支持')]:
                data = reply(start(), b'private fixture-token-001', code)
                assert str(code) in data and label in data
                status(1)
            for body in (b'private', b'{"data":"private"}', b'{"data":["\xff"]}'):
                assert '格式' in reply(start(), body)
                status(1)
            with start() as conn:
                conn.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: 9999999\r\n\r\n')
                assert '过大'.encode() in run()
                status(1)
            with start() as conn:
                conn.sendall(b'HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n'
                             b'100001\r\n' + b'x' * 1048577)
                assert '过大'.encode() in run()
            status(1)
            assert '为空' in reply(start(), b'{"data":[]}')
            status(0)
            body = json.dumps(dict(data=[dict(id=str(i)) for i in range(1025)])).encode()
            data = reply(start(), body)
            assert '不完整' in data and '  1023\r\n' in data and '  1024\r\n' not in data
            status(0)
            before = cfg.read_bytes()
            with start('@@models --session next') as conn:
                assert '超时'.encode() in run(timeout=8)
                assert conn.recv(1) == b''
            status(124)
            assert before == cfg.read_bytes() and b'local-id' in run(b'@@model --current\n')
            with start() as conn:
                conn.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: 999\r\n\r\n')
                for _ in range(9):
                    if select.select([conn], [], [], 1)[0]:
                        break
                    conn.sendall(b' ')
                assert conn.recv(1) == b'' and '超时'.encode() in run()
            status(124)
            configure(scheme='https')
            os.write(run.fd, b'@@models\n')
            with accept_local(run, sock)[0] as conn:
                assert '超时'.encode() in run(timeout=5)
            status(124)
            subprocess.run(['/usr/bin/openssl', 'req', '-new', '-x509', '-nodes',
                            '-newkey', 'rsa:2048', '-subj', '/CN=localhost',
                            '-addext', 'subjectAltName=IP:127.0.0.1',
                            '-keyout', 'key', '-out', 'cert'], check=True, capture_output=True)
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            context.load_cert_chain('cert', 'key')
            for command in (b'@@models\n', b'@@doctor --full\n'):
                configure(scheme='https')
                os.write(run.fd, command)
                with accept_local(run, sock)[0] as conn:
                    conn.settimeout(2)
                    try:
                        context.wrap_socket(conn, server_side=True)
                        raise AssertionError('trusted self-signed certificate')
                    except ssl.SSLError:
                        pass
                data = run()
                assert 'TLS 握手失败'.encode() in data, data
                status(1)
                with socket.socket() as refused:
                    refused.bind(('127.0.0.1', 0))
                    configure()
                    cfg.write_text(cfg.read_text().replace(host, '127.0.0.1:%d' % refused.getsockname()[1]))
                    challenge = run(command, b'[yes/N] > ')
                    assert str(refused.getsockname()[1]).encode() in challenge
                    assert '连接'.encode() in run(b'yes\n')
                status(1)
            for bad in ('missing', 'broken', 'unsafe'):
                configure()
                if bad == 'missing':
                    cfg.unlink()
                elif bad == 'broken':
                    cfg.write_text('private="')
                else:
                    cfg.chmod(0o666)
                for cmd in (b'@@models --current', b'@@models', b'@@doctor'):
                    data = run(cmd+b'\n')
                    assert '配置'.encode() in data and b'private' not in data
                    status(1)
            assert not select.select([sock], [], [], 0)[0]

        pair()
        cfg.chmod(0o600)
        with shell() as run:
            run()
            reply(start('@@model --session judge'), b'{"data":[{"id":"judge"}]}')
            reply(start('@@model --session other/next', '/target/models'), found)
            run(b'@@model --reset\n')
            cfg.write_text(cfg.read_text()+rules)
            assert '暂无'.encode() in run(b'@@model --recent\n')
            send(start('@@model --session judge'), b'{"data":[{"id":"judge"}]}')
            answer(b'cancel', '信任并记住')
            status(1)
            assert not select.select([sock], [], [], 0)[0]
            send(start('@@model --session other/next', '/target/models'), found)
            answer(b'cancel', '信任并记住')
            status(1)
            assert not select.select([sock], [], [], 0)[0]
