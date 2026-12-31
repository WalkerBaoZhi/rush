use super::*;

fn fixture() -> Sandbox {
    let s = Sandbox::new();
    s.program("probe", r#"pwd >>started; printf '%s\0' "$@""#);
    for name in ["a.txt", "b.txt", "3.txt", "ab cd*.txt", ".hidden", "["] {
        fs::write(s.0.join(name), "old").unwrap();
    }
    s
}

#[test]
fn patterns() {
    let s = fixture();
    let dir = OsStr::from_bytes(b"d *\xff");
    fs::create_dir(s.0.join(dir)).unwrap();
    fs::write(s.0.join(dir).join("a.rs"), "").unwrap();
    fs::write(s.0.join(OsStr::from_bytes(b"\xff.txt")), "").unwrap();
    check(
        s.run(&["-c", r#"pat='*.txt'; probe $pat "$pat" *.txt"#], b""),
        0,
        b"*.txt\0*.txt\x003.txt\0a.txt\0ab cd*.txt\0b.txt\0\xff.txt\0",
        "",
    );
    check(s.run(&["-c",r#"HOME='*'; probe ~ ?.txt [a-z].txt [!a-z].txt [^a-z].txt [ a'b'*.txt .* */ '**' {abc} '{a,b}'"#],b""),0,b"*\x003.txt\0a.txt\0b.txt\0\xff.txt\0a.txt\0b.txt\x003.txt\0\xff.txt\x003.txt\0\xff.txt\0[\0ab cd*.txt\0.hidden\0d *\xff/\0**\0{abc}\0{a,b}\0","");
    check(
        s.run(&[], b"dir='d *\xff'; probe \"$dir\"/*.rs */?.rs\n"),
        0,
        b"d *\xff/a.rs\0d *\xff/a.rs\0",
        "",
    );
    check(
        s.run(
            &["-c", r#"export X=*.txt; Y=*.txt /usr/bin/printenv X Y"#],
            b"",
        ),
        0,
        b"*.txt\n*.txt\n",
        "",
    );
    check(
        s.run(
            &["-c", r#"x='-'; probe [a${x}z].txt; /bin/cat <a.t?t"#],
            b"",
        ),
        0,
        b"a.txt\0old",
        "",
    );
    check(
        s.run(&["-c", "probe *"], b""),
        0,
        b"3.txt\0[\0a.txt\0ab cd*.txt\0b.txt\0d *\xff\0input\0probe\0started\0\xff.txt\0",
        "",
    );
    let absolute = s.0.join("a.txt");
    check(
        s.run(&["-c", "/bin/echo \"$PWD\"/a.t*"], b""),
        0,
        format!("{}\n", absolute.display()).as_bytes(),
        "",
    );
    assert_eq!(
        fs::read_to_string(s.0.join("started")).unwrap(),
        format!("{}\n", s.0.display()).repeat(5)
    );
}

#[test]
fn atomic() {
    let s = fixture();
    check(s.run(&["-c", "false && probe missing*"], b""), 1, b"", "");
    for word in ["**", "**/*.rs", "a/**/b", "{a,b}", "{1..3}"] {
        check(
            s.run(&["-c", &format!("probe >new | probe {word}")], b""),
            2,
            b"",
            "暂不支持",
        );
    }
    for line in [
        "probe >new | export PWD=bad",
        "probe | PWD=bad true",
        "probe | unset 3",
    ] {
        check(s.run(&["-c", line], b""), 2, b"", "rush");
    }
    for line in [
        "probe >a.txt >missing*",
        "probe | probe missing*",
        "probe >*.txt",
        "probe <$NONE",
        "probe >>?.txt",
        "probe 2>?.txt",
        "probe 2>>?.txt",
        "probe >new | probe <missing*",
    ] {
        check(s.run(&["-c", line], b""), 1, b"", "rush");
    }
    let denied = s.0.join("denied");
    fs::create_dir(&denied).unwrap();
    fs::set_permissions(&denied, Permissions::from_mode(0o000)).unwrap();
    let out = s.run(&["-c", "true >before; probe >new | probe denied/*"], b"");
    fs::set_permissions(denied, Permissions::from_mode(0o700)).unwrap();
    check(out, 1, b"", "访问失败");
    assert!(s.0.join("before").exists());
    for name in ["a.txt", "b.txt"] {
        assert_eq!(fs::read(s.0.join(name)).unwrap(), b"old")
    }
    for name in ["new", "started"] {
        assert!(!s.0.join(name).exists())
    }
}

#[test]
fn limits() {
    let s = fixture();
    fs::write(s.0.join("a".repeat(220)), "").unwrap();
    check(
        s.run(&["-c", &format!("probe {}b", "*a".repeat(80))], b""),
        1,
        b"",
        "无匹配",
    );
    for i in 0..4096 {
        fs::write(s.0.join(format!("m{i:063}")), "").unwrap();
    }
    check(s.run(&["-c", "true m*"], b""), 0, b"", "");
    let first = s.0.join(format!("m{:063}", 0));
    let longer = s.0.join(format!("m{:064}", 0));
    fs::rename(&first, &longer).unwrap();
    check(s.run(&["-c", "probe >new | true m*"], b""), 1, b"", "超限");
    fs::rename(&longer, s.0.join("m")).unwrap();
    fs::write(s.0.join("mm"), "").unwrap();
    check(s.run(&["-c", "probe >new | true m*"], b""), 1, b"", "超限");
    for (n, code, msg) in [(63, 0, ""), (64, 1, "超限")] {
        check(
            s.run(&["-c", &format!("true {}a.t*", "./".repeat(n))], b""),
            code,
            b"",
            msg,
        );
    }
    for name in ["new", "started"] {
        assert!(!s.0.join(name).exists())
    }
}

#[test]
fn redirect_fields_and_literals() {
    let s = fixture();
    check(
        s.run(
            &[
                "-c",
                r#"probe ok >a.t?t; probe more >>a.t?t; /bin/cat <a.t?t"#,
            ],
            b"",
        ),
        0,
        b"ok\0more\0",
        "",
    );
    for (line, message) in [
        ("true >b.txt >$WORDS", "重定向目标必须恰好一个字段"),
        ("true >b.txt >missing*", "路径模式无匹配"),
        ("true >b.txt >[ab].txt", "重定向目标必须恰好一个字段"),
    ] {
        let out = s.run(&["-c", line], b"");
        assert_eq!(out.stderr, format!("rush: {message}\n").as_bytes());
        check(out, 1, b"", message);
        assert_eq!(fs::read(s.0.join("b.txt")).unwrap(), b"old");
    }
    check(
        s.run(
            &[
                "-c",
                r#"pat='[a-z]'; probe $pat.txt \*.txt \? \[ab\] \{a,b\} '**' "#,
            ],
            b"",
        ),
        0,
        b"[a-z].txt\0*.txt\0?\0[ab]\0{a,b}\0**\0",
        "",
    );
}
