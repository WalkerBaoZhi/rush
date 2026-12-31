"""A4/A5: one real process per task, no credentials or external hosts."""
from contextlib import contextmanager
from pathlib import Path
import fcntl
import json
import pty
import termios
import time
import os
import select
import signal
import socket
import subprocess
import sys
import tempfile

RUSH = os.path.abspath(sys.argv[1])
TASK = "  测试 v1.1 $HOME | touch marker  "
TEXT = "解释管道"
BASIC_TOOLS = {"read_file", "search_text", "replace_text", "run_command"}
HEAD = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=UTF-8\r\nConnection: close\r\n\r\n"


def event(delta, reason=None):
    choice = dict(index=0, delta=delta, finish_reason=reason)
    data = json.dumps(dict(choices=[choice]), ensure_ascii=False)
    return f"data: {data}\r\n\r\n".encode()


FIRST = event(dict(content="首"))
END = event({}, "stop") + b"data: [DONE]\n\n"


def read_request(conn):
    with conn.makefile("rb") as stream:
        assert stream.readline() == b"POST /v1/chat/completions HTTP/1.1\r\n"
        headers = {}
        for line in iter(stream.readline, b"\r\n"):
            key, val = line.split(b":", 1)
            headers[key.lower()] = val.strip()
        return headers, json.loads(stream.read(int(headers[b"content-length"])))


@contextmanager
def task(path="/v1/", scheme="http", command=None, merged=False, stdout=subprocess.PIPE, multi=False, prompt=TASK, allow=False):
    header = ("version=2\n[agent]\nprovider='chosen'\nmodel='fixture'\n"
              "[providers.alt]\nprotocol='openai-chat'\nbase_url='http://127.0.0.1'\n"
              "api_key_env='UNSET'\n[providers.chosen]\nprotocol='openai-chat'\n"
              if multi else "provider='openai-chat'\nmodel='fixture'\n")
    reference = "api_key_env='TEST_KEY'"
    child_env = env.copy()
    if multi == 'file':
        version = '1' * 32
        reference = f"credential='file:{version}'"
        slot = config.parent / f'credential-chosen-{version}'
        slot.touch(mode=0o600)
        slot.write_text(child_env.pop('TEST_KEY'))
        header = header.replace("api_key_env='UNSET'", reference)
    config.write_text(header + f"base_url='{scheme}://{host}{path}'\n{reference}\n")
    if allow:
        with config.open("a") as file:
            file.write(f"""
[permissions]
mode="auto"
[permissions.auto]
workspace="{root}"
endpoint="http://{host}/v1/"
model="fixture"
commands=[["/usr/bin/ls","-1"]]
send_results=["run_command"]
fallback="deny"
""")
    expected = "deadline" if command else prompt
    proc = subprocess.Popen(command or [RUSH, "-a", prompt], cwd=root, env=child_env,
                            stdin=subprocess.DEVNULL, stdout=stdout,
                            stderr=subprocess.STDOUT if merged else subprocess.PIPE)
    try:
        with listener.accept()[0] as conn:
            conn.settimeout(3)
            if scheme == "http":
                headers, body = read_request(conn)
                assert headers[b"authorization"] == b"Bearer fake-secret"
                assert body["model"] == "fixture" and body["stream"]
                assert body["messages"][-1] == {"role":"user","content":expected}
                assert {t["function"]["name"] for t in body["tools"]} == BASIC_TOOLS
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
    assert host.encode() not in err
    assert not (root / "marker").exists()


def test_command(mode):
    command = None
    if mode == "deadline":
        command = [RUSH, "--exact", "agent::tests::full_pipe_deadline", "--nocapture"]
        env["RUSH_TEST_PIPE_PORT"] = str(listener.getsockname()[1])
    return command


