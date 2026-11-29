//! 在岛上处理共享 Codex 会话的待办请求。审批和答案始终由宿主界面提交。
use crate::paint::{Card, H};
use crate::sdk_spike::codex_live::{
    Client, ConnectionStatus, PendingRequest, Question, Reply, RequestKind,
};
use crate::theme::{self, W};
use eframe::egui::{self, Align, Id, RichText, ScrollArea, Ui, UiBuilder};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const SAMPLE_ID: &str = "example.codex-tasks";
pub(crate) const PAGE_HEIGHT: f32 = 304.0;

#[derive(Default)]
pub(crate) struct Panel {
    pub(crate) opened: bool,
    selected: Option<u64>,
    answers: BTreeMap<String, String>,
    other: BTreeSet<String>,
}

#[derive(Default)]
pub(crate) struct Interaction {
    pub(crate) focused: bool,
    pub(crate) request_focus: bool,
    pub(crate) scroll_area: Option<egui::Rect>,
}

impl Panel {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn heading(&mut self, c: &Card<'_>, pending: usize) {
        let Some(control) = c.edge_control(289.0, 5.0, 58.0, 24.0) else {
            return;
        };
        let label = if self.opened {
            "返回任务".into()
        } else if pending == 0 {
            "待处理".into()
        } else {
            format!("待处理 {pending}")
        };
        let button = control
            .hit(289.0, 5.0, 58.0, 24.0, "codex-live-heading")
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        control.fill(
            289.0,
            6.0,
            58.0,
            22.0,
            6.0,
            if button.hovered() {
                theme::BTN_HOVER
            } else {
                theme::BTN
            },
        );
        control.centered_text(
            318.0,
            17.0,
            &label,
            theme::size::SMALL,
            W::Semibold,
            theme::WHITE,
            H::Center,
        );
        if button.clicked() {
            if self.opened {
                self.reset();
            } else {
                self.opened = true;
            }
        }
    }

