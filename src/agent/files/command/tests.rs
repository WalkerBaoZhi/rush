use super::super::{Temp, control};
use super::*;
use std::{
    os::unix::fs::{PermissionsExt, symlink},
    os::unix::process::ExitStatusExt,
    path::Path,
};

fn wc(path: Option<&str>) -> Request<'_> {
    Request {
        program: "/usr/bin/wc",
        args: &["-c"],
        stdin_file: path,
    }
}
fn check_output(report: Report, expected: &[u8]) {
    assert_eq!(report.status.code(), Some(0));
    assert_eq!(report.stopped, None);
    assert!(report.stdout.eof && report.stderr.eof);
    assert_eq!(report.stdout.head, expected);
    assert!(report.stderr.head.is_empty());
}

#[test]
fn only_approved_wc_reads_revalidated_stdin() {
    let tmp = Temp::new();
    let starts = STARTS.get();
    let path = "greeting.txt";
    let file = tmp.0.join(path);
    fs::write(&file, "hello\n").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let names = [path];
    let ws = tmp.workspace(&names);
    let mut gate = Gate::default();
    let result = run_command(&ws, &mut gate, &control(), wc(Some(path)), |id, p| {
        assert_eq!(id, 1);
        for value in [
            "/usr/bin/wc",
            r#"["-c"]"#,
            tmp.0.to_str().unwrap(),
            path,
            "环境=空",
            "只读",
        ] {
            assert!(p.contains(value), "{p}");
        }
        true
    });
    check_output(result.unwrap(), b"6\n");
    check_output(
        run_command(&ws, &mut gate, &control(), wc(None), |n, _| n == 2).unwrap(),
        b"0\n",
    );
    assert_eq!(
        run_command(&ws, &mut gate, &control(), wc(Some(path)), |_, _| false).unwrap_err(),
        Failure::Stopped(End::ToolRejected)
    );
    assert_eq!(fs::read(&file).unwrap(), b"hello\n");
    assert_eq!(STARTS.get(), starts + 2);
    for link in [false, true] {
        let result = run_command(&ws, &mut gate, &control(), wc(Some(path)), |_, _| {
            if link {
                fs::rename(&file, tmp.0.join("other")).unwrap();
                symlink("other", &file).unwrap();
            } else {
                fs::write(&file, "hullo\n").unwrap();
            }
            true
        });
        assert_eq!(result.unwrap_err(), Failure::Changed);
        assert_eq!(STARTS.get(), starts + 2);
    }
}

#[test]
fn no_fallback_for_unknown_programs_or_arguments() {
    struct ResetDisabled(bool);
    impl Drop for ResetDisabled {
        fn drop(&mut self) {
            sandbox::DISABLED.set(self.0);
        }
    }
    let _reset = ResetDisabled(sandbox::DISABLED.replace(true));
    let temp = Temp::new();
    let ws = temp.workspace(&["../x", ".env"]);
    check_output(
        run_command(
            &ws,
            &mut Gate::default(),
            &control(),
            wc(None),
            |_, preview| preview.contains("受限清单降级"),
        )
        .unwrap(),
        b"0\n",
    );
    for request in [
        Request {
            program: "/usr/bin/touch",
            args: &["marker"],
            stdin_file: None,
        },
        Request {
            program: "/usr/bin/sudo",
            args: &["true"],
            stdin_file: None,
        },
        Request {
            program: "/bin/sh",
            args: &["-c", "touch marker"],
            stdin_file: None,
        },
        Request {
            program: "sudo",
            ..wc(None)
        },
        Request {
            program: "rush",
            ..wc(None)
        },
        Request {
            program: "wc",
            ..wc(None)
        },
        Request {
            args: &["-c", "file"],
            ..wc(None)
        },
        Request {
            args: &["-c;touch marker"],
            ..wc(None)
        },
        Request {
            args: &["--help"],
            ..wc(None)
        },
        wc(Some("../x")),
        wc(Some(".env")),
        wc(Some("unknown")),
    ] {
        assert_eq!(
            run_command(
                &ws,
                &mut Gate::default(),
                &control(),
                request,
                |_, _| panic!("asked")
            )
            .unwrap_err(),
            Failure::Denied
        );
    }
    assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 0);
}

// 以下固定替身直接测试执行层，绝不加入工具白名单。
fn fixture(root: &Path, script: &str, ctl: &Control<'_>, limit: Duration) -> Report {
    execute(
        "/usr/bin/python3",
        &["-I", "-S", "-c", script],
        &File::open(root).unwrap(),
        Stdio::null(),
        ctl,
        limit,
    )
    .unwrap()
}

