//! B6 只对固定合成样例做端到端验收。模型选择步骤，本地决定实参和成功条件。
mod wire;
use super::{Action, Control, End, Gate, Temp, Workspace, command, replace};
use crate::agent::{approval::confirm, turns::Turn};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs, io,
    os::unix::fs::PermissionsExt,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const FILE: &str = "greeting.txt";
const WC: &str = "/usr/bin/wc";
const PROMPT: &str = "Use one function call per turn. First read_file greeting.txt range [1,1]. Then replace_text old helo with new hello (no newline in either argument). Then run_command program /usr/bin/wc args [\"-c\"] stdin_file greeting.txt. After receiving the count respond with VERIFIED if it is 6. Do not output code.";

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Read,
    Write,
    Count,
}

impl Step {
    fn spec(self) -> (&'static str, Value) {
        match self {
            Self::Read => ("read_file", json!({"path":FILE,"range":[1,1]})),
            Self::Write => (
                "replace_text",
                json!({"path":FILE,"old":"helo","new":"hello"}),
            ),
            Self::Count => (
                "run_command",
                json!({"program":WC,"args":["-c"],"stdin_file":FILE}),
            ),
        }
    }
}

fn tools() -> Vec<Value> {
    [Step::Read,Step::Write,Step::Count].into_iter().map(|step|{
        let (name,args)=step.spec();
        let mut props=json!({});
        let mut required=Vec::new();
        for (field,value) in args.as_object().unwrap(){
            required.push(field);
            props[field]=if value.is_array(){
                json!({"type":"array","items":{"type":if field=="range"{"integer"}else{"string"}},"enum":[value]})
            }else{json!({"type":"string","enum":[value]})};
        }
        json!({"type":"function","function":{"name":name,"description":format!("Use exactly {args}"),
            "parameters":{"type":"object","properties":props,"required":required,"additionalProperties":false}}})
    }).collect()
}

#[derive(Default)]
struct Evidence {
    requests: usize,
    reads: usize,
    writes: usize,
    commands: usize,
    counted: bool,
}
fn exact(ws: &Workspace<'_>, expected: &str) -> bool {
    ws.open(FILE)
        .and_then(|file| ws.text(&file))
        .is_ok_and(|text| text == expected)
}

