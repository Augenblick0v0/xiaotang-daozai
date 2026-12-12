//! 「AI 任务」页：把本机 Codex / Claude / DeepSeek 会话正在做的东西搬上岛。
//!
//! 数据全部来自本机已经落盘的会话记录（`task_scan` 只读文件、不联网），
//! 进度只在能真实算出来时才画：DeepSeek 的待办、Codex 的 `update_plan`、
//! Claude 的 `TodoWrite` 都算「客户端自己报上来的计划」，Pacer / 岛仔这类上报工具则
//! 只给一个百分比；拿不到就画一段转圈的弧，不假装知道百分比——「不知道」比「编一个」有用。
//!
//! 列表比一屏长时用滚轮往下看（`App::task_scroll`），悬停一行约 0.4 秒就地换成这一条的
//! 详情；标题一律走 `crate::task_meta::display_title`，隐私规则只有那一处。
use crate::app::*;
use crate::paint::{self, Card, H};
use crate::task_scan::{Source, Stage, TaskItem};
use crate::theme::{self, W};
use eframe::egui::{self, Color32};
use std::f32::consts::{FRAC_PI_2, TAU};

/// 需要你回复/确认时统一用琥珀色（和额度页的告警色一致）。
const AMBER: Color32 = Color32::from_rgb(255, 166, 77);
/// 出错。
const FAIL: Color32 = Color32::from_rgb(255, 92, 92);
/// 第一行任务的基线，与页头（25）留出一点距离。
const ROW_TOP: f32 = 42.0;
/// 行距：4 行正好放进 232 高的页面。
const ROW_H: f32 = 42.0;
/// 页面最多显示几行（再多的靠「N 个在跑」汇总，避免把岛撑爆）。
/// 展开的子行也算行数：父子一起撑爆比「只显示父行」更糟。
const ROWS: usize = 4;
/// 子任务行往右缩进多少：一眼看出它是被上面那行带出来的。
const CHILD_INDENT: f32 = 12.0;
/// 悬停多久才把列表换成详情：太短一阵风就把列表掀走，太长又等不到。
const HOVER_DETAIL_S: f64 = 0.4;
/// 一个会话多久没动静就不再报速度（毫秒）。每个会话自己过期，
/// 停下来的那一条不该继续撑着「合计速度」。
const SPEED_STALE_MS: i64 = 15_000;


/// 收起态岛上那个小角标：挑「最该显示」的一个任务——等你确认的优先，其次最近有动静的。
///
/// `rate < 1.0` 视为没有速度（扫描器拿不到就填 0），`progress` 只在客户端自己报了
/// 待办清单时才有值——没有真实进度就不画环，和任务页的规矩保持一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BadgeUnit {
    /// AI 任务的 token 速度，跟着 `task_island_speed` / `task_island_progress` 两个开关走。
    Tokens,
    /// 下载的字节速度（MB/s），跟着 `download_island_speed` 走（下载的进度环没有单独开关）。
    Bytes,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct IslandBadge {
    pub rate: f32,
    pub rate_unit: BadgeUnit,
    pub progress: Option<f32>,
}

impl IslandBadge {
    /// 角标上的文字：只写速度。进度用环说，不写成百分比。
    pub(crate) fn text(&self) -> Option<String> {
        (self.rate >= 1.0).then(|| speed_text(self.rate))
    }
}

impl App {
    /// 每帧调用：只有页面（或它的设置分页）开着的时候才去读盘。
    pub(crate) fn task_tick(&mut self) {
        if !self.settings.visible_pages[TASK_PAGE] {
            return;
        }
        let watching =
            (self.open && self.page == TASK_PAGE) || (self.settings_open && self.settings_tab == crate::extras::SETTINGS_TAB_TASK);
        if !watching {
            return;
        }
        let cfg = crate::task_scan::ScanConfig {
            sources: self.settings.task_sources,
            keep_minutes: self.settings.task_keep_minutes,
            now_ms: now_ms(),
        };
        self.task.tick(std::time::Instant::now(), cfg);
    }

    pub(crate) fn page_task(&mut self, c: &Card, env: &Env, cmds: &mut Vec<Cmd>) {
        let now = now_ms();
        let items: Vec<TaskItem> = self.task.items().to_vec();
        if items.is_empty() {
            self.task_hover = None;
            self.task_scroll = 0;
            self.task_order.clear();
            c.text(34.0, 70.0, "没有正在跑的任务", 13.0, W::Bold, theme::WHITE, H::Left);
            let hint = c.fit(
                "Codex CLI、Claude Code 或 DeepSeek Harness 跑起来以后，这里会显示它们在做什么",
                11.0,
                W::Regular,
                PW - 96.0,
            );
            c.text(34.0, 91.0, &hint, 11.0, W::Regular, theme::GRAY, H::Left);
            // 后台扫描是异步的：空列表时慢一点重绘，等结果回来。
            c.ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            return;
        }
        if !c.live {
            // 岛没展开（或是翻页时留下的残影）：不接管悬停，免得回来时详情还挂着。
            self.task_hover = None;
        }
        // 汇总按整份列表算：折叠起来的、被 4 行截掉的会话同样在跑，数字不能少算。
        let alive = items.iter().filter(|task| task.stage.alive()).count();
        let waiting = items.iter().filter(|task| task.stage.needs_user()).count();
        let mut rows = display_rows(&items, |id| self.task_fold_open(id));
        // 行序：有人盯着列表时按上一帧的位置画，没人看着的时候照扫描器给的新顺序走。
        self.place_rows(&mut rows);
        self.task_scroll = self.task_scroll.min(rows.len().saturating_sub(ROWS));
        let first = self.task_scroll;
        // 悬停够久了就把列表换成这一条的详情：还在同一个岛里，不弹第二个窗。
        let detail = hover_ready(self.task_hover.as_ref(), self.t).map(str::to_string);
        if let Some(id) = detail {
            let index = rows
                .iter()
                .position(|row| row.task.id == id)
                .filter(|index| *index >= first && *index - first < ROWS);
            if let Some(index) = index {
                let row = rows[index];
                if c.live && pointer_in(c, env, row_hover_rect(index - first, row.depth).expand(8.0)) {
                    let children = child_stats(&items, &row.task.id);
                    self.task_detail(c, row.task, children, now, cmds);
                    return;
                }
            }
            // 指针走了、或者那一行已经不在屏幕上：回列表，滚动位置保持原样。
            self.task_hover = None;
        }
        let mut hovered: Option<String> = None;
        let mut fold_hover = false;
        for (slot, row) in rows.iter().skip(first).take(ROWS).enumerate() {
            let task = row.task;
            let y = ROW_TOP + slot as f32 * ROW_H;
            let indent = row.depth as f32 * CHILD_INDENT;
            let accent = if task.stage.needs_user() {
                AMBER
            } else if task.stage == Stage::Failed {
                FAIL
            } else {
                theme::WHITE
            };
            // 左边给翻页箭头留一条空档：它画在页高正中，正好压在行首。
            let rect = row_hover_rect(slot, row.depth);
            let hit = c.hit(rect.min.x, rect.min.y, rect.width(), rect.height(), ("task-row", task.id.as_str()));
            let (hover, _) = c.hover_t(&hit);
            if hover > 0.01 {
                c.fill(rect.min.x, rect.min.y, rect.width(), rect.height(), 8.0, Color32::from_white_alpha((hover * 10.0) as u8));
                hovered = Some(task.id.clone());
            }
            // 子行图标小一号：缩进 + 小图标两层都在说「这行属于上面那行」。
            let logo = if row.depth > 0 { 13.0 } else { 16.0 };
            source_logo(c, task.source, 52.0 + indent, y + 11.0, logo);
            let text_x = 68.0 + indent;
            // 父行右侧要放折叠标记，标题/副标题得先给它把宽度让出来。
            let fold = (row.children > 0).then(|| (fold_label(row.children), row.open));
            const ARROW_W: f32 = 9.0;
            let fold_w = fold
                .as_ref()
                .map_or(0.0, |(label, _)| ARROW_W + c.text_w(label, 9.0, W::Regular) + 10.0);
            let text_w = (PW - 64.0 - text_x - 12.0 - fold_w).max(80.0);
            // 标题一律走统一脱敏：开了「隐藏任务标题」就换成同客户端序号，正常模式也不
            // 让标题退回目录名时把项目名漏出来。
            let title = crate::task_meta::display_title(task, self.settings.task_hide_title, self.settings.task_hide_project);
            let title = c.fit(&title, 12.0, W::Semibold, text_w);
            c.text(text_x, y + 10.0, &title, 12.0, W::Semibold, accent, H::Left);
            // 隐藏项目名时副标题里也别再重复一遍。
            let hide_project = self.settings.task_hide_project;
            // 父行显示自己 + 名下子 agent 的合计：只看父进程自己的数字会以为它已经停了。
            let rate = row_rate(&items, task, row.depth, now);
            let sub = fitted_subtitle(c, task, rate, now, hide_project, text_w);
            c.text(text_x, y + 25.0, &sub, 10.0, W::Regular, theme::GRAY, H::Left);
            ring(c, task, PW - 64.0, y + 11.0, self.t as f32);
            // 折叠标记：点它只翻折，行里其它地方仍然是「回到那个客户端」。
            let mut folded = false;
            if let Some((label, open)) = &fold {
                let w = c.text_w(label, 9.0, W::Regular);
                let fx = PW - 78.0 - ARROW_W - w;
                let toggle = c.hit(fx - 5.0, y + 13.0, ARROW_W + w + 10.0, 17.0, ("task-fold", task.id.as_str()));
                let (th, _) = c.hover_t(&toggle);
                if th > 0.01 {
                    c.fill(fx - 5.0, y + 13.0, ARROW_W + w + 10.0, 17.0, 6.0, Color32::from_white_alpha((th * 14.0) as u8));
                    fold_hover = true;
                }
                let color = if th > 0.01 { theme::WHITE } else { theme::DIM };
                // 文字基线在 y+25，箭头按小字的中线对齐。
                fold_arrow(c, fx + ARROW_W / 2.0 - 1.0, y + 21.8, *open, color);
                c.text(fx + ARROW_W, y + 25.0, label, 9.0, W::Regular, color, H::Left);
                folded = toggle.clicked();
            }
            if folded {
                cmds.push(Cmd::ToggleTaskFold(task.id.clone()));
            } else {
                // 点一行回到那个客户端本身，不是把会话日志丢进资源管理器：用户要的是继续干活。
                let tip = format!(
                    "{}｜{}｜点击回到{}",
                    task.source.label(),
                    subtitle(task, rate, now, hide_project),
                    task.source.label()
                );
                if hit.clone().on_hover_text(tip).clicked() {
                    cmds.push(Cmd::OpenTask(crate::task_meta::TaskTarget::from(task)));
                }
            }
        }
        // 指针压在折叠标记上时不算「在看这一行」：否则 400 ms 后详情会盖掉折叠按钮，
        // 再点下去就成了跳转——折叠按钮不该触发跳转。
        if fold_hover {
            hovered = None;
        }
        let mut summary = if waiting > 0 {
            format!("{alive} 个在跑 · {waiting} 个等你")
        } else if alive > 0 {
            format!("{alive} 个在跑")
        } else {
            format!("{} 个已结束", items.len())
        };
        // 合计百分比和收起环用的是同一个数（`mixed_progress`），只是这里多说一句覆盖率：
        // 不然 54% 看着像全岛都算进去了。
        if let Some((value, with, total)) = mixed_progress(&items) {
            if with < total {
                summary.push_str(&format!(" · 合计 {}（{with}/{total} 有进度）", percent_text(value)));
            } else {
                summary.push_str(&format!(" · 合计 {}", percent_text(value)));
            }
        }
        let summary = c.fit(&summary, 10.0, W::Regular, PW - 108.0);
        c.text(15.0, TASK_H - 16.0, &summary, 10.0, W::Regular, theme::DIM, H::Left);
        // 列表比一屏长时在右下角标出正在看的是哪一段（滚轮由外壳按 `task_scroll_max` 推进）。
        if rows.len() > ROWS {
            let range = format!("{}-{}/{}", first + 1, (first + ROWS).min(rows.len()), rows.len());
            c.text(PW - 12.0, TASK_H - 16.0, &range, 10.0, W::Regular, theme::DIM, H::Right);
        }
        if c.live {
            // 同一个 id 接着算悬停时长；换了行或指针走开就重新计时。
            self.task_hover = hover_step(self.task_hover.take(), hovered.as_deref(), self.t);
            // 鼠标不动时 egui 不会自己重绘：到点之前先排一帧，否则 400 ms 的详情永远等不到。
            if self.task_hover.as_ref().is_some_and(|(_, since)| self.t - *since < HOVER_DETAIL_S) {
                c.ui.ctx().request_repaint_after(std::time::Duration::from_millis(80));
            }
        }
        // 有任务在跑/在等你时，让转圈的弧和用时继续走。
        if alive + waiting > 0 {
            c.ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
        }
    }