#[test]
fn separate_group_empty_environment_closed_fds_and_exact_status() {
    let temp = Temp::new();
    let root = File::open(&temp.0).unwrap();
    let report = fixture(
        &temp.0,
        r#"
import os
assert os.getpgrp()==os.getpid()
assert open('/proc/self/environ','rb').read()==b''
assert os.read(0,1)==b''
assert not any(int(fd)>2 and os.path.exists('/proc/self/fd/'+fd) for fd in os.listdir('/proc/self/fd'))
os.write(1,os.getcwdb())
os.write(2,b'failure')
os._exit(42)
"#,
        &control(),
        Duration::from_secs(3),
    );
    assert_eq!(report.status.code(), Some(42), "{:?}", report.stderr);
    assert_eq!(report.stdout.head, temp.0.as_os_str().as_encoded_bytes());
    assert_eq!(report.stderr.head, b"failure");
    let signal = fixture(
        &temp.0,
        "import os,signal;os.kill(os.getpid(),signal.SIGUSR1)",
        &control(),
        Duration::from_secs(3),
    );
    assert_eq!(signal.status.signal(), Some(libc::SIGUSR1));
    assert_eq!(signal.stopped, None);
    let missing = temp.0.join("missing");
    assert_eq!(
        execute(
            missing.to_str().unwrap(),
            &[],
            &root,
            Stdio::null(),
            &control(),
            Duration::from_secs(1)
        )
        .unwrap_err(),
        Failure::Spawn(io::ErrorKind::NotFound)
    );
}

#[test]
fn drains_both_streams_with_bounded_head_and_tail() {
    let temp = Temp::new();
    let report = fixture(
        &temp.0,
        r#"
import os
for i in range(256):
    os.write(1,bytes([i])*4096)
    os.write(2,bytes([255-i])*4096)
"#,
        &control(),
        Duration::from_secs(5),
    );
    assert!(report.status.success());
    for (stream, first, last) in [(&report.stdout, 0, 255), (&report.stderr, 255, 0)] {
        assert!(stream.eof);
        assert_eq!(stream.head, vec![first; EDGE]);
        assert_eq!(stream.tail, vec![last; EDGE]);
        assert_eq!(stream.omitted, (1024 * 1024 - 2 * EDGE) as u64);
    }
    assert_eq!(report.result().unwrap(), (true, "[truncated]".into()));
}

#[test]
fn timeout_and_cancellation_stop_the_group() {
    let temp = Temp::new();
    let ready = temp.0.join("ready");
    let ctl = Control {
        cancelled: &|| ready.exists(),
        ..control()
    };
    let report = fixture(
        &temp.0,
        r#"
import os,signal
signal.alarm(6)
signal.signal(signal.SIGTERM,signal.SIG_IGN)
open('ready','w').close()
while True: os.write(1,b'x'*4096)
"#,
        &ctl,
        Duration::from_secs(3),
    );
    assert_eq!(report.stopped, Some(End::Cancelled));
    assert_eq!(report.status.signal(), Some(libc::SIGKILL));
    let report = fixture(
        &temp.0,
        "import time;time.sleep(5)",
        &control(),
        Duration::from_millis(150),
    );
    assert_eq!(report.stopped, Some(End::TimedOut));
    assert_eq!(report.status.signal(), Some(libc::SIGTERM));
}

#[test]
fn descendant_holding_pipes_cannot_stall_reaping() {
    use nix::sys::{prctl, wait::waitpid};
    // subreaper 和故意泄露的 fd 都限于单独测试进程，不改变并行测试的等待关系。
    if std::env::var_os("RUSH_B5_REAPER").is_none() {
        let output = Command::new("/usr/bin/timeout")
            .arg("10")
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "agent::files::command::tests::descendant_holding_pipes_cannot_stall_reaping",
            ])
            .env_clear()
            .env("RUSH_B5_REAPER", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
        return;
    }
    prctl::set_child_subreaper(true).unwrap();
    let temp = Temp::new();
    let leaked = nix::unistd::dup(File::open(&temp.0).unwrap()).unwrap();
    assert_eq!(fcntl(&leaked, FcntlArg::F_GETFD).unwrap(), 0);
    let script = format!(
        r#"
import os,signal
assert not os.path.exists('/proc/self/fd/{}')
r,w=os.pipe()
if os.fork():
    os.close(w)
    assert os.read(r,1)==b'!'
    os._exit(0)
signal.alarm(5)
signal.signal(signal.SIGTERM,signal.SIG_IGN)
os.write(1,str(os.getpid()).encode())
os.write(w,b'!')
signal.pause()
"#,
        leaked.as_raw_fd()
    );
    let report = fixture(&temp.0, &script, &control(), Duration::from_secs(3));
    assert!(report.status.success(), "{report:?}");
    assert_eq!(report.stopped, None);
    assert!(report.stdout.eof && report.stderr.eof);
    let pid = Pid::from_raw(
        std::str::from_utf8(&report.stdout.head)
            .unwrap()
            .parse()
            .unwrap(),
    );
    assert_eq!(
        waitpid(pid, None).unwrap(),
        WaitStatus::Signaled(pid, Signal::SIGKILL, false)
    );
    assert_eq!(
        waitpid(None, Some(WaitPidFlag::WNOHANG)),
        Err(Errno::ECHILD)
    );
}