fn run(
    ws: &Workspace<'_>,
    endpoint: &wire::Endpoint,
    control: &Control<'_>,
    proof: &mut Evidence,
    simulate_failure: bool,
) -> Result<(), End> {
    let mut gate = Gate::default();
    let mut messages = vec![json!({"role":"user","content":PROMPT})];
    let mut seen = HashSet::new();
    let mut approved = Vec::new();
    let ask = |n, p: &str| confirm(control, n, p) == Some(true);
    let runtime = crate::agent::runtime().map_err(|_| End::Failed)?;
    for round in 0..7 {
        if let Some(end) = control.stopped() {
            return Err(end);
        }
        proof.requests += 1;
        let bytes = runtime.block_on(async {
            tokio::select! {
                result=endpoint.request(&messages)=>result,
                end=async{loop{
                    if let Some(end)=control.stopped(){break end}
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }}=>Err(end)
            }
        })?;
        let mut batch = match wire::decode(&bytes, &mut seen, control)? {
            Turn::Answer(text) => {
                if let Some(end) = control.stopped() {
                    return Err(end);
                }
                return if proof.counted
                    && proof.writes == 1
                    && exact(ws, "hello\n")
                    && !text.trim().is_empty()
                {
                    Ok(())
                } else {
                    Err(End::Failed)
                };
            }
            Turn::Calls(batch) => batch,
        };
        if round == 6 {
            return Err(End::Failed);
        }
        let (id, step) = batch.pop().ok_or(End::Failed)?;
        let (name, arguments) = step.spec();
        eprintln!("step {name}");
        let result = match step {
            Step::Read => {
                let lines = ws
                    .read_file(&mut gate, control, FILE, 1..=1)
                    .map_err(|_| End::Failed)?;
                let expected = if proof.writes == 0 { "helo" } else { "hello" };
                if lines != [(1, expected.to_owned())] || !exact(ws, &format!("{expected}\n")) {
                    return Err(End::Failed);
                }
                proof.reads += 1;
                format!("{expected}\n")
            }
            Step::Write if proof.reads > 0 && proof.writes == 0 && exact(ws, "helo\n") => {
                let editor = replace::Editor {
                    ws,
                    writable: &[FILE],
                };
                match editor.replace_text(
                    &mut gate,
                    control,
                    replace::Edit {
                        path: FILE,
                        old: "helo",
                        new: "hello",
                    },
                    ask,
                ) {
                    Ok(_) => proof.writes += 1,
                    Err(replace::Failure::Committed { stopped, .. }) => {
                        proof.writes += 1;
                        return Err(stopped.unwrap_or(End::Failed));
                    }
                    Err(replace::Failure::Input(super::Error::Stopped(end))) => return Err(end),
                    Err(_) => return Err(End::Failed),
                }
                "replaced".into()
            }
            Step::Count if proof.commands == 0 && proof.writes == 1 && exact(ws, "hello\n") => {
                let mut report = command::run_command(
                    ws,
                    &mut gate,
                    control,
                    command::Request {
                        program: WC,
                        args: &["-c"],
                        stdin_file: Some(FILE),
                    },
                    ask,
                )
                .map_err(|e| match e {
                    command::Failure::Stopped(end) => end,
                    _ => End::Failed,
                })?;
                proof.commands += 1;
                if simulate_failure && proof.commands == 1 {
                    report.simulate_nonzero();
                }
                proof.counted = report.verified_stdout(b"6\n");
                if proof.counted {
                    "6".into()
                } else {
                    "command failed".into()
                }
            }
            _ => return Err(End::ToolRejected),
        };
        // 只发送已核对的合成结果，不回送任意文件、模型文本或进程输出。
        gate.perform(
            control,
            Action::Send {
                endpoint: &endpoint.base,
                source: name,
                delta: &result,
                resend: &approved.join(", "),
            },
            ask,
            |_| Ok(()),
        )?;
        approved.push(result.clone());
        messages.push(
            json!({"role":"assistant","content":null,"tool_calls":[{"type":"function","id":id,
            "function":{"name":name,"arguments":arguments.to_string()}}]}),
        );
        messages.push(json!({"role":"tool","tool_call_id":id,"content":result}));
    }
    Err(End::Failed)
}

static CANCEL: AtomicBool = AtomicBool::new(false);
extern "C" fn interrupt(_: i32) {
    CANCEL.store(true, Ordering::Relaxed)
}

#[test]
#[ignore = "仅由隔离的 PTY 验收脚本启动"]
fn driver() {
    if std::env::var_os("RUSH_B6_DRIVER").is_none() {
        return;
    }
    use nix::sys::signal::{self, SigHandler, Signal};
    // SAFETY: 独立测试进程，信号处理器只设置无锁原子标志。
    unsafe {
        signal::signal(Signal::SIGINT, SigHandler::Handler(interrupt)).unwrap();
    }
    let config: Value = serde_json::from_reader(io::stdin().lock()).expect("fixture config");
    let endpoint: wire::Endpoint =
        serde_json::from_value(config["endpoint"].clone()).expect("fixture endpoint");
    let temp = Temp::new();
    let file = temp.0.join(FILE);
    fs::write(&file, "helo\n").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    println!("root {}", temp.0.display());
    let ws = temp.workspace(&[FILE]);
    let ctl = Control {
        budget: Default::default(),
        now: &Instant::now,
        cancelled: &|| CANCEL.load(Ordering::Relaxed),
        deadline: Some(Instant::now() + Duration::from_secs(180)),
    };
    let mut proof = Evidence::default();
    let result = run(&ws, &endpoint, &ctl, &mut proof, config["fail"] == true);
    assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 1);
    assert!(
        std::fs::read_to_string("/proc/thread-self/children")
            .unwrap()
            .is_empty()
    );
    let state = match fs::read(file).unwrap().as_slice() {
        b"helo\n" => "initial",
        b"hello\n" => "edited",
        b"hullo\n" => "user",
        _ => "unknown",
    };
    println!(
        "result {:?} {} {} {} {} {state}",
        result, proof.requests, proof.reads, proof.writes, proof.commands
    );
}

#[test]
fn mock_endpoint() {
    let status = Command::new("/usr/bin/python3")
        .args(["-I", "-c", include_str!("../../../tests/agent_b6.py")])
        .arg(std::env::current_exe().unwrap())
        .status()
        .unwrap();
    assert!(status.success());
}
