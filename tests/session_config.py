"""Session snapshots, synthetic credentials and two isolated local endpoints."""
import os
from unittest.mock import patch
import select
import socket
import json
import re


def check_session(shell, home):
    with socket.socket() as a, socket.socket() as b:
        for sock in (a, b):
            sock.bind(('127.0.0.1', 0))
            sock.listen()
            sock.settimeout(3)

        def config(root, sock):
            folder = root / 'rush'
            folder.mkdir(parents=True, exist_ok=True)
            cfg = folder / 'config.toml'
            cfg.write_text('version=2\n[agent]\nprovider="same"\nmodel="demo"\n'
                           '[providers.same]\nprotocol="openai-chat"\n'
                           f'base_url="http://127.0.0.1:{sock.getsockname()[1]}/v1"\n'
                           'api_key_env="S3_REF"\n')
            cfg.chmod(0o600)
            return cfg

        one, two = home / 'one', home / 'two'
        config(one, a)
        cfg = config(two, b)
        def quiet():
            assert not select.select([a, b], [], [], .05)[0]

        # 匿名端点不会弹出凭据确认，过期预览必须独立拒绝提交。
        preview_root = home / 'preview'
        def replace_target(sock):
            folder = preview_root / 'rush'
            folder.mkdir(parents=True, exist_ok=True)
            tmp = folder / 'next.toml'
            tmp.write_text('provider="openai-chat"\nmodel="demo"\n'
                           f'base_url="http://127.0.0.1:{sock.getsockname()[1]}/v1"\n')
            tmp.chmod(0o600)
            tmp.replace(folder / 'config.toml')

        replace_target(a)
        with shell(root=preview_root) as run:
            run()
            assert b'demo' in run(b'@stop', b'\x1b[11C')
            replace_target(b)
            assert b'ASK MODE' in run(b'\x1b[Z', b'\x1b[11C')
            os.write(run.fd, b'\n')
            assert b not in select.select([b], [], [], .5)[0], 'stale preview reached B'
            assert '配置已变更'.encode() in run()
            assert b'\r\n1\r\n' in run(b'/bin/echo $?\n')
            quiet()

        with patch.dict(os.environ, S3_REF='fixture1'), shell(root=one) as run:
            run()
            def request(run, sock, value):
                if not select.select([sock], [], [], 2)[0]:
                    raise AssertionError(run(prompt=b"[yes/N] > "))
                with sock.accept()[0] as conn:
                    conn.settimeout(2)
                    with conn.makefile('rb') as r:
                        assert r.readline().startswith(b'POST ')
                        headers = dict(line.lower().split(b': ', 1) for line in iter(r.readline, b'\r\n'))
                        assert headers[b'authorization'].strip().split()[-1] == value
                        r.read(int(headers[b'content-length']))
                    conn.sendall(b'HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n'
                                 b'data: {"choices":[{"index":0,"delta":{"content":"s3ok"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n')
                assert b's3ok' in run()
                quiet()
            os.write(run.fd, b'@test\n')
            request(run, a, b'fixture1')
            (home / 'sub').mkdir()
            run(b'cd sub\n')
            assert str(home / 'sub').encode() in run(b'pwd\n')
            os.write(run.fd, b'@test\n')
            request(run, a, b'fixture1')
            run(b'export S3_REF=fixture2\n')
            run(b'@test\n', b'[yes/N] > ')
            run(b'no\n')
            quiet()

        with shell(root=one) as run:
            run()
            run(b'export S3_REF=fixture1\n')
            assert b'demo' in run(b'@@status\n')
            def task(sock, value):
                prompt = run(b'@test\n', b'[yes/N] > ')
                assert str(sock.getsockname()[1]).encode() in prompt and value not in prompt
                quiet()
                os.write(run.fd, b'yes\n')
                request(run, sock, value)
            # 确认期间替换同路径文件，审批不得转用于新文件。
            run(b'@stale\n', b'[yes/N] > ')
            config(one, b)
            run(b'yes\n')
            quiet()
            config(one, a)
            task(a, b'fixture1')
            run(f'export XDG_CONFIG_HOME={two}\n'.encode())
            run(b'@deny\n', b'[yes/N] > ')
            run(b'no\n')
            quiet()
            task(b, b'fixture1')
            run(b'S3_REF=fixture2\n')
            task(b, b'fixture2')
            cfg.chmod(0o666)
            run(b'@invalid\n')
            quiet()
            cfg.unlink()
            cfg.symlink_to(one / 'rush/config.toml')
            run(b'@invalid\n')
            quiet()
            cfg.unlink()
            config(two, a)
            task(a, b'fixture2')
            config(home / '.config', b)
            run(b'XDG_CONFIG_HOME=relative\n')
            task(b, b'fixture2')
            run(b'unset S3_REF\n')
            run(b'@missing\n')
            quiet()

        (one/'rush/config').write_text('history=file\n')
        with shell(root=one) as run:
            run()
            run(b'probe old\n')
            run(b'export XDG_STATE_HOME="$HOME/other"\n')
            run(b'probe new\n')
            assert (home/'other/rush/history').read_text() == 'probe new\n'
            assert (home/'state/rush/history').read_text() == 'probe old\n'
            run(b'probe plain; FLAG="hidden\nvalue"\n')
            assert (home/'other/rush/history').read_text() == 'probe new\n'
        check_reviewer(shell, home, one, a, b)