    /// 行序：没人盯着列表时照扫描器的顺序（「等你处理」自然在最前）；有人悬停/按住某一行
    /// 时沿用上一帧的位置——后台每两秒刷一次，刷一次就把行换走，会让人点到另一条会话上去。
    fn place_rows(&mut self, rows: &mut Vec<TaskRow<'_>>) {
        if self.task_hover.is_none() {
            self.task_order = rows.iter().map(|row| row.task.id.clone()).collect();
            return;
        }
        // 顶层行按它在上一帧的顺序排；子行永远跟着父行走，新出现的行只能排在后面。
        let mut keys: Vec<(usize, usize)> = Vec::with_capacity(rows.len());
        let mut group = usize::MAX;
        for (index, row) in rows.iter().enumerate() {
            if row.depth == 0 {
                group = self.task_order.iter().position(|kept| *kept == row.task.id).unwrap_or(usize::MAX);
            }
            keys.push((group, index));
        }
        let mut order: Vec<usize> = (0..rows.len()).collect();
        order.sort_by_key(|index| keys[*index]);
        let frozen: Vec<TaskRow<'_>> = order.iter().map(|index| rows[*index]).collect();
        *rows = frozen;
        self.task_order = rows.iter().map(|row| row.task.id.clone()).collect();
    }

    /// 悬停详情：同一个岛里把「这一条到底在干什么」摊开——进度从哪来、多久没更新、
    /// 宿主是谁、当前阶段、名下子任务、近段速度。脱敏规则和列表共用一套。
    fn task_detail(&mut self, c: &Card, task: &TaskItem, children: (usize, usize), now: i64, cmds: &mut Vec<Cmd>) {
        let area = task_list_area();
        c.fill(area.min.x, area.min.y, area.width(), area.height(), 10.0, Color32::from_white_alpha(6));
        let accent = if task.stage.needs_user() {
            AMBER
        } else if task.stage == Stage::Failed {
            FAIL
        } else {
            theme::WHITE
        };
        let text_x = 28.0;
        let text_w = PW - 58.0;
        let title = crate::task_meta::display_title(task, self.settings.task_hide_title, self.settings.task_hide_project);
        let title = c.fit(&title, 12.5, W::Semibold, text_w);
        c.text(text_x, 48.0, &title, 12.5, W::Semibold, accent, H::Left);
        let mut y = 68.0;
        let lines = detail_lines(task, children, now, self.settings.task_hide_project);
        for (index, line) in lines.iter().enumerate() {
            let color = if index == 0 { theme::WHITE } else { theme::GRAY };
            let fitted = c.fit(line, 10.5, W::Regular, text_w);
            c.text(text_x, y, &fitted, 10.5, W::Regular, color, H::Left);
            y += 16.0;
        }
        ring(c, task, PW - 32.0, 54.0, self.t as f32);
        let hint = c.fit(&format!("点击回到{} · 移开回列表", task.source.label()), 9.5, W::Regular, text_w);
        c.text(text_x, TASK_H - 32.0, &hint, 9.5, W::Regular, theme::DIM, H::Left);
        let hit = c.hit(area.min.x, area.min.y, area.width(), area.height(), "task-detail");
        if hit.on_hover_text(hint.as_str()).clicked() {
            cmds.push(Cmd::OpenTask(crate::task_meta::TaskTarget::from(task)));
        }
    }

    /// 列表还要滚多少才看得到底：外壳的滚轮/翻页拿它当上限。
    /// `task_ui` 只决定「从第几条开始画」，滚动量本身由外壳推进 `task_scroll`。
    pub(crate) fn task_scroll_max(&self) -> usize {
        let items = self.task.items();
        if items.is_empty() {
            return 0;
        }
        display_rows(items, |id| self.task_fold_open(id)).len().saturating_sub(ROWS)
    }

    /// 把列表滚 `steps` 行（正数往下）：到边界就停住，不绕回第一行。
    pub(crate) fn task_scroll_by(&mut self, steps: i32) {
        let max = self.task_scroll_max();
        let next = if steps >= 0 {
            self.task_scroll.saturating_add(steps as usize)
        } else {
            self.task_scroll.saturating_sub(steps.unsigned_abs() as usize)
        };
        self.task_scroll = next.min(max);
    }

    pub(crate) fn task_settings(&mut self, ui: &mut egui::Ui) {
        use crate::extras::{
            setting_row, settings_card, settings_control_row_right, settings_hint, settings_label, settings_segmented,
        };
        settings_label(ui, "任务来源");
        settings_card(ui, |ui| {
            setting_row(ui, "DeepSeek Harness", "读取本机会话缓存，不联网", &mut self.settings.task_sources[0]);
            ui.separator();
            setting_row(ui, "Codex CLI", "含桌面客户端，优先使用 CODEX_HOME", &mut self.settings.task_sources[1]);
            ui.separator();
            setting_row(ui, "Claude Code", "读取 ~/.claude 下的会话记录", &mut self.settings.task_sources[2]);
        });
        settings_label(ui, "显示");
        settings_card(ui, |ui| {
            settings_segmented(
                ui,
                &mut self.settings.task_keep_minutes,
                &[(5u32, "5 分钟"), (15, "15 分钟"), (30, "半小时"), (60, "1 小时"), (240, "4 小时")],
                74.0,
            );
            ui.label(
                egui::RichText::new("只显示这段时间内有过活动的会话；更早的会话不再占位。")
                    .size(11.5)
                    .color(Color32::from_gray(150)),
            );
            ui.separator();
            setting_row(
                ui,
                "收起时显示速度",
                "岛上显示所有任务加起来的 token 速度；单个会话的数字会一直跳",
                &mut self.settings.task_island_speed,
            );
            ui.separator();
            setting_row(
                ui,
                "显示进度环",
                "角标里的环画所有报了进度的顶层会话合起来的合计进度；没报进度就不画",
                &mut self.settings.task_island_progress,
            );
            ui.separator();
            settings_control_row_right(ui, "角标位置", |ui| {
                settings_segmented(ui, &mut self.settings.task_badge_side, &[(0u8, "左侧"), (1u8, "右侧")], 84.0);
            });
            settings_hint(ui, "速度与进度环画在药丸的哪一侧；换边后药丸会自己重新腾位置。");
        });
        settings_label(ui, "隐私");
        settings_card(ui, |ui| {
            setting_row(
                ui,
                "隐藏任务标题",
                "共享屏幕时用「同客户端序号 + 阶段」代替任务标题",
                &mut self.settings.task_hide_title,
            );
            ui.separator();
            setting_row(ui, "隐藏项目名", "共享屏幕时不显示工作目录名", &mut self.settings.task_hide_project);
            ui.separator();
            ui.label(
                egui::RichText::new("列表、悬停详情、完成提醒和诊断共用同一套脱敏规则：不写命令全文、完整路径、提示词正文和原始错误。")
                    .size(11.5)
                    .color(Color32::from_gray(150)),
            );
        });
        settings_label(ui, "提醒");
        settings_card(ui, |ui| {
            setting_row(
                ui,
                "任务完成提醒",
                "会话跑完时在岛上提示一次；同类短时间内会合并成一条",
                &mut self.settings.task_notify_done,
            );
            ui.separator();
            setting_row(
                ui,
                "等你处理提醒",
                "会话在等你回复或确认时提示一次，解除后自动撤掉",
                &mut self.settings.task_notify_wait,
            );
            ui.separator();
            ui.label(
                egui::RichText::new("关掉上面两个角标不影响这两条提醒：只要有提醒要发，后台仍会读取会话记录。")
                    .size(11.5)
                    .color(Color32::from_gray(150)),
            );
        });
        settings_label(ui, "说明");
        settings_card(ui, |ui| {
            ui.label(
                egui::RichText::new(
                    "岛仔只读本机已经写好的会话记录，不联网、不上传。\
                     进度来自客户端自己报的待办清单，或 Pacer / 岛仔这类上报工具：\
                     客户端没报就不画环，不猜百分比。\
                     需要你回复或确认的会话标成琥珀色。\
                     父会话展开后能看到它名下的子 agent，子任务也占行数。\
                     列表比一屏长时用滚轮往下看，悬停一行约 0.4 秒会展开这一条的详情。",
                )
                .size(11.5)
                .color(Color32::from_gray(155)),
            );
        });
        // 进度接入（沿用 Pacer / 安装岛仔 / 仅本地记录）由主代理的 `task_progress_settings` 画。
        self.task_progress_settings(ui);
    }