def full_pipe(mode):
    with task(prompt=TEXT, command=test_command(mode), merged=mode == "merged") as (proc, conn):
        # 缩小管道，保留读端。等待可读字节达到容量，不以固定延时推断背压。
        fd = proc.stdout.fileno()
        if mode in ("deadline", "merged"):
            # 先取走 libtest 的测试头或端点提示。此时服务端尚未发送任何响应。
            while select.select([fd], [], [], 0)[0]:
                assert os.read(fd, 4096)
        capacity = fcntl.fcntl(fd, fcntl.F_SETPIPE_SZ, 4096)
        parts = [str(i) + "中" * 4096 for i in range(6)]
        conn.sendall(HEAD + b"".join(event(dict(content=x)) for x in parts) + END)
        end = time.monotonic() + 3
        while int.from_bytes(fcntl.ioctl(fd, termios.FIONREAD, bytes(4)), sys.byteorder) < capacity:
            assert time.monotonic() < end and proc.poll() is None, "pipe did not fill"
            time.sleep(0.005)
        if mode == "resume":
            check(proc, 0, "".join(parts).encode())
            return
        if mode == "broken":
            proc.stdout.close()
            assert proc.wait(timeout=3) == 1
            assert "输出管道已关闭".encode() in proc.stderr.read()
            return
        if mode != "deadline":
            proc.send_signal(signal.SIGINT)
        # communicate 会排空管道，必须先等进程自行退出。
        assert proc.wait(timeout=3) == (124 if mode == "deadline" else 130)
        if proc.stderr:
            message = proc.stderr.read()
            assert b"fake-secret" not in message
            assert ("任务超时" if mode == "deadline" else "任务已取消").encode() in message


@contextmanager
def output_pair(kind):
    if kind == "socket":
        reader, writer = socket.socketpair()
        with reader, writer:
            writer.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 4096)
            yield reader.fileno(), writer.fileno()
    else:
        master, slave = pty.openpty()
        try:
            yield master, slave
        finally:
            os.close(slave)
            os.close(master)


def stalled_output(kind, mode):
    with output_pair(kind) as (reader, writer):
        def state():
            flags = fcntl.fcntl(writer, fcntl.F_GETFL)
            return flags, termios.tcgetattr(writer) if kind == "pty" else None

        original = state()
        with task(prompt=TEXT, command=test_command(mode), stdout=writer) as (proc, conn):
            if mode == "deadline":
                # 子进程测试框架的标题在收到请求时已经写出。
                while select.select([reader], [], [], 0)[0]:
                    assert os.read(reader, 4096)
            parts = [str(i) + "中" * 4096 for i in range(6)]
            conn.sendall(HEAD + b"".join(event(dict(content=x)) for x in parts) + END)
            # PTY 的可写通知不可靠。检查接收队列已有部分数据并停止增长；
            # 未排空前进程必须仍在等待，不能靠提前退出通过取消测试。
            def queued():
                return int.from_bytes(fcntl.ioctl(reader, termios.FIONREAD, bytes(4)), sys.byteorder)

            assert select.select([reader], [], [], 3)[0]
            end = time.monotonic() + 2
            expected = "".join(parts).encode()
            while True:
                count = queued()
                time.sleep(0.05)
                assert proc.poll() is None and time.monotonic() < end, "not blocked"
                if 0 < count < len(expected) and queued() == count:
                    break
            assert state() == original
            if mode == "resume":
                data = bytearray()
                while len(data) < len(expected):
                    assert select.select([reader], [], [], 3)[0]
                    data.extend(os.read(reader, 8192))
                assert proc.wait(timeout=3) == 0 and data == expected
                assert not select.select([reader], [], [], 0)[0]
            else:
                if mode == "cancel":
                    proc.send_signal(signal.SIGINT)
                assert proc.wait(timeout=3) == (130 if mode == "cancel" else 124)
            assert state() == original
            assert b"fake-secret" not in proc.stderr.read()


def closed_stderr(mode):
    with task(prompt=TEXT, command=test_command(mode)) as (proc, conn):
        # 已收到完整 POST，初始端点提示已写出。在任务结束前关闭唯一读端。
        proc.stderr.close()
        if mode == "cancel":
            proc.send_signal(signal.SIGINT)
        status = proc.wait(timeout=3)
        assert status == (130 if mode == "cancel" else 124), status
        assert conn.recv(1) == b""


