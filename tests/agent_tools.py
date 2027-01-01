"""生产 -a 的回环回归。用 PTY 回答本次审批，stdout 与审批终端分离。"""
import errno
import json
import os
import pty
import re
import select
import signal
import socket
import stat
import sys
import tempfile
import time
from pathlib import Path

RUSH = os.path.abspath(sys.argv[1])
DONE = b'data: [DONE]\n\n'
HEADER = b'HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n'


def event(delta, finish=None):
    choice = dict(index=0, delta=delta, finish_reason=finish)
    return b'data: ' + json.dumps(dict(choices=[choice])).encode() + b'\n\n'


def calls(*batch):
    data = event(dict(content='not-final'))
    for index, (identifier, name, args) in reversed(list(enumerate(batch))):
        raw = args if isinstance(args, str) else json.dumps(args)
        fragment = dict(index=index, id=identifier, type='function',
                        function=dict(name=name, arguments=raw[:5]))
        data += event(dict(tool_calls=[fragment]))
        data += event(dict(tool_calls=[dict(index=index, function=dict(arguments=raw[5:]))]))
    return data + event({}, 'tool_calls') + DONE


SIGNATURE = dict(google=dict(thought_signature='hidden-signature'))
DETAILS = [dict(text='hidden-first'), dict(data='hidden-second')]
REJECT = {
    'reason_control': event(dict(reasoning_content='hidden-\x1b[2J')),
    'reason_key': event(dict(reasoning_content='fixture-key')),
    'details_key': event(dict(reasoning_details=[dict(text='fixture-key')])),
    'oversize': event(dict(reasoning_content='x'*45000))*3,
    'gap': b'',
    'bad_event': b'event: error\n\n',
}


# Four reads + wc + independent review leave one main request.
SHARED = ('review_shared', 'review_spent')


EXTENDED = ('review_metadata', 'review_file', 'review_repeat', 'review_critical', 'review_high',
            'review_bad', 'review_write', 'review_500', 'review_disconnect', 'review_ask', 'review_timeout', 'review_interrupt', 'review_fallback', 'review_tool')
SUCCESS = ('review_metadata', 'review_file')