    /// 与 island_badge 同义：下载角标复用同一份总速度/总进度。
    pub(crate) fn task_badge(&self) -> Option<IslandBadge> {
        self.task_island_badge()
    }

    /// 收起态岛角标要画的两样东西：总速度 + 有任务进度会话合起来的总进度。
    /// 没有在跑的、也没真实进度时给 `None`。开关各管一样：速度受 `task_island_speed`，
    /// 环受 `task_island_progress`。
    pub(crate) fn task_island_badge(&self) -> Option<IslandBadge> {
        let items = self.task.items();
        // 岛上只在「有东西在跑或等你」时才有意义：收场的会话不上岛。
        pick_island_task(items)?;
        let rate = if self.settings.task_island_speed {
            self.island_rate()
        } else {
            0.0
        };
        let progress = if self.settings.task_island_progress {
            self.island_progress()
        } else {
            None
        };
        badge_for(rate, progress)
    }

    /// 环画的那个数：**所有报了进度的顶层会话合起来的总进度**，不是一个会话一份。
    /// 纯清单按待办条数加权（原有的 4/6 口径不变），混了百分比上报时按有值的会话等权
    /// 平均（68% 和 40% 得 54%）；没报过进度的会话根本不进这个环。
    pub(crate) fn island_progress(&self) -> Option<f32> {
        mixed_progress(self.task.items()).map(|(value, _, _)| value)
    }

    /// 环里有几条是真有进度的：「2/3 有进度」靠它说清楚 54% 是怎么来的。
    /// 全都报了进度就没什么可说的，给 `None`。
    pub(crate) fn island_progress_coverage(&self) -> Option<(usize, usize)> {
        let (_, with, total) = mixed_progress(self.task.items())?;
        (with < total).then_some((with, total))
    }

    /// 角标用的总速度：优先用平滑之后的值，还没有平滑值时退回本次扫描的合计。
    fn island_rate(&self) -> f32 {
        let smoothed = self.smoothed_rate();
        if smoothed > 0.5 {
            smoothed
        } else {
            crate::task_scan::total_rate(self.task.items())
        }
    }

    /// 收起态角标要显示的文字：只有总速度。
    /// 速度是全岛的合计值：单个会话的数字一秒钟能跳好几次，看起来像坏了。
    /// 完成度改用环画（见 `island_badge`），不再往这段字后面接百分比：
    /// 「611 t/s · 0%」这种长串会把药丸撑得很长，而且那个百分比只算一个会话。
    pub(crate) fn island_badge_text(&self) -> Option<String> {
        self.task_island_badge()?.text()
    }

    /// 收起态也要有数据：只在任务页打开时才扫描的话，角标永远是空的。
    /// 这里只补扫描、不管绘制；任务页自己也开着时，两处共用同一次轮询（`Watcher` 自己限流）。
    pub(crate) fn task_island_tick(&mut self) {
        if !self.settings.visible_pages[TASK_PAGE] {
            return;
        }
        // 角标（速度/进度环）和任务提醒是两拨消费者：两个角标关了不等于不用提醒，
        // 只要还有一拨要数据就继续读盘。
        if !task_needs_background_scan(
            self.settings.task_island_speed || self.settings.task_island_progress,
            self.settings.task_notify_done || self.settings.task_notify_wait,
        ) {
            return;
        }
        let watching =
            (self.open && self.page == TASK_PAGE) || (self.settings_open && self.settings_tab == crate::extras::SETTINGS_TAB_TASK);
        if watching {
            // 已经在扫了，别重复起线程。
            return;
        }
        let cfg = crate::task_scan::ScanConfig {
            sources: self.settings.task_sources,
            keep_minutes: self.settings.task_keep_minutes,
            now_ms: now_ms(),
        };
        self.task.tick(std::time::Instant::now(), cfg);
    }
}

/// 一个会话在总进度里占的那「一份」：拿得到待办条数就按条数算，
/// 只报了一个百分比（Pacer / 岛仔这类上报工具）就算一份。收场的会话不算
/// （`live_progress` 的门槛）——挂着上一次的 10% 只会拖累整岛的环。
#[derive(Clone, Copy, Debug, PartialEq)]
enum TaskShare {
    /// 待办清单：`(已完成条数, 总条数)`。
    Items(u32, u32),
    /// 只报了百分比。
    Percent(f32),
}

impl TaskShare {
    fn value(self) -> f32 {
        match self {
            TaskShare::Items(done, total) => (done as f32 / total as f32).clamp(0.0, 1.0),
            TaskShare::Percent(percent) => percent.clamp(0.0, 1.0),
        }
    }
}

/// 顶层会话才参与合计：子会话报的是父会话里的一段，两边都算会把同一份工作数两遍。
fn top_level_items<'a>(items: &'a [TaskItem]) -> impl Iterator<Item = &'a TaskItem> + 'a {
    items.iter().filter(|item| {
        item.parent
            .as_deref()
            .is_none_or(|parent| !items.iter().any(|other| other.source == item.source && bare_id(&other.id) == parent))
    })
}

fn task_share(task: &TaskItem) -> Option<TaskShare> {
    let progress = live_progress(task)?;
    match task.progress_items {
        Some((done, total)) if total > 0 => Some(TaskShare::Items(done, total)),
        _ => Some(TaskShare::Percent(progress)),
    }
}

/// 整岛的总进度：`(百分比, 有进度的条数, 顶层条数)`。
///
/// * 全是清单：按待办条数加权（4/6 的老口径，清单长的不该被短的平分）；
/// * 混了百分比上报：有值的一条一票、等权平均（68% 与 40% 得 54%）。
///
/// 覆盖率单独返回，好让界面说清「2/3 有进度」：把 54% 当成全岛的完成度会骗人。
fn mixed_progress(items: &[TaskItem]) -> Option<(f32, usize, usize)> {
    let top: Vec<&TaskItem> = top_level_items(items).filter(|t| t.stage.alive() || t.stage.needs_user()).collect();
    let shares: Vec<TaskShare> = top.iter().filter_map(|item| task_share(item)).collect();
    if shares.is_empty() {
        return None;
    }
    let all_items = shares.iter().all(|share| matches!(share, TaskShare::Items(..)));
    let value = if all_items {
        let (mut done, mut total) = (0.0f32, 0.0f32);
        for share in &shares {
            if let TaskShare::Items(part_done, part_total) = share {
                done += *part_done as f32;
                total += *part_total as f32;
            }
        }
        if total <= 0.0 {
            return None;
        }
        done / total
    } else {
        shares.iter().map(|share| share.value()).sum::<f32>() / shares.len() as f32
    };
    Some((value.clamp(0.0, 1.0), shares.len(), top.len()))
}

/// 把算好的速度（`< 1.0` 当作没有）和总进度翻成角标：两样都没有时给 `None`。
fn badge_for(rate: f32, progress: Option<f32>) -> Option<IslandBadge> {
    let rate = if rate >= 1.0 { rate } else { 0.0 };
    // 两样都没有：角标是空的，不如不画（也免得岛白转一帧）。
    if rate <= 0.0 && progress.is_none() {
        return None;
    }
        Some(IslandBadge { rate, rate_unit: BadgeUnit::Tokens, progress })
}

/// 从一批任务里挑出岛上要显示的那一个：`needs_user` 优先，同档取 `updated_ms` 最大的。
/// 收场（`terminal`）的会话不参与——岛上只在「有东西在跑或等你」时才有意义。
fn pick_island_task(items: &[TaskItem]) -> Option<&TaskItem> {
    let mut best: Option<&TaskItem> = None;
    for item in items {
        if !(item.stage.alive() || item.stage.needs_user()) {
            continue;
        }
        best = match best {
            None => Some(item),
            Some(current) => {
                let take = match (item.stage.needs_user(), current.stage.needs_user()) {
                    (true, false) => true,
                    (false, true) => false,
                    _ => item.updated_ms > current.updated_ms,
                };
                if take {
                    Some(item)
                } else {
                    Some(current)
                }
            }
        };
    }
    best
}

/// 展开页要画的一行：父行（可能带若干子行）或缩进后的子行。
#[derive(Clone, Copy)]
struct TaskRow<'a> {
    task: &'a TaskItem,
    /// 0 = 顶层，1 = 子任务（缩进 + 小一号图标）。
    depth: u8,
    /// 名下有几个子任务；0 表示这行不是父行、不画折叠标记。
    children: usize,
    /// 父行当前是否展开（子行恒为 false）。
    open: bool,
}

/// `TaskItem.parent` 存的是裸会话 id（父 `id` 里冒号后面那一段），两边都化到裸 id 再比。
fn bare_id(id: &str) -> &str {
    id.split_once(':').map(|(_, rest)| rest).unwrap_or(id)
}

/// 这一条是不是 `parent` 名下的子会话。
fn is_child_of(child: &TaskItem, parent: &TaskItem) -> bool {
    let bare = bare_id(&parent.id);
    child.source == parent.source && child.parent.as_deref() == Some(bare)
}