    pub(crate) fn draw(&mut self, c: &Card<'_>, client: &mut Client, visible: bool) -> Interaction {
        let mut interaction = Interaction::default();
        if !visible {
            return interaction;
        }
        let current = client.pending();
        if self
            .selected
            .is_none_or(|id| !current.iter().any(|request| request.id == id))
        {
            self.select(current.first().map(|request| request.id));
        }
        let area = c.rect(40.0, 41.0, 340.0, 236.0);
        let clip = area.intersect(c.painter.clip_rect());
        if !clip.is_positive() {
            return interaction;
        }
        interaction.scroll_area = Some(clip);
        c.fill(36.0, 36.0, 348.0, 246.0, 9.0, theme::CARD);
        let mut ui = Ui::new(
            c.ui.ctx().clone(),
            Id::new("codex-live-panel"),
            UiBuilder::new()
                .max_rect(area)
                .layer_id(c.painter.layer_id())
                .style(c.ui.style().clone()),
        );
        ui.set_clip_rect(clip);
        let mut reply = None;
        ui.add_enabled_ui(c.live, |ui| {
            if current.is_empty() {
                let status = match client.status() {
                    ConnectionStatus::Disabled => "共享连接未开启",
                    ConnectionStatus::Connecting => "正在连接 Codex",
                    ConnectionStatus::Connected => "暂无待处理请求",
                    ConnectionStatus::Unavailable => "共享连接不可用",
                };
                ui.label(title(status));
                return;
            }
            let index = current
                .iter()
                .position(|request| self.selected == Some(request.id))
                .unwrap_or(0);
            ui.horizontal(|ui| {
                ui.label(title(&current[index].title));
                if current.len() == 1 {
                    return;
                }
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(index + 1 < current.len(), egui::Button::new("下一条"))
                        .clicked()
                    {
                        self.select(Some(current[index + 1].id));
                    }
                    if ui
                        .add_enabled(index != 0, egui::Button::new("上一条"))
                        .clicked()
                    {
                        self.select(Some(current[index - 1].id));
                    }
                    ui.label(format!("{} / {}", index + 1, current.len()));
                });
            });
            let request = current
                .iter()
                .find(|request| Some(request.id) == self.selected)
                .unwrap();
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(request_scope(request))
                        .small()
                        .color(theme::GRAY),
                );
                if ui.small_button("回到会话").clicked() {
                    let _ = crate::sdk_spike::codex_tasks::open_thread(&request.thread_id);
                }
            });
            let requested = request.id;
            let body_size = (area.bottom() - ui.cursor().top()).max(48.0) - 38.0;
            ScrollArea::vertical()
                .id_salt(("codex-live-body", requested))
                .max_height(body_size)
                .auto_shrink([false, false])
                .show(ui, |ui| match &request.kind {
                    RequestKind::Approval { details, .. } => {
                        ui.add(egui::Label::new(RichText::new(details).color(theme::WHITE)).wrap());
                    }
                    RequestKind::Questions(questions) => {
                        for (index, question) in questions.iter().enumerate() {
                            if index != 0 {
                                ui.separator();
                            }
                            self.question(
                                ui,
                                question,
                                requested,
                                !request.submitting && request.error.is_none(),
                                &mut interaction,
                            );
                        }
                    }
                });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if let Some(error) = &request.error {
                    ui.label(RichText::new(error).color(theme::RED_TOP));
                    return;
                }
                if request.submitting {
                    ui.label("等待 Codex 确认");
                    return;
                }
                reply = match &request.kind {
                    RequestKind::Approval {
                        can_approve,
                        can_deny,
                        ..
                    } => approval_buttons(ui, *can_approve, *can_deny),
                    RequestKind::Questions(questions) => {
                        let answers = self.collect(questions);
                        if ui
                            .add_enabled(answers.is_some(), egui::Button::new("发送答案"))
                            .clicked()
                        {
                            answers.map(Reply::Answers)
                        } else {
                            None
                        }
                    }
                }
                .map(|reply| (requested, reply));
            });
        });
        if let Some((id, reply)) = reply {
            client.submit(id, reply);
        }
        interaction
    }

    fn select(&mut self, id: Option<u64>) {
        self.selected = id;
        self.answers.clear();
        self.other.clear();
    }

    fn collect(&self, questions: &[Question]) -> Option<BTreeMap<String, String>> {
        questions
            .iter()
            .map(|question| {
                let answer = self.answers.get(&question.id)?.trim();
                (!answer.is_empty() && answer.len() <= 4096)
                    .then(|| (question.id.clone(), answer.to_owned()))
            })
            .collect()
    }

    fn question(
        &mut self,
        ui: &mut Ui,
        question: &Question,
        request: u64,
        enabled: bool,
        interaction: &mut Interaction,
    ) {
        ui.add_enabled_ui(enabled, |ui| {
            ui.label(title(&question.title));
            ui.add(egui::Label::new(RichText::new(&question.prompt).color(theme::WHITE)).wrap());
            let answer = self.answers.entry(question.id.clone()).or_default();
            if question.options.is_empty() && question.free_form {
                self.other.insert(question.id.clone());
            }
            for option in &question.options {
                if ui
                    .selectable_label(
                        answer == option && !self.other.contains(&question.id),
                        option,
                    )
                    .clicked()
                {
                    answer.clone_from(option);
                    self.other.remove(&question.id);
                }
            }
            if question.free_form
                && !question.options.is_empty()
                && ui
                    .selectable_label(self.other.contains(&question.id), "自填答案")
                    .clicked()
                && self.other.insert(question.id.clone())
            {
                answer.clear();
            }
            if self.other.contains(&question.id) {
                let edit = ui.add(
                    egui::TextEdit::multiline(answer)
                        .id(Id::new(("codex-live-answer", request, &question.id)))
                        .hint_text("输入答案")
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .char_limit(1024),
                );
                interaction.focused |= edit.has_focus();
                interaction.request_focus |= edit.clicked() || edit.gained_focus();
            }
        });
    }
}

fn request_scope(request: &PendingRequest) -> String {
    let short = |id: &str| {
        id.chars()
            .rev()
            .take(8)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>()
    };
    let thread = short(&request.thread_id);
    match request.turn_id.as_deref() {
        Some(turn) => format!("会话 {thread} · 轮次 {}", short(turn)),
        None => format!("会话 {thread}"),
    }
}

fn title(text: &str) -> RichText {
    RichText::new(text)
        .font(theme::font(theme::size::BODY, W::Semibold))
        .color(theme::WHITE)
}

fn approval_buttons(ui: &mut Ui, can_approve: bool, can_deny: bool) -> Option<Reply> {
    if can_deny && ui.button("拒绝").clicked() {
        return Some(Reply::Deny);
    }
    if can_approve && ui.button("同意本次").clicked() {
        return Some(Reply::Approve);
    }
    if !can_approve {
        ui.label(
            RichText::new("请回原会话核对后同意")
                .small()
                .color(theme::GRAY),
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_live_panel_discards_answers_when_switching_requests() {
        let question = Question {
            id: "fixture".into(),
            title: "题目".into(),
            prompt: "选择一个选项".into(),
            options: vec!["蓝色".into()],
            free_form: false,
        };
        let mut panel = Panel::default();
        panel.select(Some(10));
        panel.answers.insert(question.id.clone(), "蓝色".into());
        assert_eq!(
            panel.collect(std::slice::from_ref(&question)).unwrap()[&question.id],
            "蓝色"
        );
        panel.select(Some(11));
        assert!(panel.collect(&[question]).is_none());
    }
}
