use super::{App, PW, STATUS_BODY_MARGIN};
use crate::{
    christmas_desktop::{self, RendererStatus, SnowAction, SnowOptions},
    extras::{settings_card, settings_hint},
    model::{Dock, IslandShape},
    paint::{Card, H},
    sdk_spike::local::plugin_setting_switch_row,
    theme::{self, W},
};
use eframe::egui::{self, pos2, vec2, Color32, Rect};

pub(super) const PAGE_HEIGHT: f32 = 278.0;
const ICE: Color32 = Color32::from_rgb(191, 230, 255);
const PINE: Color32 = Color32::from_rgb(131, 219, 183);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Weather,
    Decorations,
    Play,
}

const GROUPS: [(Group, &str); 3] = [
    (Group::Weather, "天气"),
    (Group::Decorations, "装饰"),
    (Group::Play, "互动"),
];

#[derive(Clone, Copy, Hash)]
enum Switch {
    Desktop,
    Island,
    Pause,
    Accumulate,
    Fullscreen,
    HighFps,
    Tree,
    Lights,
    Snowman,
    PlowBreaks,
}

const WEATHER: &[(Switch, &str, &str)] = &[
    (Switch::Desktop, "桌面落雪", "飘雪、窗沿积雪和桌面装饰"),
    (Switch::Island, "岛仔积雪", "雪沿随岛体的形状与停靠位置变化"),
    (Switch::Pause, "暂停下雪", "暂时收起桌面特效，保留现有积雪"),
    (Switch::Accumulate, "地面与窗沿积雪", "关闭后雪花继续飘落"),
    (
        Switch::Fullscreen,
        "全屏时自动隐藏",
        "在对应屏幕进入全屏时隐藏桌面特效",
    ),
    (Switch::HighFps, "高帧率", "按显示器刷新节奏绘制桌面落雪"),
];

const DECORATIONS: &[(Switch, &str, &str)] = &[
    (Switch::Tree, "圣诞树", "在桌面摆放可以摇雪的树"),
    (Switch::Lights, "圣诞灯串", "点亮桌面边缘"),
    (Switch::Snowman, "戴帽雪人", "显示桌面自带的雪人"),
];

const PLOW_SWITCH: &[(Switch, &str, &str)] = &[(
    Switch::PlowBreaks,
    "铲雪车可撞散雪人",
    "开车经过雪人时把它撞成散雪",
)];

#[derive(Clone, Copy)]
enum Level {
    Snow,
    Wind,
    Depth,
}

const LEVELS: [(Level, &str, &[&str]); 3] = [
    (Level::Snow, "雪量", &["小雪", "中雪", "大雪", "暴风雪"]),
    (Level::Wind, "风力", &["无风", "微风", "阵风"]),
    (Level::Depth, "积雪厚度", &["薄", "标准", "厚", "特厚"]),
];

const TREE_ACTIONS: &[(SnowAction, &str)] = &[
    (SnowAction::ResetTree, "圣诞树靠右下角"),
    (SnowAction::MoveTree, "拖动圣诞树"),
    (SnowAction::MoveDecorations, "挪动装饰"),
];

