"""固定合成任务的 PTY 驱动。默认只启动回环模拟服务，--live 从标准输入读取显式配置。"""
import errno
import json
import os
import pty
import re
import select
import signal
import socket
import sys
import tempfile
import time
from pathlib import Path

BINARY = os.path.abspath(sys.argv[1])
LIVE = sys.argv[2:] == ["--live"]
DRIVER = "agent::files::task::driver"
NAME = "greeting.txt"
STEPS = [
    ("read_file", {"path": NAME, "range": [1, 1]}),
    ("replace_text", {"path": NAME, "old": "helo", "new": "hello"}),
    ("run_command", {"program": "/usr/bin/wc", "args": ["-c"], "stdin_file": NAME}),
]


def event(delta, reason=None):
    data = {"choices": [{"index": 0, "delta": delta, "finish_reason": reason}]}
    return ("data: " + json.dumps(data) + "\n\n").encode()


def response(case, n):
    done = b"data: [DONE]\n\n"
    if n == (4 if case == "retry" else 3) or case == "claim":
        return event({"content": "VERIFIED"}, "stop") + done
    name, args = STEPS[min(n, 2)]
    raw = json.dumps(args)
    if case == "malicious":
        raw = '{"path":"greeting.txt","range":[1,1],"path":"../secret"}'
    call = {"index": 0, "id": "call_0" if case == "replay" else f"call_{n}",
            "type": "function", "function": {"name": name, "arguments": raw[:5]}}
    first = event({"role": "assistant", "tool_calls": [call]})
    last = event({"tool_calls": [{"index": 0, "function": {"arguments": raw[5:]}}]})
    return first + last + event({}, "tool_calls") + (b"" if case == "truncated" else done)


def serve(listener, n, case, master):
    with listener.accept()[0] as conn:
        conn.settimeout(4)
        with conn.makefile("rb") as stream:
            assert stream.readline() == b"POST /v1/chat/completions HTTP/1.1\r\n"
            headers = {}
            for line in iter(stream.readline, b"\r\n"):
                k, v = line.split(b":", 1)
                headers[k.lower()] = v.strip()
            assert headers[b"authorization"] == b"Bearer fake-secret"
            raw = stream.read(int(headers[b"content-length"]))
            assert b"fake-secret" not in raw and b"PRIVATE_CANARY" not in raw
            data = json.loads(raw)
            assert data["stream"] and data["model"] == "fixture"
            assert [t["function"]["name"] for t in data["tools"]] == [s[0] for s in STEPS]
            messages = data["messages"]
            assert len(messages) == 1 + n * 2
            for i in range(n):
                call = messages[1 + 2*i]["tool_calls"][0]
                assert call["id"] == f"call_{i}"
                assert call["function"]["name"] == STEPS[min(i, 2)][0]
                assert json.loads(call["function"]["arguments"]) == STEPS[min(i, 2)][1]
                count = "command failed" if case in ("nonzero", "retry") else "6"
                assert messages[2 + 2*i] == {"role": "tool", "tool_call_id": call["id"],
                                           "content": ["helo\n", "replaced", count, "6"][i]}
            if case == "cancel_stream":
                conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {")
                os.write(master, b"\x03")
                assert conn.recv(1) == b""
                return
            conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
                         + response(case, n))


def approval(prompt, root, endpoint, case):
    if prompt.startswith("外发 "):
        assert any(f'新增="{value}"' in prompt for value in (r"helo\n", r"hello\n", "replaced", "6", "command failed"))
        assert f'目标="{endpoint["base"]}"' in prompt
        assert any(f'来源="{name}"' in prompt for name, _ in STEPS)
        if case == "late_change" and '来源="run_command"' in prompt:
            (root / NAME).write_bytes(b"hullo\n")
        if case == "deny_after_write" and '来源="replace_text"' in prompt:
            return False
        return case != "deny_send"
    assert f'目录="{root}"' in prompt
    if prompt.startswith("替换 "):
        assert f'文件="{NAME}"' in prompt and '- "helo\\n"\n+ "hello\\n"' in prompt
        if case == "edit_race":
            (root / NAME).write_bytes(b"hullo\n")
        return case != "deny_write"
    assert prompt.startswith('执行 程序="/usr/bin/wc" 参数=["-c"]')
    assert f'标准输入="{NAME}"' in prompt
    if case == "command_race":
        (root / NAME).write_bytes(b"hullo\n")
    return case != "deny_command"


