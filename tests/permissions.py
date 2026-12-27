"""D14. No provider requests, including during terminal challenges."""
import hashlib
import os
from pathlib import Path
import pty
import re
import select
import socket
import subprocess
import sys
import termios
import tomllib


def check_permissions(shell, cfg, history):
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        sock.listen()
        url = f'http://127.0.0.1:{sock.getsockname()[1]}'
        base = f'provider="openai-chat"\nmodel="demo"\nbase_url="{url}"\n'
        rules = f'''[permissions.auto]
workspace="{Path.cwd()}"
endpoint="{url}"
model="demo"
allow=["read_file"]
commands=[["/usr/bin/wc","-c"]]
send_results=["read_file"]
deny=["replace_text"]
[permissions.auto.reviewer]
endpoint="{url}/hidden"
model="judge"
policy="hidden-policy"
actions=["run_command"]
api_key_env="SECRET_REF"
'''
        prefix = b'@@permissions'
        prompt = b'[yes/N] > '

        def status(n):
            assert termios.tcgetattr(run.fd) == saved
            assert f'result:{n}\r\n'.encode() in run(b'probe $?\n')
            assert not select.select([sock], [], [], 0)[0]

        def cmd(args=b'', stop=b'rush> '):
            return run(prefix+args+b'\n', stop)

        def change(args):
            cmd(args, prompt)
            run(b'yes\n')
            status(0)

        def data():
            return tomllib.loads(cfg.read_text())['permissions']

        with shell('dumb') as run:
            run()
            saved = termios.tcgetattr(run.fd)
            assert b'@@onboard' in cmd()
            status(1)
            cfg.write_text(base)
            cfg.chmod(0o666)
            assert b'@@onboard' in cmd(b' show')
            status(1)
            cfg.chmod(0o600)
            for bad in (b' bogus', b' show x', b' mode x', b' revoke a/b',
                        b' revoke $HOME', b' reset-full > output', b' | cat'):
                cmd(bad)
                status(2)
            cmd(b' mode auto')
            status(1)
            cmd(b' mode ask')
            status(0)
            assert cfg.read_text() == base and not Path('output').exists()
            run(b'probe "first\n', b'\r\n> ')
            assert b'first\r\n@@permissions' in run(b'@@permissions"\n')
            legacy = base + rules
            cfg.write_text(legacy)
            for args in (b'', b' show'):
                report = cmd(args)
                assert b'/usr/bin/wc -c' in report and b'read_file' in report
                assert b'hidden' not in report and b'SECRET_REF' not in report
                assert '当前目标已信任：是'.encode() in report
                status(0)
            cmd(b' revoke missing')
            status(1)
            cmd(b' revoke default', prompt)
            cfg.write_text(legacy+'# concurrent\n')
            run(b'yes\n')
            status(1)
            assert cfg.read_text() == legacy+'# concurrent\n'
            change(b' revoke default')
            backup, = cfg.parent.glob('*.bak')
            assert backup.stat().st_mode & 0o777 == 0o600
            assert backup.read_text() == legacy+'# concurrent\n'
            assert data()['trust'] == {}
            change(b' mode auto')
            assert data()['mode'] == 'auto' and data()['trust'] == {}
            inode = cfg.stat().st_ino
            cmd(b' mode auto')
            status(0)
            assert cfg.stat().st_ino == inode
            change(b' mode ask')
            assert data()['mode'] == 'ask'
            for key in (b'yes\n', b'\x1b', b'\x04', b'\x03'):
                cmd(b' mode full', b'[] > ')
                run(key)
                status(130 if key == b'\x03' else 0)
                assert data()['mode'] == 'ask'
            warning = cmd(b' mode full', b'[] > ')
            assert '任意程序'.encode() in warning
            run(re.search(rb'yes 0 [0-9a-f]{8}', warning).group()+b'\n')
            status(0)
            assert data()['mode'] == 'full' and not list(cfg.parent.glob('.full-*'))
            cmd(b' reset-full')
            status(0)
            m = cfg.stat()
            stamp = f'{m.st_dev}:{m.st_ino}:{m.st_ctime_ns//10**9}:{m.st_ctime_ns%10**9}:'
            marker = cfg.parent/('.full-'+hashlib.sha256(stamp.encode()+cfg.read_bytes()).hexdigest())
            marker.touch(0o600)
            assert '当前 有效'.encode() in cmd(b' show')
            unsafe = cfg.parent/('.full-'+'a'*64)
            other = cfg.parent/'.full-other'
            other.touch()
            for kind in ('link', 'wide', 'hard'):
                if kind == 'link':
                    unsafe.symlink_to(other)
                elif kind == 'hard':
                    os.link(marker, unsafe)
                else:
                    unsafe.touch()
                    unsafe.chmod(0o644)
                cmd(b' reset-full', prompt)
                assert '警告'.encode() in run(b'yes\n')
                status(1)
                assert marker.exists() and unsafe.exists()
                unsafe.unlink()
            change(b' reset-full')
            assert other.exists() and not marker.exists()
            # Abort the independent full gate before any HTTP request.
            challenge = run(os.fsencode(sys.argv[1])+b' -a demo\n', b'\r\n')
            while not re.search(rb'yes 0 [0-9a-f]{8}', challenge):
                challenge += run(prompt=b'\r\n')
            run(b'no\n')
            status(1)
            slot = '1'*32
            credential = cfg.parent/('credential-default-'+slot)
            credential.write_bytes(b'hidden-fixture')
            credential.chmod(0o600)
            os.utime(credential, (1, 1))
            old = 'a'*64

            def key(name):
                return old+hashlib.sha256(name.encode()).hexdigest()

            cfg.write_text(f'''version=2
[agent]
provider="default"
model="demo"
[providers.default]
protocol="openai-chat"
base_url="{url}"
credential="file:{slot}"
[providers.second]
protocol="openai-chat"
base_url="{url}"
{rules}
[permissions.trust]
{key('default')}="{old}"
{key('second')}="{old}"
{old}="{old}"
''')
            assert b'hidden' not in cmd(b' show')
            change(b' revoke default')
            records = data()['trust']
            assert key('default') not in records and key('second') in records
            assert '0'*64+key('default')[64:] in records
            change(b' revoke all')
            assert data()['trust'] == {} and data()['auto']['allow'] == ['read_file']
            assert credential.stat().st_atime_ns == 10**9
            cmd(b' revoke', b'[0] > ')
            run(b'1\n', prompt)
            run(b'yes\n')
            status(0)
        with shell() as run:
            run()
            saved = termios.tcgetattr(run.fd)

            def type_line(line):
                for i, byte in enumerate(line, 7):
                    run(bytes([byte]), f'\x1b[{i}C'.encode())

            type_line(b'@@')
            run(b'\n', b'Esc')
            for byte in b'permissions':
                menu = run(bytes([byte]), b'Esc')
            assert b'> @@permissions' in menu
            run(b'\n', b'Esc')
            assert b'read_file' in run(b'\n')
            status(0)
            for key in (b'\x1b', b'\x04', b'\x03'):
                type_line(prefix)
                run(b'\n', b'Esc')
                run(key)
                status(130 if key == b'\x03' else 0)
            type_line(prefix+b' show')
            assert b'read_file' in run(b'\n')
            status(0)
            type_line(prefix)
            run(b'\n', b'Esc')
            run(b'\x1b[B', b'Esc')
            run(b'\n', b'Esc')
            run(b'\x1b[B', b'Esc')
            assert b'read_file' in run(b'\n', prompt)
            run(b'yes\n')
            status(0)
            assert data()['mode'] == 'auto' and data()['trust'] == {}
        assert credential.stat().st_atime_ns == 10**9
        assert prefix not in history.read_bytes()
        env = dict(os.environ, XDG_CONFIG_HOME=str(cfg.parent.parent))
        for args, stdin in [(['-c', '@@permissions show'], b''), ([], b'@@permissions show\n')]:
            result = subprocess.run([sys.argv[1], *args], input=stdin, capture_output=True,
                                    env=env, timeout=3)
            assert result.returncode == 127
        master, slave = pty.openpty()
        try:
            with subprocess.Popen([sys.argv[1]], stdin=slave, start_new_session=True,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  env=env) as child:
                os.write(master, b''.join(prefix+b' '+a+b'\n' for a in
                         (b'mode ask', b'mode auto', b'mode full', b'revoke all', b'reset-full'))+b'exit\n')
                try:
                    _, err = child.communicate(timeout=3)
                finally:
                    child.kill()
                assert child.returncode == 1 and err.count('前台控制终端'.encode()) == 5
        finally:
            os.close(master)
            os.close(slave)
        assert not select.select([sock], [], [], 0)[0]

        cfg.write_text(base)
        with shell('dumb') as run:
            run()
            saved = termios.tcgetattr(run.fd)
            change(b' revoke all')
            assert data() == {'trust': {}}
            cmd(b' mode auto')
            status(1)