const PLAY_ACTIONS: &[(SnowAction, &str)] = &[
    (SnowAction::ShakeTree, "摇一摇树"),
    (SnowAction::Roll, "滚一个雪球"),
    (SnowAction::StartPlow, "开铲雪车"),
    (SnowAction::ClearSnow, "清除积雪"),
    (SnowAction::ClearSnowmen, "收起手堆的雪人"),
    (SnowAction::CancelPlay, "取消当前互动"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
struct Controls {
    desktop: bool,
    island: bool,
    options: SnowOptions,
}

impl Controls {
    fn switch(&mut self, key: Switch) -> &mut bool {
        match key {
            Switch::Desktop => &mut self.desktop,
            Switch::Island => &mut self.island,
            Switch::Pause => &mut self.options.paused,
            Switch::Accumulate => &mut self.options.accumulate,
            Switch::Fullscreen => &mut self.options.hide_fullscreen,
            Switch::HighFps => &mut self.options.high_fps,
            Switch::Tree => &mut self.options.tree,
            Switch::Lights => &mut self.options.lights,
            Switch::Snowman => &mut self.options.snowman,
            Switch::PlowBreaks => &mut self.options.plow_breaks,
        }
    }

    fn level(&mut self, level: Level) -> &mut u8 {
        match level {
            Level::Snow => &mut self.options.intensity,
            Level::Wind => &mut self.options.wind,
            Level::Depth => &mut self.options.depth,
        }
    }

    fn allowed(self, action: SnowAction, status: RendererStatus) -> bool {
        if !self.desktop || !status.ready {
            return false;
        }
        match action {
            SnowAction::ClearSnow | SnowAction::ClearSnowmen | SnowAction::ResetTree => true,
            SnowAction::StopPlow => status.plow,
            SnowAction::CancelPlay => status.playing,
            _ if self.options.paused => false,
            SnowAction::ShakeTree | SnowAction::MoveTree => self.options.tree,
            SnowAction::Roll => self.options.accumulate && !status.plow,
            SnowAction::Left | SnowAction::Right => status.plow,
            _ => true,
        }
    }
}

pub(super) struct ChristmasUi {
    options: SnowOptions,
    status: RendererStatus,
    pending: Vec<SnowAction>,
    tab: Group,
}

impl Default for ChristmasUi {
    fn default() -> Self {
        Self {
            options: SnowOptions::load(),
            status: RendererStatus::default(),
            pending: Vec::new(),
            tab: Group::Weather,
        }
    }
}

impl App {
    pub fn christmas_frame_request(&mut self) -> (bool, SnowOptions, Vec<SnowAction>) {
        (
            self.plugins.christmas_effects().0,
            self.christmas.options,
            std::mem::take(&mut self.christmas.pending),
        )
    }

    pub fn christmas_renderer_state(&mut self, status: RendererStatus, snowman_knocked: bool) {
        self.christmas.status = status;
        if snowman_knocked && self.christmas.options.snowman {
            self.christmas.options.snowman = false;
            self.save_christmas_options();
        }
    }

    fn christmas_controls(&self) -> Controls {
        let (desktop, island) = self.plugins.christmas_switches();
        Controls {
            desktop,
            island,
            options: self.christmas.options,
        }
    }

    fn save_christmas_options(&mut self) {
        if let Err(error) = self.christmas.options.save() {
            self.say(format!("无法保存圣诞桌面设置：{error}"));
        }
    }

    fn apply_christmas_controls(
        &mut self,
        controls: Controls,
        before: Controls,
        ctx: &egui::Context,
    ) {
        if (controls.desktop, controls.island) != (before.desktop, before.island) {
            if let Err(error) = self
                .plugins
                .set_christmas_switches(controls.desktop, controls.island)
            {
                self.say(error.to_string());
            }
        }
        if controls.options != before.options {
            self.christmas.options = controls.options;
            self.save_christmas_options();
        }
        if controls != before {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    }

    fn christmas_action(&mut self, action: SnowAction, ctx: &egui::Context) {
        self.christmas.pending.push(action);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
        if matches!(action, SnowAction::Left | SnowAction::Right) {
            ctx.request_repaint_after(std::time::Duration::from_millis(45));
        }
    }

    pub(crate) fn christmas_settings(&mut self, ui: &mut egui::Ui) {
        let before = self.christmas_controls();
        let mut controls = before;
        let status = self.christmas.status;
        ui.add_space(12.0);
        settings_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.strong("岛体预览");
                    settings_hint(
                        ui,
                        if controls.island {
                            "岛仔积雪已开启"
                        } else {
                            "岛仔积雪已关闭"
                        },
                    );
                });
                let (rect, _) = ui.allocate_exact_size(vec2(142.0, 66.0), egui::Sense::hover());
                let dock = self.settings.dock;
                let pill = self.settings.island_shape == IslandShape::Pill;
                let (width, height) = if dock.is_side() {
                    (22.0, 50.0)
                } else {
                    (114.0, 23.0)
                };
                let center = match dock {
                    Dock::Top => pos2(rect.center().x, rect.top() + height * 0.5 + 2.0),
                    Dock::Bottom => pos2(rect.center().x, rect.bottom() - height * 0.5 - 2.0),
                    Dock::Left => pos2(rect.left() + width * 0.5 + 3.0, rect.center().y),
                    Dock::Right => pos2(rect.right() - width * 0.5 - 3.0, rect.center().y),
                };
                let body = Rect::from_center_size(center, vec2(width, height));
                let painter = ui.painter().with_clip_rect(rect);
                let fill = Color32::from_rgb(28, 52, 67);
                painter.rect_filled(rect, 8, Color32::from_rgb(14, 29, 43));
                if pill {
                    painter.rect_filled(body, 11, fill);
                } else {
                    crate::shape::fill_docked(&painter, body, dock, 4.0, 6.0, 8.0, fill, 1.0);
                }
                if controls.island {
                    let outline =
                        (!pill).then(|| crate::shape::outline_docked(body, dock, 4.0, 6.0, 8.0));
                    christmas_desktop::paint_island(
                        &painter,
                        body,
                        outline.as_deref(),
                        if pill { 11.0 } else { 8.0 },
                    );
                }
            });
        });
        ui.add_space(12.0);
        ui.strong("天气");
        settings_card(ui, |ui| {
            for (level, title, choices) in LEVELS {
                let value = controls.level(level);
                ui.horizontal(|ui| {
                    ui.add_sized([82.0, 22.0], egui::Label::new(title));
                    for (index, choice) in choices.iter().enumerate() {
                        ui.selectable_value(value, index as u8, *choice);
                    }
                });
            }
            settings_switches(ui, &mut controls, WEATHER);
        });
        ui.add_space(9.0);
        ui.strong("桌面装饰");
        settings_card(ui, |ui| {
            settings_switches(ui, &mut controls, DECORATIONS);
            self.settings_snow_actions(ui, controls, TREE_ACTIONS);
        });
        ui.add_space(9.0);
        ui.strong("桌面互动");
        settings_card(ui, |ui| {
            self.settings_snow_actions(ui, controls, PLAY_ACTIONS);
            if status.plow {
                settings_hint(ui, "长按按钮驾驶，也可以回到桌面使用方向键");
                self.settings_snow_actions(
                    ui,
                    controls,
                    &[(SnowAction::Left, "向左铲"), (SnowAction::Right, "向右铲")],
                );
            } else if status.playing {
                settings_hint(ui, "回到桌面操作，按 Esc 取消");
            }
            settings_switches(ui, &mut controls, PLOW_SWITCH);
        });
        ui.add_space(10.0);
        egui::CollapsingHeader::new("开源许可").show(ui, |ui| {
            ui.label(include_str!("../vendor/xiaotang-xmas/NOTICE"));
            ui.label(include_str!("../vendor/xiaotang-xmas/LICENSE"));
        });
        self.apply_christmas_controls(controls, before, ui.ctx());
    }

    fn settings_snow_actions(
        &mut self,
        ui: &mut egui::Ui,
        controls: Controls,
        actions: &[(SnowAction, &str)],
    ) {
        let status = self.christmas.status;
        ui.horizontal_wrapped(|ui| {
            for &(action, label) in actions {
                let (action, label) = action_label(action, label, status);
                let response =
                    ui.add_enabled(controls.allowed(action, status), egui::Button::new(label));
                if triggered(action, &response) {
                    self.christmas_action(action, ui.ctx());
                }
            }
        });
    }

    pub(super) fn christmas_page(&mut self, card: &Card, header: &Card, visible: bool) {
        let before = self.christmas_controls();
        let mut controls = before;
        let status = self.christmas.status;
        let mut c = if visible { card.clone() } else { card.ghost() };
        let mut clip = c.painter.clip_rect();
        clip.min.x = clip.min.x.max(header.pos(STATUS_BODY_MARGIN, 0.0).x);
        clip.max.x = clip.max.x.min(header.pos(PW - STATUS_BODY_MARGIN, 0.0).x);
        c.painter.set_clip_rect(clip);

        const X: f32 = 38.0;
        const WIDTH: f32 = PW - X * 2.0;
        let column = (WIDTH - 12.0) / 3.0;
        let mut tab = self.christmas.tab;
        for (index, (group, name)) in GROUPS.into_iter().enumerate() {
            if chip(
                &c,
                X + index as f32 * (column + 6.0),
                47.0,
                column,
                name,
                tab == group,
                true,
                ("christmas-tab", index),
            )
            .clicked()
            {
                tab = group;
            }
        }
        self.christmas.tab = tab;
        match tab {
            Group::Weather => {
                for (row, (level, title, choices)) in LEVELS.into_iter().enumerate() {
                    let base_y = 79.0 + 26.0 * row as f32;
                    c.text(
                        X,
                        base_y + 15.0,
                        title,
                        12.0,
                        W::Semibold,
                        theme::GRAY,
                        H::Left,
                    );
                    let width =
                        (WIDTH - 76.0 - 5.0 * (choices.len() - 1) as f32) / choices.len() as f32;
                    let selected = controls.level(level);
                    for (index, choice) in choices.iter().enumerate() {
                        let x = X + 76.0 + index as f32 * (width + 5.0);
                        if chip(
                            &c,
                            x,
                            base_y,
                            width,
                            choice,
                            *selected == index as u8,
                            true,
                            ("christmas-level", row, index),
                        )
                        .clicked()
                        {
                            *selected = index as u8;
                        }
                    }
                }
                switch_grid(&c, &mut controls, WEATHER, 164.0);
            }
            Group::Decorations => {
                switch_grid(&c, &mut controls, DECORATIONS, 82.0);
                self.christmas_action_grid(&c, controls, TREE_ACTIONS, 143.0);
            }
            Group::Play => {
                self.christmas_action_grid(&c, controls, PLAY_ACTIONS, 82.0);
                switch_grid(&c, &mut controls, PLOW_SWITCH, 150.0);
                if status.plow {
                    self.christmas_action_grid(
                        &c,
                        controls,
                        &[(SnowAction::Left, "向左铲"), (SnowAction::Right, "向右铲")],
                        189.0,
                    );
                    c.text(
                        X,
                        236.0,
                        "长按按钮驾驶，桌面方向键也可操控",
                        11.0,
                        W::Semibold,
                        theme::GRAY,
                        H::Left,
                    );
                } else if status.playing {
                    c.text(
                        X,
                        200.0,
                        "回到桌面操作，按 Esc 取消",
                        11.0,
                        W::Semibold,
                        ICE,
                        H::Left,
                    );
                } else if !controls.desktop || controls.options.paused {
                    c.text(
                        X,
                        200.0,
                        "开启桌面落雪后可开始互动",
                        11.0,
                        W::Semibold,
                        theme::GRAY,
                        H::Left,
                    );
                } else if !status.ready {
                    c.text(
                        X,
                        200.0,
                        "等待桌面落雪启动",
                        11.0,
                        W::Semibold,
                        theme::GRAY,
                        H::Left,
                    );
                }
            }
        }
        if c.live {
            self.apply_christmas_controls(controls, before, c.ui.ctx());
        }
    }

    fn christmas_action_grid(
        &mut self,
        c: &Card,
        controls: Controls,
        actions: &[(SnowAction, &str)],
        y: f32,
    ) {
        let width = (PW - 76.0 - 12.0) / 3.0;
        for (index, &(action, label)) in actions.iter().enumerate() {
            let (action, label) = action_label(action, label, self.christmas.status);
            let response = chip(
                c,
                38.0 + (index % 3) as f32 * (width + 6.0),
                y + (index / 3) as f32 * 28.0,
                width,
                label,
                action == SnowAction::StopPlow,
                controls.allowed(action, self.christmas.status),
                ("christmas-action", index, y as i32),
            );
            if triggered(action, &response) && c.live {
                self.christmas_action(action, c.ui.ctx());
            }
        }
    }
}

