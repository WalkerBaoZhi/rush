"""A4: one real process per task, no credentials or external hosts."""
from contextlib import contextmanager
from pathlib import Path
import json
import os
import select
import signal
import socket
import subprocess
import sys
import tempfile

RUSH = os.path.abspath(sys.argv[1])
TASK = "  测试 $HOME | touch marker  "
HEAD = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=UTF-8\r\nConnection: close\r\n\r\n"


def event(delta, reason=None):
    choice = dict(index=0, delta=delta, finish_reason=reason)
    data = json.dumps(dict(choices=[choice]), ensure_ascii=False)
    return f"data: {data}\r\n\r\n".encode()


FIRST = event(dict(content="首"))
END = event({}, "stop") + b"data: [DONE]\n\n"


@contextmanager
def task(path="/v1/", scheme="http"):
    config.write_text(f"provider='openai-chat'\nmodel='fixture'\n"
                      f"base_url='{scheme}://{host}{path}'\napi_key_env='TEST_KEY'\n")
    proc = subprocess.Popen([RUSH, "-a", TASK], cwd=root, env=env,
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE)
    try:
        with listener.accept()[0] as conn:
            conn.settimeout(3)
            if scheme == "http":
                with conn.makefile("rb") as stream:
                    assert stream.readline() == b"POST /v1/chat/completions HTTP/1.1\r\n"
                    headers = {}
                    for line in iter(stream.readline, b"\r\n"):
                        key, val = line.split(b":", 1)
                        headers[key.lower()] = val.strip()
                    assert headers[b"authorization"] == b"Bearer fake-secret"
                    assert json.loads(stream.read(int(headers[b"content-length"]))) == {
                        "model": "fixture", "stream": True,
                        "messages": [{"role": "user", "content": TASK}]
                    }
            yield proc, conn
        assert not select.select([listener], [], [], 0)[0], "unexpected replay"
    finally:
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=3)


def check(proc, code, output=b""):
    out, err = proc.communicate(timeout=3)
    assert (proc.returncode, out) == (code, output), (proc.returncode, out, err)
    assert b"fake-secret" not in err and b"private" not in err
    assert not (root / "marker").exists()


def exercise():
    config.write_text(f"provider='openai-chat'\nmodel='fixture'\nbase_url='http://{host}'\n")
    for args, data, code in [(["/bin/true"], b"", 0), (["-c", "exit 7"], b"", 7),
                             ([], b"exit 3\n", 3), (["-a", " "], b"", 2),
                             (["missing-rush-test"], b"", 127)]:
        result = subprocess.run([RUSH, *args], cwd=root, env=env, input=data,
                                capture_output=True, timeout=3)
        assert result.returncode == code and not result.stdout
    assert not select.select([listener], [], [], 0)[0], "ordinary command connected"

    with socket.socket() as refused:
        refused.bind(("127.0.0.1", 0))
        port = refused.getsockname()[1]
        config.write_text(f"provider='openai-chat'\nmodel='fixture'\nbase_url='http://127.0.0.1:{port}'\n")
        result = subprocess.run([RUSH, "-a", TASK], cwd=root, env=env, input=b"",
                                capture_output=True, timeout=3)
        assert result.returncode == 1 and not result.stdout
        assert "模型请求失败".encode() in result.stderr

    with task("/v1/chat/completions/") as (proc, conn):
        split = FIRST.index("首".encode()) + 1
        conn.sendall(HEAD + b": ping\r\n\r\n" + FIRST[:split])
        conn.sendall(FIRST[split:])
        assert select.select([proc.stdout], [], [], 3)[0]
        assert os.read(proc.stdout.fileno(), 3) == "首".encode()
        conn.sendall(event(dict(content="段\x1b")) + END)
        check(proc, 0, "段\\u{1b}".encode())

    for status in [307, 401, 429, 503]:
        with task() as (proc, conn):
            conn.sendall(f"HTTP/1.1 {status} private\r\nLocation: http://{host}/other\r\n"
                         "Content-Length: 7\r\n\r\nprivate".encode())
            check(proc, 1)

    tool = event({"tool_calls": [{"index": 0, "function": {"arguments": "{\"cmd\":"}}]})
    tool += event({"tool_calls": [{"index": 0, "function": {"arguments": "\"touch marker\"}"}}]})
    for tail in [b"", b"data: private\n\n", b"data: [DONE]\n\n", tool + END,
                 event({}, "stop"), event({}, "length") + END]:
        with task() as (proc, conn):
            conn.sendall(HEAD + FIRST + tail)
            conn.shutdown(socket.SHUT_WR)
            check(proc, 1, "首".encode())

    for phase in ["tls", "headers", "body"]:
        with task(scheme="https" if phase == "tls" else "http") as (proc, conn):
            if phase == "tls":
                assert conn.recv(4096)
            if phase == "body":
                conn.sendall(HEAD + FIRST)
                assert select.select([proc.stdout], [], [], 3)[0]
            assert len(list(Path("/proc", str(proc.pid), "task").iterdir())) == 1
            proc.send_signal(signal.SIGINT)
            check(proc, 130, "首".encode() if phase == "body" else b"")
            assert conn.recv(1) == b""
    subprocess.run([RUSH, "/bin/true"], cwd=root, env=env, timeout=3, check=True)


with tempfile.TemporaryDirectory() as directory, socket.socket() as listener:
    root = Path(directory)
    config = root / ".config/rush/config.toml"
    config.parent.mkdir(parents=True)
    listener.bind(("127.0.0.1", 0))
    listener.listen()
    listener.settimeout(4)
    host = "127.0.0.1:%d" % listener.getsockname()[1]
    env = dict(HOME=directory, PATH="/bin", TEST_KEY="fake-secret",
               HTTP_PROXY="http://127.0.0.1:1", http_proxy="http://127.0.0.1:1")
    exercise()
