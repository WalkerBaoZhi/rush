"""D4 private session delivery with only an isolated loopback listener."""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile

with tempfile.TemporaryDirectory() as tmp, socket.socket() as server:
    server.bind(('127.0.0.1', 0))
    server.listen()
    server.settimeout(5)
    root = Path(tmp)
    directory = root / 'rush'
    directory.mkdir()
    config = directory / 'config.toml'
    config.write_text("version=2\n[agent]\nprovider='demo'\nmodel='local'\n"
                      "[providers.offline]\nprotocol='openai-chat'\nbase_url='http://127.0.0.1:1'\napi_key_env='MISSING'\n"
                      "[providers.demo]\nprotocol='openai-chat'\napi_key_env='D4_ENV'\n"
                      f"base_url='http://127.0.0.1:{server.getsockname()[1]}'\n")
    (root / 'inspect_fds.py').write_text(
        "import os\nassert not any(int(fd)>2 and os.path.exists('/proc/self/fd/'+fd)"
        " for fd in os.listdir('/proc/self/fd'))\n")
    value = b'ephemeral-456'
    proc = subprocess.Popen([sys.argv[1], '--ignored', '--nocapture', '--test-threads=1',
                             'credential_tests::session_driver'], cwd=root,
                            env=dict(XDG_CONFIG_HOME=tmp, D4_ENV='preserved'),
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            start_new_session=True)
    try:
        for i, method in enumerate([b'GET', b'GET', b'POST', b'GET']):
            with server.accept()[0] as conn:
                conn.settimeout(3)
                with conn.makefile('rb') as stream:
                    assert stream.readline().startswith(method)
                    headers = dict(line.strip().split(b': ', 1)
                                   for line in iter(stream.readline, b'\r\n'))
                    assert headers[b'authorization'] == b' '.join([b'Bearer', value])
                    request = stream.read(int(headers.get(b'content-length', 0)))
                    assert value not in request
                    if method == b'POST':
                        assert json.loads(request)['model'] == 'session-model'
                tasks = Path(f'/proc/{proc.pid}/task')
                children = [pid for task in tasks.iterdir()
                            for pid in (task/'children').read_text().split()]
                assert len(children) == 1
                child = Path('/proc') / children[0]
                for path in [child, tasks.parent]:
                    for name in ['cmdline', 'environ']:
                        data = (path/name).read_bytes()
                        assert value not in data and b'session-model' not in data
                    stdio = {os.readlink(path/'fd'/str(i)) for i in range(3)}
                    for fd in (path/'fd').iterdir():
                        if int(fd.name) > 2:
                            target = os.readlink(fd)
                            assert not target.startswith('pipe:') or target in stdio
                if method == b'POST':
                    mime = b'text/event-stream'
                    body = (b'data: {"choices":[{"index":0,"delta":{"content":"' + value +
                            b'"},"finish_reason":null}]}\n\ndata: [DONE]\n\n')
                else:
                    mime = b'application/json'
                    body = b'{"data":[{"id":"listed"}]}'
                    if i == 0:
                        body = b'{"data":[],"has_more":true}'
                    elif i == 1:
                        body = b'{"data":[{"id":"session-model"}]}'
                conn.sendall(b'HTTP/1.1 200 OK\r\nContent-Type: ' + mime +
                             b'\r\nConnection: close\r\n\r\n' + body)
        out, err = proc.communicate(timeout=5)
        assert value not in out + err
        assert proc.returncode == 0 and b'listed' in out and b'D4_ENV=preserved' in out, (out, err)
        assert list(directory.iterdir()) == [config] and value not in config.read_bytes()
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=3)