fn action_label<'a>(
    action: SnowAction,
    label: &'a str,
    status: RendererStatus,
) -> (SnowAction, &'a str) {
    if action == SnowAction::StartPlow && status.plow {
        (SnowAction::StopPlow, "收起铲雪车")
    } else {
        (action, label)
    }
}

fn triggered(action: SnowAction, response: &egui::Response) -> bool {
    response.clicked()
        || (matches!(action, SnowAction::Left | SnowAction::Right)
            && response.is_pointer_button_down_on())
}

fn settings_switches(
    ui: &mut egui::Ui,
    controls: &mut Controls,
    switches: &[(Switch, &str, &str)],
) {
    for &(key, title, tip) in switches {
        let value = controls.switch(key);
        if plugin_setting_switch_row(ui, title, title, tip, *value, false) {
            *value = !*value;
        }
    }
}

fn switch_grid(c: &Card, controls: &mut Controls, switches: &[(Switch, &str, &str)], y: f32) {
    let width = (PW - 76.0 - 8.0) / 2.0;
    for (index, &(key, title, tip)) in switches.iter().enumerate() {
        let value = controls.switch(key);
        let x = 38.0 + (index % 2) as f32 * (width + 8.0);
        let y = y + (index / 2) as f32 * 25.0;
        let response = c
            .hit(x, y, width, 22.0, ("christmas-switch", key))
            .on_hover_text(tip);
        if response.clicked() {
            *value = !*value;
        }
        let (hover, _) = c.hover_t(&response);
        c.fill(
            x,
            y,
            width,
            22.0,
            6.0,
            Color32::from_white_alpha((14.0 + hover * 18.0) as u8),
        );
        c.text(
            x + 10.0,
            y + 15.0,
            title,
            11.5,
            W::Semibold,
            theme::WHITE,
            H::Left,
        );
        let track = x + width - 34.0;
        c.fill(
            track,
            y + 5.0,
            24.0,
            12.0,
            6.0,
            if *value {
                PINE
            } else {
                Color32::from_white_alpha(57)
            },
        );
        let knob = if *value { 18.0 } else { 6.0 };
        c.circle(
            track + knob,
            y + 11.0,
            4.0,
            if *value {
                Color32::from_rgb(23, 62, 52)
            } else {
                ICE
            },
        );
    }
}

fn chip(
    c: &Card,
    x: f32,
    y: f32,
    width: f32,
    title: &str,
    active: bool,
    enabled: bool,
    id: impl std::hash::Hash,
) -> egui::Response {
    let surface = if enabled { c.clone() } else { c.ghost() };
    let response = surface.hit(x, y, width, 22.0, id);
    let (hover, press) = surface.hover_t(&response);
    let fill = if active {
        Color32::from_rgba_unmultiplied(99, 174, 162, 71)
    } else {
        Color32::from_white_alpha((18.0 + hover * 22.0 + press * 14.0) as u8)
    };
    surface.fill(x, y, width, 22.0, 6.0, fill);
    let ink = if !enabled {
        theme::DIM
    } else if active {
        PINE
    } else {
        theme::WHITE
    };
    surface.text(
        x + width * 0.5,
        y + 15.0,
        title,
        11.5,
        W::Semibold,
        ink,
        H::Center,
    );
    response
}