#[test]
fn real_workspace_sandbox() {
    let t = Temp::new();
    let ws = t.workspace(&[]);
    let ctl = control();
    let Some(plan) = sandbox::probe(&t.0, &ws.root, &ctl, false) else {
        assert!(
            std::env::var_os("RUSH_REQUIRE_BWRAP").is_none(),
            "sandbox unavailable"
        );
        eprintln!("skipping real bwrap");
        return;
    };
    assert!(!plan.is_empty());
    for dir in [".git/hooks", ".ssh", ".config/rush"] {
        fs::create_dir_all(t.0.join(dir)).unwrap();
        fs::write(t.0.join(dir).join("secret"), "private").unwrap();
    }
    for d in [".git/objects", ".git/refs"] {
        fs::create_dir(t.0.join(d)).unwrap();
    }
    fs::write(t.0.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let outside = Temp::new();
    let strict = std::env::var_os("RUSH_REQUIRE_BWRAP").is_some();
    let listener = strict.then(|| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
    let port = listener
        .as_ref()
        .map_or(0, |l| l.local_addr().unwrap().port());
    let script = format!(
        r#"import socket,os,subprocess,pathlib
P=pathlib.Path
assert os.getcwd()=='/work'
for p in ['.ssh/secret','.config/rush/secret','.git/hooks/secret','/etc/passwd']:
 assert not P(p).exists()
for p in ['{}/escape','.git/config','.git/hooks/secret','/usr/bin/escape']:
 try: P(p).write_text('bad')
 except OSError: pass
 else: raise AssertionError(p)
for host in ['127.0.0.1','192.0.2.1']:
 try: socket.create_connection((host,{port}),0.2)
 except OSError: pass
 else: raise AssertionError(host)
P('/tmp/cache/test').touch()
P('ok').touch()
subprocess.Popen(['/bin/sleep','60'],start_new_session=True)
"#,
        outside.0.display()
    );
    fs::write(t.0.join("test.py"), script).unwrap();
    fs::write(
        t.0.join("Makefile"),
        "all:\n\tgcc test.c -o example\n\t./example\n",
    )
    .unwrap();
    fs::write(t.0.join("test.c"), "int main(void){return 0;}").unwrap();
    fs::write(
        t.0.join("Cargo.toml"),
        "[package]\nname='example'\nversion='0.1.0'\nedition='2021'\n",
    )
    .unwrap();
    fs::create_dir(t.0.join("src")).unwrap();
    fs::write(t.0.join("src/main.rs"), "fn main(){}").unwrap();
    for (program, args) in [
        ("/usr/bin/python3", &["test.py"][..]),
        ("/usr/bin/ls", &["-la"]),
        ("/usr/bin/git", &["--version"]),
        ("/usr/bin/git", &["status", "--short"]),
        ("/usr/bin/make", &[]),
        ("/opt/rust/bin/cargo", &["test", "--offline"]),
        ("/opt/node/bin/node", &["-e", "console.log(42)"]),
        ("/opt/node/bin/npm", &["--offline", "--version"]),
    ] {
        if !strict && program != "/usr/bin/ls" {
            continue;
        }
        let r = run_command(
            &ws,
            &mut Gate::default(),
            &ctl,
            Request {
                program,
                args,
                stdin_file: None,
            },
            |_, p| {
                assert!(p.contains("隔离执行"));
                true
            },
        )
        .unwrap();
        assert!(
            r.status.success() && r.stopped.is_none(),
            "{program} {:?} {}",
            r.stopped,
            String::from_utf8_lossy(&r.stderr.head)
        );
        if args.first() == Some(&"status") {
            assert!(String::from_utf8_lossy(&r.stdout.head).contains("test.py"));
        }
        if program.ends_with("python3") {
            assert!(t.0.join("ok").exists() && r.stdout.eof && r.stderr.eof)
        }
    }

    if strict {
        let ready = t.0.join("ready");
        for stop in [End::TimedOut, End::Cancelled] {
            let mut ctl = control();
            let cancelled = || stop == End::Cancelled && ready.exists();
            ctl.cancelled = &cancelled;
            ctl.budget.command = Duration::from_millis(500);
            let r=run_command(&ws,&mut Gate::default(),&ctl,Request{
                program:"/usr/bin/python3",args:&["-c","import time;open('ready','w').close();print('x'*8192,flush=True);time.sleep(30)"],stdin_file:None
            },|_,_|true).unwrap();
            assert_eq!(r.stopped.as_ref(), Some(&stop));
            assert!(r.stdout.eof && r.stderr.eof);
            if stop == End::TimedOut {
                assert!(r.stdout.omitted > 0)
            }
            fs::remove_file(&ready).unwrap();
        }
    }
}
