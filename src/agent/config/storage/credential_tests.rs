use super::super::credentials::{self, CHOOSE, Keyring, Vault};
use super::{managed::Store, *};
use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

#[derive(Default)]
struct Fake(bool, RefCell<HashMap<String, String>>);
impl Keyring for Fake {
    fn available(&self) -> bool {
        self.0
    }
    fn get(&self, name: &str) -> Result<Option<credentials::Value>, &'static str> {
        Ok(self.1.borrow().get(name).cloned().map(credentials::Value))
    }
    fn put(&self, name: &str, data: &[u8]) -> Result<(), &'static str> {
        assert!(self.0);
        self.1
            .borrow_mut()
            .insert(name.into(), std::str::from_utf8(data).unwrap().into());
        Ok(())
    }
    fn remove(&self, name: &str) -> Result<(), &'static str> {
        self.1.borrow_mut().remove(name);
        assert!(self.get(name)?.is_none());
        Ok(())
    }
}

#[test]
fn auto_and_rollback() {
    let f = tests::Fixture::new();
    let mut vault = Vault::default();
    let mut ring = Fake::default();
    let before = fs::read(f.path()).unwrap();
    assert_eq!(
        f.snapshot()
            .rotate(Store::Auto, b"first", &mut vault, &ring),
        Err(CHOOSE)
    );
    assert_eq!(fs::read_dir(&f.0).unwrap().count(), 1);
    let stale = f.snapshot();
    fs::write(f.path(), &before).unwrap();
    ring.0 = true;
    assert_eq!(
        stale.rotate(Store::Keyring, b"second", &mut vault, &ring),
        Err(CONFLICT)
    );
    assert!(ring.1.borrow().is_empty());
    f.snapshot()
        .rotate(Store::Auto, b"third", &mut vault, &ring)
        .unwrap();
    assert_eq!(ring.1.borrow().len(), 1);
    let text = fs::read_to_string(f.path()).unwrap();
    assert!(text.contains("keyring:") && !text.contains("third"));
    f.snapshot()
        .rotate(Store::File, b"fourth", &mut vault, &ring)
        .unwrap();
    assert!(ring.1.borrow().is_empty());
    f.snapshot()
        .rotate(Store::Keyring, b"fifth", &mut vault, &ring)
        .unwrap();
    assert_eq!(fs::read_dir(&f.0).unwrap().count(), 2);
    f.snapshot()
        .disconnect("default", &mut vault, &ring)
        .unwrap();
    assert!(ring.1.borrow().is_empty());
}

#[test]
fn file_atomic_and_private() {
    let f = tests::Fixture::new();
    let mut vault = Vault::default();
    let ring = Fake::default();
    let save = |s: Snapshot, v: &mut Vault| s.rotate(Store::File, b"first-value", v, &ring);
    save(f.snapshot(), &mut vault).unwrap();
    let before = fs::read_to_string(f.path()).unwrap();
    assert!(!before.contains("first-value"));
    let (_, credentials::Source::File(slot)) = select(&f.snapshot().draft).unwrap() else {
        panic!()
    };
    let path = f.0.join(&slot);
    assert_eq!(path.metadata().unwrap().mode() & 0o7777, 0o600);
    let read = || read_value(&f.path(), &slot);
    assert!(read().unwrap().0 == "first-value");
    let stale = f.snapshot();
    fs::write(f.path(), &before).unwrap();
    assert_eq!(save(stale, &mut vault), Err(CONFLICT));
    for fault in [nix::libc::ENOSPC, nix::libc::EINTR] {
        assert!(
            f.snapshot()
                .rotate_with(
                    Store::File,
                    b"short-write",
                    &mut vault,
                    &ring,
                    |file, data| {
                        file.write_all(&data[..2])?;
                        Err(io::Error::from_raw_os_error(fault))
                    }
                )
                .is_err()
        );
        assert_eq!(fs::read_to_string(f.path()).unwrap(), before);
        assert_eq!(read().unwrap().0, "first-value");
        assert_eq!(fs::read_dir(&f.0).unwrap().count(), 3);
    }
    let mut invalid = f.snapshot();
    invalid.draft.insert("extra".into(), true.into());
    assert!(save(invalid, &mut vault).is_err());
    assert_eq!(fs::read_to_string(f.path()).unwrap(), before);
    assert!(read().unwrap().0 == "first-value");
    assert_eq!(fs::read_dir(&f.0).unwrap().count(), 3);
    f.clean();
    let mode = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
    for m in [0o644, 0o666, 0o400] {
        mode(&path, m);
        assert!(read().is_err());
    }
    mode(&path, 0o600);
    mode(&f.0, 0o777);
    assert!(read().is_err());
    mode(&f.0, 0o700);
    for bad in [b"".as_slice(), b"abc\n", b"\xff", &[b'x'; 1025]] {
        fs::write(&path, bad).unwrap();
        assert!(read().is_err());
    }
    let other = f.0.join(slot.replace("default", "other"));
    fs::rename(&path, &other).unwrap();
    fs::write(&other, b"other").unwrap();
    symlink(&other, &path).unwrap();
    assert!(read().is_err());
    assert!(
        f.snapshot()
            .disconnect("default", &mut vault, &ring)
            .is_err()
    );
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(read().is_err());
    fs::remove_dir(&path).unwrap();
    fs::write(&path, b"selected").unwrap();
    mode(&path, 0o600);
    f.snapshot()
        .disconnect("default", &mut vault, &ring)
        .unwrap();
    assert!(!path.exists() && fs::read(other).unwrap() == b"other");
}