def serve(listener, step, responses, task, history, case, pid):
    with listener.accept()[0] as conn, conn.makefile('rb') as stream:
        conn.settimeout(3)
        assert stream.readline() == b'POST /v1/chat/completions HTTP/1.1\r\n'
        headers = {}
        while (line := stream.readline()) != b'\r\n':
            name, value = line.split(b':', 1)
            headers[name.lower()] = value.strip()
        raw = stream.read(int(headers[b'content-length']))
        assert b'fixture-key' not in raw and b'not-final' not in raw
        if os.getenv("RUSH_MEASURE") and case in ("ok","exact","exhausted"):
            print(case, step, "POST bytes", len(raw))
        body = json.loads(raw)
        if 'temperature' in body:
            conn.sendall(b'HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n')
            raise AssertionError('unexpected temperature')
        if 'tools' not in body and case.startswith('review_'):
            assert b'hidden-' not in raw and b'reasoning_' not in raw
            assert step == (5 if case in SHARED else 3)
            messages = body['messages']
            assert '/usr/bin/wc' in messages[1]['content']
            if case in EXTENDED:
                assert body['model'] == 'fixture' and headers[b'authorization'] == b'Bea' + b'rer fixture-key'
                data = json.loads(messages[1]['content'])
                assert data['untrusted_goal_and_constraints'] == task
                assert ['replace_text', True] in data['completed_action_success']
                assert len(messages) in (2, 4)
                if len(messages) == 4:
                    assert json.loads(messages[-1]['content'])['untrusted_target_bytes'] == 6
                if case in ('review_timeout', 'review_interrupt'):
                    start = time.monotonic()
                    if case == 'review_interrupt':
                        os.kill(pid, signal.SIGINT)
                    conn.settimeout(18 if case == 'review_timeout' else 2)
                    assert conn.recv(1) == b''
                    if case == 'review_timeout':
                        assert 14 < time.monotonic() - start < 18
                    return False
                if case == 'review_tool':
                    conn.sendall(HEADER + calls(('bad', 'replace_text', dict(path='test.in', old='hello', new='bad'))))
                    return False
                if case == 'review_500':
                    conn.sendall(b'HTTP/1.1 500 Error\r\nContent-Length: 0\r\n\r\n')
                    return False
                if case == 'review_disconnect':
                    return False
                risk = {'review_critical':'critical', 'review_high':'high'}.get(case, 'medium')
                verdict = json.dumps(dict(risk=risk, authorization='goal_clear', decision='ask' if case == 'review_ask' else 'allow',
                                          reason='hidden-review', alternative='read_only'))
                if case == 'review_repeat' or (case == 'review_metadata' and len(messages) == 2):
                    verdict = '{"check":"metadata"}'
                if case == 'review_write':
                    verdict = '{"check":"run_command"}'
                if case == 'review_fallback':
                    verdict = '{'
                if case == 'review_bad':
                    verdict = 'ALLOW'
            else:
                assert len(messages) == 2 and task.encode() not in raw and b'authorization' not in headers
                assert body['model'] == ('fixture' if case == 'review_same' else 'independent')
                verdict = 'ALLOW' if case in SHARED else {
                    'review_same': '{"risk":"low","authorization":"goal_clear","decision":"allow","reason":"bounded"}',
                    'review_allow': 'ALLOW', 'review_deny': 'DENY', 'review_unknown': 'unclear',
                    'review_legacy_ask': 'ASK'}[case]
            conn.sendall(HEADER + event(dict(content=verdict), 'stop') + DONE)
            return False
        assert headers[b'authorization'] == b'Bearer fixture-key'
        assert body['stream'] and body['model'] == 'fixture'
        assert {t['function']['name'] for t in body['tools']} == {
            'read_file', 'search_text', 'replace_text', 'run_command'}
        messages = body['messages']
        assert messages[0]['role'] == 'system'
        assert messages[1] == dict(role='user', content=task)
        if case == 'trim' and step >= 2:
            history = history[1:]
            visible = step - 1
        else:
            visible = step
        assert len(messages) == 2 + visible + sum(map(len, history[:visible]))
        offset = 2
        for turn in history[:visible]:
            assistant = messages[offset]
            assert assistant['role'] == 'assistant' and assistant['content'] is None
            assert len(assistant['tool_calls']) == len(turn)
            first = offset == 2
            expected = {}
            if case == 'trim' and first:
                expected['reasoning_content'] = 'x'*72000
            if first and case in ('deepseek', 'review_allow', 'review_metadata'):
                expected['reasoning_content'] = 'hidden-' + '思'*6000
            if first and case == 'router':
                expected['reasoning_details'] = DETAILS
            extra = SIGNATURE if first and case == 'gemini' else None
            if ({k: assistant[k] for k in ('reasoning_content', 'reasoning_details') if k in assistant} != expected
                    or assistant['tool_calls'][0].get('extra_content') != extra):
                conn.sendall(b'HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n')
                raise AssertionError((case, 'bad assistant metadata'))
            for item in assistant['tool_calls'][int(extra is not None):]:
                assert 'extra_content' not in item
            offset += 1
            for call, (identifier, result) in zip(assistant['tool_calls'], turn):
                assert call['id'] == identifier
                assert messages[offset] == dict(role='tool', tool_call_id=identifier, content=result)
                offset += 1
        conn.sendall(HEADER + responses[step])
        return True


