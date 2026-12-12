//! 正式版更新检查、手动安装及用户开启的托盘退出更新。
use eframe::egui;
use std::{io::{Read, Write}, path::PathBuf, sync::{mpsc::{self, Receiver}, Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant}};

const REPOSITORY: &str = "https://github.com/Renly1994/xiaotang-daozai";
const GITEE_REPO: &str = "https://gitee.com/xiaotangtoken/xiaotang-daozai";
const GITEE_MANIFEST: &str = "https://gitee.com/xiaotangtoken/xiaotang-daozai/raw/main/updates/latest.json";
const GITEE_RELEASES: &str = "https://gitee.com/xiaotangtoken/xiaotang-daozai/releases";
const MAX_METADATA: usize = 256 * 1024;
const API: &str = "https://api.github.com/repos/Renly1994/xiaotang-daozai/releases/latest";
const RELEASES: &str = "https://github.com/Renly1994/xiaotang-daozai/releases/latest";
const BACKUP_DOWNLOAD: &str = "https://pan.quark.cn/s/0a39b4e1f332";
const STARTUP_WINDOW: Duration = Duration::from_secs(10);
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 3600);
const RETRY_INTERVAL: Duration = Duration::from_secs(3600);
const MANUAL_INTERVAL: Duration = Duration::from_secs(30);
pub(crate) const AUTO_UPDATE_AVAILABLE: bool = cfg!(all(windows, not(debug_assertions))) && option_env!("DAOZAI_TEST_BUILD").is_none();
#[cfg(windows)]
const INSTALL_PREPARE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
struct Release { version: String, notes: String, page: String, package: Option<Package> }
#[derive(Clone, Debug)]
pub(crate) struct Package { pub(crate) url: String, pub(crate) size: u64, pub(crate) hash: String }
enum Event { Checked(Result<Option<Release>, String>), Progress(f32), MirrorDownload, Ready(DownloadedUpdate), Installed, Failed(String) }

struct DownloadedUpdate(PathBuf);

impl DownloadedUpdate {
    fn install(mut self, restart: bool) -> Result<(), String> {
        launch_installer(&self.0, restart)?;
        // 安装脚本接管目录并在成功后清理。
        self.0.clear();
        Ok(())
    }
}

impl Drop for DownloadedUpdate {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() { let _ = std::fs::remove_dir_all(&self.0); }
    }
}

#[derive(Clone, Default)]
pub(crate) struct ExitAction(Arc<Mutex<Option<DownloadedUpdate>>>);

