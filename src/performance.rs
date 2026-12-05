//! 模块开启时独立保留最近一分钟的采样，界面可见时才请求重绘。
use eframe::egui;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::start_cpu_probe;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Metric {
    Cpu, Gpu, Ram, Vram, GpuTemp, Download, Upload, Read, Write, CpuTemp, CpuPower, GpuPower,
}

impl Metric {
    pub(crate) const ALL: [Self; 12] = [
        Self::Cpu, Self::Gpu, Self::Ram, Self::Vram, Self::GpuTemp, Self::CpuTemp,
        Self::Upload, Self::Download, Self::Read, Self::Write, Self::CpuPower, Self::GpuPower,
    ];
    pub(crate) const RATE_PAIRS: [[Self; 2]; 2] = [
        [Self::Upload, Self::Download],
        [Self::Read, Self::Write],
    ];
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU", Self::Gpu => "GPU", Self::Ram => crate::tr!("内存", "RAM"), Self::Vram => crate::tr!("显存", "VRAM"),
            Self::GpuTemp => crate::tr!("显卡温度", "GPU temp"), Self::Download => crate::tr!("下载", "Download"), Self::Upload => crate::tr!("上传", "Upload"),
            Self::Read => crate::tr!("磁盘读", "Disk read"), Self::Write => crate::tr!("磁盘写", "Disk write"), Self::CpuTemp => crate::tr!("CPU 温度", "CPU temp"),
            Self::CpuPower => crate::tr!("CPU 功耗", "CPU power"), Self::GpuPower => crate::tr!("显卡功耗", "GPU power"),
        }
    }
    pub(crate) const POWER_MASK: u16 = Self::CpuPower.bit() | Self::GpuPower.bit();
    pub(crate) const TEMPERATURE_MASK: u16 = Self::CpuTemp.bit() | Self::GpuTemp.bit();
    pub(crate) const fn bit(self) -> u16 { 1 << self as u16 }
    pub(crate) fn ordered(order: &[Self]) -> impl Iterator<Item = Self> + '_ {
        order.iter().copied().chain(Self::ALL.into_iter().filter(move |m| !order.contains(m)))
    }
    pub(crate) fn rate_label(self) -> Option<&'static str> {
        match self {
            Self::Download => Some("↓"),
            Self::Upload => Some("↑"),
            Self::Read => Some(crate::tr!("读", "R")),
            Self::Write => Some(crate::tr!("写", "W")),
            _ => None,
        }
    }
    fn width(self) -> f32 {
        match self {
            Self::Cpu | Self::Gpu | Self::Ram => 52.,
            Self::CpuPower | Self::GpuPower => 84.,
            Self::Vram | Self::GpuTemp | Self::CpuTemp => 68.,
            _ => BarStyle::RATE_WIDTH,
        }
    }
}

pub(crate) struct CustomColumn(pub Metric, pub Option<Metric>);