#[test]
#[ignore = "由隔离回环测试启动"]
fn session_driver() {
    let mut shell = crate::shell::Session::default();
    let ring = credentials::System;
    assert!(!ring.available());
    let load = || Snapshot::load().unwrap();
    load().disconnect("demo", &mut shell.vault, &ring).unwrap();
    assert!(!fs::read_to_string(load().path).unwrap().contains("D4_ENV"));
    assert!(std::env::var("D4_ENV").is_ok_and(|v| v == "preserved"));
    load()
        .rotate(Store::Session, b"ephemeral-456", &mut shell.vault, &ring)
        .unwrap();
    let path = load().path;
    let original = fs::read_to_string(&path).unwrap();
    fs::write(&path, original.replace("127.0.0.1", "127.0.0.2")).unwrap();
    assert!(shell.vault.prepare().is_err());
    fs::write(&path, &original).unwrap();
    // 持久默认值换到另一个实例，只有会话覆盖可到达测试监听器。
    let mut pending = load();
    pending.draft["agent"]["provider"] = "offline".into();
    pending.save().unwrap();
    assert_eq!(
        crate::management(b"@@model --session demo/missing", &mut shell, false).unwrap(),
        1
    );
    assert!(shell.selection.is_none());
    assert_eq!(
        crate::management(b"@@models --session demo/session-model", &mut shell, false).unwrap(),
        0
    );
    shell.agent(b"chat", crate::agent::Mode::Ask);
    assert_eq!(shell.status, 1);
    assert_eq!(
        crate::management(b"@@models", &mut shell, false).unwrap(),
        0
    );
    shell.execute(crate::parser::parse(b"/usr/bin/printenv | /bin/cat"));
    assert_eq!(shell.status, 0);
    shell.execute(crate::parser::parse(b"/usr/bin/python3 inspect_fds.py &"));
    shell.execute(crate::parser::parse(b"fg"));
    assert_eq!(shell.status, 0);
    shell.execute(crate::parser::parse(b"/usr/bin/python3 inspect_fds.py"));
    assert_eq!(shell.status, 0);
    shell.switch(None).unwrap();
    fs::write(&path, original).unwrap();
    load().disconnect("demo", &mut shell.vault, &ring).unwrap();
    assert!(shell.vault.prepare().unwrap().is_none());
    // The driver runs in a new session without a controlling terminal.
    credentials::invalidate();
    assert_eq!(crate::paths::lookup("D4_ENV").as_deref(), Some("preserved"));
    assert!(
        credentials::Source::Env("D4_ENV".into())
            .resolve(
                &path,
                "http://127.0.0.1",
                "fixture",
                crate::paths::lookup,
                None
            )
            .is_err()
    );
}

