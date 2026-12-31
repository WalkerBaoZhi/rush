use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "rush-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn program(&self, name: impl AsRef<OsStr>, body: &str) {
        let file = self.0.join(name.as_ref());
        fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(file, Permissions::from_mode(0o700)).unwrap();
    }

    fn run(&self, args: &[&str], input: &[u8]) -> Output {
        self.invoke(args, input)
    }

    fn invoke(&self, args: &[impl AsRef<OsStr>], input: &[u8]) -> Output {
        self.launch(env!("CARGO_BIN_EXE_rush"), args, input)
    }

    fn launch(&self, binary: &str, args: &[impl AsRef<OsStr>], input: &[u8]) -> Output {
        self.launch_with_env(binary, args, input, &[])
    }

    fn launch_with_env(
        &self,
        binary: &str,
        args: &[impl AsRef<OsStr>],
        input: &[u8],
        vars: &[(&str, &OsStr)],
    ) -> Output {
        self.launch_timed(binary, args, input, vars, "5s")
    }

    fn launch_timed(
        &self,
        binary: &str,
        args: &[impl AsRef<OsStr>],
        input: &[u8],
        vars: &[(&str, &OsStr)],
        timeout: &str,
    ) -> Output {
        let stdin = self.0.join("input");
        fs::write(&stdin, input).unwrap();
        Command::new("/usr/bin/timeout")
            .args(["-k", "1s", timeout, binary])
            .args(args)
            .env_clear()
            .env("HOME", &self.0)
            .env("WORDS", "  a b  ")
            .env("LITERAL", "x|y > marker")
            .env("PWD", &self.0)
            .env("PATH", &self.0)
            .envs(vars.iter().copied())
            .current_dir(&self.0)
            .stdin(File::open(stdin).unwrap())
            .output()
            .unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn check(out: Output, code: i32, stdout: &[u8], error: &str) {
    assert_eq!(out.status.code(), Some(code), "{out:?}");
    assert_eq!(out.stdout, stdout, "{out:?}");
    if error.is_empty() {
        assert!(out.stderr.is_empty(), "{out:?}");
    } else {
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(error),
            "{out:?}"
        );
    }
}

#[test]
fn sudo_only_records_arguments() {
    let s = Sandbox::new();
    s.program("sudo", r#"printf '%s\0' "$@" > args"#);
    check(s.run(&["sudo", "apt", "update"], b""), 0, b"", "");
    assert_eq!(fs::read(s.0.join("args")).unwrap(), b"apt\0update\0");
}

#[test]
fn raw_arguments_and_streams() {
    let s = Sandbox::new();
    s.program(
        "probe",
        r#"printf '%s\0' "$@"; echo diagnostic >&2; exit 42"#,
    );
    let args = ["--", "probe", "a b", "", "*", "|"].map(OsStr::new);
    let out = s.invoke(&[&args[..], &[OsStr::from_bytes(b"\xff")]].concat(), b"");
    assert_eq!(out.stderr, b"diagnostic\n");
    check(out, 42, b"a b\0\0*\0|\0\xff\0", "diagnostic");
}

#[test]
fn single_program_path_is_opaque() {
    let s = Sandbox::new();
    for name in [
        OsStr::new("a b"),
        OsStr::new("中文"),
        OsStr::from_bytes(b"x\xfe"),
    ] {
        s.program(name, "echo ok");
        check(s.invoke(&[s.0.join(name)], b""), 0, b"ok\n", "");
    }
}

#[test]
fn launch_failures() {
    let s = Sandbox::new();
    fs::write(s.0.join("blocked"), "").unwrap();
    check(s.run(&["gti", "status"], b""), 127, b"", "gti");
    check(s.run(&["blocked"], b""), 126, b"", "blocked");
}

#[test]
fn reject_whole_command_before_execution() {
    let s = Sandbox::new();
    s.program("touch", ": > marker");
    for syntax in [
        "|",
        "||",
        "&&",
        "; ; bad",
        ";;",
        "; &",
        "&& echo |",
        "> ",
        "'a",
        "$(",
        "**",
        "\\",
        "'ok' | | wc",
        "${bad:=x}",
        "2>&3",
        "3>file",
        ">> >file",
        "<<<x",
        "& bad",
        "\"unfinished",
        "`pwd`",
    ] {
        let line = format!("touch marker {syntax}");
        check(s.run(&["-c", &line], b""), 2, b"", "rush");
        assert!(!s.0.join("marker").exists());
    }
}

#[test]
fn session_directory_and_recovery() {
    let s = Sandbox::new();
    let sub = s.0.join("sub");
    fs::create_dir(&sub).unwrap();
    s.program("whereami", "pwd");
    let cwd = format!("{}\n", s.0.display());
    check(s.run(&["-c", "pwd"], b""), 0, cwd.as_bytes(), "");
    let expected = format!("{0}\n{0}\n{0}\n", sub.display());
    check(
        s.run(&[], b"cd sub\npwd\ncd missing\npwd\nwhereami\nexit\ngti\n"),
        0,
        expected.as_bytes(),
        "missing",
    );
    check(s.run(&[], b"cd missing\nexit\n"), 1, b"", "missing");
}

#[test]
fn last_status_and_eof() {
    let s = Sandbox::new();
    s.program("fail", "exit 42");
    check(s.run(&[], b"fail\n\nexit\n"), 42, b"", "");
    check(s.run(&[], b"fail"), 42, b"", "");
    check(s.run(&[], b""), 0, b"", "");
    check(s.run(&["-c", "exit 7"], b""), 7, b"", "");
    check(s.run(&[], b"pwd | bad\n"), 127, b"", "rush");
}

#[test]
fn options_and_forced_external_programs() {
    let s = Sandbox::new();
    for args in [&["--"][..], &["-c"], &["-c", "pwd", "extra"], &["-x"]] {
        check(s.run(args, b""), 2, b"", "rush");
    }
    s.program("pwd", "echo external");
    check(s.run(&["--", "pwd"], b""), 0, b"external\n", "");
    let help = s.run(&["--help"], b"");
    assert!(help.status.success() && help.stderr.is_empty());
    assert!(String::from_utf8_lossy(&help.stdout).contains("-c"));
    assert!(String::from_utf8_lossy(&help.stdout).contains("-a TASK"));
}

#[test]
fn agent_requires_one_nonblank_utf8_task() {
    let s = Sandbox::new();
    for args in [
        &["-a"][..],
        &["-a", ""],
        &["-a", " \t\u{3000}"],
        &["-a", "a", "b"],
    ] {
        check(s.run(args, b"ignored"), 2, b"", "rush -a TASK");
    }
    check(
        s.invoke(&[OsStr::new("-a"), OsStr::from_bytes(b"\xff")], b""),
        2,
        b"",
        "UTF-8",
    );
}

#[test]
fn agent_unavailable_is_local_and_does_not_execute_task_or_stdin() {
    let s = Sandbox::new();
    s.program("probe", ": > marker");
    for task in ["检查 项目", "probe", "probe > marker", "--help"] {
        let out = s.run(&["-a", task], b"probe\n");
        assert!(!String::from_utf8_lossy(&out.stderr).contains(task));
        check(out, 1, b"", "模型不可用");
        assert!(!s.0.join("marker").exists());
    }
    s.program("-a", r#"pwd; printf '%s\n' "$@""#);
    let expected = format!("{}\n检查 项目\n", s.0.display());
    check(
        s.run(&["--", "-a", "检查 项目"], b""),
        0,
        expected.as_bytes(),
        "",
    );
    check(
        s.run(&["-c", "-a '检查 项目'"], b""),
        0,
        expected.as_bytes(),
        "",
    );
    check(
        s.run(&[], "-a '检查 项目'\n".as_bytes()),
        0,
        expected.as_bytes(),
        "",
    );
}

const LOCAL: &str =
    "provider = 'openai-chat'\nmodel = 'fixture'\nbase_url = 'http://127.0.0.1:18080/v1'\n";

#[test]
fn agent_config_is_explicit_and_uses_xdg_before_home() {
    let s = Sandbox::new();
    fs::write(s.0.join("config.toml"), LOCAL).unwrap();
    let run = |env: &[(&str, &OsStr)]| {
        s.launch_with_env(env!("CARGO_BIN_EXE_rush"), &["-a", "task"], b"", env)
    };
    check(run(&[]), 1, b"", "config.toml");
    let dir = s.0.join(".config/rush");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("config"), "invalid editor config").unwrap();
    fs::write(
        dir.join("config.toml"),
        format!("{LOCAL}api_key_env='MISSING'\n"),
    )
    .unwrap();
    check(run(&[]), 1, b"", "api_key_env");
    check(
        run(&[("XDG_CONFIG_HOME", OsStr::new("relative"))]),
        1,
        b"",
        "api_key_env",
    );
    let xdg = s.0.join("xdg");
    let vars = [("XDG_CONFIG_HOME", xdg.as_os_str())];
    check(run(&vars), 1, b"", "config.toml");
    fs::create_dir_all(xdg.join("rush")).unwrap();
    fs::write(xdg.join("rush/config.toml"), "model = 'bad").unwrap();
    check(run(&vars), 1, b"", "TOML");
    fs::write(dir.join("config.toml"), "api_key = 'private'").unwrap();
    check(s.run(&["-a", " "], b""), 2, b"", "rush -a TASK");
    check(s.run(&["-c", "exit 7"], b""), 7, b"", "");
    check(s.run(&[], b"exit 9\n"), 9, b"", "");
    s.program("probe", "pwd");
    let cwd = format!("{}\n", s.0.display());
    check(s.run(&["probe"], b""), 0, cwd.as_bytes(), "");
}

#[test]
fn agent_config_rejects_unsafe_files_without_blocking() {
    let s = Sandbox::new();
    let dir = s.0.join(".config/rush");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.toml");
    let reject = |message| check(s.run(&["-a", "task"], b""), 1, b"", message);
    check(s.launch("/usr/bin/mkfifo", &[&file], b""), 0, b"", "");
    reject("普通文件");
    fs::remove_file(&file).unwrap();
    fs::write(s.0.join("other"), LOCAL).unwrap();
    std::os::unix::fs::symlink(s.0.join("other"), &file).unwrap();
    reject("符号链接");
    fs::remove_file(&file).unwrap();
    fs::write(&file, vec![b' '; 65537]).unwrap();
    reject("过大");
    fs::write(&file, [0xff]).unwrap();
    reject("UTF-8");
    fs::write(&file, LOCAL).unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o666)).unwrap();
    reject("权限");
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&dir, Permissions::from_mode(0o777)).unwrap();
    reject("权限");
    fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
    fs::rename(&dir, s.0.join("moved")).unwrap();
    std::os::unix::fs::symlink(s.0.join("moved"), &dir).unwrap();
    reject("目录");
}

