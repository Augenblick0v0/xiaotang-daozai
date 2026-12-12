//! AI notices share the island's surface, expiry clock and bounded alert queue.
use crate::{
    app::{App, Cmd, PW, TASK_PAGE},
    extras::{Alert, AlertSource},
    paint::{Card, H},
    task_meta::{display_title, TaskTarget},
    task_scan::{Source, Stage},
    theme::{self, W},
};
use eframe::egui;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TaskNotice {
    pub stage: Stage,
    target: TaskTarget,
    waiting_for: Option<TaskTarget>,
    count: usize,
    hidden: (bool, bool),
}

impl Alert {
    pub(crate) fn ai_task(&self) -> Option<&TaskNotice> {
        match &self.source {
            AlertSource::AiTask(n) => Some(n),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct TaskNotices {
    primed: [bool; 3],
    seen: HashMap<(String, String, bool), i64>,
    hovering: bool,
    last_update: f64,
    config_state: Option<String>,
    result: Option<String>,
}

impl App {
    pub(crate) fn task_notice_tick(&mut self, quiet: bool) {
        let enabled = self
            .settings
            .task_sources
            .map(|on| on && self.settings.visible_pages[TASK_PAGE]);
        let hide = (
            self.settings.task_hide_title,
            self.settings.task_hide_project,
        );
        let notify = self.settings.notifications && !quiet;
        let done = self.settings.task_notify_done;
        let wait = self.settings.task_notify_wait;
        let state = &mut self.task_notices;
        let previous = state.last_update;
        state.last_update = self.t;
        let hovered = std::mem::take(&mut state.hovering);
        if hovered {
            if let Some(a) = self.notice.as_mut().filter(|a| a.ai_task().is_some()) {
                a.at += (self.t - previous).clamp(0.0, 0.5);
            }
        }
        let extra = self.task.take_finished();
        let items = self.task.items();
        let keep = |a: &Alert| {
            a.ai_task().is_none_or(|n| {
                notify
                    && enabled[n.target.source.index()]
                    && n.hidden == hide
                    && if n.stage.needs_user() {
                        wait && items.iter().any(|t| {
                            t.stage.needs_user()
                                && Some(&TaskTarget::from(t)) == n.waiting_for.as_ref()
                        })
                    } else {
                        done
                    }
            })
        };
        self.alerts
            .retain(|a| keep(a) && (a.ai_task().is_none() || self.t - a.at < 30.0));
        if self.notice.as_ref().is_some_and(|a| !keep(a)) {
            self.notice = None;
        }
        if self.hud_notice.as_ref().is_some_and(|a| !keep(a)) {
            self.hud_notice = None;
        }
        for (primed, on) in state.primed.iter_mut().zip(enabled) {
            *primed &= on;
        }
        if !self.task.has_snapshot() {
            return;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let keep_ms = self.settings.task_keep_minutes as i64 * 60_000;
        state
            .seen
            .retain(|_, seen_at| now.saturating_sub(*seen_at) <= keep_ms);
        let mut fresh = Vec::new();
        for item in items.iter().chain(extra.iter()) {
            let source = item.source.index();
            let waiting = item.stage.needs_user();
            if !enabled[source]
                || (!waiting && !matches!(item.stage, Stage::Done | Stage::Failed))
                || (item.parent.is_some() && item.stage == Stage::Done)
            {
                continue;
            }
            let target = TaskTarget::from(item);
            let key = (target.id.clone(), target.turn.clone(), waiting);
            if state.seen.insert(key, now).is_some()
                || !state.primed[source]
                || !notify
                || (waiting && !wait)
                || (!waiting && !done)
                || (!waiting && now.saturating_sub(item.updated_ms) > 30_000)
            {
                continue;
            }
            let mut title = display_title(item, hide.0, hide.1);
            let mut destination = target;
            if let Some(parent) = &item.parent {
                if let Some(root) = items.iter().find(|p| {
                    p.source == item.source
                        && (p.id == *parent
                            || p.id.strip_prefix(&format!("{}:", p.source.key()))
                                == Some(parent.as_str()))
                }) {
                    destination = TaskTarget::from(root);
                    title = format!("{} · 子任务", display_title(root, hide.0, hide.1));
                }
            }
            let seconds = item.turn_ms.max(0) / 1000;
            let duration = if waiting {
                String::new()
            } else {
                format!(" · {}分{:02}秒", seconds / 60, seconds % 60)
            };
            fresh.push(Alert {
                source: AlertSource::AiTask(TaskNotice {
                    stage: item.stage,
                    target: destination,
                    waiting_for: waiting.then(|| TaskTarget::from(item)),
                    count: 1,
                    hidden: hide,
                }),
                title: format!("{} · {}{duration}", item.source.short(), item.stage.label()),
                body: title,
                page: TASK_PAGE,
                at: self.t,
                duration: 5.0,
                bluetooth: None,
                meeting: None,
                unread: None,
                download: None,
            });
        }
        state.primed = enabled;
        if fresh.is_empty() {
            return;
        }
        // Coalesce only successful completions. Never change a target under the pointer.
        let completed =
            |a: &Alert| a.ai_task().is_some_and(|n| n.stage == Stage::Done) && self.t - a.at <= 2.0;
        let merge_active = !hovered && self.notice.as_ref().is_some_and(completed);
        let count: usize = self
            .notice
            .iter()
            .filter(|_| merge_active)
            .chain(self.alerts.iter())
            .chain(fresh.iter())
            .filter(|a| completed(a))
            .filter_map(|a| a.ai_task().map(|n| n.count))
            .sum();
        if count >= 3 && fresh.iter().any(completed) {
            let mut group = fresh.iter().find(|a| completed(a)).unwrap().clone();
            if let AlertSource::AiTask(n) = &mut group.source {
                n.count = count;
            }
            group.title = format!("{count} 个任务已完成");
            group.body = "点击查看任务列表".into();
            self.alerts.retain(|a| !completed(a));
            fresh.retain(|a| !completed(a));
            if merge_active {
                self.notice = Some(group);
            } else {
                fresh.push(group);
            }
        }
        fresh.sort_by_key(|a| !a.ai_task().is_some_and(|n| n.stage.needs_user()));
        for a in fresh {
            if self.alerts.len() >= 8 {
                if a.ai_task().is_some_and(|n| n.stage != Stage::Done) {
                    if let Some(pos) = self
                        .alerts
                        .iter()
                        .rposition(|b| b.ai_task().is_some_and(|n| n.stage == Stage::Done))
                    {
                        self.alerts.remove(pos);
                    }
                }
                if self.alerts.len() >= 8 {
                    continue;
                }
            }
            if a.ai_task().is_some_and(|n| n.stage.needs_user()) {
                let pos = self
                    .alerts
                    .iter()
                    .position(|b| b.ai_task().is_some_and(|n| !n.stage.needs_user()))
                    .unwrap_or(self.alerts.len());
                self.alerts.insert(pos, a);
            } else {
                self.alerts.push_back(a);
            }
        }
    }

    pub(crate) fn draw_task_notice(
        &mut self,
        c: &Card,
        alert: &Alert,
        expanded: bool,
        cmds: &mut Vec<Cmd>,
    ) {
        let Some(n) = alert.ai_task() else { return };
        let tint = match n.stage {
            Stage::Failed => egui::Color32::from_rgb(255, 104, 104),
            Stage::Done => theme::SOFT_GREEN,
            _ => egui::Color32::from_rgb(255, 174, 80),
        };
        let (x, y, w, h) = if expanded {
            (48.0, 3.0, PW - 96.0, 24.0)
        } else {
            (0.0, 0.0, 314.0, 54.0)
        };
        if expanded {
            c.fill(x, y, w, h, 11.0, egui::Color32::from_rgb(39, 41, 46));
            let line = c.fit(
                &format!("{}  {}", alert.title, alert.body),
                11.0,
                W::Semibold,
                w - 20.0,
            );
            c.text(
                x + w / 2.0,
                y + 16.0,
                &line,
                11.0,
                W::Semibold,
                tint,
                H::Center,
            );
        } else {
            crate::task_ui::source_logo(c, n.target.source, 25.0, 27.0, 21.0);
            c.text(47.0, 23.0, &alert.title, 12.0, W::Semibold, tint, H::Left);
            let body = c.fit(&alert.body, 11.0, W::Regular, 246.0);
            c.text(47.0, 40.0, &body, 11.0, W::Regular, theme::WHITE, H::Left);
        }
        let hit = c.hit(x, y, w, h, "task-banner");
        self.task_notices.hovering = hit.hovered() || hit.is_pointer_button_down_on();
        if hit.clicked() {
            if n.count > 1 {
                self.task_scroll = 0;
                self.show_page(TASK_PAGE);
            } else {
                cmds.push(Cmd::OpenTask(n.target.clone()));
            }
            self.notice = None;
        } else if hit.secondary_clicked() {
            self.notice = None;
        }
        c.ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(120));
    }

    pub(crate) fn task_progress_settings(&mut self, ui: &mut egui::Ui) {
        #[cfg(windows)]
        {
            use crate::{
                extras::{settings_card, settings_hint, settings_label},
                progress_config,
            };
            settings_label(ui, "AI 主动上报 · Codex");
            let state = &mut self.task_notices;
            let latest = self
                .task
                .items()
                .iter()
                .filter(|i| {
                    i.source == Source::Codex
                        && matches!(i.meta.progress_source.as_str(), "Pacer" | "岛仔")
                })
                .max_by_key(|i| i.meta.progress_at_ms);
            settings_card(ui, |ui| {
                ui.label(
                    state
                        .config_state
                        .get_or_insert_with(progress_config::detect)
                        .as_str(),
                );
                if let Some(item) = latest {
                    if let Some(progress) = item.progress {
                        ui.label(format!(
                            "最近收到 · {}  {:.0}%",
                            item.meta.progress_source,
                            progress * 100.0
                        ));
                    }
                } else {
                    settings_hint(ui, "暂未收到进度。已有 Pacer 可直接使用，无需重复安装。");
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.button("重新检测").clicked() {
                        state.config_state = None;
                        state.result = None;
                    }
                    if ui.button("安装岛仔 MCP").clicked() {
                        state.result = Some(progress_config::install().unwrap_or_else(|e| e));
                        state.config_state = None;
                    }
                    if ui.button("移除岛仔 MCP").clicked() {
                        state.result = Some(progress_config::uninstall().unwrap_or_else(|e| e));
                        state.config_state = None;
                    }
                });
                if let Some(result) = &state.result {
                    ui.label(result);
                }
                settings_hint(ui,"只修改 Codex 的岛仔进度配置，修改前备份。重启客户端后对新会话生效。关闭任务来源只停止读取。");
            });
        }
    }
}
