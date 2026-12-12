use eframe::egui::{self, pos2, Color32, Painter, Pos2, Rect, Shape};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

pub(crate) const PLUGIN_ID: &str = "daozai.christmas-desktop";
const RENDERER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/daozai-christmas-desktop.exe"));

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct SnowOptions {
    pub intensity: u8,
    pub wind: u8,
    pub depth: u8,
    pub accumulate: bool,
    pub lights: bool,
    pub tree: bool,
    pub snowman: bool,
    pub plow_breaks: bool,
    pub hide_fullscreen: bool,
    pub high_fps: bool,
    pub paused: bool,
}

impl Default for SnowOptions {
    fn default() -> Self {
        Self {
            intensity: 1,
            wind: 1,
            depth: 1,
            accumulate: true,
            lights: true,
            tree: true,
            snowman: true,
            plow_breaks: false,
            hide_fullscreen: true,
            high_fps: true,
            paused: false,
        }
    }
}

impl SnowOptions {
    pub(crate) fn load() -> Self {
        let directory = directory();
        if let Ok(bytes) = fs::read(directory.join("controls.json")) {
            if let Ok(mut options) = serde_json::from_slice::<Self>(&bytes) {
                options.intensity = options.intensity.min(3);
                options.wind = options.wind.min(2);
                options.depth = options.depth.min(3);
                return options;
            }
        }
        let mut options = Self::default();
        if let Ok(legacy) = fs::read_to_string(directory.join("settings.ini")) {
            for (key, value) in legacy.lines().filter_map(|line| line.split_once('=')) {
                let value = value.trim();
                let on = value == "1" || value.eq_ignore_ascii_case("true");
                let level = |default: u8, max: u8| value.parse::<u8>().unwrap_or(default).min(max);
                match key.trim() {
                    "Intensity" => options.intensity = level(options.intensity, 3),
                    "WindLevel" => options.wind = level(options.wind, 2),
                    "SnowDepthLevel" => options.depth = level(options.depth, 3),
                    "Accumulate" => options.accumulate = on,
                    "Lights" => options.lights = on,
                    "Tree" => options.tree = on,
                    "Snowman" => options.snowman = on,
                    "PlowBreaksSnowmen" => options.plow_breaks = on,
                    "HideFullscreen" => options.hide_fullscreen = on,
                    "HighFps" => options.high_fps = on,
                    _ => {}
                }
            }
        }
        options
    }

    pub(crate) fn save(self) -> io::Result<()> {
        let directory = directory();
        fs::create_dir_all(&directory)?;
        crate::model::atomic_write(
            &directory.join("controls.json"),
            &serde_json::to_vec(&self)?,
        )
    }

