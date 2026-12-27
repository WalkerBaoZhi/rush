use super::*;
use crate::agent::{REASONED, STREAMED, TOOL_LOOP, UNSUPPORTED};

use crate::{
    agent::{
        selection::{self, Target},
        settings::Ui,
    },
    editor::menu,
};
use std::collections::HashMap;

#[derive(Clone, Copy, Default)]
enum State {
    #[default]
    Unknown,
    Verified,
    Unsupported,
}

#[derive(Default)]
pub(super) struct Records {
    recent: Vec<Target>,
    evidence: HashMap<Target, [State; 6]>,
}

impl Records {
    fn touch(&mut self, t: Target) {
        self.recent.retain(|v| v != &t);
        self.recent.insert(0, t);
        self.recent.truncate(10);
    }
    fn summary(&self, t: &Target, ui: &Ui) -> String {
        let labels = if ui.en {
            [
                "chat",
                "stream",
                "tools",
                "multi_turn",
                "vision",
                "reasoning",
            ]
        } else {
            ["聊天", "流式", "工具", "多轮", "视觉", "推理"]
        };
        labels
            .into_iter()
            .zip(self.evidence.get(t).copied().unwrap_or_default())
            .map(|(name, state)| {
                format!(
                    "{name} {}",
                    match state {
                        State::Verified => ui.tr("已验证", "verified"),
                        State::Unsupported => ui.tr("不支持", "unsupported"),
                        State::Unknown => ui.tr("未知", "unknown"),
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("  ")
    }
}
fn line(text: &str) {
    println!("{}", menu::clip(text, crate::editor::dimensions().0));
}
impl Session {
    pub(crate) fn prune(&mut self, forget: Option<&str>) {
        let valid = selection::valid_targets();
        let keep = |t: &Target| Some(t.instance.as_str()) != forget && valid(t);
        self.records.recent.retain(keep);
        self.records.evidence.retain(|t, _| keep(t));
    }
    pub(crate) fn last_listed(&self, instance: &str, ids: &[String]) -> Option<(String, String)> {
        self.records
            .recent
            .iter()
            .find(|t| t.instance == instance && ids.contains(&t.model))
            .map(|t| (t.instance.clone(), t.model.clone()))
    }
    pub(crate) fn remember(&mut self) {
        self.remember_view(self.selection.clone());
    }
    pub(crate) fn remember_view(&mut self, view: Option<View>) {
        self.prune(None);
        if let Some(t) = selection::target(view.as_ref()) {
            self.records.touch(t)
        }
    }
    pub(crate) fn capabilities(&self) {
        let ui = Ui::load();
        let Some(t) = selection::target(self.selection.as_ref().filter(|v| v.fresh())) else {
            line(ui.tr("请运行 @@onboard 初始化", "Run @@onboard to configure"));
            return;
        };
        line(&format!("{} / {}", t.instance, t.model));
        for field in self.records.summary(&t, &ui).split("  ") {
            line(field)
        }
        line(ui.tr(
            "列表可见不代表工具可用",
            "Listing a model does not guarantee tool support",
        ));
    }
    pub(crate) fn recent(&mut self, enhanced: bool) -> io::Result<u8> {
        let ui = Ui::load();
        if self.records.recent.is_empty() {
            line(ui.tr("暂无最近使用记录", "No recent models"));
            return Ok(0);
        }
        let view = self.selection.clone().unwrap_or_else(View::current);
        let current = selection::target(Some(&view));
        let rows: Vec<_> = self
            .records
            .recent
            .iter()
            .map(|t| {
                let mark = if Some(t) == current.as_ref() {
                    ui.tr("当前", "current")
                } else {
                    ""
                };
                (
                    format!("{mark} {} / {}", t.instance, t.model),
                    self.records.summary(t, &ui),
                )
            })
            .collect();
        let title = ui.tr(
            "最近使用 · 列表可见不代表工具可用",
            "Recent · Listing a model does not guarantee tool support",
        );
        if !enhanced {
            line(title);
            for (name, summary) in rows {
                line(&name);
                for field in summary.split("  ") {
                    line(field)
                }
            }
            return Ok(0);
        }
        let items: Vec<_> = rows.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let mut editing = crate::editor::Editing::begin()?;
        let choice = menu::select(
            &mut std::fs::File::open("/dev/tty")?,
            &mut io::stderr().lock(),
            title,
            &items,
            false,
            true,
            &mut self.jobs,
        )?;
        editing.finish()?;
        let index = match choice {
            menu::Choice::Item(i) => i,
            menu::Choice::Interrupt => return Ok(130),
            _ => return Ok(0),
        };
        let t = self
            .records
            .recent
            .get(index)
            .ok_or_else(|| io::Error::other(RETRY))?;
        if !view.fresh() || !selection::valid_targets()(t) {
            return Err(io::Error::other(RETRY));
        }
        if current.as_ref() == Some(t) {
            return Ok(0);
        }
        let plan = Switch::new(Some((t.instance.clone(), t.model.clone())), Some(&view))
            .map_err(io::Error::other)?
            .persist();
        self.verify_model(&plan)?;
        if self.status != 0 {
            return Ok(self.status);
        }
        if let Err(e) = self.apply_switch(plan) {
            if self.status == 130 {
                return Ok(130);
            }
            return Err(e);
        }
        Ok(0)
    }
    pub(super) fn recent_ids(&self, view: &View) -> Vec<String> {
        let Some(t) = selection::target(Some(view)) else {
            return vec![];
        };
        self.records
            .recent
            .iter()
            .filter(|v| v.instance == t.instance && v.identity == t.identity)
            .map(|v| v.model.clone())
            .collect()
    }
}

// 每个前台作业独占一对 CLOEXEC 套接字，父进程将通道绑定到 fork 前的选择快照。
pub(super) struct Report {
    view: View,
    reader: std::os::unix::net::UnixDatagram,
    writer: std::os::unix::net::UnixDatagram,
    doctor: bool,
}
impl Report {
    pub(super) fn new(view: View, doctor: bool) -> io::Result<Self> {
        let (reader, writer) = std::os::unix::net::UnixDatagram::pair()?;
        reader.set_nonblocking(true)?;
        Ok(Self {
            view,
            reader,
            writer,
            doctor,
        })
    }
    pub(super) fn send(&self) {
        let bits = crate::agent::OBSERVED.get();
        let _ = self.writer.send(&[bits]);
    }
    pub(super) fn receive(self, session: &mut Session) {
        let mut data = [0; 2];
        if self.reader.recv(&mut data).ok() != Some(1) {
            return;
        }
        let Some(t) = selection::target(Some(&self.view)) else {
            return;
        };
        let bits = data[0];
        let valid = if self.doctor {
            bits == STREAMED
        } else {
            matches!(bits & !REASONED, 0 | TOOL_LOOP)
        };
        if session.status == 0 && valid {
            let states = session.records.evidence.entry(t.clone()).or_default();
            for (i, state) in states.iter_mut().enumerate() {
                if (bits | STREAMED) & (1 << i) != 0 {
                    *state = State::Verified
                }
            }
            session.records.touch(t)
        } else if session.status == 1 && (UNSUPPORTED..UNSUPPORTED + 6).contains(&bits) {
            session.records.evidence.entry(t).or_default()[usize::from(bits - UNSUPPORTED)] =
                State::Unsupported;
        }
    }
}
