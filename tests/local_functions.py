"""Isolated local functions, including offline controls for the enhanced editor."""
import ctypes
import json
import os
from pathlib import Path
import pty
import select
import socket
import subprocess
import termios
import time
import tomllib

from fusion import DONE, RUSH, exchange, program, status
from session_context import install_inspector


def execute(source, code=0, out=b'', err=b'', stdin=False):
    args = [] if stdin else ['-c', source]
    p = subprocess.run([RUSH, *args], input=source if stdin else b'',
                       capture_output=True, timeout=4)
    assert (p.returncode, p.stdout) == (code, out), p
    assert (err in p.stderr if err else not p.stderr), p


def script(shell, path):
    items = {}

    def add(name, body, params=()):
        items[name] = (body, params)

    add('wrap', '/usr/bin/printf "<%s>" $arg', ['arg'])
    add('scope', '/usr/bin/printenv X; export arg=changed; unset X; false', ['arg'])
    add('cdtest', 'cd sub; d2', ['XDG_CONFIG_HOME'])
    add('move', 'cd sub; pwd')
    add('localpipe', 'probe hi | @missing')
    add('jump', 'break')
    add('delay', '/bin/sleep 20', ['arg'])
    add('forever', 'forever')
    for i in range(17):
        add(f'd{i}', f'd{i+1}' if i < 16 else 'true')
    path.write_text('version=1\n' + ''.join(
        f'[functions.{n}]\nparams={json.dumps(keys)}\ndescription=""\nbody={json.dumps(body)}\n'
        for n, (body, keys) in items.items()))
    path.chmod(0o600)
    program('wrap', 'echo external')
    Path('sub').mkdir()
    data = 'a 中文 *=;'.encode()+b'\xff'
    execute(b"wrap '"+data+b"'", out=b'<'+data+b'>', stdin=True)
    execute("wrap ''", out=b'<>')
    execute('wrap', 2, err=b'arg')
    execute('export arg=orig; X=local; X=prefix scope inner; /bin/echo $?; '
            '/usr/bin/printenv arg; /bin/echo $X; /usr/bin/printenv X',
            1, b'prefix\n1\norig\nlocal\n')
    execute('scope a; /usr/bin/printenv arg', 1)
    execute('for i in a b; do jump; /bin/echo $i; done', out=b'a\nb\n', err='跳转'.encode())
    cwd = os.getcwdb()
    execute('cdtest /nonexistent && d1')
    execute('move > result; pwd', out=cwd+b'/sub\n')
    assert Path('result').read_bytes() == cwd+b'/sub\n'
    execute('move | /bin/cat; pwd', out=cwd+b'/sub\n'+cwd+b'\n')
    execute(b'move > bgout &\n/bin/sleep 0.2\npwd\n', out=cwd+b'\n', err=b'Running', stdin=True)
    assert Path('bgout').read_bytes() == cwd+b'/sub\n'
    execute(r"\wrap; 'wrap'", out=b'external\nexternal\n')
    execute(b"alias proxy=wrap\nproxy foo\n", out=b'<foo>', stdin=True)
    for args in [['wrap'], ['--', 'wrap']]:
        p = subprocess.run([RUSH, *args], capture_output=True, timeout=3)
        assert (p.returncode, p.stdout, p.stderr) == (0, b'external\n', b''), p
    execute('d1')
    for name in ('d0', 'forever'):
        execute(name, 1, err=b'16')
    with shell('dumb') as run:
        run()
        run(b'localpipe\n')
        status(run, 127)
        run(b'arg=outer\n')
        original = termios.tcgetattr(run.fd)

        def foreground(keys):
            os.write(run.fd, keys+b'\n')
            deadline = time.monotonic()+2
            while os.tcgetpgrp(run.fd) == run.pid:
                assert time.monotonic() < deadline
                time.sleep(0.01)

        foreground(b'delay inner')
        run(b'\x03')
        status(run, 130)
        assert b'result:outer' in run(b'probe "$arg"\n')
        foreground(b'delay inner | /bin/cat')
        assert b'Stopped' in run(b'\x1a')
        assert b'Stopped' in run(b'jobs\n')
        run(b'bg\n')
        assert b'Running' in run(b'jobs\n')
        foreground(b'fg')
        run(b'\x03')
        status(run, 130)
        assert termios.tcgetattr(run.fd) == original
        assert os.tcgetpgrp(run.fd) == run.pid
    path.chmod(0o644)
    execute('wrap; true', out=b'external\n')
    path.chmod(0o600)
    path.write_text('broken')
    execute('wrap; pwd', out=b'external\n'+cwd+b'\n')
    path.unlink()