impl CustomColumn {
    pub(crate) fn width(&self) -> f32 {
        let first = self.0.width();
        self.1.map_or(first, |m| first.max(m.width()))
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarStyle {
    #[default]
    Gauges,
    Pulse,
    Network,
    Dashboard,
    Custom,
    Cores,
}
impl BarStyle {
    pub(crate) const RATE_WIDTH: f32 = 66.;
    pub(crate) fn custom_columns(mask: u16, order: &[Metric]) -> impl Iterator<Item = CustomColumn> + '_ {
        Self::group_custom_metrics(mask, order, mask.count_ones() > 3)
    }
    pub(crate) fn custom_side_rows(mask: u16, order: &[Metric]) -> impl Iterator<Item = CustomColumn> + '_ {
        Self::group_custom_metrics(mask, order, false)
    }
    fn group_custom_metrics(mask: u16, order: &[Metric], pair_all: bool) -> impl Iterator<Item = CustomColumn> + '_ {
        let mut metrics = Metric::ordered(order).filter(move |m| mask & m.bit() != 0).peekable();
        std::iter::from_fn(move || {
            let first = metrics.next()?;
            let second = if pair_all {
                metrics.next()
            } else {
                metrics.next_if(|m| Metric::RATE_PAIRS.iter().any(|pair| pair.contains(&first) && pair.contains(m)))
            };
            Some(CustomColumn(first, second))
        })
    }
    /// 侧边停靠时，同组且相邻的速率合用一格，其余指标各占一格。
    pub(crate) fn side_height(self, mask: u16, order: &[Metric]) -> f32 {
        match self {
            Self::Custom => Self::custom_side_rows(mask, order).count() as f32 * 23.,
            Self::Gauges => 90.,
            Self::Dashboard => 158.,
            Self::Cores | Self::Pulse => 46.,
            Self::Network => 34.,
        }
    }
    pub(crate) const ALL: [Self; 6] = [Self::Custom, Self::Gauges, Self::Cores, Self::Pulse, Self::Network, Self::Dashboard];
    pub(crate) fn width(self, mask: u16, order: &[Metric]) -> f32 {
        match self {
            Self::Custom => Self::custom_columns(mask, order).map(|column| column.width()).sum(),
            Self::Gauges => 146.,
            Self::Pulse => 78.,
            Self::Cores => 104.,
            Self::Network => 88.,
            Self::Dashboard => 308.,
        }
    }
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Gauges => "gauges",
            Self::Pulse => "pulse",
            Self::Network => "network",
            Self::Dashboard => "dashboard",
            Self::Custom => "custom",
            Self::Cores => "cores",
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Gauges => crate::tr!("三联环", "Usage rings"),
            Self::Pulse => crate::tr!("CPU 脉冲", "CPU history"),
            Self::Network => crate::tr!("上下行", "Network rates"),
            Self::Dashboard => crate::tr!("综合监测", "Dashboard"),
            Self::Custom => crate::tr!("自由搭配", "Custom"),
            Self::Cores => crate::tr!("核心点阵", "CPU cores"),
        }
    }
    /// 设置里样式卡片上的一句话概括。
    pub(crate) fn summary(self) -> &'static str {
        match self {
            Self::Gauges => crate::tr!("CPU、显卡、内存", "CPU, GPU, and RAM"),
            Self::Pulse => crate::tr!("占用率与负载曲线", "Usage and load history"),
            Self::Network => crate::tr!("上传与下载速度", "Upload and download"),
            Self::Dashboard => crate::tr!("负载、网速与磁盘", "CPU, network, and disk"),
            Self::Custom => crate::tr!("自选指标和顺序", "Choose and order metrics"),
            Self::Cores => crate::tr!("每个逻辑处理器一列灯", "A bar per logical CPU"),
        }
    }
    pub(crate) fn parse(key: &str) -> Self {
        Self::ALL.into_iter().find(|v| v.key() == key).unwrap_or_default()
    }
}
/// 展开页：总览，以及五类硬件各自的详情页。
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    #[default]
    Overview,
    Cpu,
    Gpu,
    Memory,
    Disk,
    Network,
}
impl View {
    pub(crate) const ALL: [Self; 6] = [Self::Overview, Self::Cpu, Self::Gpu, Self::Memory, Self::Disk, Self::Network];
    /// 详情页（页签条里的五项）。
    pub(crate) const DETAILS: [Self; 5] = [Self::Cpu, Self::Gpu, Self::Memory, Self::Disk, Self::Network];
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
            Self::Memory => "memory",
            Self::Disk => "disk",
            Self::Network => "network",
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Overview => crate::tr!("总览", "Overview"),
            Self::Cpu => "CPU",
            Self::Gpu => crate::tr!("显卡", "GPU"),
            Self::Memory => crate::tr!("内存", "RAM"),
            Self::Disk => crate::tr!("磁盘", "Disk"),
            Self::Network => crate::tr!("网络", "Network"),
        }
    }
    /// 旧版的「趋势 / 明细」等未知取值都回到总览。
    pub(crate) fn parse(key: &str) -> Self {
        Self::ALL.into_iter().find(|v| v.key() == key).unwrap_or_default()
    }
}