def controlling_terminal():
    config.write_text(f"provider='openai-chat'\nmodel='fixture'\nbase_url='http://{host}/v1'\n")
    (root / "agent").symlink_to(RUSH)
    pid, tty = pty.fork()
    if not pid:
        os.chdir(root)
        os.execve(RUSH, [RUSH], env)

    def read_until(suffix):
        buf = b""
        end = time.monotonic() + 3
        while not buf.endswith(suffix):
            assert select.select([tty], [], [], max(0, end - time.monotonic()))[0], buf
            buf += os.read(tty, 4096)
        return buf

    try:
        read_until(b"rush> ")
        original = termios.tcgetattr(tty)
        os.write(tty, ("./agent -a " + TEXT + "\n").encode())
        with listener.accept()[0] as conn:
            conn.settimeout(3)
            read_request(conn)
            conn.sendall(HEAD + FIRST)
            # PTY 同时携带命令回显和诊断，在恢复提示符时一起检查正文。
            assert os.tcgetpgrp(tty) != pid
            assert os.listdir(f"/proc/{pid}/task") == [str(pid)]
            os.write(tty, b"\x03")
            assert "首".encode() not in read_until(b"rush> ")
            try:
                assert conn.recv(1) == b"", "agent connection still open after Ctrl+C"
            except ConnectionResetError:
                pass  # 取消时若仍有未读响应，内核可发送 RST。
            assert os.tcgetpgrp(tty) == pid and termios.tcgetattr(tty) == original
        assert os.listdir(f"/proc/{pid}/task") == [str(pid)]
        os.write(tty, b"/bin/echo $? restored\n")
        assert b"\r\n130 restored\r\n" in read_until(b"rush> ")
        os.write(tty, b"exit\n")
        end = time.monotonic() + 3
        while True:
            child, status = os.waitpid(pid, os.WNOHANG)
            if child:
                pid = None
                assert status == 0
                break
            assert time.monotonic() < end, "shell did not exit"
            time.sleep(0.01)
    finally:
        os.close(tty)
        if pid is not None:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)


def measure():
    block = event(dict(content="a"*8192))
    for _ in range(3):
        start = time.monotonic()
        with task(prompt=TEXT) as (proc, conn):
            conn.sendall(HEAD)
            stamps = []
            for _ in range(64):
                conn.sendall(block)
                assert not select.select([proc.stdout], [], [], 0)[0]
                stamps.append(time.monotonic())
            peak = next(line.strip() for line in Path(f"/proc/{proc.pid}/status").read_text().splitlines()
                        if line.startswith("VmHWM"))
            conn.sendall(END)
            check(proc, 0, b"a" * (512 * 1024))
            gaps = [b-a for a,b in zip(stamps, stamps[1:])]
            print(len(block), 64*len(block)+len(END), peak, "send first/max gap ms",
                  round(1000*(stamps[0]-start), 2), round(1000*max(gaps), 2))
        with task(prompt=TEXT) as (proc, conn):
            start = time.monotonic()
            proc.send_signal(signal.SIGINT)
            check(proc, 130)
            assert conn.recv(1) == b""
            print("cancel ms", round(1000*(time.monotonic()-start), 2))


