import ctypes
import errno
import fcntl
import json
import os
from pathlib import Path
import re
import select
import socket
import subprocess
import sys
import termios
import tomllib


def event(delta, finish):
    data = dict(choices=[dict(index=0, delta=delta, finish_reason=finish)])
    return (b'HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: '
            + json.dumps(data).encode() + b'\n\ndata: [DONE]\n\n')


def install_inspector(root, strict=False):
    read_fd, write_fd = os.pipe()
    baseline = {}
    for n in os.listdir('/proc/self/fd'):
        if int(n) > 2:
            try:
                if os.get_inheritable(int(n)):
                    baseline[n] = os.readlink('/proc/self/fd/' + n)
            except OSError as error:
                if error.errno != errno.EBADF:
                    raise
    check = root / 'inspect_state'
    check.write_text(f"""#!/usr/bin/python3
import os
baseline = {baseline!r}
extra = set(os.environ) - {set(os.environ)!r} - {{'TERM', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME', 'OLDPWD'}}
if {strict}:
    assert not extra, extra
assert not any(any(tag in k for tag in ('CONTEXT', 'RECENT_COMMANDS', 'LAST_STATUS',
    'CHANGE_DIRECTORY', 'RUSH_DIRECTORY', 'RUSH_CWD')) for k in os.environ)
for n in os.listdir('/proc/self/fd'):
    if int(n) > 2:
        try:
            target = os.readlink('/proc/self/fd/' + n)
        except FileNotFoundError:
            continue
        assert baseline.get(n) == target, (n, target, baseline)
print('isolated')
""")
    check.chmod(0o700)
    try:
        leaked = subprocess.run([check], pass_fds=(read_fd,), capture_output=True, timeout=2)
        assert leaked.returncode != 0 and b'pipe:[' in leaked.stderr, leaked
    finally:
        os.close(read_fd)
        os.close(write_fd)


