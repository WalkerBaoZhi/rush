use super::*;
use std::cell::Cell;
use std::ffi::OsString;
use std::time::Duration;

#[derive(Default)]
struct FakeProvider {
    requests: Vec<String>,
    events: Vec<io::Result<Event>>,
    pulled: usize,
    fail_open: bool,
}

impl Provider for FakeProvider {
    fn stream(
        &mut self,
        task: &str,
    ) -> io::Result<Box<dyn Iterator<Item = io::Result<Event>> + '_>> {
        self.requests.push(task.to_owned());
        if self.fail_open {
            return Err(io::Error::other("private endpoint"));
        }
        Ok(Box::new(
            self.events.drain(..).inspect(|_| self.pulled += 1),
        ))
    }
}

#[test]
fn doctor_requires_complete_text_stream_without_retry() {
    for (events, accepted) in [
        (vec![Event::Text("OK".into()), Event::Done], true),
        (vec![Event::Text("OK".into())], false),
        (vec![Event::ToolCall, Event::Done], false),
        (vec![Event::Text("\u{202e}".into()), Event::Done], false),
    ] {
        let mut provider = FakeProvider {
            events: events.into_iter().map(Ok).collect(),
            ..Default::default()
        };
        assert_eq!(config::doctor::probe(&mut provider).is_ok(), accepted);
        assert_eq!(provider.requests, ["Reply OK."]);
    }
}

fn control() -> Control<'static> {
    Control {
        budget: Default::default(),
        cancelled: &|| false,
        now: &Instant::now,
        deadline: None,
    }
}

#[derive(Default)]
struct Output<'a> {
    bytes: Vec<u8>,
    flushed: Vec<usize>,
    cancel_on_flush: Option<&'a Cell<bool>>,
}

impl Write for Output<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushed.push(self.bytes.len());
        if let Some(cancel) = &self.cancel_on_flush {
            cancel.set(true);
        }
        Ok(())
    }
}

#[test]
fn only_explicit_valid_tasks_open_a_stream() {
    let mut fake = FakeProvider {
        events: vec![
            Ok(Event::Text("首".into())),
            Ok(Event::Text("段".into())),
            Ok(Event::Done),
        ],
        ..Default::default()
    };
    let mut output = Output::default();
    let mut errors = Vec::new();
    let mut starts = 0;
    let task = "  检查 $HOME | probe  ";
    for (args, status, calls) in [
        (&["/bin/sleep", "0"][..], 0, 0),
        (&["--", "/bin/sleep", "0"], 0, 0),
        (&["-c", "exit 7"], 7, 0),
        (&["-a", "   "], 2, 0),
        (&["-a", task, "extra"], 2, 0),
        (&["-a", task], 0, 1),
    ] {
        let argv: Vec<_> = args.iter().map(OsString::from).collect();
        let result = crate::run(&argv, |text, _| {
            starts += 1;
            Ok(execute(text, &mut fake, &control(), &mut output)?.report(Ok(&mut errors)))
        });
        assert_eq!(result.unwrap(), status);
        assert_eq!(starts, calls);
        assert_eq!(fake.requests.len(), calls);
    }
    assert_eq!(fake.requests, [task]);
    assert_eq!(output.bytes, "首段".as_bytes());
    assert_eq!(output.flushed, [3, 6]);
    assert!(errors.is_empty());
}

#[test]
fn broken_output_stops_the_stream() {
    let mut fake = FakeProvider {
        events: vec![Ok(Event::Text("first".into())), Ok(Event::Done)],
        ..Default::default()
    };
    let error = execute("task", &mut fake, &control(), &mut [][..]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WriteZero);
    assert_eq!(fake.pulled, 1);
}

#[test]
fn cancellation_after_flush_stops_before_the_next_event() {
    let mut fake = FakeProvider {
        events: vec![
            Ok(Event::Text("a".into())),
            Ok(Event::Text("b".into())),
            Ok(Event::Done),
        ],
        ..Default::default()
    };
    let cancelled = Cell::new(false);
    let mut output = Output {
        cancel_on_flush: Some(&cancelled),
        ..Default::default()
    };
    let control = Control {
        cancelled: &|| cancelled.get(),
        ..control()
    };
    let end = execute("task", &mut fake, &control, &mut output).unwrap();
    assert_eq!(end, End::Cancelled);
    assert_eq!(end.report(Ok(io::sink())), 130);
    assert_eq!(output.bytes, b"a");
    assert_eq!(fake.pulled, 1);
    assert_eq!(fake.requests.len(), 1);
}