def router_cases(watch):
    request = "帮我添加清华的软件源"
    isolated = dict(env, PATH=str(root), TERM="dumb")

    def quiet():
        assert not select.select([listener, watch], [], [], 0)[0]

    def respond(task):
        with listener.accept()[0] as conn:
            conn.settimeout(3)
            headers, body = read_request(conn)
            assert headers[b"authorization"] == b"Bearer fake-secret"
            assert body["messages"][-1:] == [{"role": "user", "content": task}]
            assert {t["function"]["name"] for t in body["tools"]} == BASIC_TOOLS
            conn.sendall(HEAD + FIRST + END)

    def cli(args, code, data=b"", task=None, path=str(root)):
        with subprocess.Popen([RUSH, *args], cwd=root, env=dict(isolated, PATH=path),
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE) as child:
            try:
                if task:
                    respond(task)
                out, err = child.communicate(data, timeout=3)
            finally:
                if child.poll() is None:
                    child.kill()
        assert (child.returncode, out) == (code, "首".encode() if task else b""), (args, out, err)
        if code == 2:
            assert b"rush -a" in err and b"rush --" in err
        elif task:
            assert b"fixture" in err and b"fake-secret" not in err
        elif not code:
            assert not err, err
        else:
            assert b"rush" in err
        if task:
            os.read(watch, 4096)
        quiet()

    def prompt(answer, code, arg="中文", send=False):
        master, slave = pty.openpty()
        original = termios.tcgetattr(slave)

        def control():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        try:
            with subprocess.Popen([RUSH, *([arg] if arg else [])], cwd=root, env=isolated,
                                  stdin=slave, stdout=slave, stderr=slave, preexec_fn=control) as child:
                try:
                    buf = b""
                    until = time.monotonic() + 3
                    while not buf.endswith(b"> "):
                        assert time.monotonic() < until and select.select([master], [], [], 3)[0], buf
                        buf += os.read(master, 4096)
                    if "\x1b" in arg:
                        assert b"\x1b" not in buf and b"\\u{1b}" in buf, buf
                    os.write(master, answer)
                    if send:
                        respond(arg)
                    assert child.wait(timeout=3) == code, (answer, child.returncode)
                    assert termios.tcgetattr(slave) == original
                finally:
                    if child.poll() is None:
                        child.kill()
        finally:
            os.close(master)
            os.close(slave)
        if send:
            os.read(watch, 4096)
        quiet()

    for name in ("修一下", request):
        cli(["--", name], 127)
    for name in ("gti", "gti status", "ls -la", "echo a | wc -l"):
        cli([name], 127)
    cli(["gti", "status"], 127)
    cli([request, "x"], 127)
    cli(["-c", request], 127)
    cli([], 127, (request + "\n").encode())
    prompt((request + "\nexit 0\n").encode(), 0, "")
    for name in ("中文", "disk usage summary"):
        cli([name], 2)
    for answer, code in [(b"p\n", 127), (b" PROGRAM \n", 127), (b"\n", 1),
                         (b"no\n", 1), (b"\x04", 1), (b"\x03", 130)]:
        prompt(answer, code)
    prompt(b"\n", 1, "é\x1b[31m")
    (root / "gti").symlink_to("/bin/true")
    cli(["gti"], 127, path="")
    (root / "gti").unlink()
    (root / "blocked").touch()
    cli(["blocked"], 126)
    for name in ("修一下", "a b", "中文", os.fsdecode(b"x\xff")):
        file = root / name
        file.symlink_to("/bin/true")
        cli([name], 0)
        cli([file], 0)
        if name == "修一下":
            cli([name], 0, path=":/bin")
        file.unlink()
    cli([request], 0, task=request)
    cli(["-a", "检查状态"], 0, task="检查状态")
    for answer in (b"a\n", b" Agent \n"):
        prompt(answer, 0, send=True)