#[test]
fn private_pipe() {
    assert!(
        std::process::Command::new("/usr/bin/python3")
            .env_clear()
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/credentials.py"))
            .arg(std::env::current_exe().unwrap())
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn d9_managed_rotation_cannot_inherit_single_target() {
    let f = tests::Fixture::new();
    let mut snapshot = f.snapshot();
    snapshot.draft["permissions"]["auto"]["workspace"] =
        Value::from(std::env::current_dir().unwrap().to_str().unwrap());
    fs::write(f.path(), encode(&snapshot.draft).unwrap()).unwrap();
    assert!(select(&f.snapshot().draft).unwrap().0.permissions.bound);
    f.snapshot()
        .rotate(
            Store::File,
            b"fixture",
            &mut Vault::default(),
            &Fake::default(),
        )
        .unwrap();
    let cfg = select(&f.snapshot().draft).unwrap().0;
    assert!(!cfg.permissions.bound && cfg.permissions.trust.is_some());
}

#[test]
fn onboarding_rollback_after_publication() {
    let f = tests::Fixture::new();
    let mut vault = Vault::default();
    let ring = Fake(true, RefCell::default());
    for store in [Store::File, Store::Session, Store::Keyring] {
        let before = fs::read(f.path()).unwrap();
        let result =
            f.snapshot()
                .rotate_with(store, b"fixture", &mut vault, &ring, |file, data| {
                    file.write_all(data)?;
                    // 模拟不遵守目录锁的外部编辑器。内容相同，文件时间戳或身份已变。
                    let other = f.0.join("external");
                    fs::write(&other, &before)?;
                    fs::rename(other, f.path())
                });
        assert_eq!(result, Err(CONFLICT));
        assert!(vault.is_empty());
        assert!(ring.1.borrow().is_empty());
        assert_eq!(fs::read(f.path()).unwrap(), before);
        assert_eq!(fs::read_dir(&f.0).unwrap().count(), 1);
    }
}

#[test]
fn removal_commits_before_erasing_managed_slots() {
    for kind in ["keyring", "session", "file"] {
        let f = tests::Fixture::new();
        let mut vault = Vault::default();
        let ring = Fake(true, RefCell::default());
        let id = "a".repeat(32);
        let slot = format!("credential-spare-{id}");
        let endpoint = "http://127.0.0.1";
        let data = b"fixture";
        match kind {
            "keyring" => ring.put(&slot, data).unwrap(),
            "session" => vault.insert(&slot, endpoint, data).unwrap(),
            _ => {
                let path = f.0.join(&slot);
                fs::write(&path, data).unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
            }
        }
        let present = |vault: &Vault| match kind {
            "keyring" => ring.get(&slot).unwrap().is_some(),
            "session" => vault.deliver(slot.clone(), endpoint).is_ok(),
            _ => f.0.join(&slot).exists(),
        };
        let mut text = encode(&f.snapshot().draft).unwrap();
        let field = "credential";
        text.push_str(&format!("\n[providers.spare]\nprotocol='openai-chat'\nbase_url='{endpoint}'\n{field}='{kind}:{id}'\n"));
        fs::write(f.path(), &text).unwrap();
        assert_eq!(
            f.snapshot()
                .remove_provider("spare", &mut vault, &ring, |_, _| Err(io::Error::other(
                    "injected"
                ))),
            Err(FAILED)
        );
        assert_eq!(fs::read_to_string(f.path()).unwrap(), text);
        assert!(present(&vault));
        assert_eq!(
            f.snapshot()
                .remove_provider("spare", &mut vault, &ring, |f, b| f.write_all(b)),
            Ok(None)
        );
        assert!(!present(&vault));
        assert!(f.snapshot().draft["providers"].get("spare").is_none());
    }
}

#[test]
fn reconnect_invalidates_full_consent_and_stale_disconnect_cannot_erase() {
    let f = tests::Fixture::new();
    let marker = || {
        super::super::load_at(&f.path(), |_| Some("fixture".into()), None)
            .unwrap()
            .permissions
            .consent
            .clone()
            .unwrap()
    };
    fs::write(marker(), b"").unwrap();
    let mut vault = Vault::default();
    let ring = Fake(true, RefCell::default());
    f.snapshot()
        .rotate(Store::File, b"replacement", &mut vault, &ring)
        .unwrap();
    assert!(!marker().exists());
    let mut stale = f.snapshot();
    let text = fs::read_to_string(f.path()).unwrap();
    fs::write(f.path(), format!("{text}\n")).unwrap();
    assert_eq!(
        stale.disconnect("default", &mut vault, &ring),
        Err(CONFLICT)
    );
    assert!(!marker().exists());
    f.snapshot()
        .disconnect("default", &mut vault, &ring)
        .unwrap();
    assert!(super::super::load_at(&f.path(), |_| None, None).is_err());
}

#[test]
fn rotate_secondary_ring_slot_then_disconnect() {
    let f = tests::Fixture::new();
    let mut vault = Vault::default();
    let ring = Fake(true, RefCell::default());
    let mut draft = f.snapshot().draft;
    let mut spare = draft["providers"]["default"].as_table().unwrap().clone();
    spare.remove("api_key_env");
    let old = "a".repeat(32);
    let new = "b".repeat(32);
    let old_slot = format!("credential-spare-{old}");
    let new_slot = format!("credential-spare-{new}");
    ring.put(&old_slot, b"old").unwrap();
    spare.insert("credential".into(), format!("keyring:{old}").into());
    draft["providers"]
        .as_table_mut()
        .unwrap()
        .insert("spare".into(), spare.into());
    let before = encode(&draft).unwrap();
    fs::write(f.path(), &before).unwrap();
    let mut pending = f.snapshot();
    pending.draft["providers"]["spare"]["credential"] = format!("keyring:{new}").into();
    assert_eq!(
        pending.publish_draft("spare", Some(b"new"), &mut vault, &ring, |_, _| {
            assert_eq!(ring.1.borrow().len(), 2);
            Err(io::Error::other("injected"))
        }),
        Err(FAILED)
    );
    assert_eq!(fs::read_to_string(f.path()).unwrap(), before);
    assert!(ring.get(&old_slot).unwrap().is_some());
    assert!(ring.get(&new_slot).unwrap().is_none());
    assert_eq!(
        pending.publish_draft("spare", Some(b"new"), &mut vault, &ring, |f, b| f
            .write_all(b)),
        Ok(None)
    );
    assert!(ring.get(&old_slot).unwrap().is_none());
    assert!(ring.get(&new_slot).unwrap().is_some());
    let mut saved = f.snapshot();
    assert_eq!(saved.draft["agent"], draft["agent"]);
    assert_eq!(
        saved.draft["providers"]["default"],
        draft["providers"]["default"]
    );
    assert_eq!(saved.disconnect("spare", &mut vault, &ring), Ok(None));
    assert!(ring.1.borrow().is_empty());
    assert_eq!(saved.draft, f.snapshot().draft);
}