#[test]
fn timeout_or_prior_cancellation_never_opens_a_stream() {
    let mut fake = FakeProvider::default();
    let now = Instant::now();
    let mut control = Control {
        now: &|| now,
        deadline: Some(now),
        ..control()
    };
    let end = execute("task", &mut fake, &control, io::sink()).unwrap();
    assert_eq!(end, End::TimedOut);
    assert_eq!(end.report(Ok(io::sink())), 124);
    control.cancelled = &|| true;
    assert_eq!(
        execute("task", &mut fake, &control, io::sink()).unwrap(),
        End::Cancelled
    );
    assert!(fake.requests.is_empty());
}

#[test]
fn deadline_during_read_discards_late_text() {
    let mut fake = FakeProvider {
        events: vec![Ok(Event::Text("late".into())), Ok(Event::Done)],
        ..Default::default()
    };
    let start = Instant::now();
    let deadline = start + Duration::from_secs(1);
    let times = Cell::new([start, start, deadline].into_iter());
    let control = Control {
        now: &|| {
            let mut values = times.take();
            let now = values.next().unwrap_or(deadline);
            times.set(values);
            now
        },
        deadline: Some(deadline),
        ..control()
    };
    let mut output = Vec::new();
    assert_eq!(
        execute("task", &mut fake, &control, &mut output).unwrap(),
        End::TimedOut
    );
    assert!(output.is_empty());
    assert_eq!(fake.pulled, 1);
}

#[test]
fn stream_failures_and_tools_cannot_turn_into_success() {
    for (tail, expected) in [
        (vec![], End::Incomplete),
        (
            vec![Err(io::Error::other("private endpoint")), Ok(Event::Done)],
            End::Failed,
        ),
        (
            vec![Ok(Event::ToolCall), Ok(Event::Done)],
            End::ToolRejected,
        ),
    ] {
        let mut fake = FakeProvider {
            events: vec![Ok(Event::Text("partial".into()))],
            ..Default::default()
        };
        fake.events.extend(tail);
        let mut output = Vec::new();
        let end = execute("task", &mut fake, &control(), &mut output).unwrap();
        assert_eq!(end, expected);
        assert_eq!(output, b"partial");
        assert!(fake.pulled <= 2);
        let mut errors = Vec::new();
        assert_eq!(end.report(Ok(&mut errors)), 1);
        assert!(!errors.is_empty());
        assert!(!String::from_utf8_lossy(&errors).contains("private"));
    }
}

#[test]
fn opening_failure_does_not_echo_provider_diagnostics_or_retry() {
    let mut fake = FakeProvider {
        fail_open: true,
        ..Default::default()
    };
    let end = execute("task", &mut fake, &control(), io::sink()).unwrap();
    assert_eq!(end, End::Failed);
    let mut errors = Vec::new();
    assert_eq!(end.report(Ok(&mut errors)), 1);
    assert!(!String::from_utf8_lossy(&errors).contains("private"));
    assert_eq!(fake.requests.len(), 1);
}

#[test]
fn untrusted_text_cannot_send_terminal_commands() {
    let mut fake = FakeProvider {
        events: vec![Ok(Event::Text("\x1b[2J\r\n\t".into())), Ok(Event::Done)],
        ..Default::default()
    };
    let mut output = Vec::new();
    assert_eq!(
        execute("task", &mut fake, &control(), &mut output).unwrap(),
        End::Complete
    );
    assert_eq!(output, b"\\u{1b}[2J\\r\n\t");
}

fn loopback(url: &str) -> config::Config {
    config::Config {
        permissions: Default::default(),
        model: "fixture".into(),
        base_url: url.parse().unwrap(),
        api_key: None,
    }
}

#[test]
fn buffered_credential_prefix_precedes_one_done_then_terminates() {
    let runtime = runtime().unwrap();
    let mut config = loopback("http://127.0.0.1");
    let key = String::from("fixture-key");
    config.api_key = Some(key);
    let mut chat =
        chat::Chat::new(&runtime, config, reqwest::Client::builder(), &chat::LIMITS).unwrap();
    let body = concat!(
        r#"data: {"choices":[{"index":0,"delta":{"content":"fix"},"finish_reason":"stop"}]}"#,
        "\n\ndata: [DONE]\n\n",
    );
    let mut events = chat.events(http::Response::new(body).into());
    assert!(matches!(events.next(), Some(Ok(Event::Text(text))) if text == "fix"));
    assert!(matches!(events.next(), Some(Ok(Event::Done))));
    assert!(events.next().is_none());
    assert!(events.next().is_none());
}