/// 一个程序（同名进程合并）在最近一秒的处理器占用和私有内存。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Process {
    pub name: String,
    pub cpu: f32,
    pub memory: u64,
    /// 最近一秒的读写字节数（文件、管道等全部读写，不只磁盘）。
    pub io: f32,
    /// 同名进程里内存最多的那个进程号，用来找程序文件取图标。
    pub pid: usize,
    /// 程序图标（32 px），取不到时为空，界面画首字母。
    pub icon: Option<std::sync::Arc<eframe::egui::ColorImage>>,
}
/// 一个本地固定磁盘分区的容量。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Volume {
    pub letter: char,
    pub used: u64,
    pub total: u64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Reading {
    pub cpu: Option<f32>,
    pub cpu_temp: Option<f32>,
    pub cpu_package_temp: bool,
    pub cpu_watts: Option<f32>,
    pub native_sensor_active: bool,
    pub gpu: Option<f32>,
    pub memory: Option<(u64, u64)>,
    pub gpu_name: String,
    pub gpu_temp: Option<f32>,
    pub gpu_watts: Option<f32>,
    pub gpu_power_kind: Option<GpuPowerKind>,
    pub video_memory: Option<(u64, u64)>,
    /// 共享显存（显卡借用的系统内存）的已用和上限；核显主要用它。
    pub shared_memory: Option<(u64, u64)>,
    /// 各类显卡引擎（3D、视频解码……）的占用率，同类取最忙的那个。
    pub gpu_engines: Vec<(&'static str, f32)>,
    pub network: [Option<f32>; 2],
    pub disk: [Option<f32>; 2],
    /// 处理器时间里内核态所占的百分比（相对全部逻辑处理器）。
    pub cpu_kernel: Option<f32>,
    /// 每个逻辑处理器的占用率。
    pub cores: Vec<f32>,
    pub cpu_mhz: Option<f32>,
    /// 内存构成：系统缓存与内核常驻（非分页池）字节数。
    pub memory_cache: Option<u64>,
    pub memory_kernel: Option<u64>,
    /// 真正空着的内存（空闲 + 已清零页）。可用 = 备用缓存 + 它。
    pub memory_free: Option<u64>,
    /// 磁盘活动时间百分比。
    pub disk_active: Option<f32>,
    /// 当前网卡的链路速率（比特每秒）与网卡启用以来的累计收发字节。
    pub link_speed: Option<u64>,
    pub net_total: Option<[u64; 2]>,
    /// 展开页打开时才统计的程序排行。
    pub by_cpu: Vec<Process>,
    pub by_memory: Vec<Process>,
    pub by_io: Vec<Process>,
    pub volumes: Vec<Volume>,
}
/// 详情列表最多列几名程序：总览只看前四，CPU、内存详情可以滚动看完这些。
pub(crate) const LIST_LEN: usize = 10;

impl Reading {
    #[cfg(windows)]
    fn clear_temperatures(&mut self) {
        self.cpu_temp = None;
        self.cpu_package_temp = false;
        self.gpu_temp = None;
    }

    /// 程序排行、内存构成和分区只在展开页显示时才统计。岛收起后、或刚展开还没算出新一轮时，
    /// 沿用上一次的结果，展开时列表直接就在，下一秒再换成新的，不会每次从空白加载。
    pub fn keep_lists(&mut self, previous: Reading) {
        if self.by_memory.is_empty() {
            self.by_memory = previous.by_memory;
            self.by_cpu = previous.by_cpu;
            self.by_io = previous.by_io;
            self.memory_cache = self.memory_cache.or(previous.memory_cache);
            self.memory_kernel = self.memory_kernel.or(previous.memory_kernel);
            if self.volumes.is_empty() {
                self.volumes = previous.volumes;
            }
        } else if self.by_cpu.is_empty() && self.by_io.is_empty() {
            // 刚开始统计的第一秒只有内存，CPU 和读写要两次采样才算得出。
            self.by_cpu = previous.by_cpu;
            self.by_io = previous.by_io;
        }
    }

    pub fn ram(&self) -> Option<f32> {
        self.memory
            .filter(|&(_, total)| total > 0)
            .map(|(used, total)| 100. * used as f32 / total as f32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GpuPowerKind { Board, Package, Core }

impl Reading {
    pub(crate) fn available_resident_metrics(&self, mut mask: u16) -> u16 {
        if self.gpu_watts.is_none() { mask &= !Metric::GpuPower.bit(); }
        mask
    }
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct CpuPowerHold(Option<(Instant, f32)>);

#[cfg(any(windows, test))]
impl CpuPowerHold {
    fn observe(&mut self, at: Instant, watts: Option<f32>) {
        if let Some(watts) = watts.filter(|w| w.is_finite() && *w > 0.) {
            self.0 = Some((at, watts));
        }
    }

    fn value(&self, now: Instant) -> Option<f32> {
        let (at, watts) = self.0?;
        (now.saturating_duration_since(at) < Duration::from_secs(3)).then_some(watts)
    }
}

#[derive(Default)]
pub(crate) struct Monitor {
    pub latest: Reading,
    pub history: VecDeque<(Instant, Reading)>,
    /// 岛内正在看的页面；切到别的页面或点常驻指标时清空，下次展开回到设置里选的页面。
    pub view: Option<View>,
    /// 最近看过的详情页，退回总览的过渡里继续画它。
    pub last_detail: View,
    /// CPU、内存详情的程序列表滚过了几名；`list_view` 记着是哪一页的，换页时回到顶部。
    pub list_first: usize,
    pub list_view: View,
    #[cfg(windows)]
    worker: Option<Worker>,
    #[cfg(windows)]
    temperature_since: Option<Instant>,
    #[cfg(windows)]
    cpu_power_hold: CpuPowerHold,
}

#[cfg(windows)]
struct Worker {
    stop: std::sync::mpsc::Sender<()>,
    visible: std::sync::Arc<std::sync::atomic::AtomicBool>,
    detail: std::sync::Arc<std::sync::atomic::AtomicBool>,
    temperature: std::sync::Arc<std::sync::atomic::AtomicBool>,
    power: std::sync::Arc<std::sync::atomic::AtomicU16>,
    samples: std::sync::Arc<std::sync::Mutex<VecDeque<(Instant, Reading)>>>,
}
#[cfg(windows)]
impl Worker {
    fn start(ctx: egui::Context, visible: bool, read_temperature: bool) -> Self {
        use std::sync::{
            atomic::{AtomicBool, AtomicU16, Ordering},
            mpsc, Arc, Mutex,
        };
        let (stop, stopped) = mpsc::channel();
        let samples = Arc::new(Mutex::new(VecDeque::with_capacity(60)));
        let output = Arc::clone(&samples);
        let visible = Arc::new(AtomicBool::new(visible));
        let repaint = Arc::clone(&visible);
        let detail = Arc::new(AtomicBool::new(false));
        let wants_detail = Arc::clone(&detail);
        let temperature = Arc::new(AtomicBool::new(read_temperature));
        let wants_temperature = Arc::clone(&temperature);
        let power = Arc::new(AtomicU16::new(0));
        let wants_power = Arc::clone(&power);
        std::thread::spawn(move || {
            let mut sampler = windows::Sampler::default();
            loop {
                let at = Instant::now();
                let reading = sampler.read_requested(at, wants_detail.load(Ordering::Relaxed), wants_temperature.load(Ordering::Relaxed), wants_power.load(Ordering::Relaxed));
                {
                    let mut queue = output.lock().unwrap();
                    if queue.len() == 60 {
                        queue.pop_front();
                    }
                    queue.push_back((at, reading));
                }
                if repaint.load(Ordering::Relaxed) {
                    ctx.request_repaint();
                }
                let wait = Duration::from_secs(1).saturating_sub(at.elapsed());
                if !matches!(stopped.recv_timeout(wait), Err(mpsc::RecvTimeoutError::Timeout)) {
                    break;
                }
            }
        });
        Self { stop, visible, detail, temperature, power, samples }
    }
}
#[cfg(windows)]
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

impl Monitor {
    /// `detail`：展开页正在显示，需要逐核、程序排行等较重的统计。
    #[cfg(test)]
    pub fn tick(&mut self, enabled: bool, visible: bool, detail: bool, temperature: bool, ctx: &egui::Context) {
        self.tick_requested(enabled, visible, detail, temperature, 0, ctx);
    }

    pub fn tick_requested(&mut self, enabled: bool, visible: bool, detail: bool, temperature: bool, power: u16, ctx: &egui::Context) {
        #[cfg(windows)]
        {
            if !enabled {
                if self.worker.take().is_some() {
                    self.latest = Reading::default();
                    self.history.clear();
                }
                self.temperature_since = None;
                self.cpu_power_hold = CpuPowerHold::default();
                self.latest.cpu_watts = None;
                return;
            }
            if temperature {
                self.temperature_since.get_or_insert_with(Instant::now);
            } else if self.temperature_since.take().is_some() {
                self.latest.clear_temperatures();
                for (_, reading) in &mut self.history {
                    reading.clear_temperatures();
                }
            }
            let worker = self.worker.get_or_insert_with(|| Worker::start(ctx.clone(), visible, temperature));
            worker.visible.store(visible, std::sync::atomic::Ordering::Relaxed);
            worker.detail.store(detail, std::sync::atomic::Ordering::Relaxed);
            worker.temperature.store(temperature, std::sync::atomic::Ordering::Relaxed);
            worker.power.store(power, std::sync::atomic::Ordering::Relaxed);
            let mut queue = worker.samples.lock().unwrap();
            // 开关切换时，已经启动的采样可能仍带着上一次开启时的温度。
            for (at, reading) in queue.iter_mut() {
                self.cpu_power_hold.observe(*at, reading.cpu_watts);
                if self.temperature_since.is_none_or(|since| *at < since) {
                    reading.clear_temperatures();
                }
            }
            let now = Instant::now();
            let held_watts = self.cpu_power_hold.value(now);
            let Some((_, last)) = queue.back() else {
                self.latest.cpu_watts = held_watts;
                return;
            };
            let previous = std::mem::replace(&mut self.latest, last.clone());
            self.latest.keep_lists(previous);
            // Keep only raw readings in history; hold is for the current UI, not the samples.
            self.latest.cpu_watts = held_watts;
            self.history.extend(queue.drain(..));
            while self
                .history
                .front()
                .is_some_and(|(at, _)| self.history.len() > 60 || now.duration_since(*at) >= Duration::from_secs(60))
            {
                self.history.pop_front();
            }
        }
        #[cfg(not(windows))]
        let _ = (enabled, visible, detail, temperature, power, ctx);
    }
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;
    use ::windows::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetProcessTimes},
    };

    fn cpu_seconds() -> f64 {
        let (mut created, mut ended, mut kernel, mut user) = Default::default();
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut ended, &mut kernel, &mut user) }.unwrap();
        let ticks = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        (ticks(kernel) + ticks(user)) as f64 / 1e7
    }

    #[test]
    fn collapsed_readings_keep_the_last_program_lists() {
        let program = |name: &str| Process { name: name.into(), cpu: 1., memory: 1, ..Default::default() };
        let open = Reading { by_cpu: vec![program("a")], by_memory: vec![program("b")], memory_cache: Some(5), ..Default::default() };
        let mut collapsed = Reading::default();
        collapsed.keep_lists(open.clone());
        assert_eq!((collapsed.by_cpu.clone(), collapsed.by_memory.clone(), collapsed.memory_cache), (open.by_cpu.clone(), open.by_memory.clone(), Some(5)));
        let mut warming = Reading { by_memory: vec![program("c")], ..Default::default() };
        warming.keep_lists(open.clone());
        assert_eq!((warming.by_memory[0].name.as_str(), warming.by_cpu.clone()), ("c", open.by_cpu.clone()));
        let mut fresh = Reading { by_memory: vec![program("c")], by_cpu: vec![program("d")], ..Default::default() };
        fresh.keep_lists(open);
        assert_eq!(fresh.by_cpu[0].name, "d");
    }

    #[test]
    fn performance_temperature_switch_clears_cached_and_pending_values() {
        use std::sync::{atomic::{AtomicBool, AtomicU16, Ordering}, mpsc, Arc, Mutex};
        let (stop, _stopped) = mpsc::channel();
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let temperature = Arc::new(AtomicBool::new(false));
        let mut monitor = Monitor {
            worker: Some(Worker {
                stop,
                visible: Arc::new(AtomicBool::new(false)),
                detail: Arc::new(AtomicBool::new(false)),
                temperature: Arc::clone(&temperature),
                power: Arc::new(AtomicU16::new(0)),
                samples: Arc::clone(&queue),
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let reading = Reading { cpu: Some(40.), cpu_temp: Some(55.), gpu_temp: Some(65.), ..Default::default() };
        monitor.tick(true, false, false, true, &ctx);
        let at = Instant::now();
        queue.lock().unwrap().push_back((at, reading.clone()));
        monitor.tick(true, false, false, true, &ctx);
        assert!(temperature.load(Ordering::Relaxed));
        assert_eq!((monitor.latest.cpu_temp, monitor.latest.gpu_temp), (Some(55.), Some(65.)));

        monitor.tick(true, false, false, false, &ctx);
        assert!(!temperature.load(Ordering::Relaxed));
        assert_eq!((monitor.latest.cpu, monitor.latest.cpu_temp, monitor.latest.gpu_temp), (Some(40.), None, None));
        assert!(monitor.history.iter().all(|(_, r)| r.cpu == Some(40.) && r.cpu_temp.is_none() && r.gpu_temp.is_none()));

        // 此份采样在关闭前启动，直到重新开启时才提交结果。
        queue.lock().unwrap().push_back((at, reading.clone()));
        monitor.tick(true, false, false, true, &ctx);
        assert_eq!((monitor.latest.cpu, monitor.latest.cpu_temp, monitor.latest.gpu_temp), (Some(40.), None, None));
        queue.lock().unwrap().push_back((Instant::now(), reading));
        monitor.tick(true, false, false, true, &ctx);
        assert_eq!((monitor.latest.cpu_temp, monitor.latest.gpu_temp), (Some(55.), Some(65.)));
    }

    #[test]
    #[ignore = "单独运行以测量实际系统采样的 CPU 时间"]
    fn continuous_sampling_cost() {
        let ctx = egui::Context::default();
        let mut monitor = Monitor::default();
        monitor.tick(true, false, false, true, &ctx);
        std::thread::sleep(Duration::from_secs(3));
        monitor.tick(true, false, false, true, &ctx);
        let wall = Instant::now();
        let cpu = cpu_seconds();
        std::thread::sleep(Duration::from_secs(45));
        monitor.tick(true, true, true, true, &ctx);
        let elapsed = wall.elapsed().as_secs_f64();
        let used = cpu_seconds() - cpu;
        let count = monitor.history.iter().filter(|(t, _)| *t >= wall).count();
        println!(
            "elapsed={elapsed:.3} cpu_seconds={used:.4} one_core_pct={:.3} samples={count}",
            100. * used / elapsed
        );
        assert!((43..=46).contains(&count));
        assert!(monitor.latest.cpu.is_some() && monitor.latest.memory.is_some());
    }
}

#[cfg(test)]
#[test]
fn resident_power_metrics_keep_cpu_slot_and_hide_absent_gpu() {
    let mask = Metric::Cpu.bit() | Metric::CpuPower.bit() | Metric::GpuPower.bit();
    let order = [Metric::GpuPower, Metric::CpuPower, Metric::Cpu];
    assert_eq!(Reading::default().available_resident_metrics(mask), Metric::Cpu.bit() | Metric::CpuPower.bit());
    let reading = Reading { gpu_watts: Some(60.), ..Default::default() };
    let shown = reading.available_resident_metrics(mask);
    assert_eq!(shown, mask);
    assert_eq!(BarStyle::custom_columns(shown, &order).map(|c| c.0).collect::<Vec<_>>(),
        [Metric::GpuPower, Metric::CpuPower, Metric::Cpu]);
    assert_eq!(BarStyle::Custom.side_height(shown, &order), 69.);
}

#[test]
fn cpu_power_holds_through_a_gap_without_refreshing_its_expiry() {
    let mut last = CpuPowerHold::default();
    let t = Instant::now();
    assert_eq!(last.value(t), None);
    last.observe(t, Some(13.2));
    last.observe(t + Duration::from_secs(1), None);
    last.observe(t + Duration::from_secs(2), Some(f32::NAN));
    assert_eq!(last.value(t + Duration::from_secs(2)), Some(13.2));
    assert_eq!(last.value(t + Duration::from_secs(3)), None);
    last.observe(t + Duration::from_secs(4), Some(16.5));
    assert_eq!(last.value(t + Duration::from_secs(4)), Some(16.5));
}
