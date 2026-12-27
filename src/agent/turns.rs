//! B1 的模型无关协议实验。输入是有界的规范化事件，不接收 HTTP 原始帧。
#[cfg(test)]
use super::approval::{Action, Gate};
use super::{Control, End};
#[cfg(test)]
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};

pub(super) const CALLS: usize = 6;

pub(super) enum Delta<'a> {
    Text(&'a str),
    Start(usize, &'a str, &'a str),
    Arguments(usize, &'a str),
    Stop,
    Tools,
    Done,
}

#[cfg(test)]
#[derive(Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
struct Echo {
    text: String,
}

#[cfg(test)]
#[derive(Debug, PartialEq)]
struct Exchange {
    id: String,
    arguments: Echo,
    result: String,
}

pub(super) enum Turn<T> {
    Answer(String),
    Calls(Vec<(String, T)>),
}

fn check(control: &Control<'_>) -> Result<(), End> {
    control.stopped().map_or(Ok(()), Err)
}

pub(super) fn decode<'a, T>(
    mut stream: impl Iterator<Item = Delta<'a>>,
    seen: &mut HashSet<String>,
    remaining: usize,
    control: &Control<'_>,
    parse: impl Fn(&str, &str) -> Result<T, End>,
) -> Result<Turn<T>, End> {
    let mut answer = String::new();
    let mut calls = BTreeMap::new();
    let mut finished = false;
    loop {
        check(control)?;
        let event = stream.next().ok_or(End::Incomplete)?;
        check(control)?;
        match event {
            Delta::Done if finished => break,
            _ if finished => return Err(End::Failed),
            Delta::Text(text) => answer.push_str(text),
            Delta::Start(index, id, name) => {
                if index >= remaining
                    || id.trim().is_empty()
                    || !seen.insert(id.to_owned())
                    || calls
                        .insert(index, (id.to_owned(), name, String::new()))
                        .is_some()
                {
                    return Err(End::Failed);
                }
            }
            Delta::Arguments(index, fragment) => {
                calls
                    .get_mut(&index)
                    .ok_or(End::Failed)?
                    .2
                    .push_str(fragment);
            }
            Delta::Stop if calls.is_empty() => finished = true,
            Delta::Tools if !calls.is_empty() => finished = true,
            _ => return Err(End::Failed),
        }
    }
    if calls.is_empty() {
        return Ok(Turn::Answer(answer));
    }
    let mut batch = Vec::new();
    for (expected, (index, (id, name, raw))) in calls.into_iter().enumerate() {
        if expected != index || !raw.trim_start().starts_with('{') {
            return Err(End::Failed);
        }
        let args = parse(name, &raw)?;
        batch.push((id, args));
    }
    Ok(Turn::Calls(batch))
}

#[cfg(test)]
fn run<'a, I: Iterator<Item = Delta<'a>>>(
    control: &Control<'_>,
    requests: usize,
    mut tools: usize,
    mut request: impl FnMut(&[Vec<Exchange>]) -> I,
    mut approve: impl FnMut(usize, &str) -> bool,
    mut execute: impl FnMut(&Echo) -> Result<String, End>,
) -> Result<String, End> {
    let mut gate = Gate::default();
    let mut history = Vec::new();
    let mut seen = HashSet::new();
    for round in 0..requests {
        check(control)?;
        let turn = decode(request(&history), &mut seen, tools, control, |name, raw| {
            if name != "echo" {
                return Err(End::Failed);
            }
            serde_json::from_str::<Echo>(raw).map_err(|_| End::Failed)
        })?;
        check(control)?;
        match turn {
            Turn::Answer(text) => return Ok(text),
            Turn::Calls(batch) => {
                // 无法再请求最终答复时，不启动新动作。
                if round + 1 == requests {
                    return Err(End::Failed);
                }
                let mut results = Vec::new();
                for (id, arguments) in batch {
                    check(control)?;
                    let result =
                        gate.perform(control, Action::Echo(&arguments.text), &mut approve, |_| {
                            tools -= 1;
                            execute(&arguments)
                        })?;
                    results.push(Exchange {
                        id,
                        arguments,
                        result,
                    });
                }
                history.push(results);
            }
        }
    }
    Err(End::Failed)
}

#[cfg(test)]
use Delta::*;
#[cfg(test)]
use std::{cell::Cell, time::Instant};

#[cfg(test)]
const ARG: &str = r#"{"text":"x"}"#;

