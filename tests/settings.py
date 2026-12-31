"""D15. Exercise both terminal paths with a passive loopback listener."""
import os
import pty
import re
import select
import socket
import subprocess
import sys
import termios
import tomllib


def check_settings(shell, cfg, history):
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        sock.listen()
        url = f'http://127.0.0.1:{sock.getsockname()[1]}'
        base = f'provider="openai-chat"\nmodel="demo"\nbase_url="{url}"\n'
        prompt = b'[yes/N] > '

        def type_line(line):
            output = b''
            for i, byte in enumerate(line, 7):
                output += run(bytes([byte]), f'\x1b[{i}C'.encode())
            return output

        def command(line, stop=b'rush> '):
            if enhanced:
                type_line(line)
                line = b''
            data = run(line+b'\n', stop)
            assert url.encode() not in data and b'hidden-slot_file' not in data
            return data

        def status(n):
            if enhanced:
                type_line(b'probe $?')
            assert f'result:{n}\r\n'.encode() in run(b'\n' if enhanced else b'probe $?\n')
            assert not select.select([sock], [], [], 0)[0]

        def save(line):
            assert b' -> ' in command(line, prompt)
            output = run(b'yes\n')
            status(0)
            return output

        enhanced = False
        with shell('dumb') as run:
            run()
            saved = termios.tcgetattr(run.fd)
            for name in (b'@@settings', b'@@config'):
                assert b'language = auto' in command(name)
                status(0)
                assert b'@@onboard' in command(name+b' reset')
                status(1)
            assert not cfg.exists()
            cfg.write_text(base)
            cfg.chmod(0o666)
            command(b'@@settings set theme plain')
            status(1)
            cfg.chmod(0o600)
            stamp = cfg.stat().st_ctime_ns
            for args in (b'set language EN', b'set theme dark', b'set show_provider 0',
                         b'set show_model True', b'set credentials.store disk', b'set x x',
                         b'show x', b'reset | cat', b'set language $LANG', b'bad'):
                command(b'@@config '+args)
                status(2)
            for answer in (b'no\n', b'YES\n', b'\x1b', b'\x04', b'\x03'):
                command(b'@@settings set language en', prompt)
                run(answer)
                assert termios.tcgetattr(run.fd) == saved
                status(130 if answer == b'\x03' else 0)
            command(b'@@config reset')
            status(0)
            assert cfg.stat().st_ctime_ns == stamp
            command(b'@@config set theme plain', prompt)
            cfg.write_text(base+'# race\n')
            run(b'yes\n')
            status(1)
            assert cfg.read_text() == base+'# race\n'
            save(b'@@config set language en')
            backup, = cfg.parent.glob('*.bak')
            assert backup.stat().st_mode & 0o777 == 0o600 and backup.read_text() == base+'# race\n'
            assert b'Local help' in command(b'@@help')
            assert b'Configured' in command(b'@@status')
            assert command(b"@@model --capabilities").count(b"unknown") == 6
            assert b"No recent" in command(b"@@models --recent")
            assert b'effective language en' in command(b'@@settings show')
            save(b'@@settings set language zh-CN')
            assert '本地帮助'.encode() in command(b'@@help')
            save(b'@@config set language auto')
            slot = '1'*32
            slot_file = cfg.parent/('credential-default-'+slot)
            slot_file.write_text('hidden-slot_file')
            slot_file.chmod(0o600)
            os.utime(slot_file, (1, 1))
            trust = 'a'*64
            cfg.write_text(cfg.read_text().replace('[providers.default]',
                f'[providers.default]\ncredential="file:{slot}"')+
                f'\n[permissions.auto]\nworkspace="{os.getcwd()}"\nendpoint="{url}"\nmodel="demo"\n[permissions.trust]\n{trust}="{trust}"\n')
            for choice in (b'env', b'keyring', b'file', b'session', b'auto'):
                line = b'@@settings set credentials.store '+choice
                save(line)
                stamp = cfg.stat().st_ctime_ns
                command(line)
                status(0)
                assert cfg.stat().st_ctime_ns == stamp
                assert b'credentials.store = '+choice in command(b'@@config show')

        enhanced = True
        with shell() as run:
            run()
            modes = termios.tcgetattr(run.fd)
            save(b'@@settings set theme plain')
            for option in (b"--current", b"--recent", b"--capabilities"):
                assert not re.search(rb"\x1b\[[0-9;]*m", command(b"@@model "+option))
                status(0)
            for change, expected in [(None, b' - demo / default'), (b'show_provider false', b' - demo'),
                                     (b'show_model false', b''), (b'show_provider true', b'')]:
                if change:
                    save(b'@@config set '+change)
                bar = type_line(b'@x')
                assert b'AUTO MODE'+expected+b'\x1b[1A' in bar, bar
                assert not re.search(rb'\x1b\[[0-9;]*m', bar)
                run(b'\x03')
            menu = command(b'@@', b'Esc')
            assert not re.search(rb'\x1b\[[0-9;]*m', menu)
            for byte in b'settings':
                menu = run(bytes([byte]), b'Esc')
            assert b'> @@settings' in menu
            run(b'\n', b'Esc')
            assert b'show_model = false' in run(b'\n')
            for key in (b'\x1b', b'\x04', b'\x03'):
                command(b'@@config', b'Esc')
                run(key)
                assert modes == termios.tcgetattr(run.fd)
                status(130 if key == b'\x03' else 0)
            command(b'@@settings', b'Esc')
            run(b'\x1b[B', b'Esc')
            run(b'\n', b'Esc')
            run(b'\x1b[B', b'Esc')
            assert b'zh-CN' in run(b'\n', prompt)
            run(b'yes\n')
            status(0)
            save(b'@@config reset')
            doc = tomllib.loads(cfg.read_text())
            assert doc['ui']['theme'] == 'default' and doc['ui']['show_model'] is True
            assert doc['permissions']['trust'] == {trust: trust}
            assert b'\x1b[34mAUTO MODE - demo / default' in type_line(b'@x')
            run(b'\x03')
        os.environ.update(NO_COLOR='', LC_MESSAGES='EN_US', LANG='zh_CN')
        with shell() as run:
            run()
            assert b'NO_COLOR=forced off' in command(b'@@settings show')
            assert b'\x1b[34m' not in type_line(b'@x')
            run(b'\x03')
            assert b'Local help' in command(b'@@', b'Esc')
            run(b'\x1b')
        enhanced = False
        for lc, messages, lang, expected in [('en_US', 'zh', 'zh', b'en'), ('C', 'en', 'en', b'zh-CN'),
                                              ('', '', 'En', b'en'), ('', 'zh', 'en', b'zh-CN')]:
            os.environ.update(LC_ALL=lc, LC_MESSAGES=messages, LANG=lang)
            with shell('dumb') as run:
                run()
                assert b'Locale='+expected in command(b'@@settings show')
        os.environ.update(LC_ALL='en')
        env = dict(os.environ, XDG_CONFIG_HOME=str(cfg.parent.parent), TERM='dumb')
        for args, stdin in [(['-c', '@@settings show'], b''), ([], b'@@config reset\n')]:
            assert subprocess.run([sys.argv[1], *args], input=stdin, capture_output=True,
                                  env=env, timeout=3).returncode == 127
        master, slave = pty.openpty()
        try:
            with subprocess.Popen([sys.argv[1]], stdin=slave, start_new_session=True,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env) as child:
                os.write(master, b'@@config reset\n@@settings set language en\nexit\n')
                try:
                    _, err = child.communicate(timeout=3)
                finally:
                    child.kill()
                assert child.returncode == 1 and err.count(b'foreground') == 2, err
        finally:
            os.close(master)
            os.close(slave)
        assert slot_file.stat().st_atime_ns == 10**9
        assert b'@@' not in history.read_bytes()
        assert not select.select([sock], [], [], 0)[0]