def shell_isolation():
    # Linux IN_ACCESS detects reads even if parsing fails before any HTTP call.
    import ctypes
    libc = ctypes.CDLL(None, use_errno=True)
    version = "1" * 32
    slot = config.parent / f"credential-chosen-{version}"
    slot.touch(mode=0o600)
    slot.write_text("fake-secret")
    config.write_text("version=2\n[agent]\nprovider='chosen'\nmodel='fixture'\n"
                      "[providers.chosen]\nprotocol='openai-chat'\n"
                      f"base_url='http://{host}/v1/'\ncredential='file:{version}'\n")
    watch = libc.inotify_init1(os.O_CLOEXEC | os.O_NONBLOCK)
    assert watch >= 0
    try:
        ids = {libc.inotify_add_watch(watch, os.fsencode(p), 0x21) for p in (config, slot)}
        assert -1 not in ids and len(ids) == 2
        router_cases(watch)
        for name in ("@probe", "@@help"):
            fake = root / name
            fake.write_text('#!/bin/sh\nprintf "%s\\0" "$@"\n')
            fake.chmod(0o700)
        (root / "one.s5").touch()
        script = "export OLDPWD; cd .; cd - >back; PATH= true ~ &&\nfalse || : ~/x; export TEST=~/x\n"
        script += "A=1; export B=2; unset B; C=3 @probe zero >capture\n# ignore @\n@probe one; @@help two &&\n@probe three |\n@@help four\n"
        script += "true &&\n@probe *.s5; false && @probe missing*; true\n"
        script += "alias ax=@probe bx=@@help\nax alias &&\nbx local\nunalias -a\n"
        script += "if true; then\n@probe block\n@@help branch\nfi\n"
        script += "A=$(@probe inside >inner; @@help local >outer)\n"
        for args, data, expected in [
                (["@probe", "*.s5"], b"", b"*.s5\0"),
                (["@probe", ";", "#", "~", ":"], b"", b";\0#\0~\0:\0"),
                (["-c", script], b"", b"one\0two\0four\0one.s5\0alias\0local\0block\0branch\0"),
                ([], script.encode(), b"one\0two\0four\0one.s5\0alias\0local\0block\0branch\0")]:
            result = subprocess.run([RUSH, *args], cwd=root, env=dict(env, PATH=str(root)),
                                    input=data, capture_output=True, timeout=3)
            assert (result.returncode, result.stdout, result.stderr) == (0, expected, b""), result
        blocks = ("if true; then @probe pipe; fi | /bin/cat\n"
                  "for x in bg; do @@help $x; done &\n/bin/sleep 0.2")
        result = subprocess.run([RUSH, "-c", blocks], cwd=root, env=dict(env, PATH=str(root)),
                                capture_output=True, timeout=3)
        assert result.returncode == 0 and result.stdout == b"pipe\0bg\0", result
        assert (root / "inner").read_bytes() == b"inside\0"
        assert (root / "outer").read_bytes() == b"local\0"
        assert not select.select([listener, watch], [], [], 0)[0]
        with task(multi="file") as (proc, conn):
            conn.sendall(HEAD + FIRST + END)
            check(proc, 0, "首".encode())
        import struct
        assert {wd for wd, _, _, _ in struct.iter_unpack("iIII", os.read(watch, 4096))} == ids
    finally:
        os.close(watch)


def answer_cases():
    failures = []
    for prompt, content in [("列出当前目录", ""), ("解释管道", ""), ("解释管道", " \t\n")]:
        with task(prompt=prompt) as (proc, conn):
            conn.sendall(HEAD + event(dict(content=content)) + END)
            out, err = proc.communicate(timeout=3)
            if (proc.returncode != 1 or out or "未通过本地验证".encode() not in err
                    or b"fake-secret" in err):
                failures.append((prompt, content, proc.returncode, out, err))

    for allow in (True, False):
        with task(prompt="解释管道", allow=allow, multi=True) as (proc, conn):
            call = dict(index=0, id="x", type="function", function=dict(
                name="run_command", arguments=json.dumps(dict(program="/usr/bin/ls", args=["-1"]))))
            conn.sendall(HEAD + event(dict(content="已处理")))
            conn.sendall(event(dict(tool_calls=[call]), "tool_calls") + b"data: [DONE]\n\n")
            conn.shutdown(socket.SHUT_WR)
            if allow:
                with listener.accept()[0] as follow:
                    follow.settimeout(3)
                    assert read_request(follow)[1]["messages"][-1]["role"] == "tool"
                    follow.sendall(HEAD + event(dict(content="finished")) + END)
            out, err = proc.communicate(timeout=3)
            if (proc.returncode, out) != ((0, b"finished") if allow else (1, b"")):
                failures.append((allow, proc.returncode, out, err))
            if not allow:
                assert "拒绝".encode() in err, err
    assert not failures, failures