#[test]
fn agent_config_checks_credentials_without_printing_them() {
    let s = Sandbox::new();
    let dir = s.0.join(".config/rush");
    fs::create_dir_all(&dir).unwrap();
    let remote = LOCAL.replace("http://127.0.0.1:18080", "https://example.invalid");
    let run = |text: &str, vars: &[(&str, &OsStr)], message: &str| {
        fs::write(dir.join("config.toml"), text).unwrap();
        let out = s.launch_with_env(env!("CARGO_BIN_EXE_rush"), &["-a", "task"], b"", vars);
        assert!(!String::from_utf8_lossy(&out.stderr).contains("SECRET"));
        check(out, 1, b"", message);
    };
    run(&remote, &[], "api_key_env");
    let with_key = format!("{remote}api_key_env = 'RUSH_TEST_KEY'\n");
    run(&with_key, &[], "api_key_env");
    for value in [
        OsStr::new(""),
        OsStr::new("SECRET\n"),
        OsStr::from_bytes(b"\xff"),
    ] {
        run(&with_key, &[("RUSH_TEST_KEY", value)], "api_key_env");
    }

    run(&format!("{LOCAL}api_key = 'SECRET'"), &[], "api_key_env");
    run("model = 'SECRET", &[], "TOML");
    run(
        &remote.replace("example.invalid", "user:SECRET@example.invalid"),
        &[],
        "base_url",
    );
}

#[test]
fn child_environment_tracks_cd() {
    let s = Sandbox::new();
    fs::create_dir(s.0.join("sub")).unwrap();
    std::os::unix::fs::symlink("/usr/bin/printenv", s.0.join("printenv")).unwrap();
    let expected = format!("{0}/sub\n{0}\n", s.0.display());
    check(
        s.run(&[], b"cd sub\nprintenv PWD\ncd\nprintenv PWD\n"),
        0,
        expected.as_bytes(),
        "",
    );
}