def review(shell, path):
    prompt = b' > '
    with shell() as run:
        run()
        modes = termios.tcgetattr(run.fd)
        run(b'@@fn save demo --from-last\n')
        status(run, 1)
        for args in (b'save cd', b'list > marker', b'save bad extra'):
            run(b'@@fn '+args+b'\n')
            status(run, 2)
        assert not Path('marker').exists()
        for abort, code in [(b'\x03', 130), (b'\x04', 0), (b'yes \n', 0)]:
            run(b'@@fn save demo\n', prompt)
            run(b'\n', prompt)
            run(b'\n', prompt)
            run(b'true\n', prompt)
            run(abort)
            status(run, code)
            assert not path.exists() and termios.tcgetattr(run.fd) == modes
        assert '暂无'.encode() in run(b'@@fn\n')
        for invalid in (b'echo PASSWORD', b'true |'):
            run(b'@@fn save demo\n', prompt)
            run(b'\n', prompt)
            run(b'\n', prompt)
            run(invalid+b'\n')
            status(run, 2)
            assert not path.exists()
        run(b'probe saved\n')
        run(b'probe SECRET\n')
        run(b'@@fn save demo --from-l\t\n', prompt)
        run(b'\n', prompt)
        preview = run(b'desc\n', prompt)
        for part in [b'probe saved', b'demo', b'desc', b'functions.toml', b'yes', '新建'.encode()]:
            assert part in preview, preview
        run(b'yes\n')
        assert b'result:saved' in run(b'demo\n')
        assert path.stat().st_mode & 0o777 == 0o600
        initial = path.read_bytes()
        for cancel, code in [(b'YES\n', 0), (b'\n', 0), (b'\x04', 0), (b'\x03', 130)]:
            run(b'@@fn remove demo\n', prompt)
            run(cancel)
            assert termios.tcgetattr(run.fd) == modes
            status(run, code)
            assert path.read_bytes() == initial
        run(b'@@fn save demo\n', prompt)
        run(b'arg\n', prompt)
        run(b'info\n', prompt)
        preview = run(b'inspect_state; @local "$arg"\n', prompt)
        assert '覆盖'.encode() in preview and b'@local' in preview
        run(b'yes\n')
        assert tomllib.loads(path.read_text())['functions']['demo']['params'] == ['arg']
        assert b'demo(arg)' in run(b'@@fu\t li\t\n')
        assert b'@local' in run(b'@@fn sh\t de\t\n')
        result = run(b'dem\t ok\n')
        assert b'isolated\r\n' in result and b'local:ok\r\n' in result, result
        run(b'@@fn remove demo\n', prompt)
        with path.open('a') as stream:
            stream.write('# concurrent\n')
        run(b'yes\n')
        status(run, 1)
        assert b'concurrent' in path.read_bytes()
        run(b'@@fn remove demo\n', prompt)
        run(b'yes\n')
        for sub in (b'show', b'remove'):
            run(b'@@fn '+sub+b' demo\n')
            status(run, 1)
    assert b'@@fn' not in Path('state/rush/history').read_bytes()


def check_functions(shell, cfg):
    os.environ.update(XDG_CONFIG_HOME=str(cfg.parent.parent), XDG_STATE_HOME=str(Path.cwd()/'state'))
    path = cfg.with_name('functions.toml')
    cfg.with_name('config').write_text('history=file')
    version = '2'*32
    slot = cfg.with_name('credential-chosen-'+version)
    slot.write_text('fixture-819')
    slot.chmod(0o600)
    program('@local', 'echo "local:$1"')
    install_inspector(Path.cwd(), strict=True)
    with socket.socket() as server:
        server.bind(('127.0.0.1', 0))
        server.listen()
        server.settimeout(4)
        cfg.write_text(f'''version=2
[agent]
provider="chosen"
model="fixture"
[providers.chosen]
protocol="openai-chat"
base_url="http://127.0.0.1:{server.getsockname()[1]}/v1"
credential="file:{version}"
''')
        cfg.chmod(0o600)
        libc = ctypes.CDLL(None)
        fd = libc.inotify_init1(os.O_CLOEXEC | os.O_NONBLOCK)
        assert fd >= 0
        try:
            for watched in (cfg, slot):
                assert libc.inotify_add_watch(fd, os.fsencode(watched), 0x21) >= 0
            script(shell, path)
            review(shell, path)
            assert not select.select([server, fd], [], [], 0)[0]
            path.write_text('version=1\n[functions.resume]\nparams=[]\ndescription=""\nbody="fg"\n'
                            '[functions.restart]\nparams=[]\ndescription=""\nbody="bg"\n'
                            '[functions.cancel]\nparams=[]\ndescription=""\nbody="jobs --cancel"\n')
            with shell() as run:
                run()
                os.write(run.fd, b'@positive\n')
                def stopped():
                    assert b'Stopped' in run(b'\x1a')
                    for command in (b'resume', b'restart', b'cancel'):
                        assert '不能恢复'.encode() in run(command+b'\n')
                        status(run, 1)
                    os.write(run.fd, b'fg\n')
                    return DONE

                exchange(server, stopped, run)
                run()
                assert os.read(fd, 4096)
                assert '离线本地函数'.encode() in run(b'@@help\n')
                run(b'@@\n', b'Esc')
                assert b'> @@fn' in run(b'f', b'Esc') + run(b'n', b'Esc')
                run(b'\n')
            os.environ['LC_ALL'] = 'en_US'
            with shell() as run:
                run()
                assert b'Offline local functions' in run(b'@@help\n')
        finally:
            os.close(fd)
    master, slave = pty.openpty()
    try:
        with subprocess.Popen([RUSH], stdin=slave, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              start_new_session=True) as child:
            os.write(master, b'@@fn save demo\nexit\n')
            _, err = child.communicate(timeout=3)
            assert child.returncode == 1 and '控制终端'.encode() in err, err
    finally:
        os.close(master)
        os.close(slave)
