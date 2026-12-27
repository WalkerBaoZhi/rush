use super::*;
use crate::{
    agent::approval::{Action, Gate},
    editor, management,
    shell::Session,
    terminal,
};
use std::process::Command;

#[test]
fn d9_bounded_pipe() {
    use nix::fcntl::{FcntlArg, FdFlag, fcntl};
    let pipe = View::default().pipe().unwrap();
    assert_ne!(
        fcntl(&pipe, FcntlArg::F_GETFD).unwrap() & FdFlag::FD_CLOEXEC.bits(),
        0
    );
    for data in [
        b"{}".as_slice(),
        b"null",
        br#"{"target":null,"ask":true,"stamp":""}"#,
        &vec![b' '; LIMIT + 1],
    ] {
        assert!(View::receive(data).is_err());
    }
    for model in ["x\u{202e}", "bad\n", &"a".repeat(513)] {
        let view = View {
            target: Some(("demo".into(), model.into())),
            ..View::default()
        };
        assert!(View::receive(view.pipe().unwrap()).is_err());
    }
}

#[test]
fn d9_pty() {
    let example = document(include_str!("../../../../examples/config.toml")).unwrap();
    let commands = &example["permissions"]["auto"]["commands"];
    assert_eq!(commands.as_array().unwrap().len(), 50);
    assert!(
        Command::new("/usr/bin/python3")
            .env_clear()
            .env("EXAMPLE_COMMANDS", serde_json::to_string(commands).unwrap())
            .env("TMPDIR", std::env::temp_dir())
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/selection.py"))
            .arg(std::env::current_exe().unwrap())
            .status()
            .unwrap()
            .success()
    )
}

fn check_gate(mut cfg: Config, ask: bool) {
    let ctl = Control {
        budget: Default::default(),
        cancelled: &|| false,
        now: &Instant::now,
        deadline: None,
    };
    let mut gate = Gate::configured(std::mem::take(&mut cfg.permissions));
    gate.select("replace_text");
    let mut count = 0;
    for action in [
        Action::Replace {
            root: "/",
            path: "demo",
            before: "a",
            after: "b",
        },
        Action::Send {
            endpoint: "fixture",
            source: "test",
            delta: "ok",
            resend: "",
        },
    ] {
        gate.perform(
            &ctl,
            action,
            |_, _| {
                count += 1;
                true
            },
            |_| Ok(()),
        )
        .unwrap();
    }
    assert_eq!(count, if ask { 2 } else { 0 });
    gate.select("run_command");
    assert!(
        gate.perform::<()>(&ctl, Action::LocalRead, |_, _| panic!(), |_| panic!())
            .is_err_and(|e| e == crate::agent::End::ToolRejected)
    );
}

