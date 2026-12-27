"""D9 内部作业复核与会话冲突，测试驱动不增加 Shell 命令。"""
import os
from pathlib import Path
import pty
import re
import select
import signal
import subprocess
import sys
import tempfile
import termios
import time

command = [sys.argv[1], '--ignored', '--nocapture', '--test-threads=1', 'd9_driver']
with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    (root/'rush').mkdir()
    cfg = root/'rush/config.toml'
    original = f"""version=2
[agent]
provider="first"
model="chosen"
[providers.first]
protocol="openai-chat"
base_url="http://127.0.0.1:1111"
api_key_env="FIRST"
[providers.second]
protocol="openai-chat"
base_url="http://127.0.0.1:2222"
api_key_env="SECOND"
[permissions]
mode="auto"
[permissions.auto]
workspace="{tmp}"
endpoint="http://127.0.0.1:1111"
model="chosen"
allow=["replace_text"]
commands=[["/usr/bin/wc","-c"]]
send_results=["replace_text"]
deny=["run_command"]
fallback="ask"
[permissions.auto.reviewer]
model="judge"
endpoint="http://127.0.0.1:4444"
policy="check"
actions=["run_command"]
"""
    commands = os.environ['EXAMPLE_COMMANDS']
    outside = root/'outside'
    outside.mkdir()
    base = original
    for scenario in ['large', 'long', 'outside-cancel', 'outside-ask', 'outside-yes', 'forged', 'empty',
                         'none', 'cancel', 'bad', 'eof', 'interrupt', 'race', 'ask', 'yes', 'full']:
        original = base
        case = scenario.removeprefix('outside-')
        cwd = outside if scenario.startswith('outside-') or case == 'forged' else root
        if case in ('large', 'long'):
            policy = '策略' * (8000 if case == 'long' else 128)
            original = base.replace('[["/usr/bin/wc","-c"]]', commands).replace(
                'policy="check"', 'policy="\\u001b[31m'+policy+'"')
            case = 'ask'
        elif case == 'empty':
            original = base.split('[permissions.auto]')[0]
        cfg.write_text(original)
        if case == 'full':
            ref = 'credential="session:'+'1'*32+'"'
            cfg.write_text(original.split('[permissions]')[0].replace('api_key_env="FIRST"', ref)
                           .replace('api_key_env="SECOND"', ref)+'[permissions]\nmode="full"\n')
        inode = cfg.stat().st_ino
        env = dict(XDG_CONFIG_HOME=tmp, TERM='xterm', CASE=case, SECOND='synthetic-secret')
        if case in ('none', 'forged', 'empty'):
            subprocess.run(command, env=env, cwd=cwd, start_new_session=True,
                           check=True, timeout=4, capture_output=True)
            assert cfg.stat().st_ino == inode and cfg.read_text() == original
            continue
        pid, fd = pty.fork()
        if not pid:
            os.chdir(cwd)
            os.execve(command[0], command, env)
        modes = termios.tcgetattr(fd)
        deadline = time.monotonic()+6
        data = bytearray()

        def until(pattern):
            while not (match := re.search(pattern, data)):
                assert select.select([fd], [], [], max(0, deadline-time.monotonic()))[0], (case, data)
                try:
                    data.extend(os.read(fd, 8192))
                except OSError:
                    raise AssertionError((case, data))
            return match.group()

        try:
            answer = until(rb'yes 0 [a-f0-9]{8}\r?\n').replace(b'\r', b'')
            if case == 'full':
                assert b'alternate' in data and b'second' in data and b'2222' in data
                assert b'temporary-secret' not in data and b'original-secret' not in data
                os.write(fd, b'no\n')
            else:
                assert all(s in data for s in [b'second', b'2222', b'chosen', b'replace_text',
                                           b'/usr/bin/wc', '结果外发'.encode()])
                assert f'工作区 "{root}"'.encode() in data
                assert all(x.encode() in data for x in ['环境变量', '本地读写', '拒绝', '回退', '独立审查', 'judge',
                                                       '仅人工审批', '信任并记住', 'cancel'])
                if scenario in ('large', 'long'):
                    assert b'\x1b[31m' not in data
                    assert data.count(b'/usr/bin/') == 50 and b'/usr/bin/python3' in data
                    assert ('省略'.encode() in data) == (scenario == 'long')
                    assert len(data) < 17000
            if case == 'race':
                cfg.write_text(original+'# external\n')
            if case != 'full':
                os.write(fd, dict(ask=answer.replace(b'yes', b'ask'), cancel=b'cancel\n',
                              bad=b'yes\n', eof=b'\x04', interrupt=b'\x03').get(case, answer))
            switched = None
            if case in ('yes', 'ask'):
                if case == 'yes':
                    until(rb'yes/N\] > ')
                    switched = cfg.stat().st_ino
                    assert switched != inode
                    os.write(fd, b'yes\n')
                    until(rb'(?:yes/N\] > )[\s\S]*yes/N\] > ')
                    assert cfg.stat().st_ino != switched
                    switched = cfg.stat().st_ino
                    os.write(fd, b'yes\n')
                until(b'SHELL MODE')
                assert '当前模型：chosen'.encode() in data and data.count('提供商 second'.encode()) >= 3
                if case == 'ask':
                    assert cfg.read_text() == original and cfg.stat().st_ino == inode
                os.write(fd, b'@')
                until((b'ASK' if case == 'ask' else b'AUTO')+b' MODE - chosen / second')
                cfg.write_text(cfg.read_text().replace('chosen', 'updated'))
                os.write(fd, b'task\n')
                until('重试'.encode())
            until(b'1 passed')
            if scenario == 'outside-yes':
                assert data.count('信任并记住'.encode()) == 1
            assert b'synthetic-secret' not in data and b'SECOND' not in data
            assert termios.tcgetattr(fd) == modes
            if case == 'yes':
                assert cfg.stat().st_ino != switched
                assert '[permissions.trust]' in cfg.read_text()
            else:
                assert cfg.stat().st_ino == inode
                if case not in ('ask','race','full'):
                    assert cfg.read_text() == original
            while True:
                done, status = os.waitpid(pid, os.WNOHANG)
                if done:
                    pid = None
                    assert status == 0
                    break
                assert time.monotonic() < deadline
                time.sleep(0.01)
        finally:
            os.close(fd)
            if pid:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