/// 把任务列表和折叠状态摊成「按顺序要画的若干行」：
/// 顶层照原顺序，紧跟它已展开的子行；父行收起时子行整个不出现。
fn display_rows<'a>(items: &'a [TaskItem], is_open: impl Fn(&str) -> bool) -> Vec<TaskRow<'a>> {
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        // 父会话被扫描窗口滤掉时子任务不能跟着消失：它的父不在列表里，就当顶层画出来。
        let orphan = item
            .parent
            .as_deref()
            .is_some_and(|parent| items.iter().any(|other| other.source == item.source && bare_id(&other.id) == parent));
        if orphan {
            continue;
        }
        let children = items.iter().filter(|other| is_child_of(other, item)).count();
        let open = children > 0 && is_open(&item.id);
        rows.push(TaskRow { task: item, depth: 0, children, open });
        if open {
            rows.extend(
                items
                    .iter()
                    .filter(|other| is_child_of(other, item))
                    .map(|child| TaskRow { task: child, depth: 1, children: 0, open: false }),
            );
        }
    }
    rows
}

/// 折叠标记的文字部分。三角箭头在 `fold_arrow` 里画——
/// ▸ / ▾ 这两个字符在岛仔这套字体里没有字形，会变成豆腐框。
fn fold_label(children: usize) -> String {
    format!("{children} 个子任务")
}

/// 折叠箭头：收起朝右 ▸，展开朝下 ▾。
fn fold_arrow(c: &Card, x: f32, cy: f32, open: bool, color: Color32) {
    let r = 3.2;
    let points = if open {
        [(x - r, cy - r * 0.75), (x + r, cy - r * 0.75), (x, cy + r * 0.8)]
    } else {
        [(x - r * 0.7, cy - r), (x + r * 0.85, cy), (x - r * 0.7, cy + r)]
    };
    c.poly(&points, color);
}

/// 「176 t/s」「1.2k t/s」：岛上和行里都只有一两个字符的位置，
/// 三位数以上不再带小数——小数每秒都在抖，除了让人以为坏了没别的用。
fn speed_text(rate: f32) -> String {
    if rate >= 1000.0 {
        format!("{:.1}k t/s", rate / 1000.0)
    } else if rate >= 100.0 {
        format!("{:.0} t/s", rate)
    } else {
        format!("{:.1} t/s", rate)
    }
}

/// 当前时间（UTC 毫秒）。
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 「2 分 10 秒」这种给人看的时长；一行位置有限，超过一天就只说天数。
fn age_text(ms: i64) -> String {
    let seconds = (ms.max(0) / 1000) as u64;
    if seconds < 60 {
        format!("{seconds} 秒")
    } else if seconds < 600 {
        format!("{} 分 {} 秒", seconds / 60, seconds % 60)
    } else if seconds < 3600 {
        format!("{} 分", seconds / 60)
    } else if seconds < 86_400 {
        format!("{} 小时", seconds / 3600)
    } else {
        format!("{} 天", seconds / 86_400)
    }
}

/// 「刚刚 / 3 分钟前」。
fn ago_text(ms: i64) -> String {
    let seconds = (ms.max(0) / 1000) as u64;
    if seconds < 30 {
        "刚刚".to_string()
    } else if seconds < 3600 {
        // 30~59 秒不要显示成「0 分钟前」。
        let minutes = seconds / 60;
        if minutes == 0 { format!("{seconds} 秒前") } else { format!("{minutes} 分钟前") }
    } else if seconds < 86_400 {
        format!("{} 小时前", seconds / 3600)
    } else {
        format!("{} 天前", seconds / 86_400)
    }
}

/// 第二行：阶段 · 模型 · 项目 · 用时/速度。
/// 一行放不下时从末尾往前丢（速度 → 项目 → 模型），阶段永远留着。
/// `rate` 由调用方给：父行传「自己 + 子 agent」的合计，子行传它自己的。
fn subtitle(task: &TaskItem, rate: f32, now: i64, hide_project: bool) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(6);
    parts.push(stage_text(task).to_string());
    // 8.5 点的圆环看不清百分比，有真实进度时顺手写在阶段后面。
    if let Some(progress) = live_progress(task) {
        parts.push(percent_text(progress));
    }
    if !task.model.is_empty() {
        parts.push(task.model.clone());
    }
    if !hide_project && !task.project.is_empty() {
        parts.push(task.project.clone());
    }
    if task.stage.needs_user() {
        // 等你的时长比「跑了多久」更有用：它反映拖了多久没处理。
        parts.push(format!("已等 {}", age_text(now - task.updated_ms)));
    } else if task.stage.alive() {
        parts.push(alive_text(task, now));
        if rate >= 1.0 {
            parts.push(speed_text(rate));
        }
    } else {
        // 收场之后也说清楚这一轮花了多久——DSH 自己就是这么算的，
        // 用户拿它对不上就会觉得时间坏了。
        if task.turn_ms > 0 {
            parts.push(format!("本轮 {}", age_text(task.turn_ms)));
        }
        parts.push(format!("{}结束", ago_text(now - task.updated_ms)));
        if task.output_tokens > 0 {
            parts.push(format!("{} tok", task.output_tokens));
        }
    }
    parts.join(" · ")
}

/// 「62%」：客户端报的完成比例。
fn percent_text(progress: f32) -> String {
    format!("{:.0}%", progress.clamp(0.0, 1.0) * 100.0)
}

/// 只有还在跑/还在等你的时候才拿计划进度来说事：已经结束的会话留着上一次的 10%，
/// 说「已完成 · 10%」只会让人觉得没做完。
fn stage_text(task: &TaskItem) -> &'static str {
    if task.stage.alive() && task.progress == Some(1.0) { "收尾中" } else { task.stage.label() }
}

fn live_progress(task: &TaskItem) -> Option<f32> {
    if task.stage.alive() || task.stage.needs_user() {
        task.progress
    } else {
        None
    }
}

/// 一条会话「现在」的速度：收场了、或者很久没动静的那一行不再报速度。
/// 每个会话自己过期——一个停下来的会话不该继续撑着合计速度。
fn live_rate(task: &TaskItem, now: i64) -> f32 {
    if !task.stage.alive() || now.saturating_sub(task.updated_ms) > SPEED_STALE_MS {
        return 0.0;
    }
    task.rate
}

/// 这一行要显示的速度：父行是「自己 + 名下子 agent」的合计（折叠只是不画子行，
/// 不是子任务不跑了，所以展开与否数字必须一样），子行只报自己的。
fn row_rate(items: &[TaskItem], task: &TaskItem, depth: u8, now: i64) -> f32 {
    if depth > 0 {
        return live_rate(task, now);
    }
    if now.saturating_sub(task.updated_ms) > SPEED_STALE_MS {
        return 0.0;
    }
    crate::task_scan::rate_with_children(items, &task.id)
}

/// 一条会话名下有几个子任务：`(总数, 还在跑的)`。
fn child_stats(items: &[TaskItem], parent_id: &str) -> (usize, usize) {
    let bare = bare_id(parent_id);
    let mut total = 0;
    let mut alive = 0;
    for item in items {
        if item.parent.as_deref() == Some(bare) && parent_id.split_once(':').is_none_or(|(source,_)| source == item.source.key()) {
            total += 1;
            if item.stage.alive() {
                alive += 1;
            }
        }
    }
    (total, alive)
}

/// 悬停计时：同一个 id 接着算，换了行或指针走开就重新开始。
fn hover_step(prev: Option<(String, f64)>, id: Option<&str>, now: f64) -> Option<(String, f64)> {
    let id = id?;
    match prev {
        Some((kept, since)) if kept == id => Some((kept, since)),
        _ => Some((id.to_owned(), now)),
    }
}

/// 悬停够久了没有：够久才把列表换成详情，鼠标划过去就掀翻列表太粗暴。
fn hover_ready(hover: Option<&(String, f64)>, now: f64) -> Option<&str> {
    let (id, since) = hover?;
    (now >= since + HOVER_DETAIL_S).then_some(id.as_str())
}

/// 任务页正文（列表与详情）占的那块：悬停判定和外壳的滚轮热区共用它。
pub(crate) fn task_list_area() -> egui::Rect {
    egui::Rect::from_min_max(egui::Pos2::new(15.0, 30.0), egui::Pos2::new(PW - 8.0, TASK_H - 26.0))
}

/// 一行的热区（卡片局部坐标）：点击命中与「悬停是不是还停在这一行」共用同一块。
fn row_hover_rect(slot: usize, depth: u8) -> egui::Rect {
    let indent = depth as f32 * CHILD_INDENT;
    egui::Rect::from_min_size(
        egui::Pos2::new(40.0 + indent, ROW_TOP + slot as f32 * ROW_H - 6.0),
        egui::vec2(PW - 52.0 - indent, ROW_H - 4.0),
    )
}

/// 指针在不在卡片局部坐标的这块矩形里（还要落在岛当前的可视范围内）。
fn pointer_in(c: &Card, env: &Env, rect: egui::Rect) -> bool {
    let Some(pointer) = c.ui.ctx().pointer_hover_pos().or(env.cursor) else {
        return false;
    };
    c.painter.clip_rect().contains(pointer) && rect.contains(c.to_local(pointer))
}

/// 缓存命中比例：只有「缓存输入」和「输入总量」都拿得到时才算得出来。
/// 缺一半就不写——用半个样本算出来的比例会骗人（数值 0 也要照写，0% 是有效结果）。
fn cache_ratio(meta: &crate::task_meta::TaskMeta) -> Option<f32> {
    let cached = meta.cached_input?;
    let input = meta.input_tokens?;
    (input > 0 && cached <= input).then(|| cached as f32 / input as f32)
}