def run(case, root, listener, env):
    file = root / 'test.in'
    file.write_bytes(b'fixture-key\n' if case == 'key' else b'helo\n')
    if case == 'sensitive':
        file.write_bytes(b'helo\nAuthorization: Bearer private\n')
    before = file.read_bytes()
    task = f'阅读{file}，修正并用 wc -c 统计'
    read = ('r', 'read_file', dict(path=str(file), range=[1, 1]))
    search = ('s', 'search_text', dict(path='test.in', literal='hel'))
    edit = ('e', 'replace_text', dict(path='test.in', old='helo', new='hello'))
    count = ('c', 'run_command', dict(program='/usr/bin/wc', args=['-c'], stdin_file='test.in'))
    answer = event(dict(content='verified', reasoning_content='hidden-answer', tool_calls=[]), 'stop') + DONE
    responses = [calls(read, search), calls(edit), calls(count), answer]
    history = [[('r', '[[1,"helo"]]'), ('s', '[[1,"helo"]]')], [('e', 'replaced')], [('c', '6')]]
    size = {'preview_limit': 2048, 'preview_over': 2500}.get(case)
    if size:
        task = f"阅读{file}，修正拼写"
        template = f'替换 目录="{root}" 文件="test.in"\n- "helo\\n{{0}}"\n+ "{{1}}\\n{{0}}"\n提交后回读并逐字节核对'
        pairs, extra = divmod(size - len(template.format('', 'hello').encode()), 2)
        padding = 'x' * pairs
        replacement = 'hello' + '!' * extra
        before += padding.encode()
        file.write_bytes(before)
        preview = template.format(padding, replacement).encode()
        edit[2]['new'] = replacement
        responses = [calls(read), calls(edit), answer]
        history = [history[0][:1], history[1]]
    if case == "ok":
        responses[0] = calls(read)
        history[0] = history[0][:1]
    if case in ('deepseek', 'review_allow', 'review_metadata'):
        responses[0] = (event(dict(reasoning_content='hidden-'))
                        + event(dict(reasoning_content='思', tool_calls=[]))*6000 + responses[0])
    if case == 'marker':
        responses = [calls(read), answer]
        history = [[('r', '[truncated]')]]
    if case in ('exact', 'exhausted', 'reserved', *SHARED):
        reads = 4 if case in SHARED else 5
        responses = [calls((str(i), *read[1:])) for i in range(reads)]
        responses += [calls(count), calls(edit) if case in ('exhausted', 'review_spent') else answer]
        history = [[(str(i), '[[1,"helo"]]')] for i in range(reads)] + [[('c', '5')]]
    if case == 'pinned':
        responses[0] = event(dict(reasoning_content='x'*43690))*3 + responses[0]
    if case == 'trim':
        for i in range(2):
            responses[i] = event(dict(reasoning_content='x'*36000))*2 + responses[i]
    if case == 'router':
        responses[0] = b''.join(event(dict(reasoning_details=[d])) for d in DETAILS) + responses[0]
    if case == 'marker':
        file.write_bytes(b'"'*5000)
        before = file.read_bytes()
    if case in ('gemini', 'extra_key'):
        extra = SIGNATURE if case == 'gemini' else dict(data='fixture-key')
        responses[0] = responses[0].replace(b'"id": "r"', b'"id": "r", "extra_content": '+json.dumps(extra).encode())
    if case == 'gap':
        responses[0] = responses[0].replace(b'"index": 1', b'"index": 3')
    elif case in REJECT:
        responses[0] = REJECT[case] + responses[0]
    requests, approvals, status = {
        'preview_limit': (3, 3, 0), 'preview_over': (2, 1, 1),
        **dict.fromkeys(REJECT, (1, 0, 1)), 'extra_key': (1, 0, 1), 'pinned': (1, 2, 1),
        **dict.fromkeys(('trim', 'deepseek', 'gemini', 'router'), (4, 6, 0)),
        'marker': (2, 1, 1), 'exact': (7, 7, 0), 'exhausted': (7, 7, 1),
        'reserved': (7, 1, 0), 'review_shared': (6, 0, 0), 'review_spent': (6, 0, 1),
        'review_allow': (4, 0, 0), 'review_deny': (3, 0, 1), 'review_unknown': (3, 0, 1),
        'review_same': (4, 0, 0), 'review_legacy_ask': (3, 0, 1),
        'blocked_material': (3, 0, 1),
        **{c: (4, 0, 0) if c in SUCCESS else (3, 0, 1) for c in EXTENDED},
        'review_fallback': (4, 1, 0), 'review_interrupt': (3, 0, 130), 'auto': (4, 0, 0), 'auto_local': (4, 4, 0), 'auto_deny': (1, 0, 1),
        'wrong_model': (1, 0, 1), 'wrong_workspace': (1, 0, 1), 'wrong_endpoint': (1, 0, 1),
        'override': (4, 6, 0), 'full': (4, 1, 0), 'remembered': (4, 0, 0),
        'untrusted_full': (4, 1, 0),
        'deny_full': (0, 1, 1), 'full_no_tty': (0, 0, 1), 'invalid': (0, 0, 1),
        'ok': (4, 5, 0), 'interrupt': (2, 4, 130), 'stale': (3, 5, 1), 'pipe': (3, 5, 1), 'late': (3, 6, 1), 'deny': (1, 1, 1), 'cancel': (1, 1, 130),
        'replay': (2, 2, 1), 'deny_write': (2, 3, 1), 'deny_command': (3, 5, 1),
        'no_tty': (1, 0, 1), 'early': (1, 0, 1), 'key': (1, 0, 1),
        'sensitive': (1, 0, 1), 'partial': (3, 4, 1), 'truncated': (1, 0, 1), 'extra': (1, 0, 1), 'duplicate': (1, 0, 1),
        'escape': (1, 0, 1), 'unlisted': (1, 0, 1), 'executable': (1, 0, 1),
    }[case]
    invalid = {
        'extra': ('s', 'read_file', dict(path='test.in', extra=True)),
        'duplicate': ('s', 'read_file', '{"path":"test.in","path":"test.in"}'),
        'escape': ('s', 'read_file', dict(path='../test.in')),
        'unlisted': ('s', 'read_file', dict(path='other.txt')),
        'executable': ('s', 'run_command', dict(program='/bin/sh', args=['-c'])),
    }
    if case in invalid:
        responses[0] = calls(read, invalid[case])
    if case == 'replay':
        responses[1] = calls(read)
    if case == 'partial':
        responses[2] = answer
    if case == 'early':
        responses[0] = answer
    if case == 'truncated':
        responses[0] = responses[0][:-len(DONE)]
    with tempfile.TemporaryFile() as output:
        reader, writer = os.pipe() if case == "pipe" else (None, None)
        pid, tty = pty.fork()
        if not pid:
            if case in ('no_tty', 'full_no_tty', 'remembered', 'auto'):
                import fcntl
                import termios
                signal.signal(signal.SIGHUP, signal.SIG_IGN)
                fcntl.ioctl(1, termios.TIOCNOTTY)
            os.chdir(root)
            if reader is not None:
                os.close(reader)
            os.dup2(writer if writer is not None else output.fileno(), 1)
            flags = ['--permissions', 'ask'] if case == 'override' else []
            if case in ("ok", "deny_write", "full", "deny_full") and env.get("TERM") != "dumb":
                env["TERM"] = "xterm"
            os.execve(RUSH, [RUSH, *flags, '-a', task], env)
        try:
            if writer is not None:
                os.close(writer)
            start = time.monotonic()
            wait = 0
            buf = b''
            step = answered = reviewed = 0
            while True:
                assert time.monotonic() - start < (22 if case == "review_timeout" else 6), (case, step, answered)
                ready = select.select([tty, listener], [], [], .1)[0]
                if listener in ready:
                    assert step + reviewed < 7, case
                    if serve(listener, step, responses, task, history, case, pid):
                        step += 1
                    else:
                        reviewed += 1
                if tty not in ready:
                    continue
                try:
                    chunk = os.read(tty, 8192)
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
                    break
                if not chunk:
                    break
                buf += chunk
                matches = re.findall('默认拒绝，确认请输入 '.encode() + rb'(yes\r?\n)', buf)
                if len(matches) > answered:
                    seen = time.monotonic()
                    answered += 1
                    if answered == 5 and case == "pipe":
                        os.close(reader)
                        reader = None
                        continue
                    if answered == 5 and case == "stale":
                        file.write_bytes(b'hullo\n')
                    assert answered <= approvals, case
                    if case == 'late' and answered == 6:
                        file.write_bytes(b'hullo\n')
                    deny = case.startswith('deny') and answered == approvals
                    reply = b'\n' if deny else b'y\n'
                    if case in ("ok", "deny_write", "full", "deny_full") and env.get("TERM") != "dumb":
                        assert b'\x1b[7mcancel' in buf
                        reply = b'\x1b' if deny else b'\x1b[B\n'
                    os.write(tty, b'\x03' if case == 'cancel' or (case == 'interrupt' and answered == 4) else reply)
                    wait += time.monotonic() - seen
            _, result = os.waitpid(pid, 0)
            if os.getenv("RUSH_MEASURE") and case in ("ok","exact","exhausted"):
                print(case,"total ms",round(1000*(time.monotonic()-start),2),"reply ms",round(1000*wait,3))
            pid = None
            labels = {
                'deny_write': ['拒绝 替换', '原文件未改', '已执行 读取'],
                'deny': ['拒绝 外发', '提议（未执行） 搜索'],
                'late': ['未验证 替换', '已替换但核验未通过', '取消不会回滚'],
                'partial': ['已验证 替换', '已替换并回读'],
                'interrupt': ['已验证 替换', '取消不会回滚', '任务已取消'],
                'pipe': ['输出管道已关闭', '提议（未执行） 命令', '已验证 替换'],
                'stale': ['拒绝 命令', '未验证 替换'],
            }
            for label in labels.get(case, []):
                assert label.encode() in buf.split('动作事实'.encode())[-1], (case, label, buf[-300:])
            assert not list(root.glob('.rush-*'))
            assert reviewed == int(case.startswith("review_")) + int(case in ("review_metadata", "review_repeat")), case
            if case in ('blocked_material','review_tool'):
                assert '独立审查 拒绝'.encode() in buf
            if case in ('review_ask','review_high','review_legacy_ask'):
                assert '需人工决定'.encode() in buf
            if case in EXTENDED:
                assert '共同误判'.encode() in buf
                if case in SUCCESS:
                    assert '改用只读操作'.encode() in buf
                if case in ('review_bad','review_500','review_disconnect','review_timeout'):
                    assert '技术故障'.encode() in buf
            actual = (step, answered, os.waitstatus_to_exitcode(result))
            if size:
                assert (preview in buf.replace(b'\r', b'')) == (size <= 2048), (case, actual, buf.decode()[-450:])
                if size == 2048:
                    url = f'http://127.0.0.1:{listener.getsockname()[1]}/v1'
                    details = (f'接收端 "{url}" 模型 "fixture"\nyes 仅本次，task 到任务结束，'
                               'remember 到 @@permissions forget-workspace，取消任务停止任务内复用')
                    assert preview + b'\n' + details.encode() in buf.replace(b'\r', b'')
                assert ('替换 目录='.encode() in buf) == (size <= 2048)
                assert file.read_bytes() == (replacement.encode() + b'\n' + padding.encode() if status == 0 else before)
            assert actual == (requests, approvals, status), (case, actual)
            if case == 'untrusted_full':
                assert '同名确认文件不可信，本次确认不会持久化，下次仍会询问'.encode() in buf, case
            assert b'hidden-' not in buf and b'fixture-key' not in buf and b'not-final' not in buf
            output.seek(0)
            assert output.read() == (b'verified' if status == 0 else b''), case
            expected = {'interrupt': b'hello\n', 'pipe': b'hello\n', 'stale': b'hullo\n', 'review_deny': b'hello\n', 'review_unknown': b'hello\n', 'partial': b'hello\n', 'ok': b'hello\n', 'late': b'hullo\n', 'deny_command': b'hello\n'}
            if case in EXTENDED or case in ('blocked_material','review_legacy_ask'):
                expected[case] = b'hello\n'
            if not size:
                assert file.read_bytes() == (b'hello\n' if status == 0 and case not in ('exact', 'reserved', *SHARED) else expected.get(case, before)), case
            assert not select.select([listener], [], [], 0)[0]
        finally:
            if reader is not None:
                os.close(reader)
            if pid is not None:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
            os.close(tty)