def check_context(shell, config, history):
    root = Path.cwd()
    sub = root / 'sub'
    sub.mkdir()
    (root / 'echo').symlink_to('/bin/echo')
    install_inspector(root)
    config.write_text('history=file\n')
    with shell() as run:
        run()
        run(b'echo prior-session\n')
    assert 'prior-session' in history.read_text()
    cfg = config.with_suffix('.toml')
    version = '1'*32
    key = 'fixture-819'
    slot = cfg.parent / f'credential-chosen-{version}'
    slot.write_text(key)
    slot.chmod(0o600)
    cfg.parent.chmod(0o700)
    with socket.socket() as server:
        server.bind(('127.0.0.1', 0))
        server.listen()
        server.settimeout(3)
        url = f'http://127.0.0.1:{server.getsockname()[1]}/v1'
        base = f'''version=2
[agent]
provider="chosen"
model="fixture"
[providers.chosen]
protocol="openai-chat"
base_url="{url}"
credential="file:{version}"
'''
        cfg.write_text(base)
        cfg.chmod(0o600)
        libc = ctypes.CDLL(None)
        fd = libc.inotify_init1(os.O_CLOEXEC | os.O_NONBLOCK)
        assert fd >= 0
        for path in (cfg, slot):
            assert libc.inotify_add_watch(fd, os.fsencode(path), 0x21) >= 0

        def idle():
            assert not select.select([server, fd], [], [], 0)[0]

        forbidden = []
        def request(reply):
            with server.accept()[0] as conn, conn.makefile('rb') as stream:
                conn.settimeout(2)
                assert stream.readline().startswith(b'POST ')
                headers = dict(line.lower().split(b': ', 1) for line in iter(stream.readline, b'\r\n'))
                raw = stream.read(int(headers[b'content-length']))
                assert key.encode() not in raw and b'prior-session' not in raw
                assert not any(marker in raw for marker in forbidden), raw
                conn.sendall(reply() if callable(reply) else reply)
                return json.loads(raw)

        answer = event(dict(content='finished'), 'stop')
        basic = ['read_file', 'search_text', 'replace_text', 'run_command']
        for args in [['-a', '修一下'], ['帮我检查状态']]:
            with subprocess.Popen([sys.argv[1], *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  env=dict(os.environ, XDG_CONFIG_HOME=str(cfg.parent.parent))) as p:
                assert [t['function']['name'] for t in request(answer)['tools']] == basic
                assert p.communicate(timeout=3)[0].strip() == b'finished' and p.returncode == 0
        for task, allowed in [('解释公钥是什么', True), ('解释 private key 是什么', True),
                              ('解释 password 哈希', True), ('解释 ' + key, False),
                              ('解释\x1b[2J', False)]:
            with subprocess.Popen([sys.argv[1], '-a', task], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  env=dict(os.environ, XDG_CONFIG_HOME=str(cfg.parent.parent))) as p:
                connected = server in select.select([server, p.stdout], [], [], 3)[0]
                if connected and allowed:
                    assert request(answer)['messages'][-1]['content'] == task
                if connected and not allowed:
                    p.kill()
                    raise AssertionError("blocked task connected to provider")
                out, err = p.communicate(timeout=3)
                assert key.encode() not in out + err
                actual = connected, p.returncode, out.strip()
                assert actual == ((True, 0, b'finished') if allowed else (False, 1, b'')), (allowed, actual)
        os.read(fd, 4096)
        name = 'session_context'
        call = dict(index=0, id='ctx', type='function', function=dict(name=name, arguments=json.dumps(dict(scope='history', limit=5))))
        for case in ('filtered', 'assignment', 'cleared', 'invalid', 'approve', 'reject', 'cancel',
                     'text', 'forged', 'auto', 'missing', 'deny', 'secret', key):
            filtering = case in ('filtered', 'assignment')
            cwd = root if filtering or case == 'cleared' else sub
            if case in ('secret', key):
                (sub / case).mkdir()
            if case == 'invalid':
                os.mkdir(os.fsencode(sub) + b'/bad-\xff')
            if filtering or case in ('auto', 'missing', 'deny'):
                cfg.write_text(base + f'''
[permissions.auto]
workspace="{cwd}"
endpoint="{url}"
model="fixture"
allow=["session_history"]
send_results={json.dumps([] if case == 'missing' else ['session_history'])}
deny={json.dumps([name] if case == 'deny' else [])}
fallback="deny"
''')
            else:
                cfg.write_text(base)
            os.read(fd, 4096)
            ask = case in ('approve', 'reject', 'cancel')
            with shell('xterm' if ask else 'dumb') as run:
                run()
                saved = termios.tcgetattr(run.fd)
                if cwd == root:
                    run(b'echo ok\n')
                else:
                    run(b'cd sub\n')
                    run(b'false\n')
                idle()
                if case == 'invalid':
                    run(b'cd bad-*\n')
                if case == 'assignment':
                    run(b' echo hidden\n')
                    run(b'@@status\n')
                    run(b'TOKEN' + b'=placeholder-999 false\n')
                if case == 'filtered':
                    for line in ['echo a | /bin/cat', 'if true; then echo a; fi',
                                 'echo $(echo hidden)', 'echo `echo hidden`', 'EXPORT X=1',
                                 'Unset X', 'Alias x', 'UNALIAS x', ' echo hidden',
                                 'X=1 false', 'TOKEN' + '=placeholder-999 false', '@@status']:
                        run((line+'\n').encode())
                if case == 'cleared':
                    run(b'export X=changed\n')
                if case in ('secret', key):
                    run(f'cd {case}\n'.encode())
                os.write(run.fd, '@修一下'.encode() + (b'\x1b[Z' if ask else b'') + b'\n')
                if case == 'cleared':
                    assert '重新授权'.encode() in run(prompt=b'[yes/N] > ')
                    os.write(run.fd, b'yes\n')
                if case == 'invalid':
                    first = request(answer)
                    assert [t['function']['name'] for t in first['tools']] == basic
                    assert b'finished' in run()
                    os.read(fd, 4096)
                    idle()
                    continue
                proposal = call
                if case == 'forged':
                    args = json.dumps(dict(program='/usr/bin/ls', args=['-la']))
                    proposal = dict(call, function=dict(name='run_command', arguments=args))
                first = request(answer if case == 'text' else event(dict(tool_calls=[proposal]), 'tool_calls'))
                assert [t['function']['name'] for t in first['tools']] == basic + [name, 'change_directory']
                assert str(sub) not in json.dumps(first) and 'last_status' not in json.dumps(first)
                assert first['messages'][1:] == [dict(role='user', content='修一下')]
                if case in ('approve', 'reject', 'cancel', 'cleared'):
                    buf = b''
                    while not (m := re.search(rb'yes \d+ [a-f0-9]{8}\r?\n', buf)):
                        assert select.select([run.fd], [], [], 3)[0], buf
                        buf += os.read(run.fd, 4096)
                    assert (case == 'cleared' or str(cwd).encode() in buf) and b'fake-secret' not in buf
                    os.write(run.fd, {'reject': b'\n', 'cancel': b'\x03'}.get(case, m[0].replace(b'\r', b'')))
                success = filtering or case in ('approve', 'auto', 'cleared')
                if success:
                    msg = request(answer)['messages'][-1]
                    assert msg['role'] == 'tool'
                    commands = [dict(command='cd sub', cwd=str(root), status=0),
                                dict(command='false', cwd=str(sub), status=1)]
                    if filtering:
                        commands = [dict(command='echo ok', cwd=str(root), status=0)]
                    elif case == 'cleared':
                        commands = []
                    assert json.loads(msg['content']) == dict(recent_commands=commands), msg
                success |= case == 'text'
                output = run()
                assert termios.tcgetattr(run.fd) == saved
                assert (b'finished' in output) == success, output
                if case == 'reject':
                    assert '拒绝 外发'.encode() in output
                os.read(fd, 4096)
                status = 0 if success else 130 if case == 'cancel' else 1
                assert f'result:{status}'.encode() in run(b'probe $?\n'), case
                assert (str(sub / case if case in ('secret', key) else cwd)+'\r\n').encode() in run(b'pwd\n')
                assert b'isolated' in run(b'inspect_state\n')
                idle()
            idle()
        directory = 'change_directory'
        def change(path, ident='dir'):
            tool = dict(index=0, id=ident, type='function', function=dict(
                name=directory, arguments=json.dumps(dict(path=path))))
            return event(dict(tool_calls=[tool]), 'tool_calls')

        listing = root / 'listing'
        listing.mkdir()
        rules = base + f'''
[permissions]
mode="auto"
[permissions.auto]
workspace="{listing}"
endpoint="{url}"
model="fixture"
allow=["session_context"]
commands=[["/usr/bin/ls","-1"]]
send_results=["run_command","session_context"]
fallback="deny"
'''
        cfg.write_text(rules)
        tasks = ('列一下目录文件', '列出当前目录', '看看这里有什么', 'Please list files here')
        def proposal(tool, **args):
            item = dict(call, function=dict(name=tool, arguments=json.dumps(args)))
            return event(dict(tool_calls=[item]), 'tool_calls')

        ls = proposal('run_command', program='/usr/bin/ls', args=['-1'])
        def check_listing(task, interactive, expected):
            first = request(ls)
            assert first['messages'][1:] == [dict(role='user', content=task)]
            assert [t['function']['name'] for t in first['tools']] == basic + (
                [name, directory] if interactive else [])
            description = first['tools'][3]['function']['description']
            assert '/usr/bin/ls -1' in description and '/usr/bin/wc -c' in description
            result = request(answer)['messages'][-1]
            assert result['role'] == 'tool' and result['tool_call_id'] == 'ctx'
            if expected is None:
                assert result['content'] == '[truncated]'
            else:
                assert json.loads(result['content']) == dict(exit=0, stdout=expected, stderr=''), result

        def cli(args, **kwargs):
            return subprocess.Popen([sys.argv[1], *args], cwd=listing, stdout=subprocess.PIPE,
                                    stderr=subprocess.PIPE, **kwargs,
                                    env=dict(os.environ, XDG_CONFIG_HOME=str(cfg.parent.parent)))

        filename = '示例 [1] #.txt'
        with shell('dumb') as run:
            run()
            run(b'cd listing\n')
            forbidden = [b'E2EARLY741', b'E2SECOND742']
            run(b'echo E2EARLY741\n')
            run(b'echo E2SECOND742\n')
            for task in tasks:
                for args in (['-a', task], [task]):
                    with cli(args) as p:
                        check_listing(task, False, filename+'\n' if (listing / filename).exists() else '')
                        out, err = p.communicate(timeout=3)
                        assert p.returncode == 0 and out == b'finished', err
                    (listing / filename).touch()
                os.write(run.fd, ('@'+task+'\n').encode())
                check_listing(task, True, filename+'\n')
                assert b'finished' in run()
            os.write(run.fd, ('@'+tasks[0]+'\n').encode())
            request(proposal(name, scope='directory'))
            assert json.loads(request(answer)['messages'][-1]['content']) == dict(cwd=str(listing))
            output = run()
            assert b'finished' not in output and '未验证'.encode() in output

            assert b'result:1' in run(b'probe $?\n')

            # A second operation forces the already approved directory to be resent.
            os.write(run.fd, '@List files here\n'.encode())
            request(proposal(name, scope='directory'))
            next_call = dict(call, id='listing', function=dict(
                name='run_command', arguments='{"program":"/usr/bin/ls","args":["-1"]}'))
            request(event(dict(tool_calls=[next_call]), 'tool_calls'))
            resent = request(answer)['messages']
            assert json.loads(resent[-3]['content']) == dict(cwd=str(listing))
            assert b'finished' in run()

            for task in tasks:
                os.write(run.fd, ('@'+task+'\n').encode())
                request(proposal(name, scope='history', limit=2))
                assert b'finished' not in run()
                assert not select.select([server], [], [], 0)[0]

            # An old directory grant must not approve either command scope.
            for params in (dict(scope='history', limit=2), dict(scope='last')):
                os.write(run.fd, '@分析近期命令\n'.encode())
                request(proposal(name, **params))
                assert b'finished' not in run()
                assert not select.select([server], [], [], 0)[0]

        with shell('dumb') as run:
            cfg.write_text(rules.replace('"session_context"', '"session_last","session_history"'))
            run()
            run(b'cd listing\n')
            run(b'echo E2EARLY741\n')
            run(b'echo E2SECOND742\n')
            run(b'false\n')
            os.write(run.fd, '@刚才为什么失败了\n'.encode())
            request(proposal(name, scope='last'))
            data = json.loads(request(answer)['messages'][-1]['content'])
            assert data['last'] == dict(command='false', cwd=str(listing), status=1)
            assert data['stderr'] is None and data['gap']
            assert b'finished' in run()
            os.write(run.fd, '@分析最近两条命令\n'.encode())
            request(proposal(name, scope='history', limit=2))
            forbidden.pop()
            data = json.loads(request(answer)['messages'][-1]['content'])
            assert [r['command'] for r in data['recent_commands']] == ['echo E2SECOND742', 'false']
            assert b'finished' in run()

            for term in (b'password', b'private key'):
                run(b'echo ' + term + b'\n')
                run(b'false\n')
                os.write(run.fd, '@分析最近两条命令\n'.encode())
                request(proposal(name, scope='history', limit=2))
                data = json.loads(request(answer)["messages"][-1]["content"])
                assert [r["command"] for r in data["recent_commands"]] == ["false", "false"]
                assert b"finished" in run()

        forbidden.append(b'E2SECOND742')
        review_rules = rules.replace('commands=[["/usr/bin/ls","-1"]]', 'commands=[]') + f"""
[permissions.auto.reviewer]
endpoint="{url}/judge"
model="judge"
policy="Check command"
actions=["run_command","send_results"]
"""
        cfg.write_text(review_rules)
        with shell('dumb') as run:
            run()
            run(b'cd listing\n')
            run(b'echo E2EARLY741\n')
            run(b'echo E2SECOND742\n')
            os.write(run.fd, '@List files here\n'.encode())
            assert request(ls)['model'] == 'fixture'
            assert request(event(dict(content='ALLOW'), 'stop'))['model'] == 'judge'
            assert request(answer)['model'] == 'fixture'
            assert b'finished' in run()

        # Once history is shared with the primary, a later command must not
        # be forwarded to the reviewer, even when its normal rule matches.
        cfg.write_text(review_rules.replace('"session_context"', '"session_last"'))
        with shell('dumb') as run:
            run()
            run(b'cd listing\n')
            run(b'echo E2EARLY741\n')
            run(b'echo E2SECOND742\n')
            os.write(run.fd, '@检查上条命令\n'.encode())
            request(proposal(name, scope='last'))
            forbidden.pop()
            next_call = dict(call, id='cmd', function=dict(
                name='run_command', arguments='{"program":"/usr/bin/ls","args":["-1"]}'))
            second = request(event(dict(tool_calls=[next_call]), 'tool_calls'))
            assert second['model'] == 'fixture' and 'E2SECOND742' in str(second['messages'][-1])
            forbidden.append(b'E2SECOND742')
            assert '拒绝 命令'.encode() in run()
            assert not select.select([server], [], [], 0)[0]

        # Denied send aborts the batch before a different scope or command can run.
        cfg.write_text(review_rules.replace('allow=["session_context"]',
                                           'allow=["session_history","session_last"]'))
        with shell('dumb') as run:
            run()
            run(b'cd listing\n')
            run(b'echo E2SECOND742\n')
            os.write(run.fd, '@分析最近两条命令\n'.encode())
            batch = [call, dict(call, index=1, id='last', function=dict(
                name=name, arguments='{"scope":"last"}')), dict(call, index=2, id='cmd',
                function=dict(name='run_command', arguments='{"program":"/usr/bin/ls","args":["-1"]}'))]
            request(event(dict(tool_calls=batch), 'tool_calls'))
            assert '拒绝 外发'.encode() in run()
            assert not select.select([server], [], [], 0)[0]

        cfg.write_text(base + '[permissions]\nmode="full"\n')
        def attach_tty():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        master, slave = os.openpty()
        try:
            with cli(['-a', tasks[2]], stdin=slave, preexec_fn=attach_tty) as p:
                buf = b''
                while not (match := re.search(rb'yes \d+ [a-f0-9]{8}\r?\n', buf)):
                    assert select.select([master], [], [], 3)[0], buf
                    buf += os.read(master, 4096)
                os.write(master, match[0].replace(b'\r', b''))
                request(proposal('run_command', program='/usr/bin/ls', args=['-la']))
                result = json.loads(request(answer)['messages'][-1]['content'])
                assert result['exit'] == 0 and filename in result['stdout'], result
                out, err = p.communicate(timeout=3)
                assert (p.returncode, out) == (0, b'finished'), err
        finally:
            os.close(master)
            os.close(slave)

        for flags in (['-l'], [], ['-lh'], ['-1']):
            command = ['/usr/bin/ls', *flags]
            cfg.write_text(re.sub(r'commands=.*', 'commands=' + json.dumps([command]), rules))
            with cli(['-a', tasks[2]]) as p:
                request(proposal('run_command', program=command[0], args=flags))
                result = json.loads(request(answer)['messages'][-1]['content'])
                assert result['exit'] == 0 and filename in result['stdout'], result
                out, err = p.communicate(timeout=3)
                assert (p.returncode, out) == (0, b'finished'), (flags, p.returncode, out, err)
        cfg.write_text(rules)

        for task in (tasks[2], '阅读 "' + filename + '"', '执行 wc -c'):
            with cli(['-a', task]) as p:
                request(answer)
                out, err = p.communicate(timeout=3)
                assert p.returncode == 1 and not out and '未验证'.encode() in err, err

        def raw_command(raw):
            item = dict(call, function=dict(name='run_command', arguments=raw))
            return event(dict(tool_calls=[item]), 'tool_calls')

        for reply in (event(dict(content='invented.txt'), 'stop'),
                      event(dict(content='run ls yourself'), 'stop'),
                      raw_command('{"program":'),
                      raw_command('{"program":"/usr/bin/ls","args":[],"args":["-1"]}'),
                      proposal('run_command', program='/usr/bin/ls', args=['-1', '.']),
                      proposal('run_command', program='/bin/sh', args=['-c', 'true']),
                      proposal('run_command', program='/usr/bin/ls', args=['-1'], stdin_file=filename),
                      proposal('read_file', path=key), proposal('read_file', path='bad\x1b[2J'),
                      proposal('unknown'), proposal(name),
                      proposal('read_file', path=filename), proposal('read_file', path='../probe'),
                      proposal('run_command', program='/usr/bin/ls', args=['-la'])):
            with cli(['-a', tasks[2]]) as p:
                request(reply)
                out, err = p.communicate(timeout=3)
                assert key.encode() not in err and b'bad\x1b' not in err
                assert p.returncode == 1 and not out and (
                    '未验证'.encode() in err or '拒绝'.encode() in err), err
        for field, fact in [('commands', '拒绝 命令'), ('send_results', '已执行 命令')]:
            cfg.write_text(re.sub(field+r'=.*', field+'=[]', rules))
            with cli([tasks[0]]) as p:
                request(ls)
                out, err = p.communicate(timeout=3)
                assert p.returncode == 1 and not out and fact.encode() in err, err
                if field == 'send_results':
                    assert '拒绝 外发'.encode() in err
        cfg.write_text(rules)
        for i in range(257):
            (listing / str(i)).touch()
        with cli([tasks[1]]) as p:
            check_listing(tasks[1], False, None)
            assert p.communicate(timeout=3)[0] == b'finished' and p.returncode == 0
        cfg.write_text(base)
        for args in [['-a', '帮我进入 sub'], ['帮我进入 sub']]:
            with subprocess.Popen([sys.argv[1], *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  env=dict(os.environ, XDG_CONFIG_HOME=str(cfg.parent.parent))) as p:
                assert [t['function']['name'] for t in request(change('sub'))['tools']] == basic
                p.communicate(timeout=3)
                assert p.returncode != 0
        os.read(fd, 4096)
        other = root / 'other'
        other.mkdir()
        (root / 'linked').symlink_to(sub)
        (root / 'secret').mkdir()
        invalid = ('..', 'linked', 'probe', 'secret')
        for case in ('ask', 'reject', 'cancel', 'auto', 'missing', 'deny', 'send', 'stale', 'back', 'resume',
                     'bg', 'replace', 'link', 'last', 'text', *invalid):
            ask = case in ('ask', 'reject', 'cancel')
            cfg.write_text(base if ask else base + f'''
[permissions.auto]
workspace="{root}"
endpoint="{url}"
model="fixture"
allow={json.dumps([] if case == 'missing' else [directory])}
send_results={json.dumps([] if case == 'send' else [directory])}
deny={json.dumps([directory] if case == 'deny' else [])}
fallback="deny"
''')
            os.read(fd, 4096)
            with shell('xterm' if ask else 'dumb') as run:
                run()
                saved = termios.tcgetattr(run.fd)
                assert b'isolated' in run(b'inspect_state\n')
                idle()
                task = '@帮我进入刚才出错的模块目录' if case == 'resume' else '@帮我进入 sub'
                os.write(run.fd, task.encode() + (b'\x1b[Z' if ask else b'') + b'\n')
                first = request(event(dict(content='cd sub'), 'stop') if case == 'text'
                                else change(case if case in invalid else 'sub'))
                assert [t['function']['name'] for t in first['tools']] == basic + [name, directory]
                if ask:
                    for step in range(2):
                        buf = b''
                        while not (m := re.search(rb'yes %d [a-f0-9]{8}\r?\n' % (step + 1), buf)):
                            assert select.select([run.fd], [], [], 3)[0], buf
                            buf += os.read(run.fd, 4096)
                        if not step:
                            assert str(sub).encode() in buf
                        os.write(run.fd, {'reject': b'\n', 'cancel': b'\x03'}.get(case, m[0].replace(b'\r', b'')))
                        if case != 'ask':
                            break
                failed = case in (*invalid, 'reject', 'cancel', 'missing', 'deny', 'send')
                if not failed and case != 'text':
                    if case == 'last':
                        request(change('other', 'second'))
                    def finish():
                        if case in ('bg', 'stale', 'back', 'resume'):
                            assert b'Stopped' in run(b'\x1a')
                            assert b'isolated' in run(b'inspect_state\n')
                            if case == 'bg':
                                run(b'bg\n')
                            else:
                                if case != 'resume':
                                    run(b'cd other\n')
                                if case == 'back':
                                    run(b'cd -\n')
                                os.write(run.fd, b'fg\n')
                        if case in ('link', 'replace'):
                            sub.rename('saved')
                            sub.mkdir() if case == 'replace' else sub.symlink_to(other)
                        return answer
                    assert 'Registered' in request(finish)['messages'][-1]['content']
                if case == 'bg':
                    buf = b''
                    while b'finished' not in buf:
                        assert select.select([run.fd], [], [], 3)[0], buf
                        buf += os.read(run.fd, 4096)
                    for _ in range(100):
                        if b'Done' in run(b'jobs\n'):
                            break
                        select.select([], [], [], 0.01)
                    else:
                        raise AssertionError('background job did not finish')
                    output = b''
                else:
                    output = run()
                assert termios.tcgetattr(run.fd) == saved
                status = 130 if case == 'cancel' else int(failed)
                assert f'result:{status}'.encode() in run(b'probe $?\n'), (case, output)
                if case == 'send':
                    assert '已登记'.encode() in output and str(sub).encode() not in output
                if case in ('stale', 'back'):
                    assert '过期'.encode() in output
                if case in ('link', 'replace'):
                    assert '目标已改变'.encode() in output
                    sub.rmdir() if case == 'replace' else sub.unlink()
                    Path('saved').rename(sub)
                expected = sub if case in ('auto', 'ask', 'resume') else other if case in ('last','stale') else root
                assert (str(expected)+'\r\n').encode() in run(b'pwd\n'), (case, output)
                if expected != root:
                    assert (str(root)+'\r\n').encode() in run(b'cd -\n')
                os.read(fd, 4096)
                assert b'isolated' in run(b'inspect_state\n')
                idle()
        os.close(fd)

        # The parent owns session grants. A remembered scope survives shell exit.
        cfg.write_text(base)
        forbidden = []
        def scope_round(scope=None, repeat=False, conflict=False, full=False):
            os.write(run.fd, b'@inspect\n')
            request(proposal(name, scope='directory'))
            if scope:
                buf = b''
                while not (match := re.search(rb'yes \d+ [a-f0-9]{8}\r?\n', buf)):
                    assert select.select([run.fd], [], [], 3)[0], buf
                    buf += os.read(run.fd, 4096)
                assert b'clear-session' in buf and b'forget-workspace' in buf, buf
                assert "yes 仅本次，task 到任务结束，session 到退出".encode() in buf, buf
                if not full:
                    assert b"remember" in buf, buf
                if full:
                    assert b'remember' not in buf and '已达上限'.encode() in buf, buf
                os.write(run.fd, match[0].replace(b'\r', b'').replace(b'yes', scope))
            if repeat:
                again = dict(call, id='again', function=dict(name=name, arguments='{"scope": "directory"}'))
                request(event(dict(tool_calls=[again]), 'tool_calls'))
            if conflict:
                def update():
                    cfg.write_text(base + '# concurrent edit\n')
                    return answer
                request(update)
                output = run()
                assert any(msg.encode() in output for msg in ('任务已取消', '并发冲突')), output
                assert cfg.read_text() == base + '# concurrent edit\n'
                return
            request(answer)
            assert b'finished' in run()

        for count in (128, 127):
            keys = [f'{i:064x}' for i in range(count)]
            original = base + '[permissions]\ngrants=' + json.dumps(keys) + '\n'
            cfg.write_text(original)
            with shell('dumb') as run:
                run()
                if count == 128:
                    scope_round(b'yes', full=True)
                    assert cfg.read_text() == original
                else:
                    scope_round(b'remember')
                    assert len(tomllib.loads(cfg.read_text())['permissions']['grants']) == 128
                    assert b"result:0" in run(b"probe $?\n")
        with shell("dumb") as run:
            run()
            scope_round()
        cfg.write_text(base)
        with shell('dumb') as run:
            run()
            scope_round(b'yes')
            scope_round(b'task', True)
            scope_round(b'session')
            scope_round()
            run(b'@@permissions clear-session\n')
            scope_round(b'remember')
            assert b"result:0" in run(b"probe $?\n")
            assert 'grants' in cfg.read_text()
        with shell('dumb') as run:
            run()
            scope_round()
            run(b'@@permissions forget-workspace\n', prompt=b'[yes/N] > ')
            run(b'yes\n')
            assert 'grants' not in cfg.read_text()
            scope_round(b'yes')

            scope_round(b'session')
            run(b'cd sub\n')
            run(b'cd -\n')
            scope_round(b'session')
            assert b'clear-session' in run(b'@@permissions show\n')
        with shell('dumb') as run:
            run()
            scope_round(b'remember', conflict=True)
