"""D13. Only a disposable XDG root and a counting loopback server."""
from session_config import accept_local
import json
import os
from pathlib import Path
import pty
import select
import socket
import subprocess
import sys
import termios


def check_doctor(shell, cfg, history):
    fixture = b'-'.join((b'd13', b'fixture', b'value'))
    os.environ['FIXTURE'] = fixture.decode()
    hit = b'{"data":[{"id":"demo"}]}'
    partial = b'{"has_more":true,"data":[{"id":"demo"}]}'
    empty = b'{"data":[]}'
    stop = b'data: {"choices":[{"index":0,"delta":{"content":"OK"},"finish_reason":"stop"}]}\n\n'
    done = b'data: [DONE]\n\n'
    full = b'@@doctor --full\n'
    basic = b'@@doctor\n'
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        sock.listen()
        sock.settimeout(2)
        url = f'http://127.0.0.1:{sock.getsockname()[1]}'
        config = f'provider="openai-chat"\nbase_url="{url}"\nmodel="demo"\napi_key_env="FIXTURE"\n'

        def accept(chat=False):
            conn = accept_local(run, sock)[0]
            conn.settimeout(2)
            with conn.makefile('rb') as f:
                path = b'POST /chat/completions' if chat else b'GET /models'
                assert f.readline().startswith(path+b' HTTP/')
                headers = dict(line.split(b': ', 1) for line in iter(f.readline, b'\r\n'))
                assert headers[b'authorization'] == b' '.join((b'Bearer', fixture))+b'\r\n'
                if chat:
                    body = f.read(int(headers[b'content-length']))
                    assert json.loads(body) == dict(model='demo', stream=True,
                        messages=[dict(role='user', content='Reply OK.')])
            return conn

        def send(body=hit, code=200):
            with accept() as conn:
                conn.sendall(f'HTTP/1.1 {code} Test\r\nLocation: /private\r\nContent-Length: {len(body)}\r\n\r\n'.encode()+body)

        def status(code, data):
            assert all(x not in data.lower() for x in [fixture, b'authorization', b'private']), data
            assert os.tcgetpgrp(run.fd) == run.pid and termios.tcgetattr(run.fd) == modes
            assert f'result:{code}\r\n'.encode() in run(b'probe $?\n'), data
            assert not select.select([sock], [], [], 0)[0]
            assert not Path(f'/proc/{run.pid}/task/{run.pid}/children').read_text()

        def prompt(body=hit, code=200):
            os.write(run.fd, full)
            send(body, code)
            data = run(prompt=b'[yes/N] > ')
            for item in (url+'/chat/completions', 'default', 'demo', 'openai-chat', '环境变量', '费用'):
                assert item.encode() in data, data
            assert fixture not in data and not select.select([sock], [], [], 0)[0]

        for term in ('dumb', 'xterm'):
            cfg.write_text(config)
            with shell(term) as run:
                run()
                modes = termios.tcgetattr(run.fd)
                data = run(b'@@status\n')
                assert url.encode() not in data and b'openai-chat' in data and b'@@doctor --full' in data
                status(0, data)
                for cmd in (b'@@doctor --full extra', b'@@doctor --bad', b'@@doctor | x',
                            b'@@doctor > marker', b'@@doctor $FIXTURE', b'@@status x'):
                    status(2, run(cmd+b'\n'))
                assert not Path('marker').exists()
                if term == 'xterm':
                    run(b'@', b'\x1b[7C')
                    run(b'@', b'\x1b[8C')
                    run(b'\n', b'Esc')
                    for byte in b'doctor':
                        data = run(bytes([byte]), b'Esc')
                    assert b'> @@doctor ' in data and b'@@doctor --full' in data
                    os.write(run.fd, b'\n')
                else:
                    os.write(run.fd, basic)
                send()
                data = run()
                assert '命中'.encode() in data and url.encode() not in data
                assert run(b"@@model --capabilities\n").count("未知".encode()) == 6
                status(0, data)
                prompt()
                status(0, run(b'no\n'))
                if term == 'xterm':
                    continue
                cfg.unlink()
                status(1, run(full))
                cfg.write_text(config)
                cfg.chmod(0o666)
                status(1, run(full))
                cfg.chmod(0o600)
                cfg.write_text(config.replace('demo', fixture.decode()))
                status(1, run(full))
                cfg.write_text(config.replace('FIXTURE', 'MISSING'))
                status(1, run(full))
                cfg.write_text(config)
                run(b'probe "first\n', b'\r\n> ')
                assert b'first\r\n@@doctor' in run(b'@@doctor"\n')
                status(0, run(b'/bin/echo ok\n'))
                for code, label in [(401,'认证'), (403,'认证'), (429,'限流'), (302,'重定向'),
                                    (404,'不支持'), (405,'不支持'), (501,'不支持'), (200,'格式')]:
                    os.write(run.fd, basic if label == '不支持' else full)
                    send(b'private '+fixture, code)
                    data = run()
                    assert label.encode() in data, data
                    status(1, data)
                for body, label in [(partial, '不完整'), (empty, '为空'),
                                    (b'{"data":[{"id":"other"}]}', '@@models'), (None, '过大')]:
                    os.write(run.fd, basic if body in (partial, empty) else full)
                    if body is None:
                        with accept() as conn:
                            conn.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: 1048577\r\n\r\n')
                    else:
                        send(body)
                    data = run()
                    assert label.encode() in data, data
                    status(1, data)
                for answer in (b'\n', b'YES\n', b'yes!\n', b'\x1b', b'\x04', b'\x03'):
                    prompt(partial)
                    status(130 if answer == b'\x03' else 0, run(answer))
                for body, code, stream, result in [
                        (hit, 200, stop+done, 0), (b'', 404, stop+done, 0),
                        (empty, 200, stop, 1), (partial, 200, stop+done, 0),
                        (hit, 200, stop.replace(b'OK', fixture)+done, 1),
                        (hit, 200, stop.replace(b'OK', b'\\u001b')+done, 1)]:
                    prompt(body, code)
                    os.write(run.fd, b'yes\n')
                    with accept(True) as conn:
                        conn.sendall(b'HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n'+stream)
                    status(result, run())
                    assert run(b"@@models --capabilities\n").count("已验证".encode()) == 2
                for chat in (False, True):
                    for interrupt in (True, False):
                        if chat:
                            prompt()
                        os.write(run.fd, b'yes\n' if chat else full)
                        with accept(chat) as conn:
                            if chat:
                                conn.sendall(b'HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n'+stop)
                            data = run(b'\x03' if interrupt else b'', timeout=1 if interrupt else 7)
                            try:
                                assert conn.recv(1) == b''
                            except ConnectionResetError:
                                pass  # unread SSE bytes can cause RST on cancellation
                            status(130 if interrupt else 124, data)
                            assert run(b'@@models --capabilities\n').count("已验证".encode()) == 2
        assert b'@@doctor' not in history.read_bytes() and fixture not in history.read_bytes()
        env = dict(os.environ, XDG_CONFIG_HOME=str(cfg.parent.parent))
        for args, stdin in [(['-c', '@@doctor'], b''), ([], full)]:
            p = subprocess.run([sys.argv[1], *args], input=stdin, capture_output=True, env=env, timeout=3)
            assert p.returncode == 127
        master, slave = pty.openpty()
        try:
            with subprocess.Popen([sys.argv[1]], stdin=slave, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE, start_new_session=True, env=env) as p:
                try:
                    os.write(master, full+b'exit\n')
                    send()
                    _, err = p.communicate(timeout=3)
                    assert p.returncode == 1 and '前台控制终端'.encode() in err
                finally:
                    p.kill()
        finally:
            os.close(master)
            os.close(slave)
        assert not select.select([sock], [], [], 0)[0]
