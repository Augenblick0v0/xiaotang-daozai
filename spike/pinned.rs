use super::{fail, fs, valid_id, LocalPlugins, Path, Result, Surface};
use crate::{
    plugin_canvas::Canvas,
    plugin_canvas_ui::{self, CanvasTheme},
    plugin_status::{StatusCountdown, StatusCounter},
};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

#[path = "pinned_payroll.rs"]
mod payroll;

const ORDER_LIMIT: u64 = 64 * 1024;
const ROTATION: Duration = Duration::from_secs(8);
const MASKED_VALUE: &str = "••••";
// Avoid reducing an ordinary 12–14 point label below about 8–9 points.
const MIN_LEGACY_SIDE_SCALE: f32 = 2.0 / 3.0;
const ORDER_FILE: &str = "island-pinned.json";

#[derive(Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pinned {
    text: Option<String>,
    value: Option<PinnedValue>,
    icon: Option<PinnedIcon>,
    #[serde(default)]
    sensitive: bool,
    primary: Option<PinnedPrimary>,
    canvas: Option<Slides>,
    side_canvas: Option<Slide>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum PinnedPrimary {
    View { view: String, item: Option<String> },
    Action { action: String, label: String },
    #[serde(skip)]
    Page,
}

impl PinnedPrimary {
    fn valid(&self) -> bool {
        use crate::plugin_status::valid_control_id;
        match self {
            Self::View { view, item } => valid_control_id(view)
                && item.as_deref().is_none_or(|item| valid_text(item, 128)),
            Self::Action { action, label } => valid_control_id(action) && valid_text(label, 6),
            Self::Page => true,
        }
    }
}

#[derive(Clone, PartialEq)]
struct Slide {
    width: f32,
    canvas: Arc<Canvas>,
    fit_width: bool,
    primary: Option<PinnedPrimary>,
}

impl Slide {
    fn scrolls_on_pin(&self) -> bool {
        self.fit_width && plugin_canvas_ui::has_pinned_text_flow(&self.canvas.nodes)
    }
}

impl<'de> Deserialize<'de> for Slide {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> std::result::Result<Self, D::Error> {
        use serde::de::Error;
        let mut value = serde_json::Value::deserialize(input)?;
        let primary = value.as_object_mut().and_then(|fields| fields.remove("primary"))
            .map(serde_json::from_value).transpose().map_err(Error::custom)?;
        let fit_width = value.as_object_mut()
            .and_then(|fields| fields.remove("fit_width"))
            .map(|value| value.as_bool().ok_or_else(|| Error::custom("常驻画布 fit_width 须为布尔值")))
            .transpose()?
            .unwrap_or(false);
        let (width, canvas) = Canvas::parse_pinned(value).map_err(Error::custom)?;
        Ok(Self { width, canvas: Arc::new(canvas), fit_width, primary })
    }
}

#[derive(Clone, PartialEq, Deserialize)]
#[serde(untagged)]
enum Slides {
    Single(Slide),
    Rotation(Vec<Slide>),
}