    fn send(self, pipe: &mut impl Write) -> io::Result<()> {
        writeln!(
            pipe,
            "options {} {} {} {} {} {} {} {} {} {} {}",
            self.intensity,
            self.wind,
            self.depth,
            u8::from(self.accumulate),
            u8::from(self.lights),
            u8::from(self.tree),
            u8::from(self.snowman),
            u8::from(self.plow_breaks),
            u8::from(self.hide_fullscreen),
            u8::from(self.high_fps),
            u8::from(self.paused)
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SnowAction {
    ClearSnow,
    ClearSnowmen,
    ResetTree,
    MoveTree,
    MoveDecorations,
    ShakeTree,
    Roll,
    CancelPlay,
    StartPlow,
    StopPlow,
    Left,
    Right,
}

impl SnowAction {
    fn command(self) -> &'static str {
        match self {
            Self::ClearSnow => "clear-snow",
            Self::ClearSnowmen => "clear-snowmen",
            Self::ResetTree => "reset-tree",
            Self::MoveTree => "move-tree",
            Self::MoveDecorations => "move-decorations",
            Self::ShakeTree => "shake-tree",
            Self::Roll => "roll",
            Self::CancelPlay => "cancel-play",
            Self::StartPlow => "start-plow",
            Self::StopPlow => "stop-plow",
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RendererStatus {
    pub ready: bool,
    pub plow: bool,
    pub playing: bool,
}

#[derive(Default)]
pub struct DesktopSnow {
    child: Option<Child>,
    wanted: bool,
    notified: bool,
    next_check: Option<Instant>,
    sent: Option<SnowOptions>,
    last_drive: Option<(SnowAction, Instant)>,
    output: Option<Receiver<String>>,
    pub status: RendererStatus,
    snowman_knocked: bool,
}

impl DesktopSnow {
    pub fn sync(
        &mut self,
        wanted: bool,
        options: SnowOptions,
        actions: Vec<SnowAction>,
        ctx: &egui::Context,
    ) -> Option<&'static str> {
        let now = Instant::now();
        if wanted != self.wanted {
            self.wanted = wanted;
            self.notified = false;
            self.next_check = None;
            if !wanted {
                if let Some(child) = &mut self.child {
                    child.stdin.take();
                }
                self.status = RendererStatus::default();
            }
        }
        if wanted {
            self.read_output();
            if self
                .child
                .as_ref()
                .is_some_and(|child| child.stdin.is_some())
                && self.send(options, actions, now).is_err()
            {
                self.child.as_mut().unwrap().stdin.take();
                self.status = RendererStatus::default();
                self.next_check = None;
            }
        }
        if self.next_check.is_some_and(|deadline| now < deadline) {
            return None;
        }
        if let Some(child) = &mut self.child {
            if let Ok(Some(exit)) = child.try_wait() {
                let unexpected = child.stdin.is_some();
                self.child = None;
                self.output = None;
                self.status = RendererStatus::default();
                if wanted && unexpected {
                    self.check_after(ctx, Duration::from_secs(5));
                    return self.report(if exit.code() == Some(2) {
                        crate::tr!(
                            "独立版圣诞桌面正在运行，退出后岛仔会接管落雪",
                            "Quit the standalone Christmas Desktop to let Daozai take over."
                        )
                    } else {
                        crate::tr!(
                            "桌面落雪已退出，稍后会重新启动",
                            "Desktop snow stopped and will retry shortly."
                        )
                    });
                }
            } else {
                let delay = if child.stdin.is_some() { 2000 } else { 250 };
                self.check_after(ctx, Duration::from_millis(delay));
                return None;
            }
        }
        if !wanted {
            self.next_check = None;
            return None;
        }
        match launch(options, ctx.clone()) {
            Ok((child, output)) => {
                self.child = Some(child);
                self.output = Some(output);
                self.sent = Some(options);
                self.last_drive = None;
                self.check_after(ctx, Duration::from_secs(2));
                None
            }
            Err(_) => {
                self.check_after(ctx, Duration::from_secs(5));
                self.report(crate::tr!(
                    "暂时无法启动桌面落雪，稍后会重试",
                    "Could not start desktop snow. Retrying shortly."
                ))
            }
        }
    }

    pub fn take_snowman_knocked(&mut self) -> bool {
        std::mem::take(&mut self.snowman_knocked)
    }

    fn read_output(&mut self) {
        if let Some(output) = &self.output {
            for line in output.try_iter() {
                match line.as_str() {
                    "snowman-knocked" => {
                        self.snowman_knocked = true;
                        if let Some(sent) = &mut self.sent {
                            sent.snowman = false;
                        }
                    }
                    "state 0 0" | "state 0 1" | "state 1 0" | "state 1 1" => {
                        let bytes = line.as_bytes();
                        self.status = RendererStatus {
                            ready: true,
                            plow: bytes[6] == b'1',
                            playing: bytes[8] == b'1',
                        };
                    }
                    _ => {}
                }
            }
        }
    }

    fn send(
        &mut self,
        options: SnowOptions,
        actions: Vec<SnowAction>,
        now: Instant,
    ) -> io::Result<()> {
        let Some(pipe) = self.child.as_mut().and_then(|child| child.stdin.as_mut()) else {
            return Ok(());
        };
        let options = if self.snowman_knocked {
            SnowOptions {
                snowman: false,
                ..options
            }
        } else {
            options
        };
        if self.sent != Some(options) {
            options.send(pipe)?;
            self.sent = Some(options);
        }
        if self.status.ready {
            for action in actions {
                if matches!(action, SnowAction::Left | SnowAction::Right) {
                    if self.last_drive.is_some_and(|(last, at)| {
                        last == action && now - at < Duration::from_millis(90)
                    }) {
                        continue;
                    }
                    self.last_drive = Some((action, now));
                }
                writeln!(pipe, "{}", action.command())?;
            }
        }
        Ok(())
    }

    fn check_after(&mut self, ctx: &egui::Context, delay: Duration) {
        self.next_check = Some(Instant::now() + delay);
        ctx.request_repaint_after(delay);
    }

    fn report(&mut self, text: &'static str) -> Option<&'static str> {
        let first = !self.notified;
        self.notified = true;
        first.then_some(text)
    }
}

fn directory() -> PathBuf {
    crate::model::config_dir().join("christmas-desktop")
}

fn launch(options: SnowOptions, ctx: egui::Context) -> io::Result<(Child, Receiver<String>)> {
    let directory = directory();
    fs::create_dir_all(&directory)?;
    let executable = directory.join("daozai-christmas-desktop-1.2.2.exe");
    if !fs::read(&executable).is_ok_and(|bytes| bytes == RENDERER) {
        crate::model::atomic_write(&executable, RENDERER)?;
    }
    let mut child = Command::new(&executable)
        .arg("--daozai")
        .arg(directory)
        .arg(std::process::id().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x08000000)
        .spawn()?;
    options.send(child.stdin.as_mut().unwrap())?;
    let stream = child.stdout.take().unwrap();
    let (tx, output) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
            ctx.request_repaint();
        }
    });
    Ok((child, output))
}

/// 沿岛体轮廓对屏幕的竖直方向取上下交点。雪始终落在物理上方。
fn upper_slice(outline: &[Pos2], x: f32) -> Option<(f32, f32)> {
    let (mut top, mut bottom) = (f32::INFINITY, f32::NEG_INFINITY);
    for (&a, &b) in outline.iter().zip(outline.iter().cycle().skip(1)) {
        if x < a.x.min(b.x) || x > a.x.max(b.x) {
            continue;
        }
        let dx = b.x - a.x;
        if dx.abs() < 0.001 {
            top = top.min(a.y.min(b.y));
            bottom = bottom.max(a.y.max(b.y));
        } else {
            let y = egui::lerp(a.y..=b.y, (x - a.x) / dx);
            top = top.min(y);
            bottom = bottom.max(y);
        }
    }
    (bottom > top).then_some((top, bottom))
}

pub(crate) fn paint_island(painter: &Painter, body: Rect, outline: Option<&[Pos2]>, radius: f32) {
    if body.height() < 2.0 || body.width() < 8.0 {
        return;
    }
    let radius = radius.min(body.height().min(body.width()) * 0.5);
    let (left, right) = outline.map_or((body.left(), body.right()), |points| {
        points
            .iter()
            .fold((body.left(), body.right()), |(left, right), p| {
                (left.min(p.x), right.max(p.x))
            })
    });
    let width = right - left;
    let narrow = width < 110.0;
    let count = (width / if narrow { 1.2 } else { 2.8 })
        .ceil()
        .clamp(12.0, 420.0) as usize;
    let mut mesh = egui::Mesh::default();
    let mut previous = None;
    for i in 1..count {
        let t = i as f32 / count as f32;
        let x = left + width * t;
        let slice = if let Some(points) = outline {
            upper_slice(points, x)
        } else {
            let dx = ((body.left() + radius - x).max(x - body.right() + radius)).max(0.0);
            let cut = radius - (radius * radius - dx * dx).max(0.0).sqrt();
            Some((body.top() + cut, body.bottom() - cut))
        };
        let Some((top, bottom)) = slice else {
            previous = None;
            continue;
        };
        // 靠两端逐渐变薄，宽岛用几处相连的雪堆，窄岛在圆肩上留一个柔和的雪帽。
        let fade = if narrow { 0.20 } else { 0.075 };
        let edge = (t.min(1.0 - t) / fade).min(1.0);
        let edge = edge * edge * (3.0 - 2.0 * edge);
        let mounds = if narrow {
            1.0 - ((t - 0.47) / 0.46).powi(2)
        } else {
            [
                (0.17_f32, 0.15_f32, 0.93_f32),
                (0.49, 0.24, 0.58),
                (0.79, 0.17, 0.85),
            ]
            .iter()
            .map(|&(center, spread, weight)| {
                weight * (1.0 - ((t - center) / spread).powi(2)).max(0.0).powi(2)
            })
            .sum()
        };
        let scallops = 0.67 * (t * 54.0).sin() + 0.37 * (t * 123.0).cos();
        let depth = (edge * (2.35 + 6.7 * mounds.max(0.0) + scallops))
            .min((bottom - top) * if narrow { 0.40 } else { 0.28 });
        if depth < 0.45 {
            previous = None;
            continue;
        }

        let index = mesh.vertices.len() as u32;
        let surface = top + 0.20;
        for (fraction, color) in [
            (0.00, Color32::from_rgba_unmultiplied(222, 240, 251, 150)),
            (0.18, Color32::from_rgb(244, 251, 255)),
            (0.55, Color32::from_rgb(234, 245, 250)),
            (0.81, Color32::from_rgba_unmultiplied(191, 220, 236, 225)),
            (1.00, Color32::TRANSPARENT),
        ] {
            mesh.colored_vertex(pos2(x, surface + depth * fraction), color);
        }
        if let Some(prior) = previous {
            for row in 0..4 {
                mesh.add_triangle(prior + row, index + row, index + row + 1);
                mesh.add_triangle(prior + row, index + row + 1, prior + row + 1);
            }
        }
        previous = Some(index);
    }
    if !mesh.indices.is_empty() {
        painter.add(Shape::mesh(mesh));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Dock, shape};

    #[test]
    fn christmas_snow_stays_inside_all_docked_outlines() {
        for (dock, rect) in [
            (
                Dock::Top,
                Rect::from_min_max(pos2(37.0, 0.0), pos2(367.0, 36.0)),
            ),
            (
                Dock::Bottom,
                Rect::from_min_max(pos2(37.0, 280.0), pos2(367.0, 316.0)),
            ),
            (
                Dock::Left,
                Rect::from_min_max(pos2(0.0, 31.0), pos2(36.0, 175.0)),
            ),
            (
                Dock::Right,
                Rect::from_min_max(pos2(360.0, 31.0), pos2(396.0, 175.0)),
            ),
        ] {
            let outline = shape::outline_docked(rect, dock, 5.0, 8.0, 12.5);
            let ctx = egui::Context::default();
            let out = ctx.run(egui::RawInput::default(), |ctx| {
                let painter = ctx.layer_painter(egui::LayerId::background());
                paint_island(&painter, rect, Some(&outline), 12.5);
                paint_island(&painter, rect, None, 12.5);
            });
            let meshes = out
                .shapes
                .iter()
                .filter_map(|item| match &item.shape {
                    Shape::Mesh(mesh) => Some(mesh),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(meshes.len(), 2, "{dock:?}");
            for vertex in &meshes[0].vertices {
                let (top, bottom) = upper_slice(&outline, vertex.pos.x).unwrap();
                assert!(vertex.pos.y >= top && vertex.pos.y <= bottom, "{dock:?}");
            }
        }
    }
}