impl ExitAction {
    pub(crate) fn apply(&self) {
        let update = self.0.lock().unwrap().take();
        if let Some(update) = update {
            if let Err(error) = update.install(false) {
                crate::resources::append_log(&crate::model::config_dir().join("diagnostics"), "updates",
                    &format!("{} 托盘退出时无法启动更新程序：{error}", chrono::Utc::now().timestamp()));
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct State {
    rx: Option<Receiver<Event>>,
    result: Option<Result<Option<Release>, String>>,
    cancel: Option<Arc<AtomicBool>>,
    progress: f32,
    message: String,
    dialog_open: bool,
    focus_requested: bool,
    logo: Option<egui::TextureHandle>,
    startup_check_until: Option<Instant>,
    manual_check_after: Option<Instant>,
    automatic_check_until: Option<Instant>,
    auto_update: Option<bool>,
    next_auto_check: Option<Instant>,
    background_download: bool,
    staged: ExitAction,
    notified_version: Option<String>,
    history_path: Option<PathBuf>,
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel { cancel.store(true, Ordering::Relaxed); }
        self.staged.0.lock().unwrap().take();
    }
}

impl State {
    pub(crate) fn load(path: PathBuf) -> Self {
        let mut state = Self::default();
        let (next, notified_version) = std::fs::read(&path).ok()
            .and_then(|bytes| serde_json::from_slice::<(i64, Option<String>)>(&bytes).ok())
            .unwrap_or_default();
        let wait = next.saturating_sub(chrono::Utc::now().timestamp()).clamp(0, CHECK_INTERVAL.as_secs() as i64);
        state.next_auto_check = Some(Instant::now() + Duration::from_secs(wait as u64));
        if option_env!("DAOZAI_TEST_BUILD").is_none() && wait == 0 {
            state.startup_check_until = Some(Instant::now() + STARTUP_WINDOW);
        }
        state.notified_version = notified_version;
        state.history_path = Some(path);
        state
    }

    pub(crate) fn set_auto_update(&mut self, enabled: bool) {
        self.configure_auto_update(enabled && AUTO_UPDATE_AVAILABLE);
    }

    fn configure_auto_update(&mut self, enabled: bool) {
        if self.auto_update == Some(enabled) { return; }
        // 首次读取设置沿用上次检查时间，手动打开则立即检查。
        if enabled && self.auto_update == Some(false) { self.next_auto_check = None; }
        self.auto_update = Some(enabled);
        if enabled { self.startup_check_until = None; }
        else {
            if self.automatic_check_until.take().is_some() { self.rx = None; }
            if self.background_download {
                if let Some(cancel) = &self.cancel { cancel.store(true, Ordering::Relaxed); }
            }
            if self.staged.0.lock().unwrap().take().is_some() { self.message.clear(); }
        }
    }

    pub(crate) fn exit_action(&self) -> ExitAction { self.staged.clone() }

    fn staged_ready(&self) -> bool { self.staged.0.lock().unwrap().is_some() }

    fn automatic_wait(&self, now: Instant) -> Option<Duration> {
        (self.auto_update == Some(true) && self.rx.is_none() && !self.staged_ready())
            .then(|| self.next_auto_check.map(|due| due.saturating_duration_since(now)).unwrap_or_default())
    }

    fn remember_check(&mut self, delay: Duration) {
        self.next_auto_check = Some(Instant::now() + delay);
        let Some(path) = &self.history_path else { return };
        let next = chrono::Utc::now().timestamp() + delay.as_secs() as i64;
        if let Some(parent) = path.parent() {
            if std::fs::create_dir_all(parent).is_err() { return; }
        }
        if let Ok(bytes) = serde_json::to_vec(&(next, &self.notified_version)) {
            let _ = crate::model::atomic_write(path, &bytes);
        }
    }

    fn take_startup_check(&mut self, now: Instant) -> Option<Instant> {
        self.startup_check_until.take().filter(|until| now < *until)
    }

    fn manual_wait(&self) -> Duration {
        self.manual_check_after.map(|t| t.saturating_duration_since(Instant::now())).unwrap_or_default()
    }

    fn begin_check(&mut self, ctx: &egui::Context, automatic_until: Option<Instant>, load: impl FnOnce() -> Result<Option<Release>, String> + Send + 'static) -> bool {
        if self.rx.is_some() || self.staged_ready() || (automatic_until.is_none() && !self.manual_wait().is_zero()) { return false; }
        let (tx, rx) = mpsc::channel(); self.rx = Some(rx); self.automatic_check_until = automatic_until;
        self.message.clear(); self.result = None; self.dialog_open = false; self.focus_requested = false;
        let ctx = ctx.clone();
        std::thread::spawn(move || { let _ = tx.send(Event::Checked(load())); ctx.request_repaint(); });
        true
    }

    fn start_download(&mut self, ctx: &egui::Context, release: Release, background: bool, fetch: DownloadFn) {
        let (tx, rx) = mpsc::channel(); self.rx = Some(rx);
        let cancel = Arc::new(AtomicBool::new(false)); self.cancel = Some(cancel.clone());
        self.background_download = background;
        self.progress = 0.0; self.message.clear();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let event = match fetch(&release, &tx, &cancel) {
                Ok(work) => Event::Ready(DownloadedUpdate(work)),
                Err(error) => Event::Failed(error),
            };
            let _ = tx.send(event); ctx.request_repaint();
        });
    }

    fn install_now(&mut self, ctx: &egui::Context, update: DownloadedUpdate) {
        let (tx, rx) = mpsc::channel(); self.rx = Some(rx);
        self.message = crate::tr!("正在准备重启…", "Preparing to restart…").into();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let event = match update.install(true) { Ok(()) => Event::Installed, Err(error) => Event::Failed(error) };
            let _ = tx.send(event); ctx.request_repaint();
        });
    }

    pub(crate) fn poll(&mut self, ctx: &egui::Context) {
        self.poll_downloads(ctx, download);
    }

    fn poll_downloads(&mut self, ctx: &egui::Context, fetch: DownloadFn) {
        loop {
            let event = match self.rx.as_ref().map(|rx| rx.try_recv()) {
                Some(Ok(event)) => event,
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    self.rx = None; self.cancel = None;
                    if self.automatic_check_until.take().is_some() || self.background_download { self.remember_check(RETRY_INTERVAL); }
                    self.background_download = false;
                    self.message = crate::tr!("检查或下载已中断，请重试。", "The update was interrupted. Try again.").into(); break;
                }
                _ => break,
            };
            match event {
                Event::Checked(result) => {
                    let automatic_until = self.automatic_check_until.take();
                    let now = Instant::now();
                    self.manual_check_after = Some(now + MANUAL_INTERVAL);
                    let new_notice = matches!(&result, Ok(Some(release)) if self.notified_version.as_deref() != Some(release.version.as_str()));
                    let automatic = automatic_until.is_some() && self.auto_update == Some(true);
                    let download = automatic && matches!(&result, Ok(Some(release)) if release.package.is_some());
                    self.dialog_open = !automatic && matches!(&result, Ok(Some(_))) && automatic_until.is_none_or(|until| now < until && new_notice);
                    self.focus_requested = self.dialog_open;
                    if self.dialog_open { if let Ok(Some(release)) = &result { self.notified_version = Some(release.version.clone()); } }
                    // 错过启动时段的新版留在设置里，下次启动时可以再提醒。
                    let delay = if result.is_err() || download { RETRY_INTERVAL }
                        else if !automatic && new_notice && !self.dialog_open { Duration::ZERO }
                        else { CHECK_INTERVAL };
                    self.remember_check(delay);
                    self.rx = None;
                    if download {
                        if let Ok(Some(release)) = &result { self.start_download(ctx, release.clone(), true, fetch); }
                    }
                    self.result = Some(result);
                }
                Event::Progress(value) => self.progress = value,
                Event::MirrorDownload => {
                    self.progress = 0.0;
                    self.message = crate::tr!("正在通过 Gitee 镜像下载…", "Downloading from the Gitee mirror…").into();
                }
                Event::Failed(message) => {
                    if self.background_download {
                        let canceled = self.cancel.as_ref().is_some_and(|cancel| cancel.load(Ordering::Relaxed));
                        self.remember_check(if canceled { CHECK_INTERVAL } else { RETRY_INTERVAL });
                    }
                    self.background_download = false;
                    self.message = message; self.rx = None; self.cancel = None;
                }
                Event::Ready(update) => {
                    let background = std::mem::take(&mut self.background_download);
                    self.rx = None;
                    if self.cancel.take().is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
                        if background { self.remember_check(CHECK_INTERVAL); }
                        self.message = crate::tr!("下载已取消", "Download canceled").into();
                        continue;
                    }
                    if background {
                        if self.auto_update == Some(true) {
                            *self.staged.0.lock().unwrap() = Some(update);
                            self.message = crate::tr!("更新已就绪，从托盘退出岛仔时安装。", "Update ready. It will install when you quit Daozai from the tray.").into();
                        }
                    } else { self.install_now(ctx, update); }
                }
                Event::Installed => {
                    self.rx = None;
                    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
                }
            }
        }
        if !cfg!(test) {
            let now = Instant::now();
            if self.auto_update == Some(true) {
                if let Some(wait) = self.automatic_wait(now) {
                    if wait.is_zero() { self.begin_check(ctx, Some(now + STARTUP_WINDOW), check); }
                    else { ctx.request_repaint_after(wait); }
                }
            } else if let Some(until) = self.take_startup_check(now) { self.begin_check(ctx, Some(until), check); }
        }
        if self.rx.is_some() && self.automatic_check_until.is_none() { ctx.request_repaint_after(Duration::from_millis(100)); }
    }

    pub(crate) fn ui(&mut self, ui: &mut egui::Ui) {
        let wait = self.manual_wait();
        let staged = self.staged_ready();
        if ui.add_enabled(self.rx.is_none() && !staged && wait.is_zero(), egui::Button::new(crate::tr!("检查更新", "Check for updates"))).clicked() {
            self.begin_check(ui.ctx(), None, check);
        }
        match &self.result {
            Some(Ok(Some(release))) => {
                if ui.button(crate::tr!("发现新版本 {} · 查看更新", "Version {} available · View update"; release.version)).clicked() {
                    self.dialog_open = true; self.focus_requested = true;
                }
                if self.auto_update == Some(true) && release.package.is_none() {
                    ui.hyperlink_to(crate::tr!("此版本需通过浏览器下载", "Download this version in your browser"), &release.page);
                }
            }
            Some(Ok(None)) => { ui.label(crate::tr!("当前已是最新版本", "You have the latest version")); }
            Some(Err(message)) => {
                ui.label(message);
                ui.hyperlink_to("GitHub", RELEASES);
                ui.hyperlink_to("Gitee", GITEE_RELEASES);
            }
            None if self.rx.is_some() => { ui.label(crate::tr!("正在检查…", "Checking…")); }
            _ => {}
        }
        if self.background_download {
            ui.add(egui::ProgressBar::new(self.progress).show_percentage().text(crate::tr!("正在自动下载更新", "Downloading update automatically")));
        }
        if !self.message.is_empty() { ui.weak(&self.message); }
        if self.rx.is_none() && !staged && !wait.is_zero() {
            let seconds = wait.as_secs_f64().ceil() as u64;
            ui.weak(crate::tr!("显示上次结果，本机 {seconds} 秒后可重新检查。", "Showing the last result. Check again in {seconds} sec.";));
            ui.ctx().request_repaint_after(Duration::from_secs(1).min(wait));
        }
        ui.add_space(5.0);
    }

    fn dismiss(&mut self) {
        if !self.background_download {
            if let Some(cancel) = &self.cancel { cancel.store(true, Ordering::Relaxed); }
        }
        self.dialog_open = false;
    }

    pub(crate) fn dialog_ui(&mut self, ctx: &egui::Context) {
        use crate::theme::{self, W};
        if !self.dialog_open { return; }
        let Some(Ok(Some(release))) = self.result.clone() else { return; };
        let focus = std::mem::take(&mut self.focus_requested);
        let logo = self.logo.get_or_insert_with(|| {
            let icon = theme::app_icon();
            ctx.load_texture("update-logo", egui::ColorImage::from_rgba_unmultiplied([icon.width as usize,icon.height as usize],&icon.rgba),egui::TextureOptions::LINEAR)
        }).id();
        let installing = self.rx.is_some() && self.cancel.is_none();
        ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("daozai-update"),
            egui::ViewportBuilder::default().with_title(crate::tr!("岛仔更新", "Daozai Update")).with_icon(theme::app_icon())
                .with_inner_size([520.0, 416.0]).with_resizable(false).with_decorations(false)
                .with_transparent(true).with_active(true), |ctx, _| {
                if focus {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                if ctx.input(|input| input.viewport().close_requested()) {
                    if installing { ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose); }
                    else { self.dismiss(); return; }
                }
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
                    let window = ui.max_rect().shrink(8.0);
                    #[cfg(windows)]
                    clip_update_window(window, ctx.pixels_per_point());
                    ui.painter().rect_filled(window, 22.0, egui::Color32::from_rgb(25,25,28));
                    ui.painter().rect_stroke(window, 22.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(55,55,61)), egui::StrokeKind::Inside);
                    let close_rect = egui::Rect::from_min_size(window.right_top()+egui::vec2(-42.0,12.0),egui::vec2(28.0,28.0));
                    let close = ui.interact(close_rect, ui.id().with("update-close"), egui::Sense::click()).on_hover_text(crate::tr!("关闭", "Close"));
                    if close.hovered() { ui.painter().rect_filled(close_rect, 8.0, theme::BTN_HOVER); }
                    let center = close_rect.center();
                    for direction in [-1.0,1.0] {
                        ui.painter().line_segment([center+egui::vec2(-4.0,-4.0*direction),center+egui::vec2(4.0,4.0*direction)],egui::Stroke::new(1.5,theme::GRAY));
                    }
                    if close.clicked() && !installing { self.dismiss(); }
                    let drag_rect = egui::Rect::from_min_max(window.min,egui::pos2(close_rect.left()-8.0,window.top()+42.0));
                    if ui.interact(drag_rect,ui.id().with("update-drag"),egui::Sense::drag()).drag_started() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                    ui.scope_builder(egui::UiBuilder::new().max_rect(window.shrink2(egui::vec2(24.0,24.0))), |ui| {
                        let style = ui.style_mut();
                        style.visuals.override_text_color = Some(theme::WHITE);
                        style.visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(10);
                        style.visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(10);
                        style.visuals.widgets.active.corner_radius = egui::CornerRadius::same(10);
                        style.spacing.item_spacing = egui::vec2(10.0,8.0);
                        style.text_styles.insert(egui::TextStyle::Body,theme::font(13.0,W::Regular));
                        style.text_styles.insert(egui::TextStyle::Button,theme::font(13.0,W::Semibold));
                        ui.horizontal(|ui| {
                            ui.image((logo,egui::vec2(52.0,52.0)));
                            ui.add_space(4.0);
                            ui.vertical(|ui| {
                                ui.label(egui::RichText::new(crate::tr!("岛仔有新版本了", "A Daozai update is available")).font(theme::font(21.0,W::Semibold)));
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(option_env!("DAOZAI_BUILD_LABEL").unwrap_or(env!("CARGO_PKG_VERSION"))).color(theme::DIM));
                                    ui.label(egui::RichText::new("→").color(theme::DIM));
                                    egui::Frame::new().fill(theme::alpha_blue(0.12)).corner_radius(6.0)
                                        .inner_margin(egui::Margin::symmetric(8,3)).show(ui, |ui| {
                                            ui.label(egui::RichText::new(&release.version).color(theme::BLUE).font(theme::font(12.0,W::Semibold)));
                                        });
                                });
                            });
                        });
                        ui.add_space(12.0);
                        egui::Frame::new().fill(egui::Color32::from_rgb(35,35,39)).corner_radius(12.0)
                            .inner_margin(16.0).show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(egui::RichText::new(crate::tr!("本次更新", "What's new")).color(theme::GRAY).font(theme::font(11.5,W::Semibold)));
                                egui::ScrollArea::vertical().id_salt("update-notes").max_height(96.0).min_scrolled_height(96.0)
                                    .auto_shrink([false,false]).show(ui, |ui| {
                                        if release.notes.trim().is_empty() { ui.label(crate::tr!("新版本已准备好。", "The update is ready.")); }
                                        else { for line in release.notes.lines() {
                                            let line = line.trim();
                                            if line.is_empty() { ui.add_space(3.0); continue; }
                                            let heading = line.starts_with('#');
                                            let text = if heading { line.trim_start_matches('#').trim().to_owned() }
                                                else if let Some(item) = line.strip_prefix("- ").or_else(||line.strip_prefix("* ")) { format!("•  {item}") }
                                                else { line.to_owned() };
                                            ui.label(egui::RichText::new(text).font(theme::font(13.0,if heading{W::Semibold}else{W::Regular})).color(egui::Color32::from_gray(225)));
                                        } }
                                    });
                            });
                        ui.add_space(4.0);
                        let message = if !self.message.is_empty() { &self.message }
                            else if self.background_download { crate::tr!("更新下载完成后，将在你从托盘退出岛仔时安装。", "After downloading, the update will install when you quit Daozai from the tray.") }
                            else { crate::tr!("更新后自动重启，设置和记录会保留。", "Daozai restarts after updating and keeps your settings and history.") };
                        ui.label(egui::RichText::new(message).color(theme::DIM).size(11.5));
                        if self.cancel.is_some() {
                            ui.add(egui::ProgressBar::new(self.progress).fill(theme::BLUE).desired_height(8.0));
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(if self.progress==0.0{crate::tr!("正在连接下载服务器…", "Connecting to the download server…").into()}else if self.progress<1.0{crate::tr!("正在下载更新 · {:.0}%", "Downloading update · {:.0}%";self.progress*100.0)}else{crate::tr!("正在校验安装包…", "Verifying the download…").into()}).color(theme::GRAY));
                                if ui.button(crate::tr!("取消下载", "Cancel download")).clicked() { self.cancel.as_ref().unwrap().store(true,Ordering::Relaxed); }
                            });
                        } else {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                if ui.add_enabled(!installing,egui::Button::new(crate::tr!("稍后", "Later")).fill(theme::BTN).min_size(egui::vec2(110.0,40.0))).clicked() { self.dismiss(); }
                                let label = if installing { crate::tr!("正在准备重启…", "Preparing to restart…") }
                                    else if self.staged_ready() { crate::tr!("立即安装并重启", "Install and restart now") }
                                    else { crate::tr!("下载并安装", "Download and install") };
                                let install = egui::Button::new(egui::RichText::new(label).color(theme::WHITE))
                                    .fill(theme::BLUE).min_size(egui::vec2(ui.available_width(),40.0));
                                if ui.add_enabled(release.package.is_some() && self.rx.is_none(),install).clicked() {
                                    let staged = self.staged.0.lock().unwrap().take();
                                    if let Some(update) = staged { self.install_now(ui.ctx(), update); }
                                    else { self.start_download(ui.ctx(), release.clone(), false, download); }
                                }
                            });
                        }
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            ui.hyperlink_to(egui::RichText::new(crate::tr!("网盘下载", "Backup drive")).size(11.5).color(theme::BLUE),BACKUP_DOWNLOAD);
                            if release.package.as_ref().is_none_or(|p| !p.url.starts_with(GITEE_REPO)) {
                                ui.label(egui::RichText::new("·").color(theme::DIM));
                                ui.hyperlink_to(egui::RichText::new("Gitee").size(11.5).color(theme::BLUE), GITEE_RELEASES);
                            }
                            ui.label(egui::RichText::new("·").color(theme::DIM));
                            ui.hyperlink_to(egui::RichText::new(crate::tr!("浏览器下载", "Download in browser")).size(11.5).color(theme::GRAY),&release.page);
                            ui.label(egui::RichText::new("·").color(theme::DIM));
                            ui.hyperlink_to(egui::RichText::new(crate::tr!("查看发布说明", "Release notes")).size(11.5).color(theme::GRAY),&release.page);
                        });
                        if release.package.is_none() { ui.label(egui::RichText::new(crate::tr!("此版本请通过浏览器下载。", "Download this version in your browser.")).size(11.5).color(theme::DIM)); }
                    });
                    if self.rx.is_some() { ctx.request_repaint_after(Duration::from_millis(100)); }
                });
            });
    }

}