with tempfile.TemporaryDirectory() as tmp, socket.socket() as sock:
    root = Path(tmp)
    sock.bind(('127.0.0.1', 0))
    sock.listen()
    (root / 'rush').mkdir()
    (root / 'other.txt').write_text('not allowed')
    (root / 'rush/config.toml').write_text(
        "provider='openai-chat'\nmodel='fixture'\napi_key_env='TEST_KEY'\n"
        f"base_url='http://127.0.0.1:{sock.getsockname()[1]}/v1'\n")
    env = dict(HOME=tmp, XDG_CONFIG_HOME=tmp, TEST_KEY='fixture-key', PATH='/usr/bin:/bin')
    for case in ('preview_over', 'preview_limit', 'interrupt', 'pipe', 'stale', 'marker', 'exact', 'exhausted', 'pinned', 'trim', 'deepseek', 'gemini', 'router', *REJECT, 'extra_key', 'ok', 'early', 'deny', 'cancel', 'deny_write', 'deny_command', 'late', 'no_tty',
                 'key', 'sensitive', 'partial', 'replay', 'duplicate', 'extra', 'escape', 'unlisted', 'executable', 'truncated'):
        run(case, root, sock, env)

    config = root / 'rush/config.toml'
    base = config.read_text()
    endpoint = f'http://127.0.0.1:{sock.getsockname()[1]}/v1'
    auto = f"""
[permissions]
mode="auto"
[permissions.auto]
workspace="{root}"
endpoint="{endpoint}"
model="fixture"
allow=["read_file","search_text","replace_text"]
commands=[["/usr/bin/wc","-c"]]
send_results=["read_file","search_text","replace_text","run_command"]
fallback="deny"
"""
    for case, rules in {
        'auto': auto,
        'override': auto,
        'auto_local': re.sub(r'send_results=.*', 'send_results=[]', auto).replace('"deny"', '"ask"'),
        'auto_deny': auto + 'deny=["send_results"]',
        'wrong_endpoint': auto.replace('/v1', '/v2'),
        'wrong_workspace': auto.replace(tmp, tmp + '/other'),
        'wrong_model': auto.replace('"fixture"', '"other"'),
        'invalid': auto.replace('"-c"', '"-c","other.txt"'),
    }.items():
        config.write_text(base + rules)
        run(case, root, sock, env)
    reviewer = re.sub(r'commands=.*', 'commands=[]', auto) + f"""
[permissions.auto.reviewer]
model="independent"
endpoint="{endpoint}"
actions=["run_command"]
policy="Only byte counting"
"""
    config.write_text(base + reviewer)
    for case in ('review_allow', 'review_deny', 'review_unknown', 'review_legacy_ask', *SHARED):
        run(case, root, sock, env)
    # Five reads + wc leave only the final request. Expect one manual fallback.
    config.write_text(base + reviewer.replace('fallback="deny"', 'fallback="ask"'))
    run('reserved', root, sock, env)
    config.write_text(base + reviewer.replace('independent', 'fixture'))
    run('review_same', root, sock, env)
    extended = reviewer.split('[permissions.auto.reviewer]')[0] + """
[permissions.auto.reviewer]
extended=true
actions=["run_command"]
policy="Only byte counting"
"""
    config.write_text(base + extended)
    for case in EXTENDED:
        if case not in ('review_file', 'review_fallback'):
            run(case, root, sock, env)
    config.write_text(base + extended.replace('fallback="deny"', 'fallback="ask"'))
    run('review_fallback', root, sock, env)
    config.write_text(base + extended.replace('Only byte counting', 'Bea' + 'rer synthetic'))
    run('blocked_material', root, sock, env)
    version = '1'*32
    slot = config.parent / f'credential-chosen-{version}'
    slot.touch(mode=0o600)
    slot.write_text(env['TEST_KEY'])
    config.write_text(f"""version=2
[agent]
provider="chosen"
model="fixture"
[providers.chosen]
protocol="openai-chat"
base_url="{endpoint}"
credential="file:{version}"
""" + extended)
    run('review_file', root, sock, {k:v for k,v in env.items() if k != 'TEST_KEY'})
    slot.unlink()
    full = base + '[permissions]\nmode="full"\n'
    config.write_text(full)
    for case in ('full_no_tty', 'deny_full', 'full', 'remembered'):
        run(case, root, sock, env)
    config.write_text(full + '# plain terminal\n')
    for case in ('deny_full', 'full'):
        run(case, root, sock, dict(env, TERM='dumb'))
    previous = set(config.parent.glob('.full-*'))
    config.write_text(full + '# new snapshot\n')
    run('full_no_tty', root, sock, env)
    run('full', root, sock, env)
    marker, = set(config.parent.glob('.full-*')) - previous
    marker.write_bytes(b'untrusted marker\n')
    marker.chmod(0o644)
    inode = marker.lstat().st_ino
    for _ in range(2):
        run('untrusted_full', root, sock, env)
        metadata = marker.lstat()
        assert metadata.st_ino == inode
        assert stat.S_IMODE(metadata.st_mode) == 0o644
        assert marker.read_bytes() == b'untrusted marker\n'

    multi = ("version=2\n[agent]\nprovider='selected'\nmodel='fixture'\n"
             "[providers.selected]\nprotocol='openai-chat'\n" + base.split('\n', 2)[2])
    for case, rules in [('auto', auto), ('wrong_endpoint', auto.replace('/v1', '/v2')),
                        ('wrong_model', auto.replace('"fixture"', '"other"')),
                        ('review_allow', reviewer)]:
        config.write_text(multi + rules)
        run(case, root, sock, env)
    config.write_text(multi + '[permissions]\nmode="full"\n')
    for case in ('full_no_tty', 'full', 'remembered'):
        run(case, root, sock, env)
    config.write_bytes(config.read_bytes() + b'# changed\n')
    run('full_no_tty', root, sock, env)