impl Slides {
    fn all(&self) -> &[Slide] {
        match self {
            Self::Single(slide) => std::slice::from_ref(slide),
            Self::Rotation(slides) => slides,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PinnedIcon {
    Clock,
    Chart,
    Coin,
    Calendar,
    Cup,
    Cloud,
}

#[derive(Clone, PartialEq, Deserialize)]
#[serde(untagged)]
enum PinnedValue {
    Text(String),
    Number(f64),
    Live(LiveValue),
}

#[derive(Clone, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LiveValue {
    Counter(StatusCounter),
    Countdown(StatusCountdown),
}

fn valid_text(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.chars().count() <= max && !text.chars().any(char::is_control)
}

impl Pinned {
    fn primary_entries(&self) -> impl Iterator<Item = &PinnedPrimary> {
        self.primary.iter().chain(self.canvas.iter().flat_map(Slides::all)
            .chain(self.side_canvas.iter()).filter_map(|slide| slide.primary.as_ref()))
    }

    pub(super) fn valid(&self) -> bool {
        if !self.primary_entries().all(PinnedPrimary::valid) {
            return false;
        }
        if let Some(slides) = &self.canvas {
            return !slides.all().is_empty() && self.text.is_none()
                && self.value.is_none() && self.icon.is_none();
        }
        self.side_canvas.is_none() && self.text.as_deref().is_some_and(|text| valid_text(text, 12))
            && self.value.as_ref().is_none_or(|value| match value {
                PinnedValue::Text(text) => valid_text(text, 24),
                PinnedValue::Number(number) => number.is_finite(),
                PinnedValue::Live(LiveValue::Counter(counter)) => counter.valid(),
                PinnedValue::Live(LiveValue::Countdown(countdown)) => countdown.valid(),
            })
    }

    pub(super) fn validate_primary(&self, package: &super::Package, status: Option<&crate::plugin_status::PluginStatus>) -> Result<()> {
        for primary in self.primary_entries() {
            if !package.manifest.has_surface(Surface::StatusPage) {
                return Err(fail("常驻快捷入口需要声明 status.page"));
            }
            if let PinnedPrimary::Action { action, label } = primary {
                if !package.manifest.has_capability("action") {
                    return Err(fail("常驻快捷动作需要声明 action"));
                }
                if !status.is_some_and(|status| status.actions.iter().any(|a| &a.id == action && &a.label == label)) {
                    return Err(fail("常驻快捷动作的 action 和 label 须与本次 status.actions 中的按钮一致"));
                }
            }
        }
        Ok(())
    }

    pub(super) fn validate_canvas(&self, package: &super::Package) -> Result<()> {
        if let Some(slides) = &self.canvas {
            if !package.manifest.supports_canvas_images() {
                return Err(fail("常驻画布需要页面管理的常驻组件或 status.canvas"));
            }
            for slide in slides.all().iter().chain(self.side_canvas.iter()) {
                slide.canvas.validate_images(|name| package.canvas_images.contains_key(name))
                    .map_err(|error| fail(&error))?;
            }
        }
        Ok(())
    }

    fn reserve_width(&self, ui: &eframe::egui::Ui) -> f32 {
        if let Some(slides) = &self.canvas {
            let slides = slides.all();
            let declared = slides.iter().map(|slide| slide.width).fold(0.0, f32::max);
            if self.sensitive || slides.iter().any(|slide| !slide.fit_width) {
                return declared;
            }
            return slides.iter().map(|slide| {
                // 绑定值可在插件输出不变时继续增长。
                if slide.canvas.binds.is_empty() {
                    plugin_canvas_ui::pinned_content_width(ui, &slide.canvas, slide.width)
                } else {
                    slide.width
                }
            }).fold(0.0, f32::max);
        }
        if !self.sensitive && match &self.value {
            Some(PinnedValue::Live(LiveValue::Counter(counter))) => !counter.sensitive,
            Some(PinnedValue::Live(LiveValue::Countdown(_))) => true,
            _ => false,
        } {
            return 156.0;
        }
        let (mut display, _) = self.display_slide(chrono::Utc::now(), 0);
        display.measure_width(ui);
        display.width(156.0)
    }

    fn page_count(&self) -> usize {
        self.canvas.as_ref().map_or(1, |slides| slides.all().len())
    }

    fn masked(&self) -> bool {
        self.sensitive || matches!(&self.value,
            Some(PinnedValue::Live(LiveValue::Counter(counter))) if counter.sensitive)
    }

    #[cfg(test)]
    fn display(&self, now: chrono::DateTime<chrono::Utc>) -> (PinnedDisplay, Option<Duration>) {
        self.display_slide(now, 0)
    }

    fn display_slide(&self, now: chrono::DateTime<chrono::Utc>, index: usize) -> (PinnedDisplay, Option<Duration>) {
        let second = now.timestamp();
        let title = self.text.clone().unwrap_or_default();
        let hide = self.masked();
        let (text, value, next) = if hide {
            if self.value.is_some() {
                (title, Some(MASKED_VALUE.into()), None)
            } else {
                (MASKED_VALUE.into(), None, None)
            }
        } else {
            let (value, next) = match &self.value {
                None => (None, None),
                Some(PinnedValue::Text(text)) => (Some(text.clone()), None),
                Some(PinnedValue::Number(number)) => (Some(number.to_string()), None),
                Some(PinnedValue::Live(LiveValue::Counter(counter))) => {
                    (Some(counter.value_at(second)), counter.repaint_at(second))
                }
                Some(PinnedValue::Live(LiveValue::Countdown(countdown))) => (
                    Some(countdown.value_at(second)),
                    countdown.repaint_at(second),
                ),
            };
            (title, value, next)
        };
        let display = PinnedDisplay {
            text,
            value,
            icon: self.icon,
            plugin: String::new(),
            primary: self.primary.as_ref().filter(|_| !hide).cloned(),
            masked: hide,
            images: BTreeMap::new(),
            slide: self.canvas.as_ref().filter(|_| !hide).map(|slides| slides.all()[index].clone()),
            side_slide: self.side_canvas.as_ref().filter(|_| !hide).cloned(),
            slide_width: self.canvas.as_ref().map(|slides| {
                slides.all().iter().map(|slide| slide.width).fold(0.0, f32::max)
            }),
            elapsed: Duration::ZERO,
            preview: false,
        };
        (
            display,
            next.map(|deadline| {
                Duration::from_millis((deadline * 1000 - now.timestamp_millis()).max(1) as u64)
            }),
        )
    }
}

pub(crate) struct PinnedDisplay {
    pub text: String,
    pub value: Option<String>,
    pub icon: Option<PinnedIcon>,
    pub(crate) plugin: String,
    primary: Option<PinnedPrimary>,
    masked: bool,
    images: super::canvas_images::CanvasImages,
    slide: Option<Slide>,
    side_slide: Option<Slide>,
    slide_width: Option<f32>,
    elapsed: Duration,
    preview: bool,
}

#[derive(Clone)]
struct PinnedPress {
    target: PinnedPrimary,
    rect: eframe::egui::Rect,
    last_pass: u64,
}

impl PinnedDisplay {
    pub(crate) fn measure_width(&mut self, ui: &eframe::egui::Ui) {
        let now = chrono::Utc::now();
        if let Some(counter) = self.payroll_counter(now) {
            self.slide_width = Some(payroll::width(ui, counter, now));
        } else if let Some(slide) = &self.slide {
            if slide.fit_width {
                self.slide_width = Some(plugin_canvas_ui::pinned_content_width(ui, &slide.canvas, slide.width));
            }
        } else if self.slide_width.is_none() {
            use crate::theme::W;
            let card = crate::paint::Card::new(ui, eframe::egui::Pos2::ZERO, ui.clip_rect());
            let label = self.caption();
            self.slide_width = Some((card.text_w(&label, 11.0, W::Semibold)
                + if self.icon.is_some() { 20.0 } else { 4.0 }).clamp(24.0, 156.0));
        }
    }

    pub(crate) fn width(&self, available: f32) -> f32 {
        self.slide_width.map_or(available, |width| width.min(available))
    }

    pub(crate) fn side_width(&self, available: f32) -> f32 {
        self.side_slide.as_ref().map_or_else(|| self.width(available), |slide| slide.width.min(available))
    }

    fn canvas_for_dock(&self, vertical: bool) -> Option<&Slide> {
        if vertical {
            self.side_slide.as_ref().or(self.slide.as_ref())
        } else {
            self.slide.as_ref()
        }
    }

    fn target(&self, vertical: bool) -> &PinnedPrimary {
        self.canvas_for_dock(vertical).and_then(|slide| slide.primary.as_ref())
            .or(self.primary.as_ref()).unwrap_or(&PinnedPrimary::Page)
    }

    fn press_id(&self) -> eframe::egui::Id {
        eframe::egui::Id::new(("pinned-primary-press", &self.plugin))
    }

    fn active_press(&self, ctx: &eframe::egui::Context) -> Option<PinnedPress> {
        if ctx.input(|i| !i.pointer.primary_pressed() && (i.pointer.primary_down() || i.pointer.primary_released())) {
            let pass = ctx.cumulative_pass_nr();
            ctx.data(|data| data.get_temp::<PinnedPress>(self.press_id()))
                .filter(|press| pass.saturating_sub(press.last_pass) <= 1)
        } else {
            None
        }
    }

    pub(crate) fn content_height(&self, vertical: bool) -> f32 {
        self.canvas_for_dock(vertical).map_or(crate::plugin_canvas::PINNED_DEFAULT_HEIGHT, |slide| slide.canvas.height)
    }

    pub(crate) fn entry_rect(&self, card: &crate::paint::Card, x: f32, y: f32, width: f32, vertical: bool) -> Option<eframe::egui::Rect> {
        if !card.live || self.preview || self.masked || width <= 0.0 { return None; }
        if let Some(press) = self.active_press(card.ui.ctx()) {
            let rect = press.rect.intersect(card.painter.clip_rect());
            return (press.target != PinnedPrimary::Page && rect.is_positive()).then_some(rect);
        }
        let height = if vertical { crate::side_dock::PINNED_HEIGHT } else { self.content_height(false) };
        let rect = card.rect(x - width / 2.0, y - height / 2.0, width, height)
            .intersect(card.painter.clip_rect());
        (self.target(vertical) != &PinnedPrimary::Page && rect.is_positive()).then_some(rect)
    }

    fn interact(&self, card: &crate::paint::Card, x: f32, y: f32, width: f32, height: f32, vertical: bool)
        -> (Option<PinnedPrimary>, Option<PinnedPrimary>)
    {
        use eframe::egui::{CursorIcon, Id, Sense};
        if !card.live || self.preview || width <= 0.0 { return (None, None); }
        let ctx = card.ui.ctx();
        let press = self.active_press(ctx);
        let target = press.as_ref().map_or_else(|| self.target(vertical), |press| &press.target);
        // 按住时数据转为敏感，立即撤下旧动作的标签和点击。
        if self.masked && *target != PinnedPrimary::Page {
            ctx.data_mut(|data| data.remove::<PinnedPress>(self.press_id()));
            return (None, None);
        }
        let height = if vertical && *target != PinnedPrimary::Page { crate::side_dock::PINNED_HEIGHT } else { height };
        let rect = press.as_ref().map(|press| press.rect).unwrap_or_else(|| {
            card.rect(x - width / 2.0, y - height / 2.0, width, height)
        }).intersect(card.painter.clip_rect());
        let response = card.ui.interact(rect, Id::new(("card", true, ("plugin-pinned", &self.plugin))), Sense::click());
        let (pressed, release, down, pos) = ctx.input(|i| (
            i.pointer.primary_pressed(), i.pointer.primary_released(), i.pointer.primary_down(), i.pointer.interact_pos()
        ));
        let inside = pos.is_some_and(|pos| rect.contains(pos));
        let hover = (*target != PinnedPrimary::Page && inside && response.hovered()).then(|| target.clone());
        let released_here = (pressed || press.is_some()) && (inside || *target == PinnedPrimary::Page);
        let click = (response.clicked() && (!release || released_here)).then(|| target.clone());
        if down && (press.is_some() || pressed && inside && response.is_pointer_button_down_on()) {
            let press = PinnedPress { target: target.clone(), rect, last_pass: ctx.cumulative_pass_nr() };
            ctx.data_mut(|data| data.insert_temp(self.press_id(), press));
        } else if !down || pressed {
            ctx.data_mut(|data| data.remove::<PinnedPress>(self.press_id()));
        }
        if let Some(target) = &hover {
            let response = response.on_hover_cursor(CursorIcon::PointingHand);
            if let PinnedPrimary::Action { label, .. } = target {
                response.on_hover_text(label);
            }
        }
        (click, hover)
    }

    fn paint_hover(&self, card: &crate::paint::Card, x: f32, y: f32, width: f32, vertical: bool, hover: Option<&PinnedPrimary>) {
        let Some(target) = hover else { return };
        use crate::{paint::H, theme::{self, W}};
        use eframe::egui::Color32;
        let h = if vertical { crate::side_dock::PINNED_HEIGHT } else { self.content_height(false) };
        let left = x - width / 2.0;
        let top = y - h / 2.0;
        if let PinnedPrimary::Action { label, .. } = target {
            card.fill(left, top, width, h, 6.0, Color32::from_gray(38));
            let card = card.clipped(left, top, width, h);
            let label = card.fit(label, 10.5, W::Semibold, (width - 3.0).max(0.0));
            card.centered_text(x, y, &label, 10.5, W::Semibold, theme::WHITE, H::Center);
        } else {
            card.fill(left, top, width, h, 6.0, Color32::from_white_alpha(24));
        }
        card.stroke(left, top, width, h, 6.0, 1.0, Color32::from_white_alpha(96));
    }

    pub(crate) fn caption(&self) -> String {
        self.value.as_ref().map_or_else(
            || self.text.clone(),
            |value| format!("{}  {value}", self.text),
        )
    }

    fn payroll_counter(&self, now: chrono::DateTime<chrono::Utc>) -> Option<&crate::plugin_canvas::live::Counter> {
        use crate::plugin_canvas::{live::Binding, Kind};
        if self.plugin != "daozai.live-pay" {
            return None;
        }
        let canvas = &self.slide.as_ref()?.canvas;
        let Binding::Counter { counter } = canvas.binds.get("cash")? else {
            return None;
        };
        (counter.decimals == 2
            && (0.0..=10_000_000.0).contains(&counter.sample(now.timestamp()).0)
            && canvas.nodes.iter().any(|node| {
                node.roll && matches!(&node.kind, Kind::Text { text, .. } if text == "{cash}")
            })).then_some(counter)
    }

    pub(crate) fn draw(
        &self,
        card: &crate::paint::Card,
        x: f32,
        y: f32,
        width: f32,
        vertical: bool,
        theme: CanvasTheme,
    ) -> (Option<PinnedPrimary>, Option<Duration>, bool) {
        self.draw_at(card, x, y, width, vertical, theme, chrono::Utc::now())
    }

    fn needs_side_fallback(&self, width: f32, now: chrono::DateTime<chrono::Utc>) -> bool {
        if self.side_slide.is_some() || self.payroll_counter(now).is_some() {
            return false;
        }
        self.slide.as_ref().is_some_and(|slide| {
            let natural = if slide.fit_width { self.slide_width.unwrap_or(slide.width) } else { slide.width };
            !slide.scrolls_on_pin() && width < natural * MIN_LEGACY_SIDE_SCALE
        })
    }

    pub(crate) fn draw_side(
        &self,
        card: &crate::paint::Card,
        x: f32,
        y: f32,
        width: f32,
        theme: CanvasTheme,
        name: Option<&str>,
        icon: Option<&super::NavigationIcon>,
    ) -> (Option<PinnedPrimary>, Option<Duration>, bool) {
        let now = chrono::Utc::now();
        // Keep the chosen representation as the side pill widens and fades on expansion.
        let collapsed_width = self.side_width(crate::side_dock::SIDE_BAR_W);
        let Some(name) = name.filter(|_| width > 0.0 && self.needs_side_fallback(collapsed_width, now)) else {
            return self.draw_at(card, x, y, width, true, theme, now);
        };
        // Canvas outputs do not have a safe structured value to re-use here.
        // Only draw package metadata; the real contents remain in the plugin page.
        use crate::{paint::H, theme::{self, W}};
        let height = crate::side_dock::PINNED_HEIGHT;
        let hit_width = if self.target(true) == &PinnedPrimary::Page { width.min(collapsed_width) } else { width };
        let (hit, hover) = self.interact(card, x, y, hit_width, height, true);
        let width = width.min(collapsed_width);
        let card = card.clipped(x - width / 2.0, y - height / 2.0, width, height);
        let ink = theme::WHITE;
        let icon_y = y - 7.0;
        if let Some(icon) = icon {
            plugin_canvas_ui::draw_navigation_icon(
                &card.painter, card.rect(x - 8.0, icon_y - 8.0, 16.0, 16.0),
                icon.commands(), ink,
            );
        } else {
            card.seg((x - 5.0, icon_y + 4.0), (x - 5.0, icon_y + 1.0), 1.7, ink);
            card.seg((x, icon_y + 4.0), (x, icon_y - 4.0), 1.7, ink);
            card.seg((x + 5.0, icon_y + 4.0), (x + 5.0, icon_y - 1.0), 1.7, ink);
        }
        let size = 10.5;
        let label = card.fit(name, size, W::Semibold, (width - 4.0).max(0.0));
        card.centered_text(x, y + 10.0, &label, size, W::Semibold, ink, H::Center);
        self.paint_hover(&card, x, y, width, true, hover.as_ref());
        (hit, None, false)
    }

    fn draw_at(
        &self,
        card: &crate::paint::Card,
        x: f32,
        y: f32,
        width: f32,
        vertical: bool,
        theme: CanvasTheme,
        now: chrono::DateTime<chrono::Utc>,
    ) -> (Option<PinnedPrimary>, Option<Duration>, bool) {
        if width <= 0.0 { return (None, None, false); }
        let height = if vertical && self.side_slide.is_none() && self.payroll_counter(now).is_some() {
            crate::side_dock::PINNED_HEIGHT
        } else { self.content_height(vertical) };
        let (click, hover) = self.interact(card, x, y, width, height, vertical);
        let (repaint, animating) = self.paint_content(card, x, y, width, vertical, theme, now);
        self.paint_hover(card, x, y, width, vertical, hover.as_ref());
        (click, repaint, animating)
    }

    fn paint_content(
        &self, card: &crate::paint::Card, x: f32, y: f32, width: f32, vertical: bool,
        theme: CanvasTheme, now: chrono::DateTime<chrono::Utc>,
    ) -> (Option<Duration>, bool) {
        use crate::{
            app,
            paint::{self, H},
            theme::{self, W},
        };
        let dedicated_side = vertical && self.side_slide.is_some();
        let payroll = if dedicated_side { None } else { self.payroll_counter(now) };
        if let Some(counter) = payroll {
            return payroll::draw(card, x, y, width, vertical, theme, counter, now);
        }
        if let Some(slide) = self.canvas_for_dock(vertical) {
            let natural = if slide.fit_width && !dedicated_side {
                self.slide_width.unwrap_or(slide.width)
            } else {
                slide.width
            };
            let scrolling = slide.scrolls_on_pin();
            let canvas_width = if !vertical || scrolling { natural.min(width) } else { natural };
            let card = if vertical { card.scaled(x, y, (width / canvas_width).min(1.0)) } else { card.clone() };
            let height = slide.canvas.height;
            let area = card.rect(x - canvas_width / 2.0, y - height / 2.0, canvas_width, height);
            let surface = if self.preview { "pinned-preview" } else { "pinned" };
            return plugin_canvas_ui::draw_pinned(&card, &format!("{}:{surface}", self.plugin), &slide.canvas, area, theme, self.elapsed, |name, pixels, fit| {
                    self.images.get(name)?.texture(card.ui.ctx(), name, pixels, fit)
                });
        }
        let icon = self.icon.map(|icon| match icon {
            PinnedIcon::Clock => app::FOCUS_PAGE,
            PinnedIcon::Chart => app::PERFORMANCE_PAGE,
            PinnedIcon::Coin => app::QUOTA_PAGE,
            PinnedIcon::Calendar => app::CALENDAR_PAGE,
            PinnedIcon::Cup => app::WATER_PAGE,
            PinnedIcon::Cloud => app::WEATHER_PAGE,
        });
        if vertical {
            if let Some(page) = icon {
                paint::page_shortcut_icon(card, page, x, y - 13.0, theme::WHITE);
            }
            let title = card.fit(&self.text, 9.0, W::Regular, width - 6.0);
            let split = self.value.is_some() || icon.is_some();
            card.centered_text(
                x,
                y - if split { 1.0 } else { 0.0 },
                &title,
                9.0,
                W::Regular,
                theme::WHITE,
                H::Center,
            );
            if let Some(value) = &self.value {
                let value = card.fit(value, 9.0, W::Semibold, width - 6.0);
                card.centered_text(
                    x,
                    y + 11.0,
                    &value,
                    9.0,
                    W::Semibold,
                    theme::WHITE,
                    H::Center,
                );
            }
        } else {
            let card = card.clipped(x - width / 2.0, y - 11.0, width, 22.0);
            let size = 11.0;
            let inset = if icon.is_some() { 16.0 } else { 0.0 };
            let room = width - inset - 4.0;
            let caption = self.caption();
            let label = if card.text_w(&caption, size, W::Semibold) <= room + 0.01 {
                caption
            } else if let Some(value) = &self.value {
                let value = card.fit(value, size, W::Semibold, room * 0.66);
                let label = card.fit(
                    &self.text,
                    size,
                    W::Semibold,
                    room - card.text_w(&value, size, W::Semibold) - card.text_w("  ", size, W::Semibold),
                );
                format!("{label}  {value}")
            } else {
                card.fit(&self.text, size, W::Semibold, room)
            };
            let left = x - (card.text_w(&label, size, W::Semibold) + inset) / 2.0;
            if let Some(page) = icon {
                paint::page_shortcut_icon(&card, page, left + 5.0, y, theme::WHITE);
            }
            card.centered_text(
                left + inset,
                y,
                &label,
                size,
                W::Semibold,
                theme::WHITE,
                H::Left,
            );
        }
        (None, false)
    }
}

#[derive(Default)]
pub(super) struct PinnedState {
    pub(super) order: Vec<String>,
    pub(super) output: BTreeMap<String, Pinned>,
    started: BTreeMap<String, Instant>,
    reserve_width: Option<(f32, f32)>,
}

impl PinnedState {
    pub(super) fn offers_primary(&self, id: &str, matches: impl Fn(&PinnedPrimary) -> bool) -> bool {
        let Some(output) = self.output.get(id) else { return false };
        if output.masked() || !self.order.iter().any(|pinned| pinned == id) { return false; }
        match &output.canvas {
            Some(slides) => slides.all().iter().chain(output.side_canvas.iter())
                .filter_map(|slide| slide.primary.as_ref().or(output.primary.as_ref())).any(matches),
            None => output.primary.as_ref().is_some_and(matches),
        }
    }

    pub(super) fn open(dir: &Path) -> Self {
        let order = super::bounded(&dir.join(ORDER_FILE), ORDER_LIMIT)
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<String>>(&text).ok())
            .unwrap_or_default();
        let mut clean = Vec::new();
        for id in order.into_iter().filter(|id| valid_id(id)) {
            if !clean.contains(&id) {
                clean.push(id);
            }
        }
        Self {
            order: clean,
            ..Self::default()
        }
    }

    pub(super) fn save(&mut self, dir: &Path, order: Vec<String>) -> Result<()> {
        let encoded = serde_json::to_vec(&order)?;
        if encoded.len() as u64 > ORDER_LIMIT {
            return Err(fail("岛上常驻顺序文件超出大小限制"));
        }
        crate::model::atomic_write(&dir.join(ORDER_FILE), &encoded)?;
        self.order = order;
        self.reserve_width = None;
        Ok(())
    }

    pub(super) fn set_output(&mut self, id: &str, value: Option<&Pinned>) {
        if self.output.get(id) == value {
            return;
        }
        if let Some(value) = value {
            self.output.insert(id.into(), value.clone());
        } else {
            self.output.remove(id);
        }
        if self.order.iter().any(|pinned| pinned == id) {
            self.reserve_width = None;
        }
    }

    pub(super) fn retain_outputs(&mut self, mut keep: impl FnMut(&str) -> bool) {
        let count = self.output.len();
        self.output.retain(|id, _| keep(id));
        if self.output.len() != count {
            self.reserve_width = None;
        }
    }

    fn reserved_width(&mut self, ui: &eframe::egui::Ui) -> f32 {
        let scale = ui.ctx().pixels_per_point();
        if let Some((previous_scale, width)) = self.reserve_width {
            if scale == previous_scale {
                return width;
            }
        }
        let width = self.order.iter()
            .filter_map(|id| self.output.get(id))
            .map(|output| output.reserve_width(ui) + 12.0)
            .sum();
        self.reserve_width = Some((scale, width));
        width
    }

    fn displays(
        &mut self,
        suppressed: bool,
        instant: Instant,
        now: chrono::DateTime<chrono::Utc>,
    ) -> (Vec<PinnedDisplay>, Option<Duration>) {
        if suppressed {
            return (Vec::new(), None);
        }
        self.started.retain(|id, _| self.order.contains(id) && self.output.contains_key(id));
        let mut displays = Vec::new();
        let mut next = None;
        for id in &self.order {
            let Some(output) = self.output.get(id) else { continue };
            let elapsed = instant.saturating_duration_since(*self.started.entry(id.clone()).or_insert(instant));
            let turn = (elapsed.as_secs() / ROTATION.as_secs()) as usize;
            let count = output.page_count();
            let (mut display, update) = output.display_slide(now, turn % count);
            display.plugin.clone_from(id);
            let turn_elapsed = Duration::from_millis((elapsed.as_millis() % ROTATION.as_millis()) as u64);
            display.elapsed = ROTATION.mul_f64((turn / count) as f64) + turn_elapsed;
            let rotate = (count > 1).then(|| ROTATION - turn_elapsed);
            next = next.into_iter().chain(update).chain(rotate).min();
            displays.push(display);
        }
        (displays, next)
    }
}

impl LocalPlugins {
    pub(crate) fn pinned_reserved_width(&mut self, ui: &eframe::egui::Ui) -> f32 {
        self.pinned.reserved_width(ui)
    }