#[test]
fn tls_requires_a_trusted_certificate() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    let mut fixture = Command::new("/usr/bin/timeout")
        .args(["20s", "/usr/bin/python3", "-I", "tests/agent_tls.py"])
        .env_clear()
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(fixture.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let (port, path) = line.trim().split_once(' ').unwrap();
    let url = format!("https://127.0.0.1:{port}");
    let ca = reqwest::Certificate::from_pem(&std::fs::read(path).unwrap()).unwrap();
    let request = |builder| {
        let runtime = runtime().unwrap();
        let mut chat = chat::Chat::new(&runtime, loopback(&url), builder, &chat::LIMITS).unwrap();
        let mut out = Vec::new();
        let end = execute("task", &mut chat, &control(), &mut out).unwrap();
        (end, out)
    };
    assert_eq!(request(reqwest::Client::builder()), (End::Failed, vec![]));
    let result = request(reqwest::Client::builder().add_root_certificate(ca));
    assert!(fixture.wait().unwrap().success());
    assert_eq!(result, (End::Complete, b"ok".to_vec()));
}

#[test]
fn stalled_handshake_headers_and_total_time_are_bounded() {
    let short = Duration::from_millis(120);
    let long = Duration::from_secs(3);
    for (scheme, connect, idle, total) in [
        ("https", short, long, long),
        ("http", long, short, long),
        ("http", long, long, short),
    ] {
        // TCP 可连接，但没有服务线程回复握手或响应头。
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("{scheme}://{}", listener.local_addr().unwrap());
        let limits = chat::Limits {
            connect,
            idle,
            total,
        };
        let runtime = runtime().unwrap();
        let mut chat = chat::Chat::new(
            &runtime,
            loopback(&url),
            reqwest::Client::builder(),
            &limits,
        )
        .unwrap();
        let start = Instant::now();
        let end = execute("task", &mut chat, &control(), io::sink()).unwrap();
        assert_eq!(end.report(Ok(io::sink())), 124);
        assert!(start.elapsed() < long);
    }
}

#[test]
fn full_pipe_deadline() {
    // 测试进程独立注入短时限，生产二进制不读测试开关。
    if let Ok(port) = std::env::var("RUSH_TEST_PIPE_PORT") {
        let port: u16 = port.parse().unwrap();
        let mut config = loopback(&format!("http://127.0.0.1:{port}/v1"));
        config.api_key = Some("fake-secret".into());
        let limits = chat::Limits {
            total: Duration::from_secs(1),
            ..chat::LIMITS
        };
        std::process::exit(
            run_task(
                "deadline",
                config,
                Budget {
                    network: limits,
                    ..Default::default()
                },
                None,
                None,
            )
            .unwrap()
            .into(),
        );
    }
    let status = std::process::Command::new("/usr/bin/timeout")
        .args(["12s", "/usr/bin/python3", "-I", "tests/agent_http.py"])
        .arg(std::env::current_exe().unwrap())
        .arg("deadline")
        .env_clear()
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn closed_diagnostic_writer_keeps_task_status() {
    for (end, code) in [
        (End::Cancelled, 130),
        (End::TimedOut, 124),
        (End::Failed, 1),
    ] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        assert_eq!(end.report(Ok(writer)), code);
    }
}

#[test]
fn task_budget_charges_before_work_and_prioritizes_cancel() {
    let start = Instant::now();
    let now = Cell::new(start);
    let cancel = Cell::new(false);
    let ctl = Control {
        now: &|| now.get(),
        cancelled: &|| cancel.get(),
        deadline: Some(start + Duration::from_millis(5)),
        budget: Budget {
            approval: Duration::from_millis(10),
            ..Default::default()
        },
    };
    for counter in [&ctl.budget.requests, &ctl.budget.tools] {
        counter.set(1);
        assert_eq!(ctl.charge(counter), Ok(()));
        assert_eq!(ctl.stopped(), None);
        assert_eq!(ctl.charge(counter), Err(End::OverBudget));
        assert_eq!(counter.get(), 0);
    }
    now.set(start + Duration::from_millis(5));
    assert!(ctl.approval_expired(now.get().duration_since(start)));
    assert_eq!(ctl.stopped(), Some(End::TimedOut));
    cancel.set(true);
    assert_eq!(ctl.charge(&ctl.budget.tools), Err(End::Cancelled));
}

#[test]
fn epipe_stops_before_next_event() {
    let (reader, writer) = nix::unistd::pipe().unwrap();
    drop(reader);
    let mut fake = FakeProvider {
        events: vec![Ok(Event::Text("first".into())), Ok(Event::ToolCall)],
        ..Default::default()
    };
    let end = execute("task", &mut fake, &control(), std::fs::File::from(writer)).unwrap();
    assert_eq!(end, End::OutputClosed);
    assert_eq!(fake.pulled, 1);
}