#[cfg(test)]
fn control() -> Control<'static> {
    Control {
        budget: Default::default(),
        now: &Instant::now,
        cancelled: &|| false,
        deadline: None,
    }
}

#[test]
fn validates_whole_batch_before_approval() {
    for tail in [
        vec![Tools],
        vec![Start(1, "b", "echo"), Arguments(1, r#"["x"]"#), Tools, Done],
        vec![Stop, Done],
        vec![Done],
        vec![Tools, Text("late"), Done],
        vec![Start(1, "a", "echo"), Arguments(1, ARG), Tools, Done],
        vec![Start(0, "b", "echo"), Arguments(0, ARG), Tools, Done],
        vec![Start(2, "b", "echo"), Arguments(2, ARG), Tools, Done],
        vec![Start(1, "b", "shell"), Arguments(1, ARG), Tools, Done],
        vec![
            Start(1, "b", "echo"),
            Arguments(1, r#"{"text":"x","text":"y"}"#),
            Tools,
            Done,
        ],
        vec![
            Start(1, "b", "echo"),
            Arguments(1, r#"{"text":"x","ok":true}"#),
            Tools,
            Done,
        ],
        vec![Start(1, "b", "echo"), Arguments(1, "{"), Tools, Done],
    ] {
        let mut events = Some(
            vec![Start(0, "a", "echo"), Arguments(0, ARG)]
                .into_iter()
                .chain(tail),
        );
        assert!(
            run(
                &control(),
                2,
                3,
                |_| events.take().unwrap(),
                |_, _| panic!("approval"),
                |_| panic!("execution")
            )
            .is_err()
        );
    }
}

#[test]
fn pairs_results_by_index_and_only_returns_final_text() {
    let mut approvals = Vec::new();
    let answer = run(
        &control(),
        2,
        2,
        |history| {
            if history.is_empty() {
                vec![
                    Text("private"),
                    Start(1, "b", "echo"),
                    Arguments(1, "{\"text\":"),
                    Start(0, "a", "echo"),
                    Arguments(0, ARG),
                    Arguments(1, "\"y\"}"),
                    Tools,
                    Done,
                ]
            } else {
                assert_eq!(history.len(), 1);
                assert_eq!(
                    history[0]
                        .iter()
                        .map(|e| (e.id.as_str(), e.result.as_str()))
                        .collect::<Vec<_>>(),
                    [("a", "x"), ("b", "y")]
                );
                vec![Text("fi"), Text("nal"), Stop, Done]
            }
            .into_iter()
        },
        |number, preview| {
            approvals.push((number, preview.to_owned()));
            true
        },
        |args| Ok(args.text.clone()),
    );
    assert_eq!(answer, Ok("final".into()));
    assert_eq!(
        approvals,
        [(1, r#"echo "x""#.into()), (2, r#"echo "y""#.into())]
    );
}

#[test]
fn replay_denial_and_limits_stop_the_loop() {
    for (id, requests, tools, expected, counts) in [
        ("a", 3, 2, End::Failed, (2, 1, 1)),
        ("b", 3, 2, End::ToolRejected, (2, 2, 1)),
        ("b", 3, 1, End::Failed, (2, 1, 1)),
        ("b", 1, 2, End::Failed, (1, 0, 0)),
        ("b", 0, 2, End::Failed, (0, 0, 0)),
    ] {
        let (mut sent, mut asked, mut ran) = (0, 0, 0);
        let result = run(
            &control(),
            requests,
            tools,
            |_| {
                sent += 1;
                [
                    Start(0, if sent == 1 { "a" } else { id }, "echo"),
                    Arguments(0, ARG),
                    Tools,
                    Done,
                ]
                .into_iter()
            },
            |_, _| {
                asked += 1;
                asked == 1
            },
            |_| {
                ran += 1;
                Ok(String::new())
            },
        );
        assert_eq!(result, Err(expected));
        assert_eq!((sent, asked, ran), counts);
    }
}

#[test]
fn late_approval_cannot_authorize_execution() {
    let cancelled = Cell::new(false);
    let control = Control {
        cancelled: &|| cancelled.get(),
        ..control()
    };
    assert_eq!(
        run(
            &control,
            2,
            1,
            |_| [Start(0, "a", "echo"), Arguments(0, ARG), Tools, Done].into_iter(),
            |_, _| {
                cancelled.set(true);
                true
            },
            |_| panic!("execution")
        ),
        Err(End::Cancelled)
    );
}