/// 「128k」这种给人看的大数：上下文窗口、样本数都只有一两个字符的位置。
fn count_text(count: u64) -> String {
    if count >= 1_000_000 {
        format!("{:.1}m", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.0}k", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

/// 「Pacer 估计 68% · 12 秒前更新」：进度数字必须带来源和更新时间，
/// 否则用户会以为它在自己涨——其实上一次上报可能已经过去很久了。
fn progress_line(task: &TaskItem, now: i64) -> String {
    let Some(progress) = live_progress(task) else {
        return "还没有可信进度".to_string();
    };
    let who = if task.meta.progress_source.is_empty() {
        "AI"
    } else {
        task.meta.progress_source.as_str()
    };
    let when = if task.meta.progress_at_ms > 0 {
        let age = now.saturating_sub(task.meta.progress_at_ms);
        if age < 2_000 {
            "刚刚更新".to_string()
        } else {
            format!("{}前更新", age_text(age))
        }
    } else {
        "更新时间未知".to_string()
    };
    format!("{who} 估计 {} · {when}", percent_text(progress))
}

/// 悬停详情里除标题外的几行字：进度来源与更新时间、宿主与阶段、
/// 子任务与近段速度、可算的计量。隐私规则和列表一致：隐藏项目名时这里也不写。
fn detail_lines(task: &TaskItem, children: (usize, usize), now: i64, hide_project: bool) -> Vec<String> {
    let mut lines = Vec::with_capacity(3);
    lines.push(progress_line(task, now));
    let mut host = vec![task.source.label().to_string()];
    if !task.meta.originator.is_empty() {
        host.push(task.meta.originator.clone());
    }
    host.push(stage_text(task).to_string());
    if !task.meta.action.is_empty() {
        host.push(task.meta.action.clone());
    }
    lines.push(host.join(" · "));
    let mut more: Vec<String> = Vec::with_capacity(4);
    if children.0 > 0 {
        more.push(if children.1 > 0 {
            format!("{} 个子任务（{} 个在跑）", children.0, children.1)
        } else {
            format!("{} 个子任务", children.0)
        });
    }
    let rate = live_rate(task, now);
    if rate >= 1.0 {
        more.push(speed_text(rate));
    }
    if !hide_project && !task.project.is_empty() {
        more.push(format!("项目 {}", task.project));
    }
    if let Some(ratio) = cache_ratio(&task.meta) {
        more.push(format!("缓存 {}", percent_text(ratio)));
    }
    if let Some(window) = task.meta.context_window {
        more.push(format!("上下文窗口 {}", count_text(window)));
    }
    if !more.is_empty() {
        lines.push(more.join(" · "));
    }
    lines
}

/// 后台还要不要读盘：角标（速度/进度环）和任务提醒是两拨消费者，
/// 「角标关了」不等于「不用提醒了」。
fn task_needs_background_scan(badge: bool, notify: bool) -> bool {
    badge || notify
}

/// 「已跑 3 分」；遇到一轮开了好几天、其实还在动的会话，说「N 分钟前更新」更实在。
fn alive_text(task: &TaskItem, now: i64) -> String {
    let running = now - task.started_ms;
    if running > 12 * 3600 * 1000 {
        format!("{}更新", ago_text(now - task.updated_ms))
    } else {
        format!("已跑 {}", age_text(running))
    }
}

/// 按宽度挑一个放得下的副标题：从最长的组合开始，放不下就丢掉最靠后的部分。
fn fitted_subtitle(c: &Card, task: &TaskItem, rate: f32, now: i64, hide_project: bool, max_w: f32) -> String {
    let full = subtitle(task, rate, now, hide_project);
    if c.text_w(&full, 10.0, W::Regular) <= max_w {
        return full;
    }
    // 结尾那一段（速度/词元数）最先丢，其次是项目名，最后连模型也去掉，只留阶段。
    let mut keep_project = !hide_project;
    let mut keep_model = true;
    loop {
        let trimmed =
            subtitle_parts(task, rate, now, keep_project && !task.project.is_empty(), keep_model).join(" · ");
        if c.text_w(&trimmed, 10.0, W::Regular) <= max_w {
            return trimmed;
        }
        if keep_project {
            keep_project = false;
        } else if keep_model && !task.model.is_empty() {
            keep_model = false;
        } else {
            return trimmed;
        }
    }
}

/// 副标题的各段，去掉末尾的「速度/词元」段（那一段在窄行里最先牺牲）。
fn subtitle_parts(task: &TaskItem, rate: f32, now: i64, with_project: bool, with_model: bool) -> Vec<String> {
    let mut parts: Vec<String> = Vec::with_capacity(5);
    parts.push(stage_text(task).to_string());
    if let Some(progress) = live_progress(task) {
        parts.push(percent_text(progress));
    }
    if with_model && !task.model.is_empty() {
        parts.push(task.model.clone());
    }
    if with_project && !task.project.is_empty() {
        parts.push(task.project.clone());
    }
    if task.stage.needs_user() {
        parts.push(format!("已等 {}", age_text(now - task.updated_ms)));
    } else if task.stage.alive() {
        parts.push(alive_text(task, now));
        if rate >= 1.0 {
            parts.push(speed_text(rate));
        }
    } else {
        parts.push(format!("{}结束", ago_text(now - task.updated_ms)));
    }
    parts
}

/// 右侧圆环：有真实进度画进度，没有就画一段转圈的弧。
fn ring(c: &Card, task: &TaskItem, cx: f32, cy: f32, t: f32) {
    let radius = 8.5;
    let color = if task.stage.needs_user() {
        AMBER
    } else if task.stage == Stage::Failed {
        FAIL
    } else if task.stage.alive() {
        theme::SOFT_GREEN
    } else {
        Color32::from_white_alpha(90)
    };
    c.ring(cx, cy, radius, 2.0, Color32::from_white_alpha(24));
    match live_progress(task) {
        Some(progress) => {
            let progress = progress.clamp(0.0, 1.0);
            if progress > 0.002 {
                c.arc(cx, cy, radius, -FRAC_PI_2, -FRAC_PI_2 + TAU * progress, 2.0, color);
            }
        }
        None if task.stage.alive() || task.stage.needs_user() => {
            // 没有可信进度：一段 97° 的弧绕圈转，速度跟着时间走。
            let start = (t * 2.4) % TAU - FRAC_PI_2;
            c.arc(cx, cy, radius, start, start + 1.7, 2.0, color);
        }
        None => {}
    }
    if task.stage == Stage::Done {
        paint::check(c, cx, cy, 6.0, 1.0, 1.7, color);
    }
}

/// 来源图标：复用额度页那套 ai-icons，DeepSeek 保留品牌蓝，其余染白。
pub(crate) fn source_logo(c: &Card, source: Source, x: f32, y: f32, size: f32) {
    let ctx = c.ui.ctx().clone();
    let ppp = ctx.pixels_per_point();
    let pixels = (size * c.s * ppp).round().max(1.0) as u32;
    let Some(texture) = source_texture(&ctx, source, pixels) else {
        return;
    };
    let center = c.pos(x, y);
    let half = pixels as f32 / 2.0;
    let min = egui::pos2((center.x * ppp - half).round() / ppp, (center.y * ppp - half).round() / ppp);
    let rect = egui::Rect::from_min_size(min, egui::Vec2::splat(pixels as f32 / ppp));
    c.painter.image(texture.id(), rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
}

fn source_texture(ctx: &egui::Context, source: Source, pixels: u32) -> Option<egui::TextureHandle> {
    let key = egui::Id::new(("task-logo", source.key(), pixels));
    if let Some(texture) = ctx.data_mut(|data| data.get_temp::<egui::TextureHandle>(key)) {
        return Some(texture);
    }
    let bytes: &[u8] = match source {
        Source::Dsh => include_bytes!("../assets/ai-icons/deepseek.svg"),
        Source::Codex => include_bytes!("../assets/ai-icons/codex.svg"),
        Source::Claude => include_bytes!("../assets/ai-icons/claude.svg"),
    };
    let mut image = egui_extras::image::load_svg_bytes_with_size(bytes, Some(egui::load::SizeHint::Size(pixels, pixels))).ok()?;
    for pixel in &mut image.pixels {
        *pixel = if source == Source::Dsh {
            Color32::from_rgba_unmultiplied(77, 107, 254, pixel.a())
        } else {
            Color32::from_white_alpha(pixel.a())
        };
    }
    let texture = ctx.load_texture(format!("task-logo-{}-{pixels}", source.key()), image, egui::TextureOptions::LINEAR);
    crate::skin_paint::mark_monochrome(texture.id());
    ctx.data_mut(|data| data.insert_temp(key, texture.clone()));
    Some(texture)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_scan::{Source, Stage};

    fn task(stage: Stage, progress: Option<f32>) -> TaskItem {
        TaskItem {
            id: "codex:demo".into(),
            source: Source::Codex,
            parent: None,
            title: "写解析器".into(),
            project: "demo".into(),
            model: "gpt-6.2-sol".into(),
            stage,
            progress,
            progress_items: None,
            started_ms: 0,
            updated_ms: 0,
            turn_ms: 0,
            output_tokens: 0,
            rate: 0.0,
            log: None,
            // 共享契约：这一轮的上报与计量都挂在 meta 上，测试里给默认值。
            meta: crate::task_meta::TaskMeta::default(),
        }
    }

    #[test]
    fn progress_shows_while_alive_and_hides_once_done() {
        let now = 60_000;
        let running = subtitle(&task(Stage::Tool, Some(0.62)), 0.0, now, false);
        assert!(running.contains("62%"), "{running}");
        // 收场后计划可能还停在 60%：说「已完成 · 62%」会让人以为没做完。
        let done = subtitle(&task(Stage::Done, Some(0.62)), 0.0, now, false);
        assert!(!done.contains("62%"), "{done}");
    }

    /// 岛上角标要的那点信息：阶段、进度、速度、最后动静的时间。
    fn badge_task(stage: Stage, progress: Option<f32>, rate: f32, updated_ms: i64) -> TaskItem {
        let mut item = task(stage, progress);
        item.rate = rate;
        item.updated_ms = updated_ms;
        item
    }

    /// 造一个只装了任务列表的 App：角标文字只读 `self.task` 和两个开关，别的都不碰。
    /// 数据目录指到临时目录，免得把测试写进用户真实的岛仔配置。
    fn app_with(items: Vec<TaskItem>, speed: bool, progress: bool, tag: &str) -> App {
        let dir = std::env::temp_dir().join(format!("daozai-task-ui-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("DAOZAI_DATA_DIR", &dir);
        let ctx = egui::Context::default();
        crate::theme::load_fonts(&ctx);
        let mut app = App::new(&ctx, Options { fetch_lyrics: false, pet_idle: 1e9 });
        app.settings.task_island_speed = speed;
        app.settings.task_island_progress = progress;
        app.task.inject(items);
        app
    }

    /// 出图目录：优先用 `DAOZAI_FEATURE_PREVIEW_DIR`（和别的出图测试一致），否则落到 %TEMP%。
    fn preview_dir(fallback: &str) -> std::path::PathBuf {
        let dir = std::env::var_os("DAOZAI_FEATURE_PREVIEW_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join(fallback));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 离屏跑一帧：点击测试不用光栅化，只要框架吐出来的 cmds。
    fn run_frame(ctx: &egui::Context, app: &mut App, t: f64, events: Vec<egui::Event>) -> crate::app::FrameOut {
        use crate::app::CANVAS_W;
        let ppp = 2.0_f32;
        let env = Env {
            t,
            clock: "09:41:00".into(),
            today: "2026-11-21".into(),
            date: "11月21日 周五".into(),
            battery: Some(76),
            bt_ready: true,
            ..Default::default()
        };
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(CANVAS_W, WIN_H))),
            time: Some(t),
            focused: true,
            events,
            viewports: std::iter::once((
                egui::ViewportId::ROOT,
                egui::ViewportInfo { native_pixels_per_point: Some(ppp), ..Default::default() },
            ))
            .collect(),
            ..Default::default()
        };
        let win = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(WIN_W, WIN_H));
        let mut out = None;
        let _ = ctx.run(raw, |ctx| {
            egui::CentralPanel::default().frame(egui::Frame::new()).show(ctx, |ui| {
                out = Some(app.frame(ui, win, &env));
            });
        });
        out.expect("一帧总会画出东西")
    }

    /// 父行右侧那块折叠标记点下去只推 `Cmd::ToggleTaskFold`，行的其它地方仍然是「回到客户端」。
    #[test]
    fn clicking_the_fold_marker_toggles_the_fold() {
        use crate::app::{App, Options, PW};

        let dir = std::env::temp_dir().join(format!("daozai-task-ui-{}-click", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("DAOZAI_DATA_DIR", &dir);

        let mut parent = task(Stage::Tool, None);
        parent.id = "dsh:parent".into();
        parent.source = Source::Dsh;
        parent.rate = 96.0;
        let mut child = task(Stage::Tool, None);
        child.id = "dsh:child".into();
        child.source = Source::Dsh;
        child.parent = Some("parent".into());
        child.rate = 40.0;

        let ctx = egui::Context::default();
        crate::theme::load_fonts(&ctx);
        let mut app = App::new(&ctx, Options { fetch_lyrics: false, pet_idle: 1e9 });
        app.settings.pet = false;
        app.task.inject(vec![parent, child]);
        app.show_page(TASK_PAGE);

        // 先让展开动画走完，行和折叠标记才会落在最终位置。
        let mut t = 0.0_f64;
        for _ in 0..45 {
            t += 1.0 / 60.0;
            run_frame(&ctx, &mut app, t, vec![]);
        }
        // 岛在 WIN_W 里水平居中；标记在第一行右侧（局部 x ≈ 287..350、y ≈ 55..72）。
        let island_left = (WIN_W - PW) / 2.0;
        let at = egui::pos2(island_left + 305.0, 63.0);
        let press = egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        };
        let release = egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        };
        let moved = egui::Event::PointerMoved(at);

        t += 1.0 / 60.0;
        let mut cmds = run_frame(&ctx, &mut app, t, vec![moved.clone(), press]).cmds;
        t += 1.0 / 60.0;
        cmds.extend(run_frame(&ctx, &mut app, t, vec![moved, release]).cmds);

        assert!(
            cmds.iter().any(|cmd| matches!(cmd, Cmd::ToggleTaskFold(id) if id == "dsh:parent")),
            "点折叠标记应该只翻折，实际 cmds = {cmds:?}"
        );
        assert!(
            !cmds.iter().any(|cmd| matches!(cmd, Cmd::OpenTask(..))),
            "点折叠标记不该顺手把客户端拉起来，实际 cmds = {cmds:?}"
        );
    }
    #[test]
    fn island_badge_prefers_the_task_waiting_for_you() {
        // 在跑的那个更「新」，但等你确认的才该出现在岛上。
        let items = vec![
            badge_task(Stage::Tool, Some(0.3), 120.0, 9_000),
            badge_task(Stage::WaitingApproval, None, 0.0, 1_000),
        ];
        let picked = pick_island_task(&items).expect("有任务在等你，就该挑出来");
        assert_eq!(picked.stage, Stage::WaitingApproval);
        // 等你确认、但客户端没报待办时，环也不该凭空出现。
        assert!(badge_for(0.0, live_progress(picked)).is_none());
    }

    #[test]
    fn island_badge_takes_the_most_recent_of_a_kind() {
        let items = vec![
            badge_task(Stage::Tool, None, 40.0, 5_000),
            badge_task(Stage::Thinking, None, 7.0, 8_000),
        ];
        let picked = pick_island_task(&items).expect("有任务在跑");
        assert_eq!(picked.updated_ms, 8_000);
    }

    #[test]
    fn island_badge_ignores_finished_tasks_and_weak_rates() {
        // 收场的会话不上岛。
        let finished = vec![badge_task(Stage::Done, Some(1.0), 90.0, 9_000)];
        assert!(pick_island_task(&finished).is_none());

        // 速度 < 1.0 当作没有；又没真实进度时不画角标。
        let idle = badge_task(Stage::Tool, None, 0.4, 1_000);
        assert!(badge_for(0.4, live_progress(&idle)).is_none());

        // 有真实进度就够了：环还能画。
        let with_plan = badge_task(Stage::Tool, Some(0.45), 0.0, 1_000);
        let badge = badge_for(0.0, live_progress(&with_plan)).expect("有真实待办就画环");
        assert_eq!(badge.rate, 0.0);
        assert_eq!(badge.progress, Some(0.45));
    }

    #[test]
    fn island_badge_text_is_speed_only_and_progress_goes_to_the_ring() {
        // 没报计划：只有速度，没有环。
        let app = app_with(vec![badge_task(Stage::Tool, None, 176.3, 1_000)], true, true, "speed");
        assert_eq!(app.island_badge_text().as_deref(), Some("176 t/s"));
        assert_eq!(app.island_progress(), None, "没人报待办就不画环");

        // 报了计划：文字还是只有速度，完成度交给环。
        let app = app_with(vec![badge_task(Stage::Tool, Some(0.67), 176.3, 1_000)], true, true, "both");
        assert_eq!(app.island_badge_text().as_deref(), Some("176 t/s"));
        assert_eq!(app.island_progress(), Some(0.67));
    }

    #[test]
    fn island_progress_sums_every_session_that_reports_todos() {
        // 两个会话：3/4 和 1/2。合起来是 4/6（按待办条数加权），不是 0.75 和 0.5 平分。
        let mut first = badge_task(Stage::Tool, Some(0.75), 10.0, 2_000);
        first.id = "dsh:first".into();
        first.progress_items = Some((3, 4));
        let mut second = badge_task(Stage::Tool, Some(0.5), 10.0, 1_000);
        second.id = "codex:second".into();
        second.progress_items = Some((1, 2));
        // 没报待办的会话不进环。
        let mut silent = badge_task(Stage::Tool, None, 10.0, 1_500);
        silent.id = "claude:silent".into();
        // 收场的会话也不算：身上挂着的上一次 9/9 不该把环顶满。
        let mut finished = badge_task(Stage::Done, Some(1.0), 0.0, 3_000);
        finished.id = "dsh:finished".into();
        finished.progress_items = Some((9, 9));

        let app = app_with(vec![first, second, silent, finished], true, true, "sum");
        let progress = app.island_progress().expect("两个会话都报了待办");
        assert!(
            (progress - 4.0 / 6.0).abs() < 0.001,
            "总进度应按待办条数合起来，实际 {progress}"
        );
    }

    #[test]
    fn island_badge_text_uses_k_for_big_rates() {
        let app = app_with(vec![badge_task(Stage::Tool, None, 1_234.0, 1_000)], true, false, "k");
        assert_eq!(app.island_badge_text().as_deref(), Some("1.2k t/s"));
    }

    #[test]
    fn island_badge_keeps_the_ring_when_speed_is_off() {
        // 关掉速度也要能看进度：这时候角标只剩一个环、没有文字。
        let app = app_with(vec![badge_task(Stage::Tool, Some(0.67), 176.3, 1_000)], false, true, "pct");
        assert_eq!(app.island_badge_text(), None);
        assert_eq!(app.island_progress(), Some(0.67));
        let badge = app.island_badge().expect("有进度的会话就该画环");
        assert_eq!(badge.rate, 0.0);
        assert_eq!(badge.progress, Some(0.67));
    }

    #[test]
    fn island_badge_text_is_empty_when_both_switches_are_off() {
        let app = app_with(vec![badge_task(Stage::Tool, Some(0.67), 176.3, 1_000)], false, false, "off");
        assert_eq!(app.island_badge_text(), None);
    }

    #[test]
    fn island_badge_text_hides_a_rate_below_one() {
        // 0.4 t/s 是采样噪声：写出来只会让人以为卡住了。
        let app = app_with(vec![badge_task(Stage::Tool, None, 0.4, 1_000)], true, true, "weak");
        assert_eq!(app.island_badge_text(), None);
    }

    #[test]
    fn display_rows_puts_children_under_their_parent_only_when_open() {
        let mut parent = badge_task(Stage::Tool, None, 120.0, 1_000);
        parent.id = "dsh:parent".into();
        parent.source = Source::Dsh;
        let mut child = badge_task(Stage::Tool, None, 60.0, 900);
        child.id = "dsh:child".into();
        child.source = Source::Dsh;
        // `parent` 存的是裸会话 id，不是带来源前缀的 `dsh:parent`。
        child.parent = Some("parent".into());
        let items = vec![parent, child];

        let closed = display_rows(&items, |_| false);
        assert_eq!(closed.len(), 1, "折叠时子行不该出现");
        assert_eq!(closed[0].children, 1);
        assert!(!closed[0].open);

        let open = display_rows(&items, |_| true);
        assert_eq!(open.len(), 2, "展开后子行紧跟父行");
        assert_eq!(open[1].depth, 1);
        assert_eq!(open[1].task.id, "dsh:child");
    }

    #[test]
    fn display_rows_keeps_orphans_on_top() {
        // 父会话被扫描窗口滤掉时，子任务不能跟着消失。
        let mut child = badge_task(Stage::Tool, None, 60.0, 900);
        child.id = "dsh:child".into();
        child.parent = Some("gone".into());
        let items = [child];
        let rows = display_rows(&items, |_| true);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].depth, 0);
    }

    /// 混合口径：两条报了百分比、一条还不知道 —— 等权平均 (68+40)/2 = 54%，覆盖 2/3。
    #[test]
    fn ai_task_page_completed_rows_do_not_dilute_coverage() {
        let active = badge_task(Stage::Tool, Some(1.0), 0.0, 1000);
        assert_eq!(stage_text(&active), "收尾中");
        let done = badge_task(Stage::Done, None, 0.0, 900);
        assert_eq!(mixed_progress(&[active, done]), Some((1.0, 1, 1)));
    }

    #[test]
    fn ai_task_page_mixed_progress_averages_reported_percentages() {
        let mut first = badge_task(Stage::Tool, Some(0.68), 10.0, 2_000);
        first.id = "codex:first".into();
        first.meta.progress_source = "Pacer".into();
        first.meta.progress_at_ms = 2_000;
        let mut second = badge_task(Stage::Tool, Some(0.40), 10.0, 1_500);
        second.id = "dsh:second".into();
        second.meta.progress_source = "计划".into();
        second.meta.progress_at_ms = 1_500;
        let mut silent = badge_task(Stage::Tool, None, 0.0, 1_000);
        silent.id = "claude:silent".into();

        let app = app_with(vec![first, second, silent], true, true, "mixed");
        let progress = app.island_progress().expect("两条报了进度，环要画");
        assert!((progress - 0.54).abs() < 0.005, "混合总进度要等权平均，实际 {progress}");
        assert_eq!(app.island_progress_coverage(), Some((2, 3)));
    }

    #[test]
    fn ai_task_page_progress_coverage_stays_quiet_when_everyone_reports() {
        let app = app_with(vec![badge_task(Stage::Tool, Some(0.5), 10.0, 1_000)], true, true, "covered");
        assert_eq!(app.island_progress_coverage(), None);
        // 一条都没报：环不画，也就没有覆盖率可说。
        let app = app_with(vec![badge_task(Stage::Tool, None, 10.0, 1_000)], true, true, "noshare");
        assert_eq!(app.island_progress(), None);
        assert_eq!(app.island_progress_coverage(), None);
    }

    #[test]
    fn ai_task_page_hover_detail_waits_before_replacing_the_list() {
        let hover = hover_step(None, Some("dsh:a"), 1.0);
        assert_eq!(hover, Some(("dsh:a".to_string(), 1.0)));
        assert_eq!(hover_ready(hover.as_ref(), 1.2), None, "还没到 400 ms 不该掀翻列表");
        assert_eq!(hover_ready(hover.as_ref(), 1.4), Some("dsh:a"));
        // 同一个 id 接着算；换一行重新计时；指针走开就散。
        let same = hover_step(hover, Some("dsh:a"), 5.0);
        assert_eq!(same, Some(("dsh:a".to_string(), 1.0)));
        let moved = hover_step(same, Some("dsh:b"), 6.0);
        assert_eq!(moved, Some(("dsh:b".to_string(), 6.0)));
        assert_eq!(hover_step(moved, None, 7.0), None);
    }

    #[test]
    fn ai_task_page_hover_detail_shows_progress_source() {
        let mut item = task(Stage::Tool, Some(0.68));
        item.meta.progress_source = "Pacer".into();
        item.meta.progress_at_ms = 48_000;
        item.meta.originator = "orca_desktop".into();
        item.meta.action = "改 task_ui.rs".into();
        item.rate = 176.0;
        item.updated_ms = 59_000;
        item.meta.cached_input = Some(1_200);
        item.meta.input_tokens = Some(2_000);
        item.meta.context_window = Some(128_000);

        let lines = detail_lines(&item, (2, 1), 60_000, false);
        assert_eq!(lines[0], "Pacer 估计 68% · 12 秒前更新");
        assert!(lines[1].contains("Codex"), "{lines:?}");
        assert!(lines[1].contains("orca_desktop"), "{lines:?}");
        assert!(lines[1].contains("调用工具"), "{lines:?}");
        let more = lines.last().expect("除标题外至少两行");
        assert!(more.contains("2 个子任务（1 个在跑）"), "{more}");
        assert!(more.contains("176 t/s"), "{more}");
        assert!(more.contains("缓存 60%"), "{more}");
        assert!(more.contains("上下文窗口 128k"), "{more}");
    }

    #[test]
    fn ai_task_page_cache_ratio_needs_both_halves() {
        let mut item = task(Stage::Tool, Some(0.5));
        item.meta.cached_input = Some(400);
        assert_eq!(cache_ratio(&item.meta), None, "只有缓存输入、没有输入总量就不算");
        item.meta.input_tokens = Some(1_000);
        assert_eq!(cache_ratio(&item.meta), Some(0.4));
        // 缓存比输入还多说明样本不完整：不写，宁可留空也不给一个假比例。
        item.meta.cached_input = Some(2_000);
        assert_eq!(cache_ratio(&item.meta), None);
    }

    #[test]
    fn ai_task_privacy_detail_keeps_the_project_name_out() {
        let mut item = task(Stage::Tool, Some(0.5));
        item.project = "超级秘密项目".into();
        let shown = detail_lines(&item, (0, 0), 1_000, false);
        assert!(shown.iter().any(|line| line.contains("超级秘密项目")), "{shown:?}");
        let hidden = detail_lines(&item, (0, 0), 1_000, true);
        assert!(hidden.iter().all(|line| !line.contains("超级秘密项目")), "{hidden:?}");
    }

    #[test]
    fn ai_task_privacy_hiding_the_title_uses_the_redacted_name() {
        let item = task(Stage::Tool, Some(0.5));
        let shown = crate::task_meta::display_title(&item, false, false);
        assert!(shown.contains("写解析器"), "{shown}");
        let hidden = crate::task_meta::display_title(&item, true, false);
        assert!(!hidden.contains("写解析器"), "开了隐藏任务标题就不该出现标题：{hidden}");
    }

    #[test]
    fn folding_children_does_not_change_the_speed_shown() {
        let mut parent = badge_task(Stage::Tool, None, 96.0, 1_000);
        parent.id = "dsh:parent".into();
        parent.source = Source::Dsh;
        let mut child = badge_task(Stage::Tool, None, 40.0, 1_000);
        child.id = "dsh:child".into();
        child.source = Source::Dsh;
        child.parent = Some("parent".into());
        let items = vec![parent, child];

        let closed = display_rows(&items, |_| false);
        let open = display_rows(&items, |_| true);
        let folded = row_rate(&items, closed[0].task, closed[0].depth, 1_500);
        let expanded = row_rate(&items, open[0].task, open[0].depth, 1_500);
        assert!((folded - 136.0).abs() < 0.01, "父行是父子合计，实际 {folded}");
        assert!((expanded - folded).abs() < 0.01, "折叠只影响画不画子行，不影响速度");
        assert!((row_rate(&items, open[1].task, open[1].depth, 1_500) - 40.0).abs() < 0.01, "子行只报自己的");
    }

    #[test]
    fn a_quiet_task_stops_reporting_speed() {
        let mut item = badge_task(Stage::Tool, None, 120.0, 1_000);
        assert!((live_rate(&item, 5_000) - 120.0).abs() < 0.01);
        assert_eq!(live_rate(&item, 61_000), 0.0, "一分钟没动静就不该再报速度");
        item.stage = Stage::Done;
        assert_eq!(live_rate(&item, 2_000), 0.0, "收场之后本来就不报");
    }

    #[test]
    fn ai_task_page_scrolling_reaches_the_last_of_twenty_tasks() {
        let items: Vec<TaskItem> = (0..20i64)
            .map(|index| {
                let mut item = badge_task(Stage::Tool, None, 10.0, 1_000 - index);
                item.id = format!("dsh:{index:02}");
                item.source = Source::Dsh;
                item
            })
            .collect();
        let mut app = app_with(items, true, true, "scroll");
        assert_eq!(app.task_scroll_max(), 16, "20 条减一屏 4 行");
        app.task_scroll_by(5);
        assert_eq!(app.task_scroll, 5);
        app.task_scroll_by(1_000);
        assert_eq!(app.task_scroll, 16, "到底就停住，不往空处滚");
        {
            let items = app.task.items().to_vec();
            let rows = display_rows(&items, |_| false);
            let visible: Vec<&str> = rows
                .iter()
                .skip(app.task_scroll)
                .take(ROWS)
                .map(|row| row.task.id.as_str())
                .collect();
            assert!(visible.contains(&"dsh:19"), "滚到底要能看到第 20 条：{visible:?}");
        }
        app.task_scroll_by(-100);
        assert_eq!(app.task_scroll, 0, "往上滚到头顶就停住");
    }

    #[test]
    fn ai_task_page_keeps_rows_in_place_while_hovering() {
        let mut first = badge_task(Stage::Tool, None, 10.0, 1_000);
        first.id = "dsh:first".into();
        let mut second = badge_task(Stage::Tool, None, 10.0, 900);
        second.id = "dsh:second".into();
        let mut app = app_with(vec![first.clone(), second.clone()], true, true, "order");
        let items = app.task.items().to_vec();
        let mut rows = display_rows(&items, |_| false);
        app.place_rows(&mut rows);
        assert_eq!(app.task_order, vec!["dsh:first".to_string(), "dsh:second".to_string()]);

        // 有人盯着第二行：新来的「等你回复」不能把行换走，只能排在后面。
        app.task_hover = Some(("dsh:second".into(), 0.0));
        let mut waiting = badge_task(Stage::WaitingInput, None, 0.0, 2_000);
        waiting.id = "dsh:waiting".into();
        let items = vec![waiting, first, second];
        let mut rows = display_rows(&items, |_| false);
        app.place_rows(&mut rows);
        let order: Vec<&str> = rows.iter().map(|row| row.task.id.as_str()).collect();
        assert_eq!(order, vec!["dsh:first", "dsh:second", "dsh:waiting"]);

        // 没人看着了：照扫描器的顺序重排，「等你回复」的行立刻顶上第一行。
        app.task_hover = None;
        let mut rows = display_rows(&items, |_| false);
        app.place_rows(&mut rows);
        let order: Vec<&str> = rows.iter().map(|row| row.task.id.as_str()).collect();
        assert_eq!(order, vec!["dsh:waiting", "dsh:first", "dsh:second"]);
    }

    #[test]
    fn ai_task_page_shorter_list_pulls_the_scroll_back() {
        let items: Vec<TaskItem> = (0..20i64)
            .map(|index| {
                let mut item = badge_task(Stage::Tool, None, 10.0, 1_000 - index);
                item.id = format!("dsh:{index:02}");
                item.source = Source::Dsh;
                item
            })
            .collect();
        let mut app = app_with(items, true, true, "shrink");
        app.task_scroll_by(10);
        assert_eq!(app.task_scroll, 10);
        // 只剩两条：滚动位置必须跟着收回来，否则页面空一大片。
        let mut only_two = app.task.items().to_vec();
        only_two.truncate(2);
        app.task.inject(only_two);
        assert_eq!(app.task_scroll_max(), 0);
        app.task_scroll_by(0);
        assert_eq!(app.task_scroll, 0);
    }

    #[test]
    fn notifications_alone_keep_the_background_scan_alive() {
        // 两个角标都关、只开了任务提醒：还得继续扫，不然提醒永远不来。
        assert!(task_needs_background_scan(false, true));
        assert!(task_needs_background_scan(true, false));
        assert!(!task_needs_background_scan(false, false));
    }

    /// 出图用：收起态药丸上的角标到底压没压到电池/时钟，只有看图才知道。
    /// 跑法：`cargo test --lib --target x86_64-pc-windows-msvc island_badge_preview -- --ignored --test-threads=1`
    /// 图落在 `%TEMP%\daozai-badge-preview\`（或 `DAOZAI_FEATURE_PREVIEW_DIR`）。
    #[test]
    #[ignore]
    fn island_badge_preview() {
        use crate::app::{App, Env, Options, CANVAS_W, WIN_H, WIN_W};

        let dir = preview_dir("daozai-badge-preview");
        std::env::set_var("DAOZAI_DATA_DIR", dir.join("data"));

        let ppp = 2.0_f32;
        // 位置（左/右）× 有没有进度环：四种都看一眼，才知道撑开的药丸把角标挤到哪儿去了。
        for (name, side, progress) in [
            ("badge-left-speed", 0u8, false),
            ("badge-right-speed", 1u8, false),
            ("badge-left-both", 0u8, true),
            ("badge-right-both", 1u8, true),
        ] {
            let ctx = egui::Context::default();
            crate::theme::load_fonts(&ctx);
            let mut app = App::new(&ctx, Options { fetch_lyrics: false, pet_idle: 1e9 });
            app.settings.task_island_speed = true;
            app.settings.task_island_progress = progress;
            app.settings.task_badge_side = side;
            app.settings.pet = true;
            let mut item = task(Stage::Tool, progress.then_some(0.62));
            item.rate = 173.4;
            item.updated_ms = 1_000;
            app.task.inject(vec![item]);

            let mut raster = crate::preview_raster::Raster::new((CANVAS_W * ppp) as usize, (WIN_H * ppp) as usize);
            let mut t = 0.0_f64;
            let steps = 90;
            for i in 0..=steps {
                t += 1.0 / 60.0;
                let env = Env {
                    t,
                    clock: "09:41:00".into(),
                    today: "2026-11-21".into(),
                    date: "11月21日 周五".into(),
                    battery: Some(76),
                    bt_ready: true,
                    ..Default::default()
                };
                // 不给指针事件：岛保持收起态。
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(CANVAS_W, WIN_H))),
                    time: Some(t),
                    focused: true,
                    viewports: std::iter::once((egui::ViewportId::ROOT, egui::ViewportInfo { native_pixels_per_point: Some(ppp), ..Default::default() })).collect(),
                    ..Default::default()
                };
                let output = ctx.run(raw, |ctx| {
                    egui::CentralPanel::default().frame(egui::Frame::new()).show(ctx, |ui| {
                        let win = egui::Rect::from_min_size(ui.max_rect().min, egui::vec2(WIN_W, WIN_H));
                        app.frame(ui, win, &env);
                    });
                });
                raster.update_textures(&output.textures_delta);
                raster.buf.fill([0.16, 0.18, 0.24, 1.0]);
                raster.draw(&ctx.tessellate(output.shapes, output.pixels_per_point), output.pixels_per_point);
                raster.free_textures(&output.textures_delta);
                if i == steps {
                    let mut rgba = Vec::new();
                    raster.to_rgba8(&mut rgba);
                    let full = image::RgbaImage::from_raw((CANVAS_W * ppp) as u32, (WIN_H * ppp) as u32, rgba).unwrap();
                    // 只留岛那一条，左右各留出余量，方便看角标与电池/时钟的间距。
                    let x0 = ((WIN_W / 2.0 - 150.0) * ppp) as u32;
                    let shot = image::imageops::crop_imm(&full, x0, 0, (300.0 * ppp) as u32, (56.0 * ppp) as u32).to_image();
                    shot.save(dir.join(format!("{name}.png"))).unwrap();
                }
            }
        }
        println!("island badge preview -> {}", dir.display());
    }

    /// 出图用：一个父会话带两个子 agent，折叠 / 展开各一张——
    /// 缩进、「▸ 2 个子任务」和圆环有没有撞上，只有看图才知道。
    /// 跑法：`cargo test --lib --target x86_64-pc-windows-msvc ai_task_page_fold_gallery -- --ignored --test-threads=1`
    #[test]
    #[ignore]
    fn ai_task_page_fold_gallery() {
        use crate::app::{App, Env, Options, CANVAS_W, PW, WIN_H, WIN_W};

        let dir = preview_dir("daozai-task-gallery");
        std::env::set_var("DAOZAI_DATA_DIR", dir.join("data"));

        let ppp = 2.0_f32;
        let now = now_ms();
        let mut parent = task(Stage::Tool, Some(0.62));
        parent.id = "dsh:parent".into();
        parent.source = Source::Dsh;
        parent.title = "重构额度页".into();
        parent.project = "daozai".into();
        parent.model = "deepseek-v4".into();
        parent.rate = 96.0;
        parent.started_ms = now - 240_000;
        parent.updated_ms = now - 2_000;

        let mut child_a = task(Stage::Tool, Some(0.4));
        child_a.id = "dsh:child-a".into();
        child_a.source = Source::Dsh;
        child_a.parent = Some("parent".into());
        child_a.title = "改 paint.rs".into();
        child_a.project = "daozai".into();
        child_a.rate = 41.0;
        child_a.started_ms = now - 120_000;
        child_a.updated_ms = now - 1_500;

        let mut child_b = task(Stage::Thinking, None);
        child_b.id = "dsh:child-b".into();
        child_b.source = Source::Dsh;
        child_b.parent = Some("parent".into());
        child_b.title = "核对缓存命中率".into();
        child_b.project = "daozai".into();
        child_b.rate = 12.5;
        child_b.started_ms = now - 60_000;
        child_b.updated_ms = now - 800;

        for (name, open) in [("ai-task-fold-closed", false), ("ai-task-fold-open", true)] {
            let ctx = egui::Context::default();
            crate::theme::load_fonts(&ctx);
            let mut app = App::new(&ctx, Options { fetch_lyrics: false, pet_idle: 1e9 });
            app.settings.pet = false;
            app.task.inject(vec![parent.clone(), child_a.clone(), child_b.clone()]);
            // 折叠态是 App 那边存着的，出图直接翻，不必绕过 Cmd → 外壳那一段。
            if open {
                app.toggle_task_fold("dsh:parent");
            }
            app.show_page(TASK_PAGE);

            let mut raster = crate::preview_raster::Raster::new((CANVAS_W * ppp) as usize, (WIN_H * ppp) as usize);
            let mut t = 0.0_f64;
            let steps = 90;
            for i in 0..=steps {
                t += 1.0 / 60.0;
                let env = Env {
                    t,
                    clock: "09:41:00".into(),
                    today: "2026-11-21".into(),
                    date: "11月21日 周五".into(),
                    battery: Some(76),
                    bt_ready: true,
                    ..Default::default()
                };
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(CANVAS_W, WIN_H))),
                    time: Some(t),
                    focused: true,
                    viewports: std::iter::once((egui::ViewportId::ROOT, egui::ViewportInfo { native_pixels_per_point: Some(ppp), ..Default::default() })).collect(),
                    ..Default::default()
                };
                let output = ctx.run(raw, |ctx| {
                    egui::CentralPanel::default().frame(egui::Frame::new()).show(ctx, |ui| {
                        let win = egui::Rect::from_min_size(ui.max_rect().min, egui::vec2(WIN_W, WIN_H));
                        app.frame(ui, win, &env);
                    });
                });
                raster.update_textures(&output.textures_delta);
                raster.buf.fill([0.16, 0.18, 0.24, 1.0]);
                raster.draw(&ctx.tessellate(output.shapes, output.pixels_per_point), output.pixels_per_point);
                raster.free_textures(&output.textures_delta);
                if i == steps {
                    let mut rgba = Vec::new();
                    raster.to_rgba8(&mut rgba);
                    let full = image::RgbaImage::from_raw((CANVAS_W * ppp) as u32, (WIN_H * ppp) as u32, rgba).unwrap();
                    // 岛在 WIN_W 里水平居中（展开后宽 PW、高 TASK_H），四周留一点余量。
                    let left = (WIN_W - PW) / 2.0;
                    let shot = image::imageops::crop_imm(
                        &full,
                        ((left - 6.0) * ppp) as u32,
                        0,
                        ((PW + 12.0) * ppp) as u32,
                        ((TASK_H + 16.0) * ppp) as u32,
                    )
                    .to_image();
                    shot.save(dir.join(format!("{name}.png"))).unwrap();
                }
            }
        }
        println!("ai task fold gallery -> {}", dir.display());
    }
}