/// 只统计岛仔自己的文件（KB）。共享安装文件夹里的其他软件不算在内。
/// 诊断脚本已内嵌在程序里（`--collect-diagnostics`），安装目录不再附带单独的诊断文件。
fn own_files_kb(dir: &std::path::Path) -> u32 {
    let bytes: u64 = ["daozai.exe", "Uninstall.exe", "LICENSE", "THIRD_PARTY_NOTICES.txt"].iter()
        .filter_map(|name| std::fs::metadata(dir.join(name)).ok()).filter(|meta| meta.is_file()).map(|meta| meta.len()).sum();
    bytes.div_ceil(1024).min(u64::from(u32::MAX)) as u32
}

/// 启动时为安装版登记真实大小：旧版安装器没有写 `EstimatedSize`，
/// 软件管家会统计整个安装文件夹；装进共享文件夹时会显示几十 GB。只在登记的安装位置就是本程序所在目录时写入。
#[cfg(windows)]
pub fn record_install_size() {
    use windows::{core::w, Win32::System::Registry::{RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_SZ}};
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Daozai");
    let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(PathBuf::from)) else { return };
    let mut buffer = [0u16; 1024];
    let mut size = (buffer.len() * 2) as u32;
    if unsafe { RegGetValueW(HKEY_CURRENT_USER, key, w!("InstallLocation"), RRF_RT_REG_SZ, None, Some(buffer.as_mut_ptr().cast()), Some(&mut size)) }.is_err() { return; }
    let location = String::from_utf16_lossy(&buffer[..buffer.iter().position(|c| *c == 0).unwrap_or(0)]);
    let same = |a: &std::path::Path, b: &std::path::Path| a.canonicalize().ok().zip(b.canonicalize().ok()).is_some_and(|(a, b)| a == b);
    if location.trim().is_empty() || !same(std::path::Path::new(location.trim()), &dir) { return; }
    let kb = own_files_kb(&dir);
    if kb == 0 { return; }
    let _ = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key, w!("EstimatedSize"), REG_DWORD.0, Some((&kb as *const u32).cast()), 4) };
}

#[cfg(windows)]
fn clip_update_window(rect: egui::Rect, scale: f32) {
    use windows::Win32::{Foundation::{BOOL, HWND, LPARAM}, Graphics::Gdi::*,
        System::Threading::GetCurrentThreadId, UI::WindowsAndMessaging::*};
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
        let mut title = [0u16; 64];
        let len = GetWindowTextW(hwnd, &mut title) as usize;
        if !matches!(String::from_utf16_lossy(&title[..len]).as_str(), "岛仔更新" | "Daozai Update") { return BOOL(1); }
        let &(rect, scale) = &*(data.0 as *const (egui::Rect, f32));
        let region = update_window_region(rect, scale);
        let old = CreateRectRgn(0, 0, 0, 0);
        GetWindowRgn(hwnd, old);
        if EqualRgn(old, region).as_bool() || SetWindowRgn(hwnd, region, true) == 0 {
            let _ = DeleteObject(region);
        }
        let _ = DeleteObject(old);
        BOOL(0)
    }
    let data = (rect, scale);
    unsafe { let _ = EnumThreadWindows(GetCurrentThreadId(), Some(visit), LPARAM(&data as *const _ as isize)); }
}

#[cfg(windows)]
unsafe fn update_window_region(rect: egui::Rect, scale: f32) -> windows::Win32::Graphics::Gdi::HRGN {
    windows::Win32::Graphics::Gdi::CreateRoundRectRgn(
        (rect.left()*scale).round() as i32, (rect.top()*scale).round() as i32,
        (rect.right()*scale).round() as i32 + 1, (rect.bottom()*scale).round() as i32 + 1,
        (44.0*scale).round() as i32, (44.0*scale).round() as i32,
    )
}

fn update_agent_builder(proxy: Option<&str>, timeout: Duration) -> Result<ureq::AgentBuilder, String> {
    // 整体 timeout 会覆盖读取超时，分别限制连接和无数据等待。
    let mut builder = ureq::AgentBuilder::new().try_proxy_from_env(false)
        .timeout_connect(Duration::from_secs(20)).timeout_read(timeout).timeout_write(timeout);
    if let Some(proxy) = proxy {
        builder = builder.proxy(ureq::Proxy::new(proxy).map_err(|_| crate::tr!("代理地址无效，请检查代理设置后重试", "Invalid proxy address. Check your proxy settings and try again."))?);
    }
    Ok(builder)
}

pub(crate) fn http_agent_builder() -> Result<ureq::AgentBuilder, String> {
    let proxy = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "HTTP_PROXY", "http_proxy"]
        .iter().find_map(|key| std::env::var(key).ok().filter(|value| !value.trim().is_empty()))
        .or_else(crate::quota::system_proxy);
    update_agent_builder(proxy.as_deref(), Duration::from_secs(15))
}

fn check_error(error: ureq::Error) -> String {
    let limited_message = crate::tr!("更新服务暂时限流，请稍后再试。", "The update service is rate-limited. Try again later.");
    match error {
        ureq::Error::Status(429, _) => limited_message,
        ureq::Error::Status(403, response) => {
            let limited = response.header("X-RateLimit-Remaining") == Some("0") || response.has("Retry-After")
                || serde_json::from_reader::<_, serde_json::Value>(response.into_reader().take(8192))
                    .is_ok_and(|body| body["message"].as_str().is_some_and(|s| s.to_ascii_lowercase().contains("rate limit")));
            if limited { limited_message } else { crate::tr!("更新服务拒绝访问（403），可打开发布页查看版本。", "The update service denied access (403). See the releases page.") }
        }
        ureq::Error::Status(404, _) => crate::tr!("暂未找到正式版本，请查看发布页", "No release found. See the releases page."),
        _ => crate::tr!("无法连接更新服务，请检查网络或代理后重试", "Could not reach the update service. Check your connection or proxy and try again."),
    }.to_owned()
}

fn check() -> Result<Option<Release>, String> {
    check_sources(check_github, check_gitee)
}