def accept_local(run, listener):
    """Only answer the new one-shot prompt for a request the test already expects."""
    import time
    deadline = time.monotonic() + 3
    pending = b''
    while True:
        ready = select.select([listener, run.fd], [], [], max(0, deadline-time.monotonic()))[0]
        if listener in ready:
            run.pending = getattr(run, 'pending', b'') + pending
            return listener.accept()
        assert run.fd in ready, pending[-120:]
        pending += os.read(run.fd, 4096)
        if pending.endswith(b'[yes/N] > '):
            marker = '主模型凭据重新授权'.encode()
            start = pending.rfind(marker)
            assert start >= 0 and str(listener.getsockname()[1]).encode() in pending[start:]
            pending = pending[:start]
            os.write(run.fd, b'yes\n')


def check_reviewer(shell, home, root, main, judge):
    primary = f'http://127.0.0.1:{main.getsockname()[1]}/v1'
    reviewer = f'http://127.0.0.1:{judge.getsockname()[1]}/v1'
    (home/'test.in').write_text('fixture')
    (root/'rush/config.toml').write_text(f'''provider="openai-chat"
model="demo"
base_url="{primary}"
[permissions]
mode="auto"
[permissions.auto]
workspace="{home}"
endpoint="{primary}"
model="demo"
allow=["read_file"]
fallback="deny"
[permissions.auto.reviewer]
model="judge"
endpoint="{reviewer}"
api_key_env="JUDGE_REF"
actions=["run_command"]
policy="count"
''')

    def reply(sock, delta, reason):
        with sock.accept()[0] as conn, conn.makefile('rb') as stream:
            conn.settimeout(2)
            assert stream.readline().startswith(b'POST ')
            headers = dict(line.lower().split(b': ', 1) for line in iter(stream.readline, b'\r\n'))
            body = json.loads(stream.read(int(headers[b'content-length'])))
            if sock is judge:
                assert body['model'] == 'judge'
                assert headers[b'authorization'].strip().split()[-1] == b'fixture3'
            else:
                assert b'authorization' not in headers
            data = json.dumps(dict(choices=[dict(index=0, delta=delta, finish_reason=reason)]))
            conn.sendall(b'HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: '
                         + data.encode()+b'\n\ndata: [DONE]\n\n')

    with shell('dumb', root) as run:
        run()
        run(b'export JUDGE_REF=fixture3\n')
        os.write(run.fd, b'@count test.in\n')
        args = dict(program='/usr/bin/wc', args=['-c'], stdin_file='test.in')
        call = dict(index=0, id='c', type='function',
                    function=dict(name='run_command', arguments=json.dumps(args)))
        reply(main, dict(tool_calls=[call]), 'tool_calls')
        data = b''
        while not (match := re.search(rb'yes 0 [a-f0-9]{8}', data)):
            assert select.select([run.fd], [], [], 2)[0], data[-150:]
            data += os.read(run.fd, 4096)
        assert reviewer.split('/v1')[0].encode() in data and b'fixture3' not in data
        assert not select.select([judge], [], [], .05)[0]
        os.write(run.fd, match.group()+b'\n')
        reply(judge, dict(content='DENY'), 'stop')
        run()