#[test]
fn child_can_read_shared_stdin() {
    let s = Sandbox::new();
    s.program("readline", r#"read -r line; echo "$1:$line""#);
    check(
        s.run(&[], b"readline\t first\ndata\nexit 9\n"),
        9,
        b"first:data\n",
        "",
    );
    check(
        s.run(&["-c", " readline   second "], b"data\n"),
        0,
        b"second:data\n",
        "",
    );
}

#[test]
fn builtin_usage_errors_are_recoverable() {
    let s = Sandbox::new();
    for line in [
        "exit 256",
        "exit bad",
        "exit 1 2",
        "pwd extra",
        "cd one two",
    ] {
        check(s.run(&["-c", line], b""), 2, b"", "rush");
    }
    check(s.run(&[], b"exit bad\nexit 5\n"), 5, b"", "exit");
}

#[test]
fn invalid_stdin_syntax_stops_before_following_lines() {
    let s = Sandbox::new();
    s.program("touch", ": > marker");
    check(
        s.run(&[], b"cat <<END\ntouch marker\nEND\n"),
        2,
        b"",
        "rush",
    );
    assert!(!s.0.join("marker").exists());
}

#[test]
fn quoting_matches_reference_shell() {
    let s = Sandbox::new();
    s.program("probe", r#"printf '%s\0' "$@""#);
    for line in [
        r#"probe '' "" a''b ""'' end"#,
        r#"pr'ob'"e" one" two "'three' 四\ 五"#,
        r#"probe '|\$HOME*' \| \* \$HOME \# \~ "#,
        r#"probe "a\qb" "a\\b" "a\"b" "\$HOME" "'x'" "#,
        r#"probe 'a'\''b' "a | b" a\ b \; \" \' \\"#,
        "probe\t'a\tb'\t\"  \"",
    ] {
        let expected = s.launch("/bin/sh", &["-c", line], b"");
        assert!(
            expected.status.success() && expected.stderr.is_empty(),
            "{expected:?}"
        );
        check(s.run(&["-c", line], b""), 0, &expected.stdout, "");
    }
}

#[test]
fn quoted_paths_and_raw_bytes() {
    let s = Sandbox::new();
    fs::create_dir(s.0.join("a b")).unwrap();
    s.program("my probe", r#"printf '%s\n' "$1""#);
    let cwd = format!("{}/a b\n", s.0.display());
    check(s.run(&[], b"cd 'a b'\np\"w\"d\n"), 0, cwd.as_bytes(), "");
    check(s.run(&[], b"'my probe' 'a \xff'\n"), 0, b"a \xff\n", "");
}

#[test]
fn malformed_input_never_starts_program() {
    let s = Sandbox::new();
    s.program("touch", ": > marker");
    for (line, message) in [
        ("touch 'bad", "单引号"),
        ("touch \"bad", "双引号"),
        ("touch bad\\", "反斜杠"),
    ] {
        check(s.run(&["-c", line], b""), 2, b"", message);
        assert!(!s.0.join("marker").exists());
    }
    check(s.run(&[], b"touch '\0'\n"), 2, b"", "rush");
    assert!(!s.0.join("marker").exists());
}

#[test]
fn adjacent_fragments_preserve_word_boundaries() {
    let s = Sandbox::new();
    s.program("probe", r#"printf '%s\0' "$@""#);
    let fragments = [
        "a",
        "''",
        "\"\"",
        "'a b'",
        "\"中文\"",
        "\\ ",
        "\\|",
        "'*'",
        "\"\\q\"",
        "\\\\",
    ];
    let mut line = String::from("probe");
    for left in fragments {
        for middle in fragments {
            for right in fragments {
                line.push(' ');
                line.push_str(left);
                line.push_str(middle);
                line.push_str(right);
            }
        }
    }
    let expected = s.launch("/bin/sh", &["-c", &line], b"");
    assert!(expected.status.success() && expected.stderr.is_empty());
    assert_eq!(expected.stdout.iter().filter(|&&b| b == 0).count(), 1000);
    check(s.run(&["-c", &line], b""), 0, &expected.stdout, "");
}

#[test]
fn expansion_and_short_circuit_match_dash() {
    let s = Sandbox::new();
    s.program("probe", r#"printf '%s\0' "$@""#);
    s.program("fail", "exit 42");
    s.program("ok", "exit 0");
    s.program("skip", ": > marker");
    for line in [
        r#"probe $WORDS "$WORDS" x$WORDS-y '$HOME' "\$HOME" \$HOME "$NONE" $NONE end"#,
        r#"probe $LITERAL "$LITERAL" "$PWD" "$HOME""#,
        "fail && skip >marker || probe $? && ok || skip",
        "ok || skip && probe $? | /bin/cat",
        "fail|ok && probe $? || skip",
        "ok|fail || probe $? && fail",
        "fail && skip || ok && fail",
    ] {
        let expected = s.launch("/bin/sh", &["-c", line], b"");
        let actual = s.run(&["-c", line], b"");
        assert_eq!(actual, expected, "{line}");
        assert!(!s.0.join("marker").exists());
    }
}

#[test]
fn redirects_are_ordered_like_dash() {
    let s = Sandbox::new();
    s.program("both", "echo out; echo err >&2");
    for line in [
        "both >log 2>&1",
        "both 2>&1 >log",
        "both 2>log >&2",
        "both >log 2>>log",
        "both 2>log | /bin/cat",
    ] {
        let expected = s.launch("/bin/sh", &["-c", line], b"");
        let log = fs::read(s.0.join("log")).unwrap();
        fs::remove_file(s.0.join("log")).unwrap();
        assert_eq!(s.run(&["-c", line], b""), expected, "{line}");
        assert_eq!(fs::read(s.0.join("log")).unwrap(), log, "{line}");
    }
    check(
        s.run(
            &[
                "-c",
                "both >'a b' 2>err && /bin/cat <err >>'a b' && /bin/cat <'a b'",
            ],
            b"",
        ),
        0,
        b"out\nerr\n",
        "",
    );
}

#[test]
fn pipeline_concurrency_and_early_close() {
    let s = Sandbox::new();
    check(
        s.run(
            &[
                "-c",
                "/usr/bin/head -c 4194304 /dev/zero|/bin/cat|/usr/bin/wc -c",
            ],
            b"",
        ),
        0,
        b"4194304\n",
        "",
    );
    check(
        s.run(&["-c", "/usr/bin/yes|/usr/bin/head -n 1"], b""),
        0,
        b"y\n",
        "",
    );
    check(
        s.run(&["-c", "/usr/bin/yes|missing|/bin/cat"], b""),
        0,
        b"",
        "missing",
    );
    check(
        s.run(&["-c", "/usr/bin/yes|/bin/cat <missing"], b""),
        1,
        b"",
        "missing",
    );
}

#[test]
fn builtins_and_redirect_failures_preserve_session() {
    let s = Sandbox::new();
    fs::create_dir(s.0.join("sub")).unwrap();
    let cwd = format!("{}\n", s.0.display());
    check(
        s.run(&[], b"cd sub | /bin/cat\nexit 9 | pwd\npwd | exit 7\npwd\n"),
        0,
        cwd.repeat(2).as_bytes(),
        "",
    );
    check(
        s.run(&[], b"cd sub >missing/file\npwd\n"),
        0,
        cwd.as_bytes(),
        "missing",
    );
    check(
        s.run(&["-c", "cd missing 2>log || pwd >here"], b""),
        0,
        b"",
        "",
    );
    assert_eq!(fs::read(s.0.join("here")).unwrap(), cwd.as_bytes());
    assert!(
        fs::read_to_string(s.0.join("log"))
            .unwrap()
            .contains("missing")
    );
}

#[test]
fn expansions_follow_directory_and_status_without_reparsing() {
    let s = Sandbox::new();
    fs::create_dir(s.0.join("sub")).unwrap();
    s.program("probe", r#"printf '%s\n' "$@""#);
    let line =
        r#"cd sub && probe "${PWD}/tmp" "$?" "${NONE}" >"${HOME}/a b" && /bin/cat <"../a b""#;
    let expected = format!("{}/sub/tmp\n0\n\n", s.0.display());
    check(s.run(&["-c", line], b""), 0, expected.as_bytes(), "");
    check(
        s.run(&["probe", "$HOME", "&&", "|", ">marker"], b""),
        0,
        b"$HOME\n&&\n|\n>marker\n",
        "",
    );
    assert!(!s.0.join("marker").exists());
    check(s.run(&[], b"missing 2>log\nprobe $?\n"), 0, b"127\n", "");
    assert!(
        fs::read_to_string(s.0.join("log"))
            .unwrap()
            .contains("missing")
    );
}

#[test]
fn pipeline_reaps_every_stage_before_next_command() {
    let s = Sandbox::new();
    s.program(
        "children",
        r#"
        read -r children < "/proc/$PPID/task/$PPID/children"
        test "$children" = "$$" || exit 11
    "#,
    );
    check(
        s.run(
            &[],
            b"/bin/cat </dev/null | /bin/cat | /bin/cat\nchildren && exit 0\nexit 11\n",
        ),
        0,
        b"",
        "",
    );
    check(
        s.run(&[], b"/usr/bin/yes | missing 2>log | /bin/cat\nchildren\n"),
        0,
        b"",
        "",
    );
    check(s.run(&["-c", "pwd | exit 17"], b""), 17, b"", "");
    check(s.run(&["-c", "exit 3 | /bin/cat"], b""), 0, b"", "");
}

#[test]
fn valid_pipeline_runs_but_syntax_error_has_no_side_effects() {
    let s = Sandbox::new();
    s.program("touch", ": > marker");
    check(
        s.run(&["-c", "touch marker >log && pwd |"], b""),
        2,
        b"",
        "rush",
    );
    assert!(!s.0.join("marker").exists() && !s.0.join("log").exists());
    check(
        s.run(&["-c", "touch marker | /usr/bin/wc -l"], b""),
        0,
        b"0\n",
        "",
    );
    assert!(s.0.join("marker").exists());
}

#[test]
fn unsupported_forms_reject_the_entire_line() {
    let s = Sandbox::new();
    s.program("mark", ": > marker");
    for line in [
        "mark $((mark))",
        "mark `mark`",
        "pwd \"$(mark\"",
        "mark && mark &",
        "mark & pwd",
    ] {
        check(s.run(&["-c", line], b""), 2, b"", "rush");
        assert!(!s.0.join("marker").exists(), "{line}");
    }
}

#[test]
fn fifo_redirections_open_concurrently() {
    let s = Sandbox::new();
    check(s.launch("/usr/bin/mkfifo", &["fifo"], b""), 0, b"", "");
    s.program("emit", "echo payload");
    for line in [
        "emit >fifo | /bin/cat <fifo",
        "/bin/cat <fifo >out | emit >fifo && /bin/cat out",
        "pwd >fifo | /bin/cat | /bin/cat <fifo",
        "emit >fifo | /bin/cat <fifo | /usr/bin/wc -c",
        "/usr/bin/head -c 4194304 /dev/zero >fifo | /usr/bin/wc -c <fifo",
    ] {
        let expected = s.launch("/bin/sh", &["-c", line], b"");
        assert!(expected.status.success(), "{line}: {expected:?}");
        if line.contains(">out") {
            fs::remove_file(s.0.join("out")).unwrap();
        }
        assert_eq!(s.run(&["-c", line], b""), expected, "{line}");
    }
}

#[test]
fn controlling_terminal_and_jobs() {
    let s = Sandbox::new();
    let out = s.launch(
        "/usr/bin/python3",
        &[
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/job_control.py"),
            env!("CARGO_BIN_EXE_rush"),
        ],
        b"",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    check(out, 0, b"", "");
}

#[test]
fn background_pipeline_and_job_selection() {
    let s = Sandbox::new();
    s.program("later", "/bin/sleep 0.15; exit 42");
    check(
        s.run(&[], b"/bin/sleep 10 &\npwd | later &\njobs\nfg %2\nexit\n"),
        42,
        b"[1] Running /bin/sleep\n[2] Running pwd | later\n",
        "[2] Running",
    );
    let cwd = format!("{}\n", s.0.display());
    fs::create_dir(s.0.join("sub")).unwrap();
    check(
        s.run(&[], b"cd sub &\nexit 9 &\npwd\n"),
        0,
        cwd.as_bytes(),
        "Running",
    );
    check(
        s.run(&[], b"/bin/cat &\n/bin/sleep 0.1\njobs\n"),
        0,
        b"[1] Done /bin/cat\n",
        "Running",
    );
}

#[test]
fn invalid_jobs_and_non_parent_control() {
    let s = Sandbox::new();
    for line in ["fg", "bg %99", "pwd | fg", "pwd | bg"] {
        check(s.run(&["-c", line], b""), 1, b"", "rush");
    }
    for line in ["fg %bad", "jobs 1", "bg 1 2", "pwd & pwd", "pwd && pwd &"] {
        check(s.run(&["-c", line], b""), 2, b"", "rush");
    }
    check(s.run(&["-c", "jobs"], b""), 0, b"", "");
}

#[test]
fn invalid_executable_never_falls_back_to_an_interpreter() {
    let s = Sandbox::new();
    let raw = s.0.join("raw");
    fs::write(&raw, ": > marker\n").unwrap();
    fs::set_permissions(raw, Permissions::from_mode(0o700)).unwrap();
    for args in [&["raw"][..], &["-c", "raw"], &["-c", "pwd | ./raw"]] {
        check(s.run(args, b""), 126, b"", "raw");
        assert!(!s.0.join("marker").exists());
    }
}

#[test]
fn session_context() {
    run_session_test("session_context");
}

#[test]
fn local_functions() {
    run_session_test("local_functions");
}

#[test]
fn agent_jobs() {
    run_session_test("agent_jobs");
}

#[test]
fn fusion_acceptance() {
    run_session_test("fusion");
}

fn run_session_test(case: &str) {
    let s = Sandbox::new();
    let out = s.launch_timed(
        "/usr/bin/python3",
        &[
            "-B",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/editor.py"),
            env!("CARGO_BIN_EXE_rush"),
            case,
        ],
        b"",
        &[],
        // 管道验收覆盖真实的 60 秒审批超时。
        if case == "fusion" { "90s" } else { "25s" },
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn settings() {
    let s = Sandbox::new();
    let out = s.launch_timed(
        "/usr/bin/python3",
        &[
            "-B",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/editor.py"),
            env!("CARGO_BIN_EXE_rush"),
            "settings",
        ],
        b"",
        &[],
        "25s",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn permissions() {
    let s = Sandbox::new();
    let out = s.launch_timed(
        "/usr/bin/python3",
        &[
            "-B",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/editor.py"),
            env!("CARGO_BIN_EXE_rush"),
            "permissions",
        ],
        b"",
        &[],
        "25s",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn offline_acceptance() {
    let s = Sandbox::new();
    let out = s.launch_timed(
        "/usr/bin/python3",
        &[
            "-B",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/editor.py"),
            env!("CARGO_BIN_EXE_rush"),
            "offline_acceptance",
        ],
        b"",
        &[],
        "45s",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn doctor() {
    let s = Sandbox::new();
    let out = s.launch_timed(
        "/usr/bin/python3",
        &[
            "-B",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/editor.py"),
            env!("CARGO_BIN_EXE_rush"),
            "doctor",
        ],
        b"",
        &[],
        "25s",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn onboard_wizard() {
    let s = Sandbox::new();
    let out = s.launch_timed(
        "/usr/bin/python3",
        &[
            "-B",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/editor.py"),
            env!("CARGO_BIN_EXE_rush"),
            "onboard",
        ],
        b"",
        &[],
        "25s",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn interactive_editor() {
    let s = Sandbox::new();
    let out = s.launch_timed(
        "/usr/bin/python3",
        &[
            "-B",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/editor.py"),
            env!("CARGO_BIN_EXE_rush"),
        ],
        b"",
        &[],
        "25s",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    check(out, 0, b"", "");
}

#[test]
fn noninteractive_ignores_editor_files() {
    let s = Sandbox::new();
    let dir = s.0.join(".config/rush");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("config"), b"invalid\n").unwrap();
    s.program("probe", "echo ok");
    check(s.run(&["probe"], b""), 0, b"ok\n", "");
    check(s.run(&["-c", "probe"], b""), 0, b"ok\n", "");
    check(s.run(&[], b"probe\n"), 0, b"ok\n", "");
    s.program("@probe", "echo local");
    check(s.run(&["@probe"], b""), 0, b"local\n", "");
    check(s.run(&["-c", "@probe"], b""), 0, b"local\n", "");
    check(s.run(&[], b"@probe\n"), 0, b"local\n", "");
    assert!(!s.0.join(".local").exists());
}

#[test]
fn agent_loopback() {
    let out = Command::new("/usr/bin/timeout")
        .args([
            "-k",
            "2s",
            "40s",
            "/usr/bin/python3",
            "-I",
            "tests/agent_http.py",
            env!("CARGO_BIN_EXE_rush"),
        ])
        .env_clear()
        .output()
        .unwrap();
    check(out, 0, b"", "");
}

#[test]
fn agent_tool_approvals_and_evidence() {
    let out = Command::new("/usr/bin/timeout")
        .args([
            "-k",
            "2s",
            "40s",
            "/usr/bin/python3",
            "-I",
            "tests/agent_tools.py",
            env!("CARGO_BIN_EXE_rush"),
        ])
        .env_clear()
        .output()
        .unwrap();
    check(out, 0, b"", "");
}

#[test]
fn units_match_dash() {
    let s = Sandbox::new();
    s.program("probe", "printf '%s\\0' \"$@\"");
    s.program("false", "exit 1");
    let script = "false; /bin/echo $?; false && probe no || probe a#b '#' \"#\" \\#; # \\\nprobe ab\\\ncd | # ignored\n/bin/cat\nprobe 'a\nb'; pwd";
    let mut expected = b"1\na#b\0#\0#\0#\0abcd\0a\nb\0".to_vec();
    expected.extend(s.0.as_os_str().as_bytes());
    expected.push(b'\n');
    for binary in ["/bin/sh", env!("CARGO_BIN_EXE_rush")] {
        check(s.launch(binary, &["-c", script], b""), 0, &expected, "");
        check(
            s.launch(binary, &[] as &[&str], script.as_bytes()),
            0,
            &expected,
            "",
        );
    }
}

#[test]
fn control_is_distinct_from_exit_status() {
    let s = Sandbox::new();
    s.program("probe", "printf '%s\\0' \"$@\"");
    s.program("normal", "exit 130");
    s.program("interrupt", "kill -INT $$");
    check(
        s.run(
            &[
                "-c",
                "normal || probe $?; normal; probe $?; exit 7; probe no",
            ],
            b"",
        ),
        7,
        b"130\x00130\0",
        "",
    );
    check(
        s.run(&["-c", "interrupt | /bin/true || probe no; probe no"], b""),
        130,
        b"",
        "",
    );
    check(
        s.run(&["-c", "interrupt; probe no\nprobe $?"], b""),
        0,
        b"130\0",
        "",
    );
}

#[test]
fn syntax_error_preserves_only_prior_units() {
    let s = Sandbox::new();
    s.program("probe", "printf '%s\\0' \"$@\"");
    fs::write(s.0.join("keep"), b"old").unwrap();
    for bad in [
        "; probe",
        "probe; ; bad",
        "probe;;",
        "probe; &",
        "probe '",
        "probe \\",
        "probe &&",
    ] {
        let line = format!("probe ok\nprobe >keep; probe >new; {bad}");
        for out in [s.run(&["-c", &line], b""), s.run(&[], line.as_bytes())] {
            check(out, 2, b"ok\0", "rush:");
            assert_eq!(fs::read(s.0.join("keep")).unwrap(), b"old");
            assert!(!s.0.join("new").exists());
        }
    }
    for out in [
        s.run(&["-c", "; probe SECRET\nprobe no"], b""),
        s.run(&[], b"; probe SECRET\nprobe no\n"),
    ] {
        assert_eq!(out.stderr, "rush: 缺少命令\n".as_bytes());
        check(out, 2, b"", "rush:");
    }
}

#[test]
fn session_values_and_export_flags() {
    let s = Sandbox::new();
    s.program(
        "show",
        r#"printf '<%s><%s>\n' "${A-missing}" "${B-missing}""#,
    );
    s.program("args", r#"printf '%s\0' "$@""#);
    let script = r#"A=1 B=$A; args "$A" "$B"; show
export B; A=; show
unset A B; export A; show
A=; show
A='a b'; export B=$A; show
unset A B MISSING; show"#;
    let expected = b"1\x001\0<missing><missing>\n<missing><1>\n<missing><missing>\n<><missing>\n<a b><a b>\n<missing><missing>\n";
    for binary in ["/bin/sh", env!("CARGO_BIN_EXE_rush")] {
        check(s.launch(binary, &["-c", script], b""), 0, expected, "");
        check(
            s.launch(binary, &[] as &[&str], script.as_bytes()),
            0,
            expected,
            "",
        );
    }
    check(
        s.run(&["args", "A=x", "export", "unset"], b""),
        0,
        b"A=x\0export\0unset\0",
        "",
    );
    check(
        s.run(&[], b"A='a\tb\nc'; B=; args $A $B \"$B\" \"A=$A\" A=1\n"),
        0,
        b"a\0b\0c\0\0A=a\tb\nc\0A=1\0",
        "",
    );
    check(
        s.run(&[], b"export A='\xff *;x'; B=$A; args \"$B\"; show\n"),
        0,
        b"\xff *;x\0<\xff *;x><missing>\n",
        "",
    );
    check(
        s.launch_with_env(
            env!("CARGO_BIN_EXE_rush"),
            &["-c", "args \"$A\"; show"],
            b"",
            &[("A", OsStr::from_bytes(b"\xfe"))],
        ),
        0,
        b"\xfe\0<\xfe><missing>\n",
        "",
    );
}

#[test]
fn prefixes_scope_and_paths() {
    let s = Sandbox::new();
    s.program("probe", r#"printf '%s|%s|%s\n' "$1" "$A" "$B""#);
    check(
        s.run(
            &[
                "-c",
                r#"A=old; A=new B=$A probe "$A" >"$A"; probe "$A"; A=1 export B=2; probe "$A""#,
            ],
            b"",
        ),
        0,
        b"old||\nold||2\n",
        "",
    );
    assert_eq!(fs::read(s.0.join("old")).unwrap(), b"old|new|new\n");
    assert!(!s.0.join("new").exists());
    check(
        s.run(&["-c", "HOME=/tmp cd; pwd; cd; ./probe back"], b""),
        0,
        b"/tmp\nback||\n",
        "",
    );
    check(s.run(&["-c", "PATH=missing probe"], b""), 127, b"", "rush");
    check(s.run(&["-c", "PATH=missing; probe"], b""), 127, b"", "rush");
    check(
        s.run(
            &[
                "-c",
                "PATH= probe here; PATH=no:; probe end; unset PATH; echo default",
            ],
            b"",
        ),
        0,
        b"here||\nend||\ndefault\n",
        "",
    );
    let pipeline = "export A=old; export A=new | probe right; unset A | /bin/cat; \
                    /bin/false && A=bad; probe end";
    check(
        s.run(&["-c", pipeline], b""),
        0,
        b"right|old|\nend|old|\n",
        "",
    );
    check(
        s.run(
            &[
                "-c",
                "A=tmp export A=kept; probe same; A=tmp unset A; probe gone",
            ],
            b"",
        ),
        0,
        b"same|kept|\ngone||\n",
        "",
    );
    let pid = s.run(&["-c", "A=$$; /bin/echo $A $$ | /bin/cat"], b"");
    let ids: Vec<_> = pid
        .stdout
        .strip_suffix(b"\n")
        .unwrap()
        .split(|&b| b == b' ')
        .collect();
    assert!(pid.status.success() && pid.stderr.is_empty());
    assert_eq!(ids.len(), 2);
    assert!(!ids[0].is_empty() && ids[0].iter().all(u8::is_ascii_digit));
    assert_eq!(ids[0], ids[1]);
    check(
        s.run(&[], b"export A=old\nexport A=new &\nprobe parent\n"),
        0,
        b"parent|old|\n",
        "[1] Running export",
    );
    for fail in [
        "A=bad missing",
        "A=bad probe >missing/file",
        "A=bad >missing/file",
        "export A=bad >missing/file",
    ] {
        check(
            s.run(
                &["-c", &format!("export A=old; {fail}; probe restored")],
                b"",
            ),
            0,
            b"restored|old|\n",
            "rush",
        );
    }
}

#[test]
fn variables_atomic_and_private() {
    let s = Sandbox::new();
    for bad in [
        "export A=changed 1bad",
        "unset A 1bad",
        "unset A PWD",
        "export A=changed OLDPWD=bad",
        "A=changed PWD=bad",
        "PWD=bad /bin/echo leak",
        "OLDPWD=bad",
        "$$=bad",
        "$?=bad",
    ] {
        check(s.run(&["-c", bad], b""), 2, b"", "rush");
        check(
            s.run(
                &[],
                format!("export A=old\n{bad}\n/bin/echo $? \"$A\"\n").as_bytes(),
            ),
            0,
            b"2 old\n",
            "rush",
        );
    }
    check(
        s.run(&["-c", "unset; unset OLDPWD; export PWD OLDPWD"], b""),
        0,
        b"",
        "",
    );
    let list = s.run(&["-c", "export Z=sentinel A; export"], b"");
    assert!(list.status.success() && list.stderr.is_empty());
    let names: Vec<_> = list
        .stdout
        .strip_suffix(b"\n")
        .unwrap()
        .split(|&b| b == b'\n')
        .collect();
    assert!(
        names.is_sorted()
            && names.contains(&b"A".as_slice())
            && names.contains(&b"Z".as_slice())
            && !list.stdout.contains(&b'=')
    );
    let bad = s.run(&["-c", "export 1bad=sentinel"], b"");
    assert!(!bad.stderr.windows(8).any(|bytes| bytes == b"sentinel"));
    check(bad, 2, b"", "rush");
}

#[test]
fn environment_empty_command_keeps_local_attribute() {
    let s = Sandbox::new();
    check(
        s.run(&["-c", r#"A=sentinel $MISSING; /usr/bin/printenv A"#], b""),
        1,
        b"",
        "",
    );
}

#[test]
fn environment_split_command_redacts_arguments() {
    let s = Sandbox::new();
    let out = s.run(&["-c", "CMD='cd sentinel-missing'; $CMD"], b"");
    assert!(!out.stderr.windows(8).any(|bytes| bytes == b"sentinel"));
    check(out, 1, b"", "cd");
}

#[test]
fn environment_pid_in_redirect_is_main_pid() {
    let s = Sandbox::new();
    check(
        s.run(
            &["-c", r#"/bin/echo $$ >"pid-$$"; /usr/bin/test -s "pid-$$""#],
            b"",
        ),
        0,
        b"",
        "",
    );
}

#[test]
fn environment_export_repeated_name_keeps_explicit_value() {
    let s = Sandbox::new();
    check(
        s.run(&["-c", "A=tmp export A=kept A; /usr/bin/printenv A"], b""),
        0,
        b"kept\n",
        "",
    );
}

#[test]
fn environment_expanded_data_cannot_inject_assignment() {
    let s = Sandbox::new();
    check(
        s.run(&["-c", r#"A=B=sentinel; export "$A""#], b""),
        2,
        b"",
        "rush",
    );
    let out = s.run(&["-c", "1bad=sentinel"], b"");
    assert!(!out.stderr.windows(8).any(|b| b == b"sentinel"));
    check(out, 127, b"", "rush");
}

#[test]
fn session_config() {
    let s = Sandbox::new();
    let out = s.launch_timed(
        "/usr/bin/python3",
        &[
            "-B",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/editor.py"),
            env!("CARGO_BIN_EXE_rush"),
            "session_config",
        ],
        b"",
        &[],
        "25s",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    check(out, 0, b"", "");
}

#[test]
fn s4_basics() {
    let s = Sandbox::new();
    let cases = [
        ("/bin/echo ~", 0),
        ("cd -", 1),
        ("PATH= true", 0),
        ("PATH= false", 1),
        ("PATH= :", 0),
    ];
    let results = cases.map(|(line, _)| s.run(&["-c", line], b""));
    assert_eq!(
        results.each_ref().map(|o| o.status.code()),
        cases.map(|(_, code)| Some(code))
    );
    for ((line, code), out) in cases.into_iter().zip(results) {
        let expected = if line.starts_with('/') {
            format!("{}\n", s.0.display())
        } else {
            String::new()
        };
        check(
            out,
            code,
            expected.as_bytes(),
            if line == "cd -" { "OLDPWD" } else { "" },
        );
    }
}

#[test]
fn s4_home_bytes() {
    let s = Sandbox::new();
    s.program("probe", r#"printf '%s\0' "$@""#);
    let home = b"a *\n\xff;$A";
    let script = r#"A=~; export B=~/x; probe ~ ~/ ~user '~' "~" \~ x=~ "$A" "$B"; C=~/y /usr/bin/printenv C"#;
    let out = s.launch_with_env(
        env!("CARGO_BIN_EXE_rush"),
        &["-c", script],
        b"",
        &[("HOME", OsStr::from_bytes(home))],
    );
    check(
        out,
        0,
        &[
            &home[..],
            b"\0",
            home,
            b"/\0~user\0~\0~\0~\0x=~\0",
            home,
            b"\0",
            home,
            b"/x\0",
            home,
            b"/y\n",
        ]
        .concat(),
        "",
    );
    let script = r#"HOME=bad probe ~ >~/out; unset HOME; probe ~; HOME=; probe ~/x; HOME=new A=~/x PATH=~/a:~/b; /bin/echo "$A" "$PATH""#;
    check(
        s.run(&["-c", script], b""),
        0,
        b"~\0~/x\0new/x new/a:~/b\n",
        "",
    );
    assert_eq!(
        fs::read(s.0.join("out")).unwrap(),
        [s.0.as_os_str().as_bytes(), b"\0"].concat()
    );
}

#[test]
fn s4_deleted_cwd() {
    let s = Sandbox::new();
    fs::create_dir(s.0.join("gone")).unwrap();
    let script = r#"export OLDPWD; cd gone; /bin/rmdir ../gone; cd "$HOME" && pwd && /usr/bin/printenv PWD OLDPWD"#;
    let root = s.0.display();
    check(
        s.run(&["-c", script], b""),
        0,
        format!("{root}\n{root}\n{root}\n").as_bytes(),
        "",
    );
}

#[test]
fn s4_directories() {
    let s = Sandbox::new();
    fs::create_dir(s.0.join("a")).unwrap();
    std::os::unix::fs::symlink("a", s.0.join("link")).unwrap();
    let root = s.0.display();
    let script = r#"export OLDPWD; cd link; /usr/bin/printenv PWD OLDPWD; cd - >back; cd -; cd .. | :
cd .. &
/bin/echo "$PWD" "$OLDPWD"; cd - >missing/out || /bin/echo "$PWD" "$OLDPWD"; unset OLDPWD; cd -"#;
    let out = s.run(&["-c", script], b"");
    check(
        out,
        1,
        format!("{root}/a\n{root}\n{root}/a\n{root}/a {root}\n{root}/a {root}\n").as_bytes(),
        "OLDPWD",
    );
    assert_eq!(
        fs::read(s.0.join("a/back")).unwrap(),
        format!("{root}\n").as_bytes()
    );
    for (line, key) in [
        ("unset HOME; cd", "HOME"),
        ("HOME= cd", "HOME"),
        ("cd -", "OLDPWD"),
    ] {
        let out = s.launch_with_env(
            env!("CARGO_BIN_EXE_rush"),
            &["-c", line],
            b"",
            &[("OLDPWD", OsStr::new(""))],
        );
        assert_eq!(
            out.stderr,
            format!("rush: cd: 未设置 {key} 或值为空\n").as_bytes()
        );
        check(out, 1, b"", key);
    }
    for line in [
        "HOME=private-missing cd",
        "X=private-missing; cd $X",
        "HOME=private-missing; cd ~/x",
    ] {
        let out = s.run(&["-c", line], b"");
        assert!(!String::from_utf8_lossy(&out.stderr).contains("private-missing"));
        check(out, 1, b"", "cd");
    }
}

#[test]
fn s4_broken_pipe() {
    let s = Sandbox::new();
    fs::create_dir(s.0.join("a")).unwrap();
    let (read, write) = std::io::pipe().unwrap();
    drop(read);
    let out = Command::new("/usr/bin/timeout")
        .args([
            "-k",
            "1s",
            "5s",
            env!("CARGO_BIN_EXE_rush"),
            "-c",
            r#"cd a; cd -; rc=$?; /bin/echo "$PWD" "$OLDPWD" >state; exit $rc"#,
        ])
        .current_dir(&s.0)
        .env_clear()
        .stdout(write)
        .output()
        .unwrap();
    check(out, 1, b"", "目录已改变");
    let root = s.0.display();
    assert_eq!(
        fs::read(s.0.join("state")).unwrap(),
        format!("{root} {root}/a\n").as_bytes()
    );
}

#[test]
fn s4_status_and_scope() {
    let s = Sandbox::new();
    s.program("probe", "echo hit");
    let script = r#"A=old; A=new true $WORDS; false && probe; true || probe; : && probe; false | true; /bin/echo "$?" "$A"
: &
true | false"#;
    check(s.run(&["-c", script], b""), 1, b"hit\n0 old\n", "Running :");
    for name in ["true", "false", ":"] {
        check(
            s.run(&["-c", &format!("PATH= {name} arg >missing/out")], b""),
            1,
            b"",
            "missing",
        );
    }
}

#[test]
fn s4_raw_directory_and_direct_argv() {
    let s = Sandbox::new();
    let dir = s.0.join(OsStr::from_bytes(b"a *\xff"));
    fs::create_dir(&dir).unwrap();
    let out = s.launch_with_env(
        env!("CARGO_BIN_EXE_rush"),
        &["-c", "cd -; pwd"],
        b"",
        &[("OLDPWD", dir.as_os_str())],
    );
    check(
        out,
        0,
        &[dir.as_os_str().as_bytes(), b"\n"].concat().repeat(2),
        "",
    );
    s.program("true", "printf '%s' \"$1\"; exit 23");
    check(s.run(&["true", "~/x"], b""), 23, b"~/x", "");
}
mod glob;

#[test]
fn alias_basic() {
    let s = Sandbox::new();
    s.program("alias", r#"printf '%s\0' "$@""#);
    check(s.run(&["alias", "p=*.rs"], b""), 0, b"p=*.rs\0", "");
    check(
        s.run(&[], b"alias \xff=true a=false\nalias"),
        0,
        b"alias a='false'\nalias \\xff='true'\n",
        "",
    );
    check(s.run(&[], b"alias"), 0, b"", "");
    check(s.run(&[],b"alias z=true a=false a a=true a\nalias\nunalias a z\nalias\nalias x=true\nunalias -a\nalias\n"),0,b"alias a='false'\nalias a='true'\nalias a='true'\nalias z='true'\n","");
    check(
        s.run(&[], b"alias a=true b=false\nalias a missing b"),
        1,
        b"alias a='true'\nalias b='false'\n",
        "未定义 missing",
    );
    check(
        s.run(&[], b"alias a=true b=false\nunalias a missing b"),
        1,
        b"",
        "未定义 missing",
    );
    check(
        s.run(&[], b"alias x=\"probe 'a' \\\\b \x1b[31m\"\nalias x"),
        0,
        br"alias x='probe \'a\' \\b \x1b[31m'
",
        "",
    );
}
#[test]
fn alias_dash_prefix() {
    let s = Sandbox::new();
    let cases = ["-x=true", "-a=true", "-x"];
    let outputs = cases.map(|arg| s.run(&[], format!("alias {arg}").as_bytes()));
    assert_eq!(outputs.each_ref().map(|o| o.status.code()), [Some(2); 3]);
    for (arg, output) in cases.into_iter().zip(outputs) {
        check(output, 2, b"", "rush: alias:");
        let script = format!("alias x=true\nalias x=false {arg}\nalias");
        check(
            s.run(&[], script.as_bytes()),
            0,
            b"alias x='true'\n",
            "rush: alias:",
        );
    }
}

#[test]
fn alias_escaped_management() {
    let s = Sandbox::new();
    s.program("probe", "printf 'probe\\n'");
    check(
        s.run(
            &[],
            b"alias alias=probe\nalias\n\\alias\n\\unalias alias\nalias x=true\nalias",
        ),
        0,
        b"probe\nalias alias='probe'\nalias x='true'\n",
        "",
    );
}

#[test]
fn alias_invalid() {
    let s = Sandbox::new();
    for bad in [
        "unalias",
        "unalias -a x",
        "unalias -b",
        "unalias x a=b",
        "unalias x /",
        "alias x=false =v",
        "alias x=false 'a b=v'",
        "alias x=false 'a\tb=v'",
        "alias x=false 'a\x01=v'",
        "alias x=false @foo=v",
        "alias x=false @@status=v",
        "alias x=false if=v",
        "alias x=false a/b=v",
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(
        [
            "",
            " ",
            ";",
            "|",
            "&&",
            "||",
            "&",
            ">x",
            "<x",
            "2>&1",
            "a\nb",
            "if",
            "$(id)",
            "`id`",
            "(a)",
            "probe **",
            "probe {a,b}",
            "true;",
        ]
        .map(|v| format!("alias x=false y='{v}'")),
    ) {
        check(s.run(&[], bad.as_bytes()), 2, b"", "rush:");
        check(
            s.run(&[], format!("alias x=true\n{bad}\nalias x").as_bytes()),
            0,
            b"alias x='true'\n",
            "rush:",
        );
    }
}
#[test]
fn alias_snapshot() {
    let s = Sandbox::new();
    s.program("probe", r#"pwd >>started; printf '%s\0' "$@""#);
    s.program("p", "printf raw");
    s.program("a", "printf cycle");
    fs::write(s.0.join("a.rs"), "").unwrap();
    let out = s.run(
        &[],
        br#"alias p='probe ok'; p
A=1 p
>out p
'p'; "p"; \p; cmd=p; $cmd
alias p='probe ' q=arg
p q
alias p=false | /bin/cat
unalias p | /bin/cat
alias p=false &
unalias p &
unalias p; p keep
p
alias lsrs='probe *.rs "*.rs" $pat'
pat='*.rs'; lsrs
alias probe='probe self' a=b b=a
probe; a
"#,
    );
    assert_eq!(out.stderr, b"[1] Running alias\n[2] Running unalias\n");
    check(
        out,
        0,
        b"rawok\0rawrawrawrawq\0keep\0rawa.rs\0*.rs\0*.rs\0self\0cycle",
        "Running",
    );
    assert_eq!(fs::read(s.0.join("out")).unwrap(), b"ok\0");
    assert_eq!(
        fs::read_to_string(s.0.join("started")).unwrap(),
        format!("{}\n", s.0.display()).repeat(6)
    );
}
#[test]
fn alias_limits() {
    let s = Sandbox::new();
    for extra in [0, 1] {
        let depth = 32 + extra;
        let chain = (1..depth)
            .map(|i| format!("alias a{i}=a{}\n", i + 1))
            .collect::<String>();
        for script in [
            format!("{chain}alias a{depth}=true\ntrue >marker; a1"),
            format!(
                "alias b=true a='true {}'\ntrue >marker; a; a {}",
                "x ".repeat(2047),
                if extra == 1 { "; b" } else { "" }
            ),
            format!(
                "alias a='true{}' b='true{}'\ntrue >marker; a && b",
                " ".repeat(32764),
                " ".repeat(32764 + extra)
            ),
        ] {
            let marker = s.0.join("marker");
            if extra == 0 {
                check(s.run(&[], script.as_bytes()), 0, b"", "");
                fs::remove_file(marker).unwrap()
            } else {
                check(s.run(&[], script.as_bytes()), 2, b"", "别名展开超限");
                assert!(!marker.exists())
            }
        }
    }
}

#[test]
fn substitution_contract() {
    let s = Sandbox::new();
    s.program("probe", r#"printf '<%s>\n' "$@""#);
    s.program("interrupt", "kill -INT $$");
    for (line, expected) in [
        (r"probe \$(echo ok)", "<$(echo ok)>\n"),
        ("probe $(/bin/echo ok)", "<ok>\n"),
        (
            r#"probe '$(true)' "\$(true)" "$( /bin/echo ')' )""#,
            "<$(true)>\n<$(true)>\n<)>\n",
        ),
        (
            "probe \"$(/bin/echo a # )\n/bin/echo b\\\nc\n/bin/echo)\"",
            "<a\nbc>\n",
        ),
        ("probe x $(exit 7) $(exit 130) \"$(true)\"", "<x>\n<>\n"),
        (
            r#"probe $(/usr/bin/printf 'a\tb\nc * ; > marker')"#,
            "<a>\n<b>\n<c>\n<*>\n<;>\n<>>\n<marker>\n",
        ),
        ("A=$(/bin/echo 'a *'); probe \"$A\"", "<a *>\n"),
        ("alias p=false\n$(/bin/echo probe) $(/bin/echo p)", "<p>\n"),
        (
            "alias keep=probe\nexport A=old B=ok; probe \"$(cd /; export A=new; unset B; alias x=false; unalias keep; jobs; probe $A $B; pwd; exit 7)\"; keep $A $B; alias x || true",
            "<<new>\n/>\n<old>\n<ok>\n",
        ),
    ] {
        let out = s.run(&["-c", line], b"");
        assert_eq!(
            (out.status.code(), out.stdout.as_slice()),
            (Some(0), expected.as_bytes()),
            "{line}: {out:?}"
        );
    }
    assert!(!s.0.join("marker").exists());
    for line in [
        "probe $(true",
        "probe $((1))",
        "probe `true`",
        "probe $(true |)",
        "alias x=$(/bin/echo true)",
    ] {
        check(s.run(&["-c", line], b""), 2, b"", "rush")
    }
    for (line, code) in [
        ("A=$(exit 7)", 7),
        ("A=$(exit 7) B=$(exit 130)", 130),
        ("probe $(interrupt)", 130),
    ] {
        check(s.run(&["-c", line], b""), code, b"", "")
    }
    check(
        s.run(&["-c", r#"probe "$(/usr/bin/printf '\377')""#], b""),
        0,
        b"<\xff>\n",
        "",
    );
    let deep = format!(
        "{}/bin/echo ok{}",
        "/bin/echo $(".repeat(16),
        ")".repeat(16)
    );
    check(s.run(&["-c", &deep], b""), 0, b"ok\n", "");
    check(
        s.run(&["-c", &format!("probe $({deep})")], b""),
        2,
        b"",
        "rush",
    );
}

#[test]
fn substitution_limits() {
    let s = Sandbox::new();
    s.program(
        "emit",
        r#"/usr/bin/head -c "$1" /dev/zero | /usr/bin/tr '\000' x"#,
    );
    s.program("mark", ": > marker");
    for line in [
        "X=1 A=${X:-$(emit 1)} B=${X:+$(emit 4194304)} C=$(emit 4194304)",
        "A=$(emit 4194303)",
        "A=$(emit 4194304)",
        "A=$(emit 4194304) B=$(emit 4194304)",
    ] {
        check(s.run(&["-c", line], b""), 0, b"", "")
    }
    check(s.run(&["-c", "A=$(emit 4194305)"], b""), 1, b"", "4 MiB");
    for expr in [
        "${X:-$(emit 4194305)}",
        "${X:-$(emit 4194304)}$(emit 4194304)$(emit 1)",
        "$(emit 4194305)",
        "$(emit 4194304)$(emit 4194304)$(emit 1)",
        "$(/usr/bin/head -c1 /dev/zero)",
        "$(/usr/bin/yes)",
    ] {
        check(
            s.run(&["-c", &format!("mark {expr} > out")], b""),
            1,
            b"",
            "rush",
        );
        assert!(!s.0.join("out").exists() && !s.0.join("marker").exists());
    }
    check(
        s.run(&["-c", "/bin/echo $(emit 150000)"], b""),
        126,
        b"",
        "E2BIG",
    );
}

#[test]
fn substitution_cleanup() {
    let s = Sandbox::new();
    check(
        s.launch(
            "/usr/bin/python3",
            &[
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/substitution.py"),
                env!("CARGO_BIN_EXE_rush"),
            ],
            b"",
        ),
        0,
        b"",
        "",
    );
}

#[test]
fn conditional_units() {
    let s = Sandbox::new();
    s.program("interrupt", "kill -INT $$");
    s.program("ordinary", "exit 130");
    s.program("if", "echo literal");
    for (unit, status, out) in [
        (
            "x=a; for i in b $x; do x=c; /bin/echo $i; done",
            0,
            "b\na\n",
        ),
        ("for i in; do exit 8; done", 0, ""),
        ("while false; do exit 8; done", 0, ""),
        ("until true; do exit 8; done", 0, ""),
        ("x=true; while $x; do x=false; false; done", 1, ""),
        ("x=false; until $x; do x=true; false; done", 1, ""),
        (
            "for i in a b; do while true; do /bin/echo $i; ! continue 2; done; exit 8; done",
            0,
            "a\nb\n",
        ),
        (
            "while true; do until false; do ! break 2; done; exit 8; done",
            0,
            "",
        ),
        (
            "alias p='/bin/echo old'\nif true; then alias p=false; for i in $(p)\ndo\np $i\ndone; fi",
            0,
            "old old\n",
        ),
        ("! false | true || ! true | false", 0, ""),
        ("! ordinary && /bin/echo ok", 0, "ok\n"),
        ("! exit 7", 7, ""),
        ("! exit 130", 130, ""),
        ("! false", 0, ""),
        ("false && if exit 1; then exit 2; fi || true", 0, ""),
        ("! if interrupt; then exit 8; fi; true", 130, ""),
        ("if true; then false; elif exit 7; then true; fi", 1, ""),
        ("if false; then exit 1; fi", 0, ""),
        (
            "if false; then exit 1; else /bin/echo yes | /bin/cat; fi",
            0,
            "yes\n",
        ),
        (
            "export B=bad; if false; then exit 1; elif true; then cd /; export A=ok; unset B; else exit 2; fi; pwd; /bin/echo $A$B",
            0,
            "/\nok\n",
        ),
        (r"K=if; 'if'; i\f; $K", 0, "literal\nliteral\nliteral\n"),
        (
            "alias p='/bin/echo old'\nif\n p\nthen\n unalias p; alias p='/bin/echo new'\n p; /bin/echo $(if true; then /bin/echo $(p); fi)\nfi\np",
            0,
            "old\nold\nold\nnew\n",
        ),
    ] {
        check(s.run(&["-c", unit], b""), status, out.as_bytes(), "");
        check(s.run(&[], unit.as_bytes()), status, out.as_bytes(), "");
    }
    let nested = |n| format!("{}true{}", "if true; then ".repeat(n), "; fi".repeat(n));
    check(s.run(&["-c", &nested(32)], b""), 0, b"", "");
    for bad in [
        "! if true; then true; fi &",
        "if true; then true & fi",
        "if true; then true; fi & true",
        "true $(if true; then true)",
        "if true; then\ntrue\n",
        "if true; then true",
        "if then true; fi",
        "if true; then fi",
        "if true; then true; else fi",
        "for i; do true; done",
        "for 1x in a; do true; done",
        "for PWD in; do true; done",
        "for OLDPWD in; do true; done",
        "for i in a; do :; done >out &",
        "for x in a; do\ntrue",
        "for",
        "while",
        "until",
        "case x in esac",
        "{ true; }",
        "(true)",
        "f() { true; }",
        "true <<EOF",
        &nested(33),
    ] {
        let unit = format!("true >marker; {bad}");
        check(s.run(&[], unit.as_bytes()), 2, b"", "rush");
        check(s.run(&["-c", &unit], b""), 2, b"", "rush");
        assert!(!s.0.join("marker").exists(), "{bad}");
    }
}

#[test]
fn loop_control() {
    let s = Sandbox::new();
    for cmd in ["break", "continue", "for i in a; do x=$(break); done"] {
        check(s.run(&["-c", cmd], b""), 2, b"", "rush");
    }
    for arg in ["0", "-1", "x", "18446744073709551616", "2", "1 1"] {
        check(
            s.run(&["-c", &format!("for i in a; do break {arg}; done")], b""),
            2,
            b"",
            "rush",
        );
    }
    let unit = "! for i in a; do while true; do :; done; exit 8; done; exit 9";
    for args in [vec!["-c", unit], vec![]] {
        let mut flags = vec![
            "--preserve-status",
            "-s",
            "INT",
            "-k",
            "1",
            "0.2",
            env!("CARGO_BIN_EXE_rush"),
        ];
        flags.extend(args);
        check(
            s.launch("/usr/bin/timeout", &flags, unit.as_bytes()),
            130,
            b"",
            "",
        );
    }
}

#[test]
fn block_streams() {
    let s = Sandbox::new();
    let unit = "alias p='/bin/echo result'
false && if true; then :; fi >skip
for i in a b; do if true; then /bin/echo $i; continue; fi >>~/inner; exit 8; done >outer
alias p=false; while true; do /bin/cat; break; done <inn* >$HOME/$(p) 2>&1
until false; do /bin/echo c 1>&2; break; done 2>>res*
/bin/cat result; /bin/cat";
    check(s.run(&["-c", unit], b"rest"), 0, b"a\nb\nc\nrest", "");
    assert!(!s.0.join("skip").exists());
    assert_eq!(fs::read(s.0.join("outer")).unwrap(), b"");
    for tail in [">missing/*", "<input >partial 2>missing/file"] {
        let cmd =
            format!("if true; then exit 8; fi {tail}; /bin/echo $?; /bin/cat; /bin/echo err 1>&2");
        let out = s.run(&["-c", &cmd], b"rest");
        assert!(out.stderr.ends_with(b"err\n"));
        check(out, 0, b"1\nrest", "rush");
    }
}

#[test]
fn compound_jobs() {
    let s = Sandbox::new();
    for (code, status, out) in [
        (
            r#"for x in a b; do /bin/echo "$x"; done | /usr/bin/wc -l"#,
            0,
            "2\n",
        ),
        (
            "while true; do /bin/echo hi; break; done | if false; then exit 9; elif true; then /bin/cat; fi | until false; do /bin/cat; break; done",
            0,
            "hi\n",
        ),
        (
            "until false; do /bin/echo x; break; done | for i in a; do /bin/cat; done | while true; do /bin/cat; exit 7; done",
            7,
            "x\n",
        ),
        (
            "for x in a b; do /bin/echo $x; done | /bin/cat",
            0,
            "a\nb\n",
        ),
        (
            "true | if true; then export Z=inner; /usr/bin/printenv Z; unset Z; /bin/echo x$Z; fi",
            0,
            "inner\nx\n",
        ),
        (
            "if true; then /bin/echo chain; fi | while true; do /bin/cat; break; done | until false; do /bin/cat; break; done | for i in a; do /bin/cat; done",
            0,
            "chain\n",
        ),
        ("! true | if true; then exit 5; fi", 0, ""),
        (
            "if true; then /usr/bin/yes; fi | /usr/bin/head -n 1",
            0,
            "y\n",
        ),
        (
            "if true; then /bin/echo file; /bin/echo pipe >&2; fi 2>&1 >f | /bin/cat; /bin/cat f; /bin/echo parent",
            0,
            "pipe\nfile\nparent\n",
        ),
        (
            "alias p='/bin/echo ok'\nexport X=a; Y=b; true | if true; then cd /; unset X; export Y=c; unalias p; exit 6; fi; /bin/echo $? $X $Y; /usr/bin/printenv X; /bin/cat f\np",
            0,
            "6 a b\na\nfile\nok\n",
        ),
    ] {
        check(s.run(&["-c", code], b""), status, out.as_bytes(), "");
    }
    for (op, status, msg) in [
        ("fg", 1, "fg/bg"),
        ("bg", 1, "fg/bg"),
        ("break", 2, "循环"),
        ("continue", 2, "循环"),
    ] {
        let code = format!("for i in a; do true | if true; then {op}; fi; exit $?; done");
        check(s.run(&["-c", &code], b""), status, b"", msg);
    }
    let o = s.run(
        &[
            "-c",
            "if true; then /bin/echo bad >marker; fi | if true; then true; fi >missing*",
        ],
        b"",
    );
    assert!(!o.status.success() && !s.0.join("marker").exists(), "{o:?}");
}

#[test]
fn background_blocks() {
    let s = Sandbox::new();
    fs::write(s.0.join("data"), "explicit\n").unwrap();
    for (job, out, name) in [
        ("if true; then /bin/echo bg; fi &", "bg\n", "if … fi"),
        (
            "if true; then /bin/cat; fi | /bin/cat &",
            "",
            "if … fi | /bin/cat",
        ),
        (
            "for i in secret; do /bin/cat; done <data &",
            "explicit\n",
            "for … done",
        ),
    ] {
        let code = format!("{job}\n/bin/sleep 0.2");
        let o = s.run(&["-c", &code], b"stdin\n");
        assert_eq!(o.stderr, format!("[1] Running {name}\n").as_bytes());
        check(o, 0, out.as_bytes(), name);
    }
    check(s.run(&["-c","X=parent\nif true; then X=child; cd /; /bin/echo $X; exit 9; fi &\n/bin/sleep 0.2; /bin/echo $X; /bin/cat data"],b""),0,b"child\nparent\nexplicit\n","Running if");
    s.program(
        "group",
        r#"exec /usr/bin/python3 -c 'import os; assert os.getppid()==os.getpgrp(); print(os.getpgrp())'"#,
    );
    let code = "/bin/sleep 3 &\nif true; then jobs; group; /bin/echo $(group); exit 4; fi | /bin/cat &\n/bin/sleep 0.3\njobs";
    let o = s.run(&["-c", code], b"");
    let output = String::from_utf8_lossy(&o.stdout);
    let lines: Vec<_> = output.lines().collect();
    assert!(
        o.status.success()
            && lines.len() == 4
            && lines[0].parse::<u32>().is_ok()
            && lines[1].parse::<u32>().is_ok()
            && lines[0] != lines[1]
            && output.contains("[1] Running /bin/sleep")
            && output.contains("[2] Done"),
        "{o:?}"
    );
}

#[test]
fn parameter_expansion() {
    let s = Sandbox::new();
    s.program("probe", r#"printf '<%s>\n' "$@""#);
    fs::write(s.0.join("x.file"), "").unwrap();
    for line in [
        r#"X=; Y=ok; probe ${X:-a b} ${Y:+c} ${Y:-no} ${X:+no} ${#X} ${#Y}"#,
        r#"probe ${X:-} ${X:-""} ${X:-"a b"} ${X:-'c d'} ${X:-e\ f} ${X:-\}}"#,
        r#"probe "${X:-}" "${X:+alt}" "${X:-"a b"}" "${X:-'a b'}" "${X:-\"\\\$\`\}}""#,
        r#"X=你好; probe ${A:-${B:-ok}} ${A:-${#X}} ${A:-$(/bin/echo "${B:-hi}")} ${#X}"#,
        r#"false; probe ${#?} ${?:-x} ${?:+ok} ${$:+pid} ${PWD:-bad}"#,
        r#"probe ${A:-~/x} "${A:-~/x}" ${A:-*.file} "${A:-*.file}""#,
        r#"A=old; A=new probe ${A:-x} >${A:-out}; /bin/cat old"#,
        r#"export A=${X:-a b *}; probe "$A"; if true; then for x in ${X:-a b}; do probe "$x"; done; fi"#,
    ] {
        let expected = s.launch("/bin/sh", &["-c", line], b"");
        check(s.run(&["-c", line], b""), 0, &expected.stdout, "");
        assert!(expected.status.success(), "{line}");
    }
    check(
        s.run(
            &[
                "-c",
                r#"X='*.file'; probe ${X:-no} ${A:-$X} ${A:-$(/bin/echo '*.file')}"#,
            ],
            b"",
        ),
        0,
        b"<*.file>\n<*.file>\n<*.file>\n",
        "",
    );
    check(
        s.run(&[], b"X=\xff\xfe; probe ${#X} ${X:-x} ${Y:-\xff}\n"),
        0,
        b"<2>\n<\xff\xfe>\n<\xff>\n",
        "",
    );
    check(
        s.run(&[], b"alias a=probe\nalias a=false; probe ${X:-$(a ok)}\n"),
        0,
        b"<<ok>>\n",
        "",
    );
    check(s.run(&["-c",r#"A=1 B=${A:+$(/bin/echo "$A")}; probe "$B"; X=; C=${X:-$(/bin/echo ok; exit 7)}; probe "$?" "$C""#],b""),0,b"<1>\n<7>\n<ok>\n","");
    check(
        s.run(&["-c", r#"cd /; probe "${OLDPWD:-no}" "${PWD:+ok}""#], b""),
        0,
        format!("<{}>\n<ok>\n", s.0.display()).as_bytes(),
        "",
    );
    let pid = s.run(&["-c", "/bin/echo ${$:-x} ${#$}"], b"");
    let text = String::from_utf8(pid.stdout).unwrap();
    let (digits, length) = text.trim().split_once(' ').unwrap();
    assert!(digits.parse::<u32>().is_ok());
    assert_eq!(digits.len().to_string(), length);
    for (line, code) in [
        (
            "A=1 B=${A:-$(/usr/bin/touch marker)}; true ${A:-missing*} ${X:+missing*}",
            0,
        ),
        ("X=1; A=${X:-$(exit 7)}", 0),
        ("X=; A=${X:-$(/bin/echo ok; exit 7)}", 7),
        ("X=1; true ${X:-$(/usr/bin/head -c 9000000 /dev/zero)}", 0),
        ("true ${X:-$(/usr/bin/head -c 1 /dev/zero)}", 1),
        ("true >marker | true ${X:-missing*}", 1),
        ("true >${X:-two paths}", 1),
        ("true >${X:+none}", 1),
        ("alias a='probe ${X:-$(true)}'", 2),
    ] {
        let out = s.run(&["-c", line], b"");
        assert_eq!(out.status.code(), Some(code), "{line} {out:?}");
        assert!(!s.0.join("marker").exists());
    }
    let out = s.run(&["-c", "X=private/path; true >${X:-file}"], b"");
    assert_eq!(out.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("private"));
}

#[test]
fn invalid_parameter_is_atomic() {
    let s = Sandbox::new();
    for bad in [
        "V-x",
        "V+x",
        "V:=x",
        "V=x",
        "V:?x",
        "V?x",
        "V#x",
        "V%x",
        "V/a/b",
        "V:0:1",
        "!V",
        "#",
        "#0",
        "#@",
        "#*",
        "#1",
        "1:-x",
        "@:-x",
        "#V:-x",
        "V:-$(true ||)",
        "V:-'",
        "V:-$(true",
        "V:-${X:=bad}",
    ] {
        let line = format!("true >marker; V=1; true ${{{bad}}}");
        let out = s.run(&["-c", &line], b"");
        assert_eq!(out.status.code(), Some(2), "{line} {out:?}");
        assert!(!s.0.join("marker").exists());
    }
    for n in [32, 33] {
        let line = format!("true {}ok{}", "${X:-".repeat(n), "}".repeat(n));
        assert_eq!(
            s.run(&["-c", &line], b"").status.code(),
            Some(if n == 32 { 0 } else { 2 })
        );
    }
}

#[test]
fn login_and_script_boundaries() {
    let s = Sandbox::new();
    s.program("-l", "echo external");
    check(s.run(&["--", "-l"], b""), 0, b"external\n", "");
    for flag in ["-l", "--login"] {
        check(s.run(&[flag], b"exit 7\n"), 7, b"", "");
        check(
            s.run(&[flag, "-c", "pwd >/dev/null; exit 9"], b""),
            9,
            b"",
            "",
        );
        for bad in ["-c", "-z", "task"] {
            check(s.run(&[flag, bad], b""), 2, b"", "rush");
        }
    }
    for syntax in [
        "echo $1",
        "echo $@",
        "echo $*",
        "echo $#",
        "for x; do :; done",
        "f(){ :; }",
        "(:)",
        "{ :; }",
        "case x in x) :;; esac",
        "cat <<EOF",
        "echo $((1))",
        "echo `true`",
        "echo **",
        "echo {a,b}",
        "eval true",
        "source x",
        ". x",
    ] {
        check(
            s.run(&["-l", "-c", &format!(": >marker; {syntax}")], b""),
            2,
            b"",
            "rush",
        );
        assert!(!s.0.join("marker").exists(), "{syntax}");
    }
}