fn check_sources(
    github: impl FnOnce() -> Result<Option<Release>, String>,
    gitee: impl FnOnce() -> Result<Option<Release>, String>,
) -> Result<Option<Release>, String> {
    match github() {
        ok @ Ok(_) => ok,
        Err(_) => gitee().map_err(|_| crate::tr!(
            "无法从 GitHub 或 Gitee 检查更新，可打开发布页手动下载。",
            "Could not check GitHub or Gitee. Open a releases page to download manually."
        ).into()),
    }
}

fn check_github() -> Result<Option<Release>, String> {
    let response = http_agent_builder()?.timeout(Duration::from_secs(5)).build()
        .get(API).set("User-Agent", concat!("Daozai/", env!("CARGO_PKG_VERSION")))
        .set("Accept", "application/vnd.github+json").call().map_err(check_error)?;
    release_info(&metadata(response)?, env!("CARGO_PKG_VERSION"))
}

fn metadata(response: ureq::Response) -> Result<serde_json::Value, String> {
    let invalid = || crate::tr!("更新信息格式异常，请稍后重试", "Invalid update data. Try again later.").to_owned();
    let mut bytes = Vec::new();
    response.into_reader().take((MAX_METADATA + 1) as u64).read_to_end(&mut bytes).map_err(|_| invalid())?;
    if bytes.len() > MAX_METADATA { return Err(invalid()); }
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

fn valid_package_fields(size: u64, hash: &str) -> bool {
    size > 0 && size <= 200 * 1024 * 1024 && hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit())
}

fn package_name(tag: &str) -> String {
    format!("Daozai-v{}-windows-x64.zip", tag.trim_start_matches('v'))
}

fn gitee_zip(tag: &str) -> String {
    format!("{GITEE_REPO}/releases/download/{tag}/{}", package_name(tag))
}

fn check_gitee() -> Result<Option<Release>, String> {
    let agent = update_agent_builder(None, Duration::from_secs(4))?.timeout(Duration::from_secs(4)).redirects(0).build();
    let response = gitee_get(&agent, GITEE_MANIFEST, None, &AtomicBool::new(false)).map_err(|e| e.message)?;
    mirror_release(&metadata(response)?, env!("CARGO_PKG_VERSION"))
}

fn mirror_release(value: &serde_json::Value, current: &str) -> Result<Option<Release>, String> {
    let invalid = || crate::tr!("Gitee 更新信息格式异常", "Invalid Gitee update data").to_owned();
    if value["schema"].as_u64() != Some(1) { return Err(invalid()); }
    let tag = value["version"].as_str().ok_or_else(invalid)?;
    let latest = version(tag).ok_or_else(invalid)?;
    if tag != format!("v{}.{}.{}", latest[0], latest[1], latest[2]) { return Err(invalid()); }
    let size = value["size"].as_u64().ok_or_else(invalid)?;
    let hash = value["sha256"].as_str().ok_or_else(invalid)?;
    if !valid_package_fields(size, hash) { return Err(invalid()); }
    if latest <= version(current).ok_or_else(invalid)? { return Ok(None); }
    Ok(Some(Release {
        version: tag.into(),
        notes: value["notes"].as_str().unwrap_or("").to_owned(),
        page: format!("{GITEE_REPO}/releases/tag/{tag}"),
        package: Some(Package {url: gitee_zip(tag), size, hash: hash.to_ascii_lowercase()}),
    }))
}

fn https_host(url: &url::Url, host: &str) -> bool {
    url.scheme() == "https" && url.host_str() == Some(host) && url.port().is_none()
        && url.username().is_empty() && url.password().is_none() && url.fragment().is_none()
}

fn numbered_path(path: &str, prefix: &str, suffix: &str) -> bool {
    path.strip_prefix(prefix).and_then(|s| s.strip_suffix(suffix))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

fn mirror_redirect(first: &url::Url, from: &url::Url, next: &str, name: Option<&str>) -> Option<url::Url> {
    let target = from.join(next).ok()?;
    let allowed = match name {
        None => from == first && https_host(&target, "raw.giteeusercontent.com")
            && target.path() == first.path()
            && target.query_pairs().any(|(k, v)| k == "signature" && !v.is_empty()),
        Some(name) => {
            let attachment = |u: &url::Url| https_host(u, "gitee.com")
                && numbered_path(u.path(), "/xiaotangtoken/xiaotang-daozai/attach_files/", &format!("/download/{name}"));
            if from == first {
                attachment(&target)
            } else {
                attachment(from) && https_host(&target, "foruda.gitee.com")
                    && target.path().rsplit_once('/').is_some_and(|(directory, filename)| {
                        numbered_path(directory, "/attach_file/", "") && filename.eq_ignore_ascii_case(name)
                    })
            }
        }
    };
    allowed.then_some(target)
}

fn gitee_get(agent: &ureq::Agent, initial: &str, name: Option<&str>, cancel: &AtomicBool) -> Result<ureq::Response, DownloadError> {
    let failed = || DownloadError::source(crate::tr!("无法连接 Gitee 镜像", "Could not reach the Gitee mirror"));
    let first = url::Url::parse(initial).map_err(|_| failed())?;
    let mut current = first.clone();
    let metadata_deadline = name.is_none().then(|| Instant::now() + Duration::from_secs(4));
    for _ in 0..3 {
        if cancel.load(Ordering::Relaxed) { return Err(DownloadError::canceled()); }
        let mut request = agent.get(current.as_str()).set("User-Agent", concat!("Daozai/", env!("CARGO_PKG_VERSION")))
            .set("Cache-Control", "no-cache");
        if let Some(deadline) = metadata_deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() { return Err(failed()); }
            request = request.timeout(remaining);
        }
        let response = request.call().map_err(|_| failed())?;
        match response.status() {
            200 => return Ok(response),
            301 | 302 | 303 | 307 | 308 => {
                current = response.header("Location").and_then(|loc| mirror_redirect(&first, &current, loc, name)).ok_or_else(failed)?;
            }
            _ => return Err(failed()),
        }
    }
    Err(failed())
}

fn release_info(value: &serde_json::Value, current: &str) -> Result<Option<Release>, String> {
    let Some(tag) = parse_release(value, current)? else { return Ok(None); };
    let name = package_name(&tag);
    let expected = format!("{REPOSITORY}/releases/download/{tag}/{name}");
    let package = value["assets"].as_array().and_then(|assets| assets.iter().find(|asset| asset["name"] == name))
        .and_then(|asset| {
            let hash = asset["digest"].as_str()?.strip_prefix("sha256:")?;
            let size = asset["size"].as_u64()?;
            (asset["browser_download_url"].as_str()? == expected && valid_package_fields(size, hash))
                .then(|| Package { url: expected, size, hash: hash.to_ascii_lowercase() })
        });
    Ok(Some(Release { page: format!("{REPOSITORY}/releases/tag/{tag}"), version: tag,
        notes: value["body"].as_str().unwrap_or("").to_owned(), package }))
}

type DownloadFn = fn(&Release, &mpsc::Sender<Event>, &AtomicBool) -> Result<PathBuf, String>;

#[cfg(windows)]
fn clean_interrupted_downloads(root: &std::path::Path, now: u128) {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::{Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0}, Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
        System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE}};
    let plain_dir = |path: &std::path::Path| std::fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0);
    if !root.parent().is_some_and(plain_dir) || !plain_dir(root) { return; }
    let Ok(entries) = std::fs::read_dir(root) else { return; };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((pid, time)) = name.to_str().and_then(|s| s.split_once('-')) else { continue };
        let (Ok(pid), Ok(time)) = (pid.parse::<u32>(), time.parse::<u128>()) else { continue };
        if pid == 0 || now.saturating_sub(time) < CHECK_INTERVAL.as_nanos() || !plain_dir(&entry.path()) { continue; }
        // 仍在运行、PID 已复用或无权确认时，保留该目录。
        match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
            Ok(handle) => {
                let exited = unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0;
                let _ = unsafe { CloseHandle(handle) };
                if !exited { continue; }
            }
            Err(error) if error.code() == windows::core::HRESULT::from_win32(ERROR_INVALID_PARAMETER.0) => {}
            Err(_) => continue,
        }
        // 托盘 ExitProcess 会中断下载线程。只清除旧包，保留可能存在的错误记录和回滚备份。
        let _ = std::fs::remove_file(entry.path().join("update.zip"));
        let _ = std::fs::remove_dir(entry.path());
    }
}