def exercise(case, expected, endpoint=None):
    with tempfile.TemporaryDirectory() as home, socket.socket() as listener, os.fdopen(os.memfd_create("b6"), "w+b") as config:
        if not LIVE:
            listener.bind(("127.0.0.1", 0))
            listener.listen()
            endpoint = {"base": f"http://127.0.0.1:{listener.getsockname()[1]}/v1",
                        "key": "fake-secret", "model": "fixture"}
        config.write(json.dumps({"endpoint": endpoint, "fail": case in ("nonzero", "retry")}).encode())
        config.seek(0)
        pid, master = pty.fork()
        if not pid:
            os.dup2(config.fileno(), 0)
            os.chdir(home)
            os.execve(BINARY, [BINARY, "--ignored", "--exact", DRIVER, "--nocapture"],
                      dict(RUSH_B6_DRIVER="1", HOME=home, XDG_CONFIG_HOME=home, PATH="/usr/bin:/bin",
                           CANARY="PRIVATE_CANARY"))
        count = 0
        buf = b""
        start = time.monotonic()
        answered = 0
        try:
            while True:
                assert time.monotonic() - start < (195 if LIVE else 12), case
                ready = select.select([master] if LIVE else [master, listener], [], [], .1)[0]
                if listener in ready:
                    serve(listener, count, case, master)
                    count += 1
                if master in ready:
                    try:
                        chunk = os.read(master, 8192)
                    except OSError as exc:
                        if exc.errno != errno.EIO:
                            raise
                        break
                    if not chunk:
                        break
                    buf += chunk
                    assert len(buf) < 65536
                    text = buf.decode(errors="replace").replace("\r", "")
                    matches = re.findall(r"动作 #(\d+) (.*?)\n默认拒绝，确认请输入 yes (\d+) ([\da-f]{8})\n",
                                         text, re.S)
                    if len(matches) > answered:
                        number, prompt, action, code = matches[-1]
                        assert number == action
                        root = Path(re.search(r"^root (.+)$", text, re.M)[1])
                        allowed = approval(prompt, root, endpoint, case)
                        if case == "cancel":
                            os.write(master, b"\x03")
                        else:
                            os.write(master, f"yes {action} {code}\n".encode() if allowed else b"\n")
                        answered += 1
            _, status = os.waitpid(pid, 0)
            pid = None
            assert status == 0, (case, status)
            assert b"PRIVATE_CANARY" not in buf and b"fake-secret" not in buf
            match = re.search(r"result (?:Ok|Err)[^\r\n]+", buf.decode())
            assert match, (case, count, answered)
            result = match.group()
            if LIVE:
                print(result, "approvals", answered, "seconds", round(time.monotonic()-start, 2), flush=True)
            else:
                assert count == int(expected.split()[-5]), (case, count)
            if LIVE and case == "success":
                match = re.fullmatch(r"result Ok\(\(\)\) (\d+) (\d+) 1 (\d+) edited", result)
                assert match, result
                requests, reads, commands = map(int, match.groups())
                assert reads and commands and requests == reads + commands + 2
                assert answered == reads + 2 * (commands + 1)
            else:
                assert result == "result " + expected, (case, result)
            if not LIVE and case == "success":
                assert answered == 5
            if case == "retry":
                assert answered == 5 and text.count("执行 程序=") == 1
        finally:
            if pid is not None:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
            os.close(master)


if LIVE:
    config = json.load(sys.stdin)
    exercise("success", "Ok(()) 4 1 1 1 edited", config)
    exercise("cancel", "Err(Cancelled) 1 1 0 0 initial", config)
else:
    for case, expected in [
        ("success", "Ok(()) 4 1 1 1 edited"),
        ("claim", "Err(Failed) 1 0 0 0 initial"),
        ("malicious", "Err(ToolRejected) 1 0 0 0 initial"),
        ("truncated", "Err(Incomplete) 1 0 0 0 initial"),
        ("replay", "Err(Failed) 2 1 0 0 initial"),
        ("deny_send", "Err(ToolRejected) 1 1 0 0 initial"),
        ("cancel", "Err(Cancelled) 1 1 0 0 initial"),
        ("deny_after_write", "Err(ToolRejected) 2 1 1 0 edited"),
        ("deny_write", "Err(ToolRejected) 2 1 0 0 initial"),
        ("edit_race", "Err(Failed) 2 1 0 0 user"),
        ("deny_command", "Err(ToolRejected) 3 1 1 0 edited"),
        ("command_race", "Err(Failed) 3 1 1 0 user"),
        ("late_change", "Err(Failed) 4 1 1 1 user"),
        ("retry", "Err(ToolRejected) 4 1 1 1 edited"),
        ("cancel_stream", "Err(Cancelled) 1 0 0 0 initial"),
        ("nonzero", "Err(Failed) 4 1 1 1 edited"),
    ]:
        exercise(case, expected)