    pub(crate) fn pinned_displays(
        &mut self,
        suppressed: bool,
    ) -> (Vec<PinnedDisplay>, Option<Duration>) {
        let (mut displays, update) = self.pinned.displays(suppressed, Instant::now(), chrono::Utc::now());
        displays.retain_mut(|display| self.attach_pinned_images(display));
        (displays, update)
    }

    fn attach_pinned_images(&self, display: &mut PinnedDisplay) -> bool {
        if display.slide.is_some() {
            let Some(package) = self.records.get(&display.plugin).and_then(|record| record.package.as_ref()) else {
                return false;
            };
            display.images.clone_from(&package.canvas_images);
        }
        true
    }

    pub(crate) fn pinned_preview(&self, id: &str, ui: &eframe::egui::Ui) -> Option<PinnedDisplay> {
        let (mut display, _) = self.pinned.output.get(id)?.display_slide(chrono::Utc::now(), 0);
        display.plugin = id.into();
        display.preview = true;
        if !self.attach_pinned_images(&mut display) { return None; }
        display.measure_width(ui);
        Some(display)
    }

    pub(crate) fn pinned_items(&self) -> impl Iterator<Item = (&str, &str)> {
        self.pinned.order.iter().filter_map(|id| self.pinned_name(id).map(|name| (id.as_str(), name)))
    }