def exercise():
    missing = subprocess.run([RUSH, "帮我添加清华的软件源"], cwd=root, env=env,
                             capture_output=True, timeout=3)
    assert missing.returncode == 1 and not missing.stdout and b"config.toml" in missing.stderr
    shell_isolation()
    answer_cases()
    block = event(dict(content="a" * 8192))
    for extra in (b"", event(dict(content="b"))):
        with task(prompt=TEXT) as (proc, conn):
            conn.sendall(HEAD + block * 64 + extra + END)
            check(proc, 1 if extra else 0, b"" if extra else b"a" * (512 * 1024))
    with task(prompt=TEXT) as (proc, conn):
        proc.stdout.close()
        assert proc.wait(timeout=2) == 1
        assert conn.recv(1) == b""
        assert "输出管道已关闭".encode() in proc.stderr.read()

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

    with task(multi="file") as (proc, conn):
        conn.sendall(HEAD + FIRST + END)
        check(proc, 0, "首".encode())
    with task(multi="file", prompt=TEXT) as (proc, conn):
        conn.sendall(HEAD + event(dict(content="fake-")) + event(dict(content="secret")) + END)
        check(proc, 1)
    with task(multi=True) as (proc, conn):
        conn.sendall(HEAD + FIRST + END)
        check(proc, 0, "首".encode())

    with task("/v1/chat/completions/", prompt=TEXT) as (proc, conn):
        split = FIRST.index("首".encode()) + 1
        conn.sendall(HEAD + b": ping\r\n\r\n" + FIRST[:split])
        conn.sendall(FIRST[split:])
        assert not select.select([proc.stdout], [], [], 0.1)[0]
        conn.sendall(event(dict(content="段\x1b")) + END)
        check(proc, 0, "首段\\u{1b}".encode())

    for tail, code, expected in [(END, 0, b"fake-"), (b"", 1, b"")]:
        with task(prompt=TEXT) as (proc, conn):
            conn.sendall(HEAD + event(dict(content="fake-")) + tail)
            conn.shutdown(socket.SHUT_WR)
            check(proc, code, expected)

    for status in [307, 401, 429, 503]:
        with task() as (proc, conn):
            conn.sendall(f"HTTP/1.1 {status} private\r\nLocation: http://{host}/other\r\n"
                         "Content-Length: 7\r\n\r\nprivate".encode())
            check(proc, 1)

    tool = event({"tool_calls": [{"index": 0, "function": {"arguments": "{\"cmd\":"}}]})
    tool += event({"tool_calls": [{"index": 0, "function": {"arguments": "\"touch marker\"}"}}]})
    with task(prompt=TEXT) as (proc, conn):
        conn.sendall(HEAD + b"\xef\xbb\xbf" + tool + END)
        check(proc, 1)
    for tail in [b"", b"data: private\n\n", b"data: [DONE]\n\n", tool + END,
                 event({}, "stop"), event({}, "length") + END]:
        with task(prompt=TEXT) as (proc, conn):
            conn.sendall(HEAD + FIRST + tail)
            conn.shutdown(socket.SHUT_WR)
            check(proc, 1)

    for phase in ["tls", "headers", "body"]:
        with task(prompt=TEXT, scheme="https" if phase == "tls" else "http") as (proc, conn):
            if phase == "tls":
                assert conn.recv(4096)
            if phase == "body":
                conn.sendall(HEAD + FIRST)
                assert not select.select([proc.stdout], [], [], 0.1)[0]
            assert len(list(Path("/proc", str(proc.pid), "task").iterdir())) == 1
            proc.send_signal(signal.SIGINT)
            check(proc, 130)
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
    if os.getenv("RUSH_MEASURE"):
        measure()
    elif len(sys.argv) == 4:
        if sys.argv[2] == "stderr":
            closed_stderr(sys.argv[3])
        else:
            stalled_output(sys.argv[2], sys.argv[3])
    elif len(sys.argv) == 3:
        full_pipe(sys.argv[2])
        for kind in ("socket", "pty"):
            stalled_output(kind, "deadline")
        closed_stderr("deadline")
    else:
        exercise()
        controlling_terminal()
        full_pipe("resume")
        full_pipe("broken")
        full_pipe("cancel")
        full_pipe("merged")
        for kind in ("socket", "pty"):
            stalled_output(kind, "resume")
            stalled_output(kind, "cancel")
        closed_stderr("cancel")
