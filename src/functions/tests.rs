use super::*;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

fn fixture() -> Definition {
    Definition {
        params: vec!["file".into()],
        description: "计数".into(),
        body: r#"/usr/bin/wc -c < "$file""#.into(),
    }
}
#[test]
fn strict_document() {
    for n in [
        "",
        "-foo",
        "@foo",
        "a/b",
        "中文",
        "a.b",
        "1",
        "cd",
        "pwd",
        "alias",
        "unalias",
        "true",
        "break",
        "if",
        "done",
        "while",
        &"a".repeat(65),
    ] {
        assert!(!valid(n), "{n}")
    }
    assert!(valid("a-b_2") && valid(&"a".repeat(64)));
    for keys in [
        vec!["a", "a"],
        vec!["PWD"],
        vec!["OLDPWD"],
        vec!["a-b"],
        vec!["1a"],
        vec!["a", "b", "c", "d", "e", "f", "g", "h", "i"],
    ] {
        let mut f = fixture();
        f.params = keys.into_iter().map(String::from).collect();
        assert!(!f.valid())
    }
    for body in [
        "",
        "  ",
        "# comment",
        "foo |",
        "echo '",
        "echo \0",
        "foo\x1b",
        "API_KEY",
        "Password",
        "SECRET",
        "Token",
        "Private Key",
        "BEARER x",
        "Authorization:",
    ] {
        assert!(!safe_body(body), "{body}")
    }
    let mut f = fixture();
    f.description = "a".repeat(256);
    f.body = "a".repeat(4096);
    assert!(f.valid());
    f.body.push('b');
    assert!(!f.valid());
    f.body.pop();
    f.description.push('x');
    assert!(!f.valid());
    for s in [
        "",
        "version=2",
        "version=1\nx=0",
        "version=1\n[functions.cd]",
        "version=1\n[functions.f]\nparams=[]\nbody='pwd'\ndescription=''\nx=1",
    ] {
        assert!(decode(s).is_err())
    }
    let mut text = "version=1\n#".to_string();
    text.push_str(&"x".repeat(MAX - text.len()));
    assert!(decode(&text).is_ok());
    text.push('x');
    assert!(decode(&text).is_err());
    let mut items: Functions = (0..64).map(|i| (format!("f{i}"), fixture())).collect();
    assert!(encode(&items).is_ok());
    items.insert("extra".into(), fixture());
    assert!(encode(&items).is_err());
}
#[test]
fn private_atomic_snapshot() {
    let root = std::env::temp_dir().join(format!("rush-fn-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join(FILE);
    let open = || Snapshot::open(path.clone());
    let mut first = open().unwrap();
    let stale = open().unwrap();
    first.items.insert("size".into(), fixture());
    first.save().unwrap();
    assert!(stale.save().is_err());
    let stale = open().unwrap();
    first = open().unwrap();
    first.items.clear();
    first.save().unwrap();
    assert!(stale.save().is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(open().is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let other = root.join("other");
    fs::hard_link(&path, &other).unwrap();
    assert!(open().is_err());
    fs::remove_file(&path).unwrap();
    symlink(&other, &path).unwrap();
    assert!(open().is_err());
    fs::remove_file(&path).unwrap();
    nix::unistd::mkfifo(&path, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
    assert!(open().is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn save_preserves_stale_pid_files() {
    let pid = std::process::id();
    let root = std::env::temp_dir().join(format!("rush-fn-stale-{pid}"));
    fs::create_dir(&root).unwrap();
    let path = root.join(FILE);
    let mut snapshot = Snapshot::open(path.clone()).unwrap();
    snapshot.items.insert("size".into(), fixture());
    let stale = [
        root.join(format!(".functions.{pid}.tmp")),
        root.join(format!(".functions.{pid}.1.tmp")),
    ];
    for file in &stale {
        fs::write(file, b"keep").unwrap();
    }
    snapshot.save().unwrap();
    for file in stale {
        assert_eq!(fs::read(file).unwrap(), b"keep");
    }
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    assert!(Snapshot::open(path).unwrap().items.contains_key("size"));
    assert_eq!(fs::read_dir(&root).unwrap().count(), 3);
    fs::remove_dir_all(root).unwrap();
}