    pub(crate) fn pinned_name(&self, id: &str) -> Option<&str> {
        let package = self.records.get(id)?.package.as_ref()?;
        package
            .manifest
            .has_surface(Surface::IslandPinned)
            .then_some(package.manifest.name.as_str())
    }

    pub(super) fn set_pinned(&mut self, id: &str, enabled: bool) -> Result<()> {
        let mut order = self.pinned.order.clone();
        if enabled {
            if self.pinned_name(id).is_none() {
                return Err(fail("此插件未声明岛上常驻位"));
            }
            if order.iter().any(|item| item == id) {
                return Ok(());
            }
            order.push(id.to_owned());
        } else {
            order.retain(|item| item != id);
            if order == self.pinned.order {
                return Ok(());
            }
        }
        self.pinned.save(&self.dir, order)
    }

    pub(super) fn restore_pins(&mut self) {
        let mut order = self.pinned.order.clone();
        order.retain(|id| self.pinned_name(id).is_some());
        if order != self.pinned.order {
            if let Err(error) = self.pinned.save(&self.dir, order.clone()) {
                self.notice = error.to_string();
            }
            self.pinned.order = order;
            self.pinned.reserve_width = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, Env, Options, TODO_PAGE, WIN_H, WIN_W};
    use eframe::egui;
    use serde_json::json;

    #[test]
    fn pinned_primary_validates_the_two_click_forms() {
        let valid = |primary| serde_json::from_value::<Pinned>(json!({"text":"待办","primary":primary}))
            .is_ok_and(|pinned| pinned.valid());
        assert!(valid(json!({"view":"today"})));
        assert!(valid(json!({"view":"tasks","item":"待办-42"})));
        assert!(valid(json!({"action":"copy_1","label":"复制"})));
        for malformed in [
            json!({}), json!({"view":"today","action":"copy","label":"复制"}),
            json!({"view":"today","plugin":"another"}), json!({"view":"other:today"}),
            json!({"view":"tasks","item":" "}), json!({"view":"tasks","item":"字".repeat(129)}),
            json!({"action":"copy"}), json!({"action":"copy","label":"字".repeat(7)}),
        ] {
            assert!(!valid(malformed));
        }
    }

    #[test]
    fn pinned_primary_follows_the_displayed_canvas_and_privacy() -> Result<()> {
        let root = json!({"view":"all"});
        let first = json!({"view":"tasks","item":"today"});
        let side = json!({"action":"copy","label":"复制"});
        let mut output = json!({"primary":root, "canvas":[
            {"width":80,"nodes":[],"primary":first}, {"width":64,"nodes":[]}
        ]});
        let now = chrono::Utc::now();
        let target = |output: &serde_json::Value, slide, vertical| -> Result<PinnedPrimary> {
            Ok(serde_json::from_value::<Pinned>(output.clone())?.display_slide(now, slide).0.target(vertical).clone())
        };
        let parse = |value| serde_json::from_value::<PinnedPrimary>(value).unwrap();
        assert_eq!(target(&output, 0, true)?, parse(first.clone()));
        assert_eq!(target(&output, 1, false)?, parse(root.clone()));
        output["side_canvas"] = json!({"width":32,"nodes":[]});
        assert_eq!(target(&output, 0, true)?, parse(root));
        output["side_canvas"]["primary"] = side.clone();
        assert_eq!(target(&output, 0, false)?, parse(first.clone()));
        assert_eq!(target(&output, 1, true)?, parse(side));
        let mut state = PinnedState::default();
        let id = "example.targets";
        state.order.push(id.into());
        let inherited = target(&output, 1, false)?;
        let pin = |output: &serde_json::Value| serde_json::from_value::<Pinned>(output.clone());
        state.set_output(id, Some(&pin(&output)?));
        assert!(state.offers_primary(id, |primary| primary == &inherited));
        output["canvas"][1]["primary"] = first;
        state.set_output(id, Some(&pin(&output)?));
        assert!(!state.offers_primary(id, |primary| primary == &inherited));
        output["sensitive"] = json!(true);
        assert_eq!(target(&output, 0, false)?, PinnedPrimary::Page);
        assert_eq!(target(&output, 1, true)?, PinnedPrimary::Page);
        assert_eq!(target(&json!({"text":"旧插件"}), 0, false)?, PinnedPrimary::Page);
        Ok(())
    }

    #[test]
    fn pinned_primary_press_keeps_the_target_and_hit_rect_through_rotation() -> Result<()> {
        let output: Pinned = serde_json::from_value(json!({"canvas":[
            {"width":120,"nodes":[],"primary":{"view":"today"}},
            {"width":40,"nodes":[],"primary":{"action":"copy","label":"复制"}}
        ]}))?;
        let now = chrono::Utc::now();
        let first = output.display_slide(now, 0).0;
        let second = output.display_slide(now, 1).0;
        let masked: Pinned = serde_json::from_value(json!({"text":"保密","sensitive":true}))?;
        let masked = masked.display(now).0;
        let ctx = egui::Context::default();
        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200.0, 90.0));
        let point = egui::pos2(55.0, 45.0);
        let button = |pressed| egui::Event::PointerButton {
            pos:point, button:egui::PointerButton::Primary, pressed, modifiers:egui::Modifiers::NONE,
        };
        let frame = |display: &PinnedDisplay, width, events| {
            let mut hit = None;
            let mut hover = None;
            let mut entry = None;
            let _ = ctx.run(egui::RawInput { screen_rect:Some(bounds), events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let card = crate::paint::Card::new(ui, egui::Pos2::ZERO, bounds);
                    entry = display.entry_rect(&card, 100.0, 45.0, width, false);
                    (hit, hover) = display.interact(&card, 100.0, 45.0, width, 22.0, false);
                });
            });
            (hit, hover, entry)
        };
        frame(&first, 120.0, vec![]);
        let (_, hover, _) = frame(&first, 120.0, vec![egui::Event::PointerMoved(point)]);
        assert_eq!(hover.as_ref(), Some(first.target(false)));
        let (_, _, initial) = frame(&first, 120.0, vec![button(true)]);
        let (click, _, release) = frame(&second, 40.0, vec![button(false)]);
        assert_eq!(initial, release);
        assert_eq!(click.as_ref(), Some(first.target(false)));
        assert!(frame(&second, 40.0, vec![]).0.is_none());

        frame(&first, 120.0, vec![]);
        frame(&first, 120.0, vec![button(true)]);
        assert_eq!(frame(&masked, 120.0, vec![button(false)]), (None, None, None));

        frame(&first, 120.0, vec![]);
        frame(&first, 120.0, vec![button(true)]);
        assert_eq!(frame(&masked, 120.0, vec![]), (None, None, None));
        assert!(frame(&first, 120.0, vec![button(false)]).0.is_none());

        frame(&first, 120.0, vec![button(true)]);
        let _ = ctx.run(egui::RawInput { screen_rect:Some(bounds), ..Default::default() }, |_| {});
        assert!(frame(&first, 120.0, vec![button(false)]).0.is_none());
        Ok(())
    }

    #[test]
    fn pinned_side_canvas_uses_its_own_width_and_respects_sensitive_output() {
        let canvas = |width| json!({"width":width,"nodes":[{"rect":[0,1,12,12]}]});
        let output = |sensitive| json!({
            "sensitive":sensitive, "canvas":canvas(140), "side_canvas":canvas(32)
        });
        let pinned: Pinned = serde_json::from_value(output(false)).unwrap();
        assert!(pinned.valid());
        let display = pinned.display(chrono::Utc::now()).0;
        assert_eq!(display.width(156.0), 140.0);
        assert_eq!(display.side_width(36.0), 32.0);
        assert_eq!(display.side_width(28.0), 28.0);
        assert_eq!(display.canvas_for_dock(true).unwrap().width, 32.0);
        assert_eq!(display.canvas_for_dock(false).unwrap().width, 140.0);
        let sensitive: Pinned = serde_json::from_value(output(true)).unwrap();
        assert!(sensitive.display(chrono::Utc::now()).0.canvas_for_dock(true).is_none());
        let missing_base: Pinned = serde_json::from_value(json!({"text":"测试","side_canvas":canvas(32)})).unwrap();
        assert!(!missing_base.valid());
        let original: Pinned = serde_json::from_value(json!({"canvas":canvas(32)})).unwrap();
        assert_eq!(original.display(chrono::Utc::now()).0.canvas_for_dock(true).unwrap().width, 32.0);
    }

    #[test]
    fn side_pinned_legacy_canvas_fallback_keeps_other_rendering_paths() {
        let canvas = |text, width| json!({"width":width,"nodes":[{"text":text,"at":[1,15],"size":12}]});
        let display = |value| serde_json::from_value::<Pinned>(value).unwrap().display(chrono::Utc::now()).0;
        let wide = display(json!({"canvas":canvas("Legacy",120)}));
        let dedicated = display(json!({"canvas":canvas("Legacy",120),"side_canvas":canvas("Side",32)}));
        let narrow = display(json!({"canvas":canvas("Fit",32)}));
        let private = display(json!({"canvas":canvas("Secret",120),"sensitive":true}));
        let text = display(json!({"text":"Only"}));
        let flowing = display(json!({"canvas":{
            "width":120,"fit_width":true,"nodes":[{"text":"Scrolling","at":[1,15],"size":11,"max_width":100,
                "loop":{"kind":"flow","period_ms":60000}}]
        }}));
        let now = chrono::Utc::now();
        assert!(wide.needs_side_fallback(36.0, now));
        assert!(!wide.needs_side_fallback(80.0, now));
        for unchanged in [&dedicated,&narrow,&private,&text,&flowing] {
            assert!(!unchanged.needs_side_fallback(36.0, now));
        }
        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(180.0, 52.0));
        for scale in [1.0, 1.5] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(scale);
            crate::theme::load_fonts(&ctx);
            let labels = |display: &PinnedDisplay, side, available| {
                let mut labels = Vec::new();
                for _ in 0..3 {
                    let out = ctx.run(egui::RawInput { screen_rect: Some(bounds), ..Default::default() }, |ctx| {
                        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
                            let card = crate::paint::Card::new(ui, egui::Pos2::ZERO, bounds);
                            let theme = CanvasTheme { palette: None, accent: None, background: egui::Color32::BLACK };
                            if side {
                                display.draw_side(&card, 90.0, 26.0, display.side_width(available), theme, Some("Demo"), None);
                            } else {
                                display.draw(&card, 90.0, 26.0, 130.0, false, theme);
                            }
                        });
                    });
                    labels = out.shapes.into_iter().filter_map(|s| match s.shape {
                        egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.galley.job.sections[0].format.font_id.size)),
                        _ => None,
                    }).collect();
                    if !labels.is_empty() { break; }
                }
                labels
            };
            let fallback = labels(&wide, true, 36.0);
            assert!(fallback.contains(&("Demo".to_owned(), 10.5)), "{scale}: {fallback:?}");
            assert!(!fallback.iter().any(|(label, _)| label == "Legacy"));
            assert_eq!(labels(&wide, true, 120.0), fallback, "keep the fallback as the side pill widens");
            for (display, side, expected) in [
                (&wide,false,"Legacy"),(&dedicated,true,"Side"),(&narrow,true,"Fit"),(&text,true,"Only")
            ] {
                let rendered = labels(display, side, 36.0);
                assert!(rendered.iter().any(|(label, _)| label == expected), "{scale}: {rendered:?}");
                assert!(!rendered.iter().any(|(label, _)| label == "Demo"));
            }
            let masked = labels(&private, true, 36.0);
            assert!(!masked.iter().any(|(label, _)| label == "Secret" || label == "Demo"));
            assert!(masked.iter().any(|(label, _)| label.starts_with('•')), "{scale}: {masked:?}");
        }
    }

    #[test]
    fn side_pinned_fallback_click_opens_the_correct_page_on_both_edges() -> Result<()> {
        use crate::model::Dock;
        let _lock = crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        let fixture = Fixture::new()?;
        let _config = TestConfig::use_dir(&fixture.0.join("config"));
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, Options { fetch_lyrics: false, ..Default::default() });
        app.plugins = LocalPlugins::open(fixture.0.join("installed"));
        for (id, name) in [("test.legacy-first","First"),("test.legacy-second","Next")] {
            let package = fixture.0.join(id);
            fs::create_dir(&package)?;
            let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/payday/cover.png");
            fs::copy(source, package.join("cover.png"))?;
            let manifest = package.join("plugin.json");
            fs::write(&manifest, json!({
                "id":id,"name":name,"author":"test","version":"1.0.0","api":1,"runtime":"js",
                "entry":"main.js","cover":"cover.png","owner":"status","capabilities":["status.page","status.canvas","island.pinned"],
                "dataVersion":1,"settings":[],"permissions":{}
            }).to_string())?;
            fs::write(package.join("main.js"), "function refresh() { return {}; }")?;
            app.plugins.install(&manifest)?;
            app.plugins.enable(id, true)?;
            let pin: Pinned = serde_json::from_value(json!({"canvas":{"width":140,"nodes":[{"text":"Legacy","at":[2,15],"size":12}]}}))?;
            let mut display = pin.display(chrono::Utc::now()).0;
            display.plugin = id.to_owned();
            app.pinned_displays.push(display);
        }
        let win = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(260.0, 370.0));
        let hit_id = egui::Id::new(("card", true, ("plugin-pinned","test.legacy-second")));
        for dock in [Dock::Left, Dock::Right] {
            // Each placement starts with an independent window / previous-frame widget map.
            let ctx = egui::Context::default();
            crate::theme::load_fonts(&ctx);
            app.settings.dock = dock;
            app.page = TODO_PAGE;
            let (width, height) = app.side_base_size(false);
            let bar = app.island_rect(win, width, height);
            let frame = |app: &mut App, events| {
                ctx.run(egui::RawInput { screen_rect: Some(win), events, ..Default::default() }, |ctx| {
                    egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
                        let card = crate::paint::Card::new(ui, bar.min, win);
                        app.side_bar(&card, width, height, &Env::default(), None);
                    });
                })
            };
            frame(&mut app, vec![]);
            let hit = ctx.read_response(hit_id).expect("fallback pin is clickable");
            assert_eq!(hit.rect.height(), 42.0);
            let pos = hit.rect.center();
            assert!(bar.contains(pos), "{dock:?}: hit {:?}, bar {:?}", hit.rect, bar);
            frame(&mut app, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(&mut app, vec![egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
            assert_eq!(app.navigation_page_name(app.page), "Next", "{dock:?}");
        }
        Ok(())
    }
    #[test]
    fn pinned_canvas_limits_size_and_rotates_its_slides() {
        let canvas = |width, height, count| json!({
            "width":width, "height":height,
            "nodes": vec![json!({"rect":[0,0,10,10]}); count]
        });
        for (width, height, count) in [(0,22,1), (157,22,1), (30,21,1), (30,29,1), (30,22,61)] {
            assert!(Canvas::parse_pinned(canvas(width,height,count)).is_err());
        }
        assert!(Canvas::parse_pinned(canvas(156,22,60)).is_ok());
        assert_eq!(Canvas::parse_pinned(canvas(28,28,1)).unwrap().1.height, 28.0);
        assert_eq!(Canvas::parse_pinned(json!({"width":28,"nodes":[]})).unwrap().1.height, 22.0);
        assert!(Canvas::parse_pinned(json!({"width":30,"nodes":[{"rect":[0,0,10,10],"hit":{"action":"test"}}]})).is_err());
        let pinned: Pinned = serde_json::from_value(json!({"canvas":[canvas(70,22,1),canvas(80,28,2)]})).unwrap();
        assert!(pinned.valid());
        let mut state = PinnedState::default();
        state.order.push("test.canvas".into());
        state.output.insert("test.canvas".into(), pinned);
        state.order.push("test.other".into());
        state.output.insert("test.other".into(), serde_json::from_value(json!({"text":"在旁显示"})).unwrap());
        let instant = Instant::now();
        let now = chrono::Utc::now();
        let (mut first, next) = state.displays(false, instant, now);
        assert_eq!(first[1].text, "在旁显示");
        let first = first.remove(0);
        assert_eq!(first.width(156.0), 80.0);
        assert_eq!(first.content_height(false), 22.0);
        assert_eq!(first.slide.unwrap().width, 70.0);
        assert_eq!(next, Some(ROTATION));
        let second = state.displays(false, instant + ROTATION, now).0.remove(0);
        assert_eq!(second.content_height(false), 28.0);
        assert_eq!(second.slide.unwrap().width, 80.0);
        assert_eq!(second.elapsed, Duration::ZERO);
        let first_again = state.displays(false, instant + ROTATION * 2, now).0.remove(0);
        assert_eq!(first_again.elapsed, ROTATION);
    }

    #[test]
    fn taller_pinned_canvas_paints_and_registers_the_full_height() {
        let pinned: Pinned = serde_json::from_value(json!({
            "canvas":{"width":28,"height":28,"nodes":[{"rect":[0,0,28,28],"fill":"#45CC88"}]}
        })).unwrap();
        let display = pinned.display(chrono::Utc::now()).0;
        let ctx = egui::Context::default();
        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(30.0, 30.0));
        let output = ctx.run(egui::RawInput { screen_rect: Some(bounds), ..Default::default() }, |ctx| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
                let card = crate::paint::Card::new(ui, egui::Pos2::ZERO, bounds);
                display.draw(&card, 15.0, 15.0, 28.0, false, CanvasTheme {
                    palette: None, accent: None, background: egui::Color32::BLACK,
                });
            });
        });
        let painted_area = egui::Rect::from_min_max(egui::pos2(1.0, 1.0), egui::pos2(29.0, 29.0));
        assert!(output.shapes.iter().any(|shape| shape.clip_rect == painted_area));
        let hit = ctx.read_response(egui::Id::new(("card", true, ("plugin-pinned", &display.plugin)))).unwrap();
        assert_eq!(hit.rect, painted_area);
    }

    #[test]
    fn pinned_fit_width_measures_text_with_room_for_graphics() {
        let ctx = egui::Context::default();
        crate::theme::load_fonts(&ctx);
        let width = |ui: &egui::Ui, value| {
            let pinned: Pinned = serde_json::from_value(value).unwrap();
            let mut display = pinned.display(chrono::Utc::now()).0;
            display.measure_width(ui);
            display.width(156.0)
        };
        let canvas = |label, fit_width| json!({"canvas":{
            "width":150, "fit_width":fit_width,
            "nodes":[{"circle":[9,11,5]},{"text":label,"at":[20,15],"size":11,"max_width":126}]
        }});
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let short = width(ui, canvas("假期", true));
                let long = width(ui, canvas("下周还有一个假期", true));
                assert!((35.0..58.0).contains(&short), "{short}");
                assert!(long > short + 30.0 && long < 150.0, "{long}");
                assert_eq!(width(ui, canvas("假期", false)), 150.0);
                assert!(width(ui, json!({"text":"假期"})) < short);
            });
        });
    }

    #[test]
    fn pinned_reservation_measures_short_content_and_reuses_the_result() -> Result<()> {
        let mut state = PinnedState::default();
        let id = "pinned.short";
        state.order.push(id.into());
        let short: Pinned = serde_json::from_value(json!({"canvas": {
            "width": 156, "fit_width": true, "nodes": [{"rect": [0, 1, 20, 20]}]
        }}))?;
        state.set_output(id, Some(&short));
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                assert_eq!(state.reserved_width(ui), 36.0);
                state.set_output(id, Some(&short.clone()));
                assert_eq!(state.reserve_width, Some((ui.ctx().pixels_per_point(), 36.0)));
                assert_eq!(state.reserved_width(ui), 36.0);
                assert!(state.started.is_empty());
                state.set_output(id, None);
                assert_eq!(state.reserve_width, None);
                assert_eq!(state.reserved_width(ui), 0.0);
            });
        });
        Ok(())
    }

    #[test]
    fn horizontal_pinned_canvas_keeps_font_size_when_the_slot_is_narrow() {
        let pinned: Pinned = serde_json::from_value(json!({"canvas":{
            "width":140,"nodes":[{"text":"常驻字号","at":[6,15],"size":12}]
        }})).unwrap();
        let display = pinned.display(chrono::Utc::now()).0;
        let ctx = egui::Context::default();
        crate::theme::load_fonts(&ctx);
        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200.0, 36.0));
        let size = |width| {
            let mut found = None;
            for _ in 0..3 {
                let out = ctx.run(egui::RawInput { screen_rect: Some(bounds), ..Default::default() }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let card = crate::paint::Card::new(ui, egui::Pos2::ZERO, bounds);
                        display.draw(&card, 100.0, 17.0, width, false,
                            CanvasTheme { palette: None, accent: None, background: egui::Color32::BLACK },);
                    });
                });
                found = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.text() == "常驻字号" => {
                        Some((t.galley.job.sections[0].format.font_id.size, shape.clip_rect))
                    }
                    _ => None,
                });
                if found.is_some() { break; }
            }
            found.expect("常驻字号样例已绘制")
        };
        let (wide_size, _) = size(140.0);
        let (narrow_size, clip) = size(72.0);
        assert_eq!(wide_size, 12.0);
        assert_eq!(narrow_size, 12.0);
        assert!(clip.width() <= 72.0);
    }

    #[test]
    #[cfg(windows)]
    fn input_status_is_visible_on_the_collapsed_island_after_enable() -> Result<()> {
        use crate::model::{Dock, Skin};
        let _lock = crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        let fixture = Fixture::new()?;
        let _config = TestConfig::use_dir(&fixture.0.join("config"));
        let mut app = App::new(&egui::Context::default(), Options { fetch_lyrics: false, ..Default::default() });
        app.plugins = LocalPlugins::open(fixture.0.join("installed"));
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/input-status/plugin.json");
        let id = "daozai.input-status";
        app.plugins.install(&manifest)?;
        app.plugins.enable(id, true)?;
        assert!(!app.plugins.status_pages().any(|(page, _)| page == id));

        for (name, dock, skin, native, locks, expected) in [
            ("top-zh", Dock::Top, Skin::Cream, true, false, &["中"][..]),
            ("top-en", Dock::Top, Skin::Classic, false, true, &["英", "Num", "Scr"][..]),
            ("side-en", Dock::Left, Skin::Classic, false, true, &["英", "N", "S"][..]),
        ] {
            let ctx = egui::Context::default();
            crate::theme::load_fonts(&ctx);
            ctx.set_pixels_per_point(2.0);
            app.settings.dock = dock;
            app.settings.skin = skin;
            app.settings.minimal = false;
            app.settings.browser_minimal = false;
            app.set_plugin_input_state(crate::input::PluginInputState {
                language: Some("zh-CN".into()),
                mode: Some(if native { "native" } else { "alphanumeric" }.into()),
                caps_lock: locks,
                num_lock: !locks,
                scroll_lock: locks,
                method: Some("微软拼音".into()),
            });
            let size = if dock.is_side() {
                egui::vec2(crate::side_dock::SIDE_W, crate::side_dock::SIDE_H)
            } else {
                egui::vec2(WIN_W, WIN_H)
            };
            let win = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let mut raster = crate::preview_raster::Raster::new((size.x * 2.0) as usize, (size.y * 2.0) as usize);
            let mut visible = false;
            let mut labels = Vec::new();
            for i in 0..120 {
                let t = match name {
                    "top-zh" => 0.0,
                    "top-en" => 2.0,
                    _ => 4.0,
                } + i as f64 / 60.0;
                let mut bounds = win;
                let output =
                    ctx.run(egui::RawInput { time: Some(t), screen_rect: Some(win), ..Default::default() }, |ctx| {
                        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
                            bounds = app
                                .frame(
                                    ui,
                                    win,
                                    &Env {
                                        t,
                                        clock: "10:24:00".into(),
                                        battery: Some(86),
                                        today: "2026-12-02".into(),
                                        ..Default::default()
                                    },
                                )
                                .region;
                        });
                    });
                raster.update_textures(&output.textures_delta);
                labels.clear();
                for shape in &output.shapes {
                    if let egui::Shape::Text(text) = &shape.shape {
                        labels.push((text.galley.text().to_owned(), text.galley.elided));
                    }
                }
                visible = !app.open
                    && expected
                        .iter()
                        .all(|expected| labels.iter().any(|(shown, elided)| shown == expected && !elided));
                if visible && i >= 64 {
                    if let Some(dir) = std::env::var_os("DAOZAI_CANVAS_SCREENSHOTS") {
                        let dir = std::path::PathBuf::from(dir);
                        fs::create_dir_all(&dir)?;
                        let scale = output.pixels_per_point;
                        raster.draw(&ctx.tessellate(output.shapes, scale), scale);
                        let crop = bounds.expand(8.0).intersect(win);
                        let left = (crop.left() * scale) as usize;
                        let top = (crop.top() * scale) as usize;
                        let preview = image::RgbaImage::from_fn(
                            (crop.width() * scale) as u32,
                            (crop.height() * scale) as u32,
                            |x, y| {
                                let [r, g, b, a] = raster.buf[(top + y as usize) * raster.w + left + x as usize];
                                let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                                if a > 0.0 {
                                    image::Rgba([byte(r / a), byte(g / a), byte(b / a), byte(a)])
                                } else {
                                    image::Rgba([0; 4])
                                }
                            },
                        );
                        preview.save(dir.join(format!("input-status-{name}.png")))?;
                    }
                    break;
                }
                raster.free_textures(&output.textures_delta);
                if !visible {
                    std::thread::sleep(Duration::from_millis(4));
                }
            }
            assert!(visible, "{name}：期望 {expected:?}，岛上文字和省略状态为 {labels:?}");
        }
        Ok(())
    }

    #[test]
    fn pinned_canvas_demo_fits_top_and_side() -> Result<()> {
        use crate::skin_paint::{CREAM, GLASS_DARK};
        let fixture = Fixture::new()?;
        let mut host = LocalPlugins::open(fixture.0.join("installed"));
        let id = "example.canvas-pinned-demo";
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/canvas-pinned-demo/plugin.json");
        host.install(&path)?;
        host.enable(id, true)?;
        host.set_pinned(id, true)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let display = loop {
            host.tick(true, true, "2026-11-24");
            if let Some(display) = host.pinned_displays(false).0.into_iter().next() {
                break display;
            }
            assert!(Instant::now() < deadline, "等待常驻画布超时：{:?}", host.errors.get(id));
            std::thread::sleep(Duration::from_millis(2));
        };
        for (skin, palette) in [("cream", CREAM), ("glass-dark", GLASS_DARK)] {
            for (dock, w, h) in [("top", 117_u32, 30_u32), ("left", 44, 42), ("right", 44, 42)] {
                let ctx = egui::Context::default();
                crate::theme::load_fonts(&ctx);
                let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w as f32, h as f32));
                let [r, g, b] = palette.paper;
                let color = egui::Color32::from_rgb(r, g, b);
                let mut raster = crate::preview_raster::Raster::new(w as usize, h as usize);
                for _ in 0..2 {
                    let out = ctx.run(egui::RawInput { screen_rect: Some(bounds), ..Default::default() }, |ctx| {
                        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
                            let card = crate::paint::Card::new(ui, egui::Pos2::ZERO, bounds);
                            card.fill(0.0, 0.0, w as f32, h as f32, 10.0, color);
                            display.draw(&card, bounds.center().x, bounds.center().y,
                                display.width(w as f32 - 8.0), dock != "top",
                                CanvasTheme { palette: Some(palette), accent: None, background: color });
                        });
                    });
                    raster.update_textures(&out.textures_delta);
                    let primitives = ctx.tessellate(out.shapes, out.pixels_per_point);
                    assert!(primitives.iter().all(|primitive| bounds.contains_rect(primitive.clip_rect)));
                    if let Some(dir) = std::env::var_os("DAOZAI_CANVAS_SCREENSHOTS") {
                        raster.buf.fill([0.0; 4]);
                        raster.draw(&primitives, out.pixels_per_point);
                        let mut rgba = Vec::new();
                        raster.to_rgba8(&mut rgba);
                        image::RgbaImage::from_raw(w, h, rgba).unwrap().save(
                            Path::new(&dir).join(format!("C-canvas-pinned-{skin}-{dock}.png")))?;
                    }
                    raster.free_textures(&out.textures_delta);
                }
            }
        }
        Ok(())
    }

    struct Fixture(std::path::PathBuf);

    impl Fixture {
        fn new() -> Result<Self> {
            let path = std::env::temp_dir().join(format!(
                "daozai-pinned-{}-{}",
                std::process::id(),
                chrono::Utc::now().timestamp_nanos_opt().unwrap()
            ));
            fs::create_dir_all(&path)?;
            Ok(Self(path))
        }

        fn install(&self, plugins: &mut LocalPlugins, id: &str) -> Result<()> {
            let package = self.0.join(id);
            fs::create_dir(&package)?;
            let sample =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/payday/cover.png");
            fs::copy(sample, package.join("cover.png"))?;
            let manifest = package.join("plugin.json");
            fs::write(&manifest, json!({
                "id":id,"name":id,"author":"岛仔","version":"1.0.0","api":1,"runtime":"js",
                "entry":"main.js","cover":"cover.png","owner":"tasks","capabilities":["card","island.pinned"],
                "dataVersion":1,"permissions":{},"settings":[],
            }).to_string())?;
            fs::write(
                package.join("main.js"),
                "function refresh() { return {pinned:{text:'常驻示例',value:'25',icon:'clock'}}; }",
            )?;
            plugins.install(&manifest)?;
            plugins.enable(id, true)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct TestConfig(Option<std::ffi::OsString>);

    impl TestConfig {
        fn use_dir(path: &Path) -> Self {
            let old = std::env::var_os("DAOZAI_DATA_DIR");
            std::env::set_var("DAOZAI_DATA_DIR", path);
            Self(old)
        }
    }

    impl Drop for TestConfig {
        fn drop(&mut self) {
            if let Some(old) = &self.0 {
                std::env::set_var("DAOZAI_DATA_DIR", old);
            } else {
                std::env::remove_var("DAOZAI_DATA_DIR");
            }
        }
    }

    #[test]
    fn pinned_plugins_keep_their_order_and_mask_values() {
        let mut state = PinnedState::default();
        for id in ["one", "two", "three"] {
            state.order.push(id.into());
            state.output.insert(
                id.into(),
                serde_json::from_value(serde_json::json!({
                    "text":id,"value":"10000","sensitive":true,
                }))
                .unwrap(),
            );
        }
        let t = Instant::now();
        let now = chrono::Utc::now();
        for instant in [t, t + ROTATION] {
            let (displays, repaint) = state.displays(false, instant, now);
            assert_eq!(displays.iter().map(|d| d.text.as_str()).collect::<Vec<_>>(), ["one", "two", "three"]);
            assert_eq!(displays[0].caption(), "one  ••••");
            assert!(repaint.is_none());
        }
        assert!(state.displays(true, t + ROTATION, now).0.is_empty());
        state.output.remove("one");
        let (displays, _) = state.displays(false, t + ROTATION, now);
        assert_eq!(displays.iter().map(|d| d.text.as_str()).collect::<Vec<_>>(), ["two", "three"]);
    }

    #[test]
    fn pinned_counter_and_countdown_follow_second_boundaries() -> Result<()> {
        let now = chrono::DateTime::from_timestamp_millis(100_250).unwrap();
        let counter =
            json!({"start_value":100,"per_second":2,"start_at":100,"until":102,"decimals":0});
        let pinned: Pinned =
            serde_json::from_value(json!({"text":"工资","value":{"counter":counter}}))?;
        assert_eq!(pinned.display(now).0.value.as_deref(), Some("100"));
        assert_eq!(pinned.display(now).1, Some(Duration::from_millis(750)));
        let done = now + chrono::TimeDelta::seconds(2);
        assert_eq!(pinned.display(done).0.value.as_deref(), Some("104"));
        assert!(pinned.display(done).1.is_none());
        let mut counter = counter;
        counter["sensitive"] = json!(true);
        let hidden: Pinned =
            serde_json::from_value(json!({"text":"工资","value":{"counter":counter}}))?;
        assert_eq!(hidden.display(now).0.value.as_deref(), Some(MASKED_VALUE));
        assert!(hidden.display(now).1.is_none());
        let countdown: Pinned =
            serde_json::from_value(json!({"text":"下班","value":{"countdown":{
                "label":"距离下班","target_at":102,"format":"HH:mm:ss","done_label":"已下班"
            }}}))?;
        assert_eq!(countdown.display(now).0.value.as_deref(), Some("00:00:02"));
        assert_eq!(countdown.display(now).1, Some(Duration::from_millis(750)));
        assert_eq!(countdown.display(done).0.value.as_deref(), Some("已下班"));
        assert!(countdown.display(done).1.is_none());
        Ok(())
    }

    #[test]
    fn pinned_preferences_keep_all_five_plugins_across_restarts() -> Result<()> {
        let fixture = Fixture::new()?;
        let dir = fixture.0.join("records");
        let mut plugins = LocalPlugins::open(dir.clone());
        for id in ["pinned.one", "pinned.two", "pinned.three", "pinned.four", "pinned.five"] {
            fixture.install(&mut plugins, id)?;
            plugins.set_pinned(id, true)?;
        }
        assert_eq!(
            plugins.pinned.order,
            ["pinned.one", "pinned.two", "pinned.three", "pinned.four", "pinned.five"]
        );
        let mut legacy_order = plugins.pinned.order.clone();
        legacy_order.swap(4, 0);
        plugins.pinned.save(&plugins.dir, legacy_order)?;
        let mut plugins = LocalPlugins::open(dir);
        assert_eq!(
            plugins.pinned.order,
            ["pinned.five", "pinned.two", "pinned.three", "pinned.four", "pinned.one"]
        );
        plugins.uninstall("pinned.four", false)?;
        assert_eq!(plugins.pinned.order, ["pinned.five", "pinned.two", "pinned.three", "pinned.one"]);
        plugins.pinned.output.insert(
            "pinned.one".into(),
            serde_json::from_value(json!({"text":"第一个插件"}))?,
        );
        assert_eq!(plugins.pinned_displays(false).0.len(), 1);
        plugins.enable("pinned.one", false)?;
        assert!(plugins.pinned_displays(false).0.is_empty());
        assert_eq!(plugins.pinned.order, ["pinned.five", "pinned.two", "pinned.three", "pinned.one"]);
        Ok(())
    }

    #[test]
    fn compatibility_reserves_wide_pins_before_the_first_close() -> Result<()> {
        use crate::app::PW;

        let _lock = crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        let fixture = Fixture::new()?;
        let _config = TestConfig::use_dir(&fixture.0.join("config"));
        let ctx = egui::Context::default();
        crate::theme::load_fonts(&ctx);
        let mut app = App::new(&ctx, Options { fetch_lyrics: false, ..Default::default() });
        app.settings.dock = crate::model::Dock::Top;
        app.settings.minimal = false;
        app.settings.browser_minimal = false;
        app.settings.pet = false;
        app.settings.skin = crate::model::Skin::Classic;
        let wide: Pinned = serde_json::from_value(json!({
            "text": "常驻宽组件", "value": "文字".repeat(12)
        }))?;
        // Make the reservation wider than the caption canvas, even before the first close.
        let count = (WIN_W / 156.0).ceil() as usize + 1;
        for i in 0..count {
            let id = format!("pinned.item{i}");
            app.plugins.pinned.order.push(id.clone());
            app.plugins.pinned.set_output(&id, Some(&wide));
        }
        let frame = |app: &mut App, t, width| {
            let win = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, WIN_H));
            let _ = ctx.run(egui::RawInput { screen_rect: Some(win), ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    app.frame(ui, win, &Env {
                        t,
                        clock: "12:30:00".into(),
                        today: "2026-11-25".into(),
                        ..Default::default()
                    });
                });
            });
        };
        app.open = true;
        app.w.snap(PW);
        let height = app.expanded_height();
        app.h.snap(height);

        app.render_compat_running = false;
        frame(&mut app, 0.00, WIN_W);
        assert_eq!(app.requested_horizontal_width(), WIN_W);
        app.render_compat_running = true;
        app.settings.island_offset = 60;
        frame(&mut app, 0.01, WIN_W);
        assert_eq!(app.requested_horizontal_width(), WIN_W);

        app.settings.island_offset = 0;
        app.w.snap(PW);
        app.w.pos -= 40.0;
        frame(&mut app, 0.02, WIN_W);
        assert_eq!(app.requested_horizontal_width(), WIN_W);
        app.w.snap(PW);
        app.h.snap(height);
        frame(&mut app, 0.04, WIN_W);
        assert!(app.open);
        assert!(app.pinned_displays.is_empty());
        assert!(app.plugins.pinned.started.is_empty());
        let requested = app.requested_horizontal_width();
        assert!(requested > WIN_W);
        let allocated = (requested / 64.0).ceil() * 64.0;

        // 鼠标继续留在岛外，跨过离开等待后按首个可见常驻帧核对宽档。
        frame(&mut app, 0.14, allocated);
        assert!(!app.open);
        frame(&mut app, 0.16, allocated);
        assert_eq!(app.pinned_displays.len(), count);
        assert!(app.requested_horizontal_width() <= allocated);
        Ok(())
    }

    #[test]
    fn pinned_and_wireless_resident_follow_shared_drag_order() -> Result<()> {
        use crate::{bar_layout::{self as bar, ResidentItem}, bt::{Device, DeviceKind}, model::{Dock, Settings}, side_dock::SideItem};
        let _lock = crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        let fixture = Fixture::new()?;
        let _config = TestConfig::use_dir(&fixture.0.join("config"));
        let ctx = egui::Context::default();
        crate::theme::load_fonts(&ctx);
        let mut app = App::new(&ctx, Options { fetch_lyrics: false, ..Default::default() });
        app.settings = Settings::default();
        app.settings.bluetooth_notifications = false;
        app.settings.bluetooth_battery_notifications = false;
        app.plugins = LocalPlugins::open(fixture.0.join("records"));
        let (text, canvas) = ("pinned.text", "pinned.canvas");
        for id in [text, canvas] {
            fixture.install(&mut app.plugins, id)?;
            app.plugins.set_pinned(id, true)?;
        }
        let caption = serde_json::from_value(json!({"text":"番茄统计","value":"25","icon":"clock"}))?;
        let drawing = serde_json::from_value(json!({"canvas":{"width":64,"nodes":[{"rect":[1,2,60,18],"fill":"#6799FF"}]}}))?;
        app.plugins.pinned.set_output(text, Some(&caption));
        app.plugins.pinned.set_output(canvas, Some(&drawing));

        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 300.0));
        let paint_settings = |app: &mut App, events| {
            let mut positions = [egui::Pos2::ZERO; 3];
            let _ = ctx.run(egui::RawInput { screen_rect: Some(bounds), events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    app.resident_order_settings(ui);
                    let ids = [ui.id().with(("resident-plugin", canvas)),
                        ui.id().with(("resident-icon", bar::BATTERY)),
                        ui.id().with(("resident-icon", bar::BLUETOOTH))];
                    for (position, id) in positions.iter_mut().zip(ids) {
                        *position = ctx.read_response(id).expect("常驻组件应在同一条预览中").rect.center();
                    }
                });
            });
            positions
        };
        let [from, to, _] = paint_settings(&mut app, vec![]);
        assert!(from.x > to.x, "未配置时保留旧插件顺序");
        let button = |pos, pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default(),
        };
        let drag = |app: &mut App, from, to| {
            paint_settings(app, vec![egui::Event::PointerMoved(from), button(from, true)]);
            paint_settings(app, vec![egui::Event::PointerMoved(from + egui::vec2(0.0, 10.0))]);
            paint_settings(app, vec![egui::Event::PointerMoved(to)]);
            paint_settings(app, vec![]);
            paint_settings(app, vec![button(to, false)]);
        };
        drag(&mut app, from, to);
        let [_, to, from] = paint_settings(&mut app, vec![]);
        drag(&mut app, from, to);
        let saved = app.settings.resident_order.clone();
        assert_eq!(saved.first(), Some(&ResidentItem::Plugin(canvas.into())));
        assert_eq!(saved.get(1), Some(&bar::BLUETOOTH.into()));
        app.settings.save();
        app.settings = Settings::load();
        assert_eq!(app.settings.resident_order, saved);

        let mut env = Env {
            battery: Some(80),
            bt: vec![Device { id: "test-headphones".into(), name: "无线耳机".into(),
                kind: DeviceKind::Headphones, connected: true, battery: Some(62), ..Default::default() }],
            ..Default::default()
        };
        let frame = |app: &mut App, env: &mut Env| {
            env.t += 1.0/60.0;
            let win = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(WIN_W, WIN_H));
            let _ = ctx.run(egui::RawInput { screen_rect: Some(win), ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.frame(ui, win, env));
            });
        };
        frame(&mut app, &mut env);
        let layout = &app.resident.target;
        let slots: Vec<_> = layout.pinned_slots().collect();
        assert_eq!(slots.len(), 2);
        assert!(layout.x[slots[1]].unwrap() < layout.x[bar::BATTERY].unwrap());
        assert!(layout.x[bar::BLUETOOTH].unwrap() < layout.x[bar::BATTERY].unwrap());
        assert!(layout.x[bar::BATTERY].unwrap() < layout.x[slots[0]].unwrap());

        if let Some(dir) = std::env::var_os("DAOZAI_CANVAS_SCREENSHOTS") {
            let preview = egui::Context::default();
            crate::theme::load_fonts(&preview);
            let output = preview.run(egui::RawInput { screen_rect: Some(bounds), ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.resident_order_settings(ui));
            });
            let mut raster = crate::preview_raster::Raster::new(600, 300);
            raster.update_textures(&output.textures_delta);
            raster.draw(&preview.tessellate(output.shapes, output.pixels_per_point), output.pixels_per_point);
            let mut rgba = Vec::new();
            raster.to_rgba8(&mut rgba);
            image::save_buffer(Path::new(&dir).join("resident-component-order.png"), &rgba, 600, 300, image::ColorType::Rgba8)?;
        }

        app.plugins.set_pinned(canvas, false)?;
        app.settings.show_bluetooth = false;
        frame(&mut app, &mut env);
        assert_eq!(app.pinned_displays[0].plugin, text);
        assert!(app.resident.target.x[bar::BLUETOOTH].is_none());
        app.plugins.set_pinned(canvas, true)?;
        app.settings.show_bluetooth = true;
        app.settings.dock = Dock::Left;
        frame(&mut app, &mut env);
        let items = app.side_items();
        assert_eq!(items.first(), Some(&SideItem::Pinned(1)));
        assert_eq!(items.get(1), Some(&SideItem::Wireless));
        assert_eq!(app.settings.resident_order, saved);
        Ok(())
    }

    #[test]
    fn pinned_plugins_render_together_in_the_collapsed_island() -> Result<()> {
        let _lock = crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        let fixture = Fixture::new()?;
        let _config = TestConfig::use_dir(&fixture.0.join("config"));
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, Options { fetch_lyrics: false, ..Default::default() });
        app.settings.minimal = false;
        app.settings.browser_minimal = false;
        app.settings.pet = false;
        app.settings.skin = crate::model::Skin::Classic;
        app.plugins = LocalPlugins::open(fixture.0.join("records"));
        app.settings.visible_pages[TODO_PAGE] = true;
        for id in ["pinned.one", "pinned.two", "pinned.three", "pinned.four", "pinned.five"] {
            fixture.install(&mut app.plugins, id)?;
            app.plugins.set_pinned(id, true)?;
        }
        for (dock, bounds) in [
            (crate::model::Dock::Top, egui::vec2(WIN_W, WIN_H)),
            (crate::model::Dock::Left, egui::vec2(crate::side_dock::SIDE_W, crate::side_dock::SIDE_H)),
        ] {
            app.settings.dock = dock;
            let win = egui::Rect::from_min_size(egui::Pos2::ZERO, bounds);
            let mut captions = 0;
            for i in 1..60 {
                let frame = ctx.run(egui::RawInput { screen_rect: Some(win), ..Default::default() },
                    |ctx| egui::CentralPanel::default().show(ctx, |ui| {
                        app.frame(ui, win, &Env {
                            t: if dock.is_side() { 1.0 } else { 0.0 } + i as f64 / 60.0,
                            clock: "12:30:00".into(),
                            today: "2026-11-25".into(),
                            ..Default::default()
                        });
                    }).inner);
                captions = frame.shapes.iter().filter(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(text)
                        if text.galley.text().starts_with("常驻"))
                }).count();
                if captions == 5 && app.visible_plugin_pins.len() == 5 { break; }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(captions, 5, "{dock:?}");
            assert_eq!(app.visible_plugin_pins, [0, 1, 2, 3, 4], "{dock:?}");
        }
        Ok(())
    }

    #[test]
    fn pinned_setting_adds_a_capsule_and_hides_on_owner_disable() -> Result<()> {
        let _lock = crate::ui_tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let fixture = Fixture::new()?;
        let _config = TestConfig::use_dir(&fixture.0.join("config"));
        let ctx = egui::Context::default();
        let mut app = App::new(
            &ctx,
            Options {
                fetch_lyrics: false,
                ..Default::default()
            },
        );
        app.settings.minimal = false;
        app.settings.browser_minimal = false;
        app.settings.pet = false;
        app.settings.dock = crate::model::Dock::Top;
        app.settings.skin = crate::model::Skin::Classic;
        app.settings.visible_pages[TODO_PAGE] = true;
        app.plugins = LocalPlugins::open(fixture.0.join("records"));
        let id = "pinned.example";
        fixture.install(&mut app.plugins, id)?;
        let settings_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(450.0, 350.0));
        let mut settings = |events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(settings_rect),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default()
                        .show(ctx, |ui| app.plugins.settings(ui, "tasks", true));
                },
            );
        };
        settings(vec![]);
        let pos = ctx
            .read_response(egui::Id::new((
                "settings-plugin-switch",
                "pinned.example:pinned",
            )))
            .unwrap()
            .rect
            .center();
        for pressed in [true, false] {
            settings(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        assert_eq!(app.plugins.pinned.order, [id]);
        let win = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(WIN_W, WIN_H));
        let frame = |app: &mut App, t| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(win),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        app.frame(
                            ui,
                            win,
                            &Env {
                                t,
                                clock: "12:30:00".into(),
                                today: "2026-11-23".into(),
                                ..Default::default()
                            },
                        );
                    });
                },
            )
        };
        let has_pinned = |output: egui::FullOutput| {
            output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text().contains("常驻示例"))
        })
        };
        let mut shown = false;
        for i in 1..60 {
            if has_pinned(frame(&mut app, i as f64 / 60.0)) {
                shown = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(shown, "收起的岛显示常驻内容");
        app.notice = Some(crate::extras::Alert {
            source: crate::extras::AlertSource::Internal,
            title: "测试弹窗".into(),
            body: String::new(),
            page: TODO_PAGE,
            at: 1.0,
            duration: 4.0,
            bluetooth: None,
            meeting: None,
            unread: None,
            download: None,
        });
        assert!(!has_pinned(frame(&mut app, 1.1)), "通知弹窗优先显示");
        assert!(app.notice.is_some());
        app.notice = None;
        let restored = (1..90).any(|index| has_pinned(frame(&mut app, 1.1 + index as f64 / 60.0)));
        assert!(restored, "弹窗退场后恢复常驻");
        app.settings.visible_pages[TODO_PAGE] = false;
        assert!(!has_pinned(frame(&mut app, 3.0)));
        Ok(())
    }

    include!("pinned_payroll_tests.rs");
}