#[test]
#[ignore = "由隔离 PTY 驱动"]
fn d9_driver() {
    let case = std::env::var("CASE").unwrap();
    let mut shell = Session::default();
    shell.jobs.tty = terminal::init().unwrap();
    if case == "full" {
        let id = "1".repeat(32);
        for (name, port, secret) in [
            ("first", 1111, "original-secret"),
            ("second", 2222, "temporary-secret"),
        ] {
            shell
                .vault
                .insert(
                    &format!("credential-{name}-{id}"),
                    &format!("http://127.0.0.1:{port}"),
                    secret.as_bytes(),
                )
                .unwrap();
        }
        let initial = View::current();
        let cfg = super::super::load(shell.vault.prepare_for(&initial).unwrap(), None).unwrap();
        assert!(cfg.api_key.as_deref() == Some("original-secret"));
        let marker = cfg.permissions.consent.as_ref().unwrap();
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(marker)
            .unwrap();
        shell
            .switch(Some(("second".into(), "alternate".into())))
            .unwrap();
        let selected = shell.selection.as_ref().unwrap();
        assert!(
            super::super::load(shell.vault.prepare_for(&initial).unwrap(), Some(selected)).is_err()
        );
        let cfg =
            super::super::load(shell.vault.prepare_for(selected).unwrap(), Some(selected)).unwrap();
        assert!(
            cfg.api_key.as_deref() == Some("temporary-secret") && cfg.permissions.consent.is_none()
        );
        shell.agent(b"synthetic", Mode::Full);
        assert_eq!(shell.status, 1);
        shell.switch(None).unwrap();
        assert!(shell.selection.is_none());
        return;
    }
    let target = Some(("second".into(), "chosen".into()));
    if case == "empty" {
        shell.switch(target).unwrap();
        assert!(!shell.selection.unwrap().ask);
        return;
    }
    assert!(Switch::new(Some(("second".into(), "judge".into())), None).is_err());
    let plan = Switch::new(target.clone(), None).unwrap();
    assert!(plan.validate(plan.candidate.pipe().unwrap()).is_err());
    if case == "forged" {
        return;
    }
    assert!(plan.validate(View::current().pipe().unwrap()).is_err());
    let result = shell.switch(target);
    if !matches!(case.as_str(), "ask" | "yes") {
        assert!(result.is_err() && shell.selection.is_none());
        return;
    }
    result.unwrap();
    let view = shell.selection.as_ref().unwrap().clone();
    let ask = case == "ask";
    assert_eq!(view.ask, ask);
    let (cfg, _) = local(Some(&view)).unwrap();
    assert_eq!(cfg.permissions.bound, !ask);
    let workspace = std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap());
    if std::env::current_dir().unwrap() != workspace {
        if !ask {
            shell.switch(view.target.clone()).unwrap();
            assert!(!shell.selection.as_ref().unwrap().ask);
        }
        check_gate(cfg, true);
        std::env::set_current_dir(workspace).unwrap();
        check_gate(local(Some(&view)).unwrap().0, ask);
    } else {
        check_gate(cfg, ask);
    }
    if !ask {
        let draft = Snapshot::load().unwrap().draft;
        assert!(select(&draft).unwrap().0.permissions.bound);
        for (section, key, value) in [
            ("second", "base_url", Value::from("http://127.0.0.1:3333")),
            ("second", "api_key_env", Value::from("FIRST")),
            (
                "auto",
                "allow",
                Value::from(vec!["replace_text", "read_file"]),
            ),
            ("auto", "workspace", Value::from("/other")),
            ("auto", "commands", Value::Array(vec![])),
            (
                "auto",
                "send_results",
                Value::from(vec!["replace_text", "read_file"]),
            ),
            ("auto", "fallback", Value::from("deny")),
        ] {
            let mut table = draft.clone();
            table[if section == "auto" {
                "permissions"
            } else {
                "providers"
            }][section][key] = value;
            assert!(!effective(table, Some(&view)).unwrap().0.permissions.bound);
        }
        let mut other = view.clone();
        other.target = Some(("second".into(), "other".into()));
        assert!(!effective(draft, Some(&other)).unwrap().0.permissions.bound);
    }
    if !ask {
        assert_eq!(
            management(b"@@config set theme plain", &mut shell, false).unwrap(),
            0
        );
        let retained = shell.selection.as_ref().unwrap();
        assert_eq!(retained.target, view.target);
        assert!(local(Some(retained)).unwrap().0.permissions.bound);
        assert_eq!(
            management(b"@@permissions revoke first", &mut shell, false).unwrap(),
            0
        );
        let retained = shell.selection.as_ref().unwrap();
        assert_eq!(retained.target, view.target);
        assert!(local(Some(retained)).unwrap().0.permissions.bound);
        assert!(!local(None).unwrap().0.permissions.bound);
    }
    management(b"@@status", &mut shell, false).unwrap();
    management(b"@@models --current", &mut shell, false).unwrap();
    let input = editor::Editor::new()
        .read(
            &mut std::fs::File::open("/dev/tty").unwrap(),
            &mut shell,
            "rush> ",
        )
        .unwrap();
    let editor::Input::Agent(task, mode) = input else {
        panic!()
    };
    shell.agent(&task, mode);
    assert_eq!(shell.status, 1);
    assert!(shell.selection.is_none());
    assert_eq!(shell.preview_model().unwrap().model, "updated");
    shell.switch(None).unwrap();
    assert!(shell.selection.is_none());
}