fn download(release: &Release, tx: &mpsc::Sender<Event>, cancel: &AtomicBool) -> Result<PathBuf, String> {
    let package = release.package.as_ref().ok_or(crate::tr!("请通过浏览器下载此版本", "Download this version in your browser"))?;
    let root = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).ok_or(crate::tr!("无法找到更新缓存目录", "Could not find the update cache folder"))?.join("Daozai/Updates");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    #[cfg(windows)] clean_interrupted_downloads(&root, now);
    let work = root.join(format!("{}-{now}", std::process::id()));
    std::fs::create_dir_all(&work).map_err(|_| crate::tr!("无法创建更新缓存", "Could not create the update cache"))?;
    let result = (|| {
        let name = package_name(&release.version);
        let mirror = gitee_zip(&release.version);
        let is_mirror = package.url == mirror;
        let progress = |value| { let _ = tx.send(Event::Progress(value)); };
        let get_mirror = || {
            let agent = update_agent_builder(None, Duration::from_secs(15)).map_err(DownloadError::source)?.redirects(0).build();
            gitee_get(&agent, &mirror, Some(&name), cancel)
        };
        let write_attempt = |response: ureq::Response| {
            let mut output = std::fs::File::create(work.join("update.zip")).map_err(|_| DownloadError::local(
                crate::tr!("无法保存更新包，请检查磁盘空间", "Could not save the update. Check available disk space.")))?;
            transfer_checked(&mut response.into_reader(), &mut output, package, cancel, progress)
        };
        let use_mirror = || { let _ = tx.send(Event::MirrorDownload); get_mirror().and_then(write_attempt) };
        let get_primary = || {
            let response = http_agent_builder().map_err(DownloadError::source)?.build()
                .get(&package.url).call().map_err(|_| DownloadError::source(crate::tr!("无法连接 GitHub 下载服务器", "Could not reach the GitHub download server")))?;
            let final_url = url::Url::parse(response.get_url()).map_err(|_| DownloadError::untrusted())?;
            if !["github.com", "release-assets.githubusercontent.com", "objects.githubusercontent.com"]
                .iter().any(|host| https_host(&final_url, host)) { return Err(DownloadError::untrusted()); }
            write_attempt(response)
        };
        download_sources(is_mirror, cancel, get_primary, use_mirror).map_err(|e| e.message)?;
        std::fs::write(work.join("apply.ps1"), concat!("\u{feff}", include_str!("../installer/update.ps1"))).map_err(|_| crate::tr!("无法准备更新程序", "Could not prepare the updater"))?;
        std::fs::write(work.join("version.txt"), release.version.trim_start_matches('v')).map_err(|_| crate::tr!("无法保存更新信息", "Could not save update information"))?;
        std::fs::write(work.join("hash.txt"), &package.hash).map_err(|_| crate::tr!("无法保存校验信息", "Could not save the update checksum"))?;
        if cancel.load(Ordering::Relaxed) { return Err(crate::tr!("下载已取消", "Download canceled").into()); }
        Ok(work.clone())
    })();
    if result.is_err() { let _ = std::fs::remove_dir_all(&work); }
    result
}

#[derive(Debug)]
struct DownloadError { can_retry: bool, message: String }

impl DownloadError {
    fn source(message: impl Into<String>) -> Self { Self { can_retry: true, message: message.into() } }
    fn local(message: impl Into<String>) -> Self { Self { can_retry: false, message: message.into() } }
    fn canceled() -> Self { Self::local(crate::tr!("下载已取消", "Download canceled")) }
    fn untrusted() -> Self {
        Self::source(crate::tr!("下载地址发生非预期跳转", "Unexpected download redirect"))
    }
}

fn download_sources<T>(
    mirror_only: bool, cancel: &AtomicBool,
    github: impl FnOnce() -> Result<T, DownloadError>,
    gitee: impl FnOnce() -> Result<T, DownloadError>,
) -> Result<T, DownloadError> {
    if cancel.load(Ordering::Relaxed) { return Err(DownloadError::canceled()); }
    if !mirror_only {
        match github() {
            success @ Ok(_) => return success,
            Err(error) if !error.can_retry => return Err(error),
            Err(_) if cancel.load(Ordering::Relaxed) => return Err(DownloadError::canceled()),
            Err(_) => {}
        }
    }
    gitee().map_err(|e| if e.can_retry {
        DownloadError::source(crate::tr!(
            "更新包下载或校验失败，请重试，或通过发布页和网盘手动下载。",
            "The download failed or could not be verified. Retry or use a releases page or the backup download."
        ))
    } else { e })
}

pub(crate) fn transfer(input: &mut impl Read, output: &mut impl Write, package: &Package, cancel: &AtomicBool, progress: impl FnMut(f32)) -> Result<(), String> {
    transfer_checked(input, output, package, cancel, progress).map_err(|e| e.message)
}

fn transfer_checked(input: &mut impl Read, output: &mut impl Write, package: &Package, cancel: &AtomicBool, mut progress: impl FnMut(f32)) -> Result<(), DownloadError> {
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0u8; 65536]; let mut total = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) { return Err(DownloadError::canceled()); }
        let length = input.read(&mut buffer).map_err(|_| DownloadError::source(
            crate::tr!("下载中断或等待超时，请重试或使用网盘下载", "Download interrupted or timed out. Try again or use the mirror.")))?;
        if length == 0 { break; }
        total += length as u64;
        if total > package.size { return Err(DownloadError::source(crate::tr!("更新包大小不符，请重新下载", "Unexpected download size. Download again."))); }
        output.write_all(&buffer[..length]).map_err(|_| DownloadError::local(
            crate::tr!("无法保存更新包，请检查磁盘空间", "Could not save the update. Check available disk space.")))?;
        hash.update(&buffer[..length]); progress(total as f32 / package.size as f32);
    }
    let digest: String = hash.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    if total != package.size || digest != package.hash { return Err(DownloadError::source(
        crate::tr!("更新包不完整或校验失败，请重新下载", "The update is incomplete or failed verification. Download again."))); }
    Ok(())
}

#[cfg(windows)]
fn launch_installer(work: &std::path::Path, restart: bool) -> Result<(), String> {
    let target = std::env::current_exe().map_err(|_| crate::tr!("无法找到当前程序", "Could not locate the current app"))?;
    let shell = std::env::var_os("SystemRoot").map(PathBuf::from).ok_or(crate::tr!("无法找到 Windows 目录", "Could not locate the Windows folder"))?
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut command = std::process::Command::new(shell);
    command.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(work.join("apply.ps1")).arg("-WorkPath").arg(work).arg("-TargetExe").arg(target)
        .arg("-ParentProcessId").arg(std::process::id().to_string());
    if !restart { command.arg("-NoRestart"); }
    let mut child = crate::child_process::spawn(&mut command)
        .map_err(|_| crate::tr!("无法启动更新程序，请通过浏览器下载安装", "Could not start the updater. Download and install the update in your browser."))?;
    // 脚本完成二次校验和解压后，才允许主程序退出。
    let ready = work.join("ready");
    let deadline = Instant::now() + INSTALL_PREPARE_TIMEOUT;
    let failure = loop {
        match child.try_wait() {
            Ok(None) => {}
            Ok(Some(status)) => break crate::tr!("更新程序在准备安装时退出（退出码 {}），请通过浏览器下载后安装。", "The updater exited during setup (code {}). Download and install the update in your browser."; status.code().unwrap_or(-1)),
            Err(error) => break crate::tr!("无法读取更新程序状态（{error}），请通过浏览器下载后安装。", "Could not read updater status ({error}). Download and install the update in your browser.";),
        }
        if ready.is_file() { return Ok(()); }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break crate::tr!("安装准备超时，请稍后重试或通过浏览器下载后安装。", "Installation preparation timed out. Try again or download the update in your browser.").into();
        }
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    };
    if child.kill().is_ok() { let _ = child.wait(); }
    Err(std::fs::read_to_string(work.join("error.txt")).unwrap_or(failure))
}
#[cfg(not(windows))]
fn launch_installer(_: &std::path::Path, _: bool) -> Result<(), String> { Err(crate::tr!("仅支持 Windows 应用内更新", "In-app updates are available on Windows").into()) }

fn version(value: &str) -> Option<[u64; 3]> {
    let mut parts = value.strip_prefix('v').unwrap_or(value).split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|c| c.is_ascii_digit()) { return None; }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

fn parse_release(value: &serde_json::Value, current: &str) -> Result<Option<String>, String> {
    let invalid = || crate::tr!("更新信息格式异常，请稍后重试", "Invalid update data. Try again later.").to_owned();
    if value["draft"].as_bool() != Some(false) || value["prerelease"].as_bool() != Some(false) {
        return Err(invalid());
    }
    let tag = value["tag_name"].as_str().ok_or_else(invalid)?;
    let latest = version(tag).ok_or_else(invalid)?;
    let current = version(current).ok_or_else(invalid)?;
    Ok((latest > current).then(|| tag.to_owned()))
}

