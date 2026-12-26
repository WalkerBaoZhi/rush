"""D5 in the isolated editor PTY fixture."""
import json
import os
from pathlib import Path
import select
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
            conn = sock.accept()[0]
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

        def reply(conn, body, code=200):
            with conn:
                conn.sendall(f'HTTP/1.1 {code} Test\r\nLocation: /other\r\n'
                             f'Content-Length: {len(body)}\r\n\r\n'.encode()+body)
            data = run().decode()
            assert all(x not in data.lower() for x in (token, 'authorization', 'private'))
            return data

        for term, multi in [('dumb', False), ('xterm', False), ('xterm', True)]:
            configure(key='MISSING', multi=multi)
            with shell(term) as run:
                run()
                if multi:
                    before = cfg.stat(), cfg.read_bytes()
                    info = run(b'@@status\n')
                    assert all(item in info for item in (b'office', b'local-id', b'HTTP (loopback)', b'Ask'))
                    assert host.encode() not in info and b'MISSING' not in info
                    assert b'AUTO MODE - local-id' in run(b'@\x7f\n')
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
                        assert b'AUTO MODE - local-id' in run(b'@\x7f\n')
                        assert not select.select([sock], [], [], 0)[0]
                    slot = cfg.parent / f'credential-office-{version}'
                    slot.touch(mode=0o600)
                    slot.write_text(token)
                    os.utime(slot, (1, 1))
                    assert token.encode() not in run(b'@@status\n')
                    assert b'local-id' in run(b'@@models --current\n')
                    assert b'AUTO MODE - local-id' in run(b'@\x7f\n')
                    assert slot.stat().st_atime_ns == 10**9
                    for cmd in ('@@models', '@@models --refresh'):
                        assert 'listed' in reply(start(cmd), b'{"data":[{"id":"listed"}]}')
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
                for arg in ('other-id', '--session x', '--reset', '--unknown', '>marker',
                            '--current extra', '--refresh $D5_KEY'):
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
                for args, stdin in [(['-c', '@@models'], b''), ([], b'@@models\n')]:
                    p = subprocess.run([sys.argv[1], *args], input=stdin, capture_output=True,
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
                    data = reply(start(cmd, url), body).split('当前模型：', 1)[1]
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

        with shell('dumb') as run:
            run()
            configure(key=None)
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
            with start() as conn:
                assert '超时'.encode() in run(timeout=8)
                assert conn.recv(1) == b''
            status(124)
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
            with sock.accept()[0] as conn:
                assert '超时'.encode() in run(timeout=5)
            status(124)
            subprocess.run(['/usr/bin/openssl', 'req', '-new', '-x509', '-nodes',
                            '-newkey', 'rsa:2048', '-subj', '/CN=localhost',
                            '-addext', 'subjectAltName=IP:127.0.0.1',
                            '-keyout', 'key', '-out', 'cert'], check=True, capture_output=True)
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            context.load_cert_chain('cert', 'key')
            os.write(run.fd, b'@@models\n')
            with sock.accept()[0] as conn:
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
                assert '连接'.encode() in run(b'@@models\n')
            status(1)
            for bad in ('missing', 'broken', 'unsafe'):
                configure()
                if bad == 'missing':
                    cfg.unlink()
                elif bad == 'broken':
                    cfg.write_text('private="')
                else:
                    cfg.chmod(0o666)
                for cmd in (b'@@models --current', b'@@models'):
                    data = run(cmd+b'\n')
                    assert '配置'.encode() in data and b'private' not in data
                    status(1)
            assert not select.select([sock], [], [], 0)[0]