#[cfg(test)]
mod install_size_tests {
    #[test]
    fn install_size_counts_only_daozai_files() {
        let dir = std::env::temp_dir().join(format!("daozai-size-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Other App")).unwrap();
        std::fs::write(dir.join("daozai.exe"), vec![0u8; 3000]).unwrap();
        std::fs::write(dir.join("LICENSE"), vec![0u8; 100]).unwrap();
        std::fs::write(dir.join("Other App").join("big.bin"), vec![0u8; 5 * 1024 * 1024]).unwrap();
        std::fs::write(dir.join("other.exe"), vec![0u8; 2 * 1024 * 1024]).unwrap();
        assert_eq!(super::own_files_kb(&dir), 4, "共享文件夹里其他软件的文件不计入");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn falls_back_for_check_failure_but_not_for_a_valid_no_update() {
        assert!(super::check_sources(|| Ok(None), || panic!("valid GitHub result must not query Gitee")).unwrap().is_none());
        let value = serde_json::json!({"schema": 1, "version": "v0.6.72", "size": 32,
            "sha256": "A".repeat(64), "notes": "release notes",
            "url": "https://untrusted.invalid/file.zip"});
        let release = super::check_sources(|| Err("GitHub blocked".into()), || super::mirror_release(&value, "0.6.71"))
            .unwrap().unwrap();
        let package = release.package.unwrap();
        assert_eq!(release.notes, "release notes");
        assert_eq!(package.url, super::gitee_zip("v0.6.72"));
        assert_eq!(package.hash, "a".repeat(64));
        assert!(super::mirror_release(&value, "0.6.72").unwrap().is_none());
        assert!(super::mirror_release(&value, "0.6.73").unwrap().is_none());
        for (field, bad) in [("schema", serde_json::json!(2)), ("size", serde_json::json!(0)),
            ("version", serde_json::json!("v0.06.72")), ("sha256", serde_json::json!("broken"))] {
            let mut broken = value.clone(); broken[field] = bad;
            assert!(super::mirror_release(&broken, "0.6.71").is_err());
        }
    }

    #[test]
    fn retries_interrupted_or_invalid_bytes_against_the_original_checksum() {
        use super::*;
        let downloaded = b"verified bytes";
        let package = Package { url: String::new(), size: downloaded.len() as u64,
            hash: ring::digest::digest(&ring::digest::SHA256, downloaded).as_ref().iter().map(|b| format!("{b:02x}")).collect() };
        let cancel = AtomicBool::new(false);
        let attempt = |bytes: &[u8]| {
            let mut out = Vec::new();
            transfer_checked(&mut &bytes[..], &mut out, &package, &cancel, |_|{})?;
            Ok(out)
        };
        assert_eq!(download_sources(false, &cancel, || attempt(b"partial"), || attempt(downloaded)).unwrap(), downloaded);
        assert!(download_sources(false, &cancel, || attempt(b"partial"), || attempt(b"tampered data!")).is_err());
        assert_eq!(download_sources(true, &cancel, || panic!("Gitee-only update"), || attempt(downloaded)).unwrap(), downloaded);
        assert_eq!(download_sources(false, &cancel, || attempt(downloaded), || panic!("already downloaded")).unwrap(), downloaded);
        assert!(download_sources::<()>(false, &cancel, || Err(DownloadError::local("disk full")), || panic!("disk error")).is_err());
        assert!(download_sources::<()>(false, &cancel, || {
            cancel.store(true, Ordering::Relaxed);
            Err(DownloadError::source("connection reset"))
        }, || panic!("canceled")).is_err());
    }

    #[test]
    fn permits_only_official_gitee_release_and_raw_redirects() {
        use super::*;
        let first = url::Url::parse(GITEE_MANIFEST).unwrap();
        let raw = format!("https://raw.giteeusercontent.com{}?signature=signed", first.path());
        assert!(mirror_redirect(&first, &first, &raw, None).is_some());
        assert!(mirror_redirect(&first, &first, &raw.replace("signed", ""), None).is_none());
        assert!(mirror_redirect(&first, &first, &raw.replace("https:", "http:"), None).is_none());
        let first = url::Url::parse(&gitee_zip("v0.6.72")).unwrap();
        let name = package_name("v0.6.72");
        let link = format!("/xiaotangtoken/xiaotang-daozai/attach_files/12/download/{name}");
        let attachment = mirror_redirect(&first, &first, &link, Some(&name)).unwrap();
        let object = format!("https://foruda.gitee.com/attach_file/456/{name}?token=test");
        assert!(mirror_redirect(&first, &attachment, &object, Some(&name)).is_some());
        let lowercase_object = object.replace(&name, &name.to_ascii_lowercase());
        assert!(mirror_redirect(&first, &attachment, &lowercase_object, Some(&name)).is_some());
        for other in [object.replace("foruda.gitee.com", "foruda.gitee.com.evil.invalid"), object.replace(&name, "other.zip")] {
            assert!(mirror_redirect(&first, &attachment, &other, Some(&name)).is_none());
        }
        assert!(mirror_redirect(&first, &first, &object, Some(&name)).is_none());
    }

    use super::*;
    #[test]
    fn automatic_check_does_not_wait_for_cooldown_in_this_session() {
        let path = std::env::temp_dir().join(format!("daozai-update-cooldown-{}.json", std::process::id()));
        let next = chrono::Utc::now().timestamp() + 60;
        std::fs::write(&path, serde_json::to_vec(&(next, Some("v0.6.66"))).unwrap()).unwrap();
        let mut state = State::load(path.clone());
        assert!(state.startup_check_until.is_none());
        assert!(state.take_startup_check(Instant::now() + Duration::from_secs(60)).is_none());
        std::fs::write(&path, b"[0,null]").unwrap();
        let state = State::load(path.clone());
        std::fs::remove_file(path).unwrap();
        assert_eq!(state.startup_check_until.is_some(), option_env!("DAOZAI_TEST_BUILD").is_none());
    }

    #[test]
    fn automatic_check_is_consumed_during_startup() {
        let start = Instant::now();
        let until = start + STARTUP_WINDOW;
        let mut state = State::default();
        state.startup_check_until = Some(until);
        assert_eq!(state.take_startup_check(start), Some(until));
        assert!(state.take_startup_check(start).is_none());
        state.startup_check_until = Some(until);
        assert!(state.take_startup_check(until).is_none());
    }

    #[test]
    fn automatic_check_records_cooldown_for_future_launches() {
        let path = std::env::temp_dir().join(format!("daozai-update-retry-{}.json", std::process::id()));
        for (result, delay) in [(Ok(None), 24 * 3600), (Err("网络失败".into()), 3600)] {
            let mut state = State::default();
            state.history_path = Some(path.clone());
            state.automatic_check_until = Some(Instant::now() + STARTUP_WINDOW);
            let (tx, rx) = mpsc::channel(); state.rx = Some(rx);
            tx.send(Event::Checked(result)).unwrap();
            let before = chrono::Utc::now().timestamp();
            state.poll(&egui::Context::default());
            let (next, _): (i64, Option<String>) = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert!((before + delay..=chrono::Utc::now().timestamp() + delay).contains(&next));
            assert!(!state.dialog_open); assert!(!state.focus_requested);
            assert!(state.automatic_check_until.is_none()); assert!(state.rx.is_none());
            assert!(state.take_startup_check(Instant::now()).is_none());
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn late_startup_result_stays_available_without_opening_the_dialog() {
        let path = std::env::temp_dir().join(format!("daozai-update-late-{}.json", std::process::id()));
        let mut state = State::default();
        state.history_path = Some(path.clone());
        state.automatic_check_until = Some(Instant::now());
        let (tx, rx) = mpsc::channel(); state.rx = Some(rx);
        tx.send(Event::Checked(Ok(Some(Release {
            version: "v0.6.67".into(), notes: String::new(), page: RELEASES.into(), package: None,
        })))).unwrap();
        state.poll(&egui::Context::default());
        assert!(!state.dialog_open);
        assert!(!state.focus_requested);
        assert!(matches!(&state.result, Some(Ok(Some(release))) if release.version == "v0.6.67"));
        let (next, notified_version): (i64, Option<String>) = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(next <= chrono::Utc::now().timestamp());
        assert!(notified_version.is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn automatic_notice_is_once_per_version_and_manual_check_can_reopen_it() {
        let path=std::env::temp_dir().join(format!("daozai-update-check-{}.json",std::process::id()));
        let _=std::fs::remove_file(&path);
        for (automatic, version, expected) in [(true, "v0.6.65", true), (true, "v0.6.65", false),
            (true, "v0.6.66", true), (false, "v0.6.66", true)] {
            let mut state=State::load(path.clone());
            if path.exists() { assert!(state.startup_check_until.is_none()); }
            state.automatic_check_until = automatic.then(|| Instant::now() + STARTUP_WINDOW);
            let (tx, rx) = mpsc::channel(); state.rx = Some(rx);
            tx.send(Event::Checked(Ok(Some(Release { version: version.into(), notes: String::new(), page: RELEASES.into(),
                package: Some(Package { url: String::new(), size: 1, hash: String::new() }) })))).unwrap();
            state.poll(&egui::Context::default());
            assert_eq!(state.dialog_open, expected); assert_eq!(state.focus_requested, expected);
            assert!(state.rx.is_none()); assert!(state.cancel.is_none()); assert_eq!(state.progress, 0.0);
            assert!(matches!(&state.result, Some(Ok(Some(release))) if release.version == version));
            state.dismiss();
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn recent_check_keeps_its_result_on_manual_retry() {
        let ctx = egui::Context::default();
        for result in [Ok(None), Err("更新服务拒绝访问".into())] {
            let mut state = State::default();
            let (tx, rx) = mpsc::channel();
            state.rx = Some(rx);
            tx.send(Event::Checked(result)).unwrap();
            state.poll(&ctx);
            assert!(!state.begin_check(&ctx, None, || Ok(None)));
            assert!(state.result.is_some() && state.rx.is_none());
            let page = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| state.ui(ui));
            });
            assert!(page.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.text().contains("秒后可重新检查"))));
            state.manual_check_after = Some(Instant::now());
            assert!(state.begin_check(&ctx, None, || Ok(None)));
        }
    }

    #[test]
    fn update_service_distinguishes_rate_limits_from_access_denied() {
        for (code, headers, body, limited) in [
            (429, "", "", true),
            (403, "X-RateLimit-Remaining: 0\r\n", "", true),
            (403, "Retry-After: 60\r\n", "", true),
            (403, "", r#"{"message":"You have exceeded a secondary rate limit."}"#, true),
            (403, "X-RateLimit-Remaining: 59\r\n", r#"{"message":"Forbidden"}"#, false),
        ] {
            let response = format!("HTTP/1.1 {code} Error\r\n{headers}\r\n{body}").parse().unwrap();
            let message = check_error(ureq::Error::Status(code, response));
            assert!(message.contains(if limited { "暂时限流" } else { "拒绝访问" }), "{message}");
        }
    }

    #[test]
    fn background_checks_do_not_overlap_active_work() {
        let mut state = State::default();
        let ctx = egui::Context::default();
        assert!(state.begin_check(&ctx, Some(Instant::now() + STARTUP_WINDOW), || Ok(None)));
        assert!(!state.begin_check(&ctx, None, || panic!("已有任务时不应发起检查")));
        assert!(matches!(state.rx.as_ref().unwrap().recv_timeout(Duration::from_secs(3)), Ok(Event::Checked(Ok(None)))));
    }

    #[test]
    fn update_requests_use_configured_proxy() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            loop {
                if let Ok((mut stream, _)) = listener.accept() {
                    stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                    let mut request = [0; 4096];
                    let n = stream.read(&mut request).unwrap();
                    assert!(String::from_utf8_lossy(&request[..n]).starts_with("GET http://127.0.0.1:1/update.zip"));
                    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
                    return;
                }
                if start.elapsed() > Duration::from_secs(3) { return; }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let result = update_agent_builder(Some(&proxy), Duration::from_millis(200)).unwrap().build()
            .get("http://127.0.0.1:1/update.zip").call();
        worker.join().unwrap();
        assert_eq!(result.unwrap().into_string().unwrap(), "ok");
    }

    #[test]
    fn stalled_update_response_times_out() {
        for (scheme, body) in [("http", false), ("https", false), ("http", true)] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("{scheme}://{}", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            if body {
                stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                stream.read(&mut [0; 4096]).unwrap();
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n").unwrap();
            }
            std::thread::sleep(Duration::from_millis(1200));
        });
        let start = std::time::Instant::now();
        let result = update_agent_builder(None, Duration::from_millis(100)).unwrap().build().get(&url).call();
        if body { assert!(result.unwrap().into_string().is_err()); }
        else { assert!(result.is_err()); }
        let elapsed = start.elapsed();
        worker.join().unwrap();
        assert!(elapsed < Duration::from_secs(1), "等待响应超时未生效：{elapsed:?}");
        }
    }
    fn release(tag: &str) -> serde_json::Value {
        serde_json::json!({"tag_name":tag,"draft":false,"prerelease":false})
    }
    #[test]
    fn compares_versions_numerically_and_never_downgrades() {
        for tag in ["v0.6.40", "0.10.0", "v1.0.0"] {
            assert_eq!(parse_release(&release(tag), "0.6.39"), Ok(Some(tag.into())));
        }
        for tag in ["v0.6.39", "v0.6.9", "v0.5.99"] {
            assert_eq!(parse_release(&release(tag), "0.6.39"), Ok(None));
        }
    }
    #[test]
    fn rejects_invalid_and_unpublished_releases() {
        for tag in ["", "latest", "v1.0", "v1.0.0.1", "v1.0.0-beta", "v+1.0.0"] {
            assert!(parse_release(&release(tag), "0.6.39").is_err());
        }
        for field in ["draft", "prerelease"] {
            let mut value = release("v1.0.0"); value[field] = true.into();
            assert!(parse_release(&value, "0.6.39").is_err());
        }
        assert!(parse_release(&serde_json::json!({}), "0.6.39").is_err());
    }
    #[test]
    fn only_matching_verified_windows_package_can_install() {
        let mut value = release("v0.6.40");
        value["body"] = "更新说明".into();
        value["assets"] = serde_json::json!([{"name":"Daozai-v0.6.40-windows-x64.zip",
            "browser_download_url":format!("{REPOSITORY}/releases/download/v0.6.40/Daozai-v0.6.40-windows-x64.zip"),
            "size":123,"digest":format!("sha256:{}", "a".repeat(64))}]);
        let parsed = release_info(&value, "0.6.39").unwrap().unwrap();
        assert!(parsed.package.is_some()); assert_eq!(parsed.notes, "更新说明");
        for (field, bad) in [("name", serde_json::json!("source.zip")), ("browser_download_url", serde_json::json!("https://example.com/download.zip")),
            ("digest", serde_json::Value::Null), ("digest", serde_json::json!("sha256:bad")), ("size", serde_json::json!(0))] {
            let mut invalid = value.clone(); invalid["assets"][0][field] = bad;
            assert!(release_info(&invalid, "0.6.39").unwrap().unwrap().package.is_none());
        }
    }
    #[test]
    fn download_rejects_truncation_corruption_excess_and_cancellation() {
        let data = b"verified update";
        let package = Package { url: String::new(), size: data.len() as u64,
            hash: ring::digest::digest(&ring::digest::SHA256, data).as_ref().iter().map(|b|format!("{b:02x}")).collect() };
        let cancel = AtomicBool::new(false); let mut output = Vec::new(); let mut progress = 0.0;
        transfer(&mut &data[..], &mut output, &package, &cancel, |value| progress = value).unwrap();
        assert_eq!(output, data); assert_eq!(progress, 1.0);
        for bad in [&data[..3], &b"corrupted data!"[..], &b"verified update excess"[..]] {
            assert!(transfer(&mut &bad[..], &mut Vec::new(), &package, &cancel, |_|{}).is_err());
        }
        cancel.store(true, Ordering::Relaxed);
        assert!(transfer(&mut &data[..], &mut Vec::new(), &package, &cancel, |_|{}).unwrap_err().contains("取消"));
    }
    #[test]
    #[ignore = "需要连接 GitHub"]
    fn live_update_check() { assert!(check().is_ok()); }

    #[cfg(windows)]
    #[test]
    fn installer_accepts_ready_after_five_seconds() {
        let work = std::env::temp_dir().join(format!("daozai-update-slow-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("apply.ps1"), r#"
param($WorkPath, $TargetExe, $ParentProcessId)
Start-Sleep -Seconds 6
[IO.File]::WriteAllText((Join-Path $WorkPath 'ready'), 'ok')
$null = (Get-Process -Id $ParentProcessId).WaitForExit(2000)
"#).unwrap();
        let result = launch_installer(&work, true);
        std::fs::remove_dir_all(work).unwrap();
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn background_result_and_disconnect_clear_in_flight_state() {
        let ctx = egui::Context::default();
        for disconnected in [false, true] {
            let (tx, rx) = mpsc::channel();
            if !disconnected { tx.send(Event::Checked(Ok(None))).unwrap(); }
            drop(tx);
            let mut state = State::default(); state.rx = Some(rx);
            state.automatic_check_until = Some(Instant::now() + STARTUP_WINDOW);
            let _ = ctx.run(Default::default(), |ctx| {
                state.poll(ctx);
                egui::CentralPanel::default().show(ctx, |ui| state.ui(ui));
            });
            assert!(state.rx.is_none());
            assert!(state.automatic_check_until.is_none());
            assert_eq!(!state.message.is_empty(), disconnected);
        }
    }

    #[test]
    fn cancellation_before_install_handoff_keeps_the_app_open() {
        let mut state = State::default();
        let (tx, rx) = mpsc::channel(); state.rx = Some(rx);
        state.cancel = Some(Arc::new(AtomicBool::new(true)));
        let work = std::env::temp_dir().join(format!("daozai-cancel-test-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        tx.send(Event::Ready(DownloadedUpdate(work.clone()))).unwrap();
        state.poll(&egui::Context::default());
        assert_eq!(state.message, "下载已取消");
        assert!(state.rx.is_none()); assert!(!work.exists());
    }

    #[test]
    fn background_download_waits_for_exit_and_disabling_discards_it() {
        let work = std::env::temp_dir().join(format!("daozai-staged-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        let mut state = State::default();
        state.auto_update = Some(true);
        state.background_download = true;
        state.cancel = Some(Arc::new(AtomicBool::new(false)));
        let (tx, rx) = mpsc::channel(); state.rx = Some(rx);
        tx.send(Event::Ready(DownloadedUpdate(work.clone()))).unwrap();
        state.poll(&egui::Context::default());
        assert!(state.staged_ready() && state.rx.is_none() && work.exists());
        assert!(!state.dialog_open && !state.focus_requested);
        state.set_auto_update(false);
        state.exit_action().apply();
        assert!(!state.staged_ready() && !work.exists());
    }

    #[test]
    fn disabling_automatic_updates_cancels_only_automatic_downloads() {
        for background in [false, true] {
            let mut state = State::default();
            state.auto_update = Some(true);
            state.background_download = background;
            let cancel = Arc::new(AtomicBool::new(false));
            state.cancel = Some(cancel.clone());
            state.set_auto_update(false);
            assert_eq!(cancel.load(Ordering::Relaxed), background);
        }
    }

    #[test]
    fn failed_background_download_retries_after_one_hour() {
        let path = std::env::temp_dir().join(format!("daozai-download-retry-{}.json", std::process::id()));
        let mut state = State::default();
        state.auto_update = Some(true);
        state.background_download = true;
        state.history_path = Some(path.clone());
        let (tx, rx) = mpsc::channel(); state.rx = Some(rx);
        tx.send(Event::Failed("网络中断".into())).unwrap();
        state.poll(&egui::Context::default());
        assert!(!state.background_download && state.rx.is_none());
        let loaded = State::load(path.clone());
        let remaining = loaded.next_auto_check.unwrap().saturating_duration_since(Instant::now());
        assert!(remaining <= RETRY_INTERVAL && remaining > RETRY_INTERVAL - Duration::from_secs(3));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn opting_in_checks_immediately_but_relaunching_respects_history() {
        let path = std::env::temp_dir().join(format!("daozai-auto-schedule-{}.json", std::process::id()));
        let next = chrono::Utc::now().timestamp() + 3600;
        std::fs::write(&path, serde_json::to_vec(&(next, Option::<String>::None)).unwrap()).unwrap();
        let mut state = State::load(path.clone());
        state.configure_auto_update(true);
        let wait = state.automatic_wait(Instant::now()).unwrap();
        assert!(wait <= RETRY_INTERVAL && wait > RETRY_INTERVAL - Duration::from_secs(3));
        state.configure_auto_update(false);
        assert!(state.automatic_wait(Instant::now()).is_none());
        state.configure_auto_update(true);
        assert_eq!(state.automatic_wait(Instant::now()), Some(Duration::ZERO));
        state.remember_check(CHECK_INTERVAL);
        let due = state.next_auto_check.unwrap();
        assert_eq!(state.automatic_wait(due), Some(Duration::ZERO));
        assert!(state.automatic_wait(due - Duration::from_secs(1)).unwrap() > Duration::ZERO);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn build_policy_gates_the_persisted_automatic_update_setting() {
        let mut state = State::default();
        state.set_auto_update(true);
        assert_eq!(state.automatic_wait(Instant::now()).is_some(), AUTO_UPDATE_AVAILABLE);
        state.set_auto_update(false);
        assert!(state.automatic_wait(Instant::now()).is_none());
    }

    #[test]
    fn automatic_check_without_a_package_leaves_the_release_in_settings() {
        let mut state = State::default();
        state.configure_auto_update(true);
        state.automatic_check_until = Some(Instant::now() + STARTUP_WINDOW);
        let (tx, rx) = mpsc::channel(); state.rx = Some(rx);
        tx.send(Event::Checked(Ok(Some(Release { version: "v0.6.67".into(), notes: String::new(), page: RELEASES.into(), package: None })))).unwrap();
        state.poll_downloads(&egui::Context::default(), |_, _, _| panic!("没有可校验的安装包"));
        assert!(!state.dialog_open && !state.focus_requested && state.rx.is_none());
        assert!(matches!(state.result, Some(Ok(Some(_)))));
        assert!(state.automatic_wait(Instant::now()).unwrap() > RETRY_INTERVAL);
    }

    #[cfg(windows)]
    #[test]
    fn automatic_check_stages_a_download_and_tray_exit_applies_it_once() {
        let ctx = egui::Context::default();
        let work = std::env::temp_dir().join(format!("daozai-tray-update-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        let mut state = State::default();
        state.configure_auto_update(true);
        let handle = state.exit_action();
        state.automatic_check_until = Some(Instant::now() + STARTUP_WINDOW);
        let (tx, rx) = mpsc::channel(); state.rx = Some(rx);
        let release = Release { version: "v0.6.67".into(), notes: String::new(), page: RELEASES.into(),
            package: Some(Package { url: String::new(), size: 3, hash: String::new() }) };
        tx.send(Event::Checked(Ok(Some(release)))).unwrap();
        state.poll_downloads(&ctx, |_, _, _| {
            let work = std::env::temp_dir().join(format!("daozai-tray-update-{}", std::process::id()));
            std::fs::write(work.join("apply.ps1"), r#"
param($WorkPath, $TargetExe, $ParentProcessId, [switch]$NoRestart)
[IO.File]::AppendAllText((Join-Path $WorkPath 'calls'), [string]$NoRestart.IsPresent)
[IO.File]::WriteAllText((Join-Path $WorkPath 'ready'), 'ok')
$until = [DateTime]::UtcNow.AddSeconds(10)
while (-not [IO.File]::Exists((Join-Path $WorkPath 'finish')) -and [DateTime]::UtcNow -lt $until) {
    Start-Sleep -Milliseconds 20
}
[IO.File]::WriteAllText((Join-Path $WorkPath 'finished'), 'ok')
"#).unwrap();
            Ok(work)
        });
        let deadline = Instant::now() + Duration::from_secs(15);
        while !state.staged_ready() {
            assert!(Instant::now() < deadline, "应完成后台下载");
            state.poll(&ctx);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!state.dialog_open && !state.focus_requested && !work.join("calls").exists());
        assert!(state.automatic_wait(Instant::now()).is_none());
        handle.apply();
        assert!(!state.staged_ready());
        handle.apply();
        assert_eq!(std::fs::read_to_string(work.join("calls")).unwrap(), "True");
        assert!(work.join("ready").exists());
        std::fs::write(work.join("finish"), b"ok").unwrap();
        while !work.join("finished").exists() {
            assert!(Instant::now() < deadline, "安装脚本应完成");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_dir_all(work).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn interrupted_download_cleanup_preserves_live_recent_and_unrelated_files() {
        let root = std::env::temp_dir().join(format!("daozai-old-updates-{}", std::process::id()));
        let mut command = std::process::Command::new("cmd.exe");
        let mut child = crate::child_process::spawn(command.args(["/d", "/c", "exit", "0"])).unwrap();
        let dead = child.id(); child.wait().unwrap();
        let now = CHECK_INTERVAL.as_nanos() * 2;
        let old = root.join(format!("{dead}-1"));
        let live = root.join(format!("{}-1", std::process::id()));
        let recent = root.join(format!("{dead}-{now}"));
        let other = root.join("其他文件");
        for dir in [&old, &live, &recent, &other] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("update.zip"), b"partial").unwrap();
        }
        std::fs::write(old.join("previous.exe"), b"backup").unwrap();
        clean_interrupted_downloads(&root, now);
        assert!(!old.join("update.zip").exists() && old.join("previous.exe").exists());
        for dir in [live, recent, other] { assert!(dir.join("update.zip").exists()); }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_a_new_release_opens_the_update_dialog() {
        for result in [Ok(None), Err("网络失败".into()), Ok(Some(Release {
            version: "v0.6.40".into(), notes: String::new(), page: RELEASES.into(), package: None,
        }))] {
            let expected = matches!(&result, Ok(Some(_)));
            let mut state = State::default();
            let (tx, rx) = mpsc::channel(); state.rx = Some(rx);
            tx.send(Event::Checked(result)).unwrap();
            state.poll(&egui::Context::default());
            assert_eq!(state.dialog_open, expected);
            assert_eq!(state.focus_requested, expected);
        }
    }

    #[test]
    fn dismissing_update_dialog_cancels_download_and_keeps_release_available() {
        let mut state = State::default(); state.dialog_open = true;
        state.result = Some(Ok(Some(Release { version: "v0.6.40".into(), notes: String::new(), page: RELEASES.into(), package: None })));
        let cancel = Arc::new(AtomicBool::new(false)); state.cancel = Some(cancel.clone());
        state.dismiss();
        assert!(!state.dialog_open); assert!(cancel.load(Ordering::Relaxed));
        assert!(matches!(state.result, Some(Ok(Some(_)))));
    }

    #[test]
    #[ignore = "按需导出发现新版时的设置界面，使用独立数据目录"]
    fn available_update_preview() {
        let dest = std::path::PathBuf::from(std::env::var_os("DAOZAI_UPDATE_PREVIEW_DIR").expect("需指定预览目录"));
        std::fs::create_dir_all(&dest).unwrap();
        let old = std::env::var_os("DAOZAI_DATA_DIR");
        std::env::set_var("DAOZAI_DATA_DIR", dest.join("data"));
        let ctx = egui::Context::default();
        let mut app = crate::app::App::new(&ctx, Default::default());
        app.updates.result = Some(Ok(Some(Release { version: format!("v{}", env!("CARGO_PKG_VERSION")),
            notes: include_str!("../docs/next-release-notes.txt").into(), page: RELEASES.into(),
            package: Some(Package { url: String::new(), size: 100, hash: String::new() }) })));
        app.updates.dialog_open = true;
        app.settings_tab = 9;
        app.settings_open = false;
        ctx.set_embed_viewports(false);
        let output = std::sync::Arc::new(std::sync::Mutex::new(None));
        let capture = output.clone();
        egui::Context::set_immediate_viewport_renderer(move |ctx, mut viewport| {
            let id = viewport.ids.this;
            assert_eq!(id, egui::ViewportId::from_hash_of("daozai-update"));
            let raw = egui::RawInput {
                viewport_id: id,
                viewports: std::iter::once((id, egui::ViewportInfo { native_pixels_per_point: Some(1.0), ..Default::default() })).collect(),
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 416.0))),
                ..Default::default()
            };
            *capture.lock().unwrap() = Some(ctx.run(raw, |ctx| (viewport.viewport_ui_cb)(ctx)));
        });
        let mut raster = crate::preview_raster::Raster::new(520, 416);
        for (name, progress, message) in [
            ("update-dialog", None, ""),
            ("update-connecting", Some(0.0), ""),
            ("update-downloading", Some(0.42), ""),
            ("update-failed", None, "连接下载服务器失败，请检查网络或代理，或使用网盘下载"),
        ] {
        app.updates.cancel = progress.map(|_| Arc::new(AtomicBool::new(false)));
        app.updates.progress = progress.unwrap_or_default();
        app.updates.message = message.into();
        for frame in 0..5 {
            let root = ctx.run(Default::default(), |ctx| app.settings_ui(ctx, false));
            raster.update_textures(&root.textures_delta);
            let child = output.lock().unwrap().take().unwrap();
            raster.update_textures(&child.textures_delta);
            if frame == 4 {
                raster.buf.fill([0.0, 0.0, 0.0, 0.0]);
                raster.draw(&ctx.tessellate(child.shapes, child.pixels_per_point), child.pixels_per_point);
                let mut rgba = Vec::new();
                raster.to_rgba8(&mut rgba);
                image::save_buffer(dest.join(format!("{name}.png")), &rgba, 520, 416, image::ColorType::Rgba8).unwrap();
            }
            raster.free_textures(&root.textures_delta);
            raster.free_textures(&child.textures_delta);
        }
        }
        if let Some(old) = old { std::env::set_var("DAOZAI_DATA_DIR", old); }
        else { std::env::remove_var("DAOZAI_DATA_DIR"); }
    }
}

#[cfg(all(test, windows))]
#[test]
fn update_window_region_excludes_black_corners() {
    use windows::Win32::Graphics::Gdi::*;
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let rect = egui::Rect::from_min_max(egui::pos2(8.0,8.0), egui::pos2(512.0,408.0));
        unsafe {
            let region = update_window_region(rect, scale);
            for (x,y) in [(9.0,9.0),(511.0,9.0),(9.0,407.0),(511.0,407.0),(1.0,208.0)] {
                assert!(!PtInRegion(region,(x*scale) as i32,(y*scale) as i32).as_bool());
            }
            for (x,y) in [(260.0,208.0),(260.0,9.0),(9.0,208.0)] {
                assert!(PtInRegion(region,(x*scale) as i32,(y*scale) as i32).as_bool());
            }
            let _ = DeleteObject(region);
        }
    }
}
