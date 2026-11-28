use super::{Process, Reading, Volume, LIST_LEN};
use ::windows::core::{w, PCWSTR};
use ::windows::Wdk::Graphics::Direct3D::*;
use ::windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use ::windows::Win32::{
    Foundation::{FILETIME, LUID},
    Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE},
    NetworkManagement::{
        IpHelper::{FreeMibTable, GetIfTable2},
        Ndis::IfOperStatusUp,
    },
    Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives},
    System::{
        Performance::*,
        Power::{CallNtPowerInformation, ProcessorInformation},
        ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION},
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::{GetActiveProcessorCount, GetSystemTimes},
    },
};
use std::collections::HashMap;
use std::time::{Duration, Instant};

mod cpu_temperature;

type Interfaces = HashMap<u64, [u64; 2]>;

#[derive(Default)]
pub(super) struct Sampler {
    cpu: Option<[u64; 2]>,
    cores: Option<Vec<[i64; 3]>>,
    max_mhz: Option<Option<f32>>,
    net: Option<(Instant, Interfaces)>,
    disk: Option<Counters>,
    /// 任务管理器口径的处理器利用率（按当前频率折算），打不开计数器时退回按时间统计。
    utility: Option<Option<Utility>>,
    /// 处理器利用率与按时间统计的占用之比，用来把程序排行的占比折算成任务管理器口径。
    cpu_scale: f32,
    gpu: Option<Gpu>,
    gpu_retry: Option<Instant>,
    /// 上一次的程序处理器时间（按进程号和创建时间区分），只在展开页打开时保留。
    processes: Option<(Instant, HashMap<(usize, i64), (i64, u64)>)>,
    process_buffer: Vec<u64>,
    /// 程序图标，按小写名称缓存；取不到也记下，免得每秒重试。
    icons: HashMap<String, Option<std::sync::Arc<eframe::egui::ColorImage>>>,
    volumes: Option<(Instant, Vec<Volume>)>,
}

impl Sampler {
    pub fn read(&mut self, now: Instant, detail: bool, temperature: bool) -> Reading {
        let mut r = Reading::default();
        let times = cpu_times();
        let time_load = self.cpu.zip(times).and_then(|(prev, cur)| cpu_load(prev, cur));
        if temperature {
            r.cpu_temp = cpu_temperature::read();
        }
        self.cpu = times;
        // 逐核读数很便宜，常驻的「核心点阵」也要用，所以一直采。
        let cores = core_times();
        if let (Some(prev), Some(cur)) = (&self.cores, &cores) {
            if prev.len() == cur.len() {
                (r.cores, r.cpu_kernel) = core_loads(prev, cur);
            }
        }
        self.cores = cores;
        // 任务管理器（Windows 10 起）按「% Processor Utility」显示：忙碌时间再乘当前频率与基础频率之比，
        // 睿频时比按时间统计高、降频时低（#381 的补充）。读不到时保留按时间统计的结果。
        let (utility, utility_cores) = self.utility.get_or_insert_with(Utility::open).as_ref().map(Utility::read).unwrap_or_default();
        r.cpu = utility.or(time_load);
        self.cpu_scale = utility_scale(time_load, utility);
        r.cpu_kernel = r.cpu_kernel.map(|kernel| (kernel * self.cpu_scale).min(100.));
        if !utility_cores.is_empty() {
            r.cores = utility_cores;
        }
        let mut mem = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok() {
            r.memory = Some((mem.ullTotalPhys.saturating_sub(mem.ullAvailPhys), mem.ullTotalPhys));
        }
        if self.gpu.is_none() && self.gpu_retry.is_none_or(|t| now >= t) {
            self.gpu = Gpu::open();
            self.gpu_retry = Some(now + Duration::from_secs(30));
        }
        if let Some(gpu) = &mut self.gpu {
            if !gpu.read(now, &mut r, temperature) {
                self.gpu = None;
            }
        }
        let next = interfaces();
        if let (Some((prev_at, prev)), Some((cur, _))) = (&self.net, &next) {
            r.network = net_rates(prev, cur, now.duration_since(*prev_at).as_secs_f64());
        }
        if let Some((cur, speed)) = &next {
            r.link_speed = (*speed > 0).then_some(*speed);
            r.net_total = Some(cur.values().fold([0, 0], |t, v| [t[0] + v[0], t[1] + v[1]]));
        }
        self.net = next.map(|(v, _)| (now, v));
        if self.disk.is_none() {
            self.disk = Counters::open();
        }
        if let Some(counters) = &self.disk {
            let [read, write, idle, performance, free] = counters.read();
            r.memory_free = free.map(|bytes| bytes as u64);
            r.disk = [read, write];
            r.disk_active = idle.map(|v| (100. - v).clamp(0., 100.));
            let max = *self.max_mhz.get_or_insert_with(max_mhz);
            r.cpu_mhz = max.zip(performance).map(|(mhz, pct)| mhz * pct / 100.).filter(|v| *v > 0.);
        }
        if detail {
            self.read_detail(now, &mut r);
        } else {
            self.processes = None;
        }
        r
    }

    /// 展开页才需要的统计：程序排行、内存构成、分区容量。
    fn read_detail(&mut self, now: Instant, r: &mut Reading) {
        let mut info = PERFORMANCE_INFORMATION {
            cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        if unsafe { GetPerformanceInfo(&mut info, info.cb) }.is_ok() {
            let page = info.PageSize as u64;
            r.memory_cache = Some(info.SystemCache as u64 * page);
            r.memory_kernel = Some(info.KernelNonpaged as u64 * page);
        }
        if let Some(table) = process_table(&mut self.process_buffer) {
            // 处理器组超过一个（64 线程以上）时 cores 只含当前组，这里按全部逻辑处理器算。
            let threads = logical_processors().or_else(|| self.cores.as_ref().map(|c| c.len())).unwrap_or(1).max(1) as f64;
            let scale = self.cpu_scale as f64;
            let elapsed = self.processes.as_ref().map(|(at, _)| now.duration_since(*at).as_secs_f64());
            let mut programs: HashMap<String, Process> = HashMap::new();
            let mut biggest: HashMap<String, u64> = HashMap::new();
            let mut times = HashMap::with_capacity(table.len());
            for entry in table {
                let (cpu, io) = match (&self.processes, elapsed) {
                    (Some((_, prev)), Some(secs)) if secs > 0. && secs <= 5. => match prev.get(&(entry.pid, entry.created)) {
                        Some((cpu, io)) => (
                            entry.cpu.checked_sub(*cpu).map_or(0., |ticks| (ticks as f64 / (secs * 1e7 * threads) * 100. * scale).min(100.) as f32),
                            entry.io.checked_sub(*io).map_or(0., |bytes| (bytes as f64 / secs) as f32),
                        ),
                        None => (0., 0.),
                    },
                    _ => (0., 0.),
                };
                times.insert((entry.pid, entry.created), (entry.cpu, entry.io));
                let program = programs.entry(entry.name.to_lowercase()).or_insert_with(|| Process {
                    name: entry.name.clone(),
                    ..Default::default()
                });
                program.cpu += cpu;
                program.io += io;
                if program.pid == 0 || entry.memory > top_memory(&biggest, &entry.name) {
                    program.pid = entry.pid;
                    biggest.insert(entry.name.to_lowercase(), entry.memory);
                }
                program.memory += entry.memory;
            }
            let warm = elapsed.is_some();
            self.processes = Some((now, times));
            let mut programs: Vec<_> = programs.into_values().filter(|p| !p.name.is_empty()).collect();
            programs.sort_by(|a, b| b.memory.cmp(&a.memory));
            r.by_memory = programs.iter().take(LIST_LEN).cloned().collect();
            if warm {
                programs.sort_by(|a, b| b.io.total_cmp(&a.io));
                r.by_io = programs.iter().take(5).filter(|p| p.io > 0.).cloned().collect();
                programs.sort_by(|a, b| b.cpu.total_cmp(&a.cpu));
                r.by_cpu = programs.into_iter().take(LIST_LEN).filter(|p| p.cpu > 0.).collect();
            }
            if self.icons.len() > 256 {
                self.icons.clear();
            }
            for program in r.by_memory.iter_mut().chain(r.by_cpu.iter_mut()).chain(r.by_io.iter_mut()) {
                program.icon = self.icons.entry(program.name.to_lowercase()).or_insert_with(|| program_icon(program.pid)).clone();
            }
        }
        if self.volumes.as_ref().is_none_or(|(at, _)| now.duration_since(*at) >= Duration::from_secs(15)) {
            self.volumes = Some((now, volumes()));
        }
        r.volumes = self.volumes.as_ref().map(|(_, v)| v.clone()).unwrap_or_default();
    }
}

/// `SystemProcessorPerformanceInformation` 的一项：每个逻辑处理器一份。
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcessorTimes {
    idle: i64,
    kernel: i64,
    user: i64,
    dpc: i64,
    interrupt: i64,
    count: u32,
}

fn core_times() -> Option<Vec<[i64; 3]>> {
    let mut buffer = vec![ProcessorTimes::default(); 256];
    let mut len = 0u32;
    let status = unsafe {
        NtQuerySystemInformation(
            SYSTEM_INFORMATION_CLASS(8),
            buffer.as_mut_ptr().cast(),
            (buffer.len() * size_of::<ProcessorTimes>()) as u32,
            &mut len,
        )
    };
    if status.0 < 0 {
        return None;
    }
    buffer.truncate(len as usize / size_of::<ProcessorTimes>());
    (!buffer.is_empty()).then(|| buffer.iter().map(|t| [t.idle, t.kernel, t.user]).collect())
}

/// 逐核占用率，以及内核态（内核时间减去空闲）占全部处理器时间的比例。
fn core_loads(prev: &[[i64; 3]], cur: &[[i64; 3]]) -> (Vec<f32>, Option<f32>) {
    let (mut kernel_busy, mut all) = (0i64, 0i64);
    let loads = prev
        .iter()
        .zip(cur)
        .map(|(a, b)| {
            let idle = (b[0] - a[0]).max(0);
            let kernel = (b[1] - a[1]).max(0);
            let total = kernel + (b[2] - a[2]).max(0);
            kernel_busy += (kernel - idle).max(0);
            all += total;
            if total > 0 { (100. * (total - idle).max(0) as f64 / total as f64) as f32 } else { 0. }
        })
        .collect();
    (loads, (all > 0).then(|| (100. * kernel_busy as f64 / all as f64) as f32))
}

fn max_mhz() -> Option<f32> {
    let count = std::thread::available_parallelism().map_or(1, |n| n.get()).max(1) * 2;
    let mut info = vec![[0u32; 6]; count];
    let status = unsafe {
        CallNtPowerInformation(
            ProcessorInformation,
            None,
            0,
            Some(info.as_mut_ptr().cast()),
            (info.len() * size_of::<[u32; 6]>()) as u32,
        )
    };
    if status.0 < 0 {
        return None;
    }
    info.iter().map(|p| p[1]).max().filter(|m| *m > 0).map(|m| m as f32)
}

fn top_memory(biggest: &HashMap<String, u64>, name: &str) -> u64 {
    biggest.get(&name.to_lowercase()).copied().unwrap_or(0)
}

/// 由进程号找到程序文件，取它的图标。系统进程打不开或没有文件时返回空。
fn program_icon(pid: usize) -> Option<std::sync::Arc<eframe::egui::ColorImage>> {
    use ::windows::Win32::Foundation::CloseHandle;
    use ::windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
    if pid <= 4 {
        return None;
    }
    let path = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32).ok()?;
        let mut name = [0u16; 1024];
        let mut length = name.len() as u32;
        let result = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, ::windows::core::PWSTR(name.as_mut_ptr()), &mut length);
        let _ = CloseHandle(process);
        result.ok()?;
        std::path::PathBuf::from(String::from_utf16_lossy(&name[..length as usize]))
    };
    crate::icons::shell_icon(&path).map(std::sync::Arc::new)
}

struct ProcessEntry {
    pid: usize,
    created: i64,
    cpu: i64,
    memory: u64,
    /// 累计读写字节数（ReadTransferCount + WriteTransferCount）。
    io: u64,
    name: String,
}

/// 一次系统调用取回全部进程的名称、处理器时间和私有工作集，不必逐个打开进程。
#[cfg(target_pointer_width = "64")]
fn process_table(buffer: &mut Vec<u64>) -> Option<Vec<ProcessEntry>> {
    const MISMATCH: i32 = 0xC000_0004_u32 as i32;
    if buffer.is_empty() {
        buffer.resize(64 * 1024, 0);
    }
    let mut len = 0u32;
    let mut done = false;
    for _ in 0..4 {
        let status = unsafe {
            NtQuerySystemInformation(SYSTEM_INFORMATION_CLASS(5), buffer.as_mut_ptr().cast(), (buffer.len() * 8) as u32, &mut len)
        };
        if status.0 == MISMATCH {
            buffer.resize((len as usize / 8 + 8 * 1024).max(buffer.len() * 2), 0);
            continue;
        }
        if status.0 < 0 {
            return None;
        }
        done = true;
        break;
    }
    if !done {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), (len as usize).min(buffer.len() * 8)) };
    // SYSTEM_PROCESS_INFORMATION（x64）里用到的字段偏移。
    let read = |at: usize, offset: usize, width: usize| -> Option<u64> {
        let slice = bytes.get(at + offset..at + offset + width)?;
        let mut raw = [0u8; 8];
        raw[..width].copy_from_slice(slice);
        Some(u64::from_le_bytes(raw))
    };
    let mut entries = Vec::with_capacity(512);
    let mut at = 0usize;
    loop {
        let next = read(at, 0, 4)? as usize;
        let pid = read(at, 80, 8)? as usize;
        if pid != 0 {
            let chars = read(at, 56, 2)? as usize / 2;
            let pointer = read(at, 64, 8)? as usize as *const u16;
            let start = bytes.as_ptr() as usize;
            let inside = (pointer as usize) >= start && (pointer as usize) + chars * 2 <= start + bytes.len();
            let name = if !inside || chars == 0 {
                String::new()
            } else {
                // 名称指针指向同一块缓冲区内部，上面已核对范围。
                String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(pointer, chars) })
            };
            let name = match name.len().checked_sub(4) {
                Some(cut) if name.get(cut..).is_some_and(|ext| ext.eq_ignore_ascii_case(".exe")) => name[..cut].to_string(),
                _ => name,
            };
            entries.push(ProcessEntry {
                pid,
                created: read(at, 32, 8)? as i64,
                cpu: read(at, 40, 8)? as i64 + read(at, 48, 8)? as i64,
                memory: read(at, 8, 8)?,
                io: read(at, 0xE8, 8)? + read(at, 0xF0, 8)?,
                name,
            });
        }
        if next == 0 {
            break;
        }
        at += next;
    }
    Some(entries)
}
#[cfg(not(target_pointer_width = "64"))]
fn process_table(_: &mut Vec<u64>) -> Option<Vec<ProcessEntry>> {
    None
}

fn volumes() -> Vec<Volume> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let letter = (b'A' + i) as char;
            let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
            // 只统计本地固定磁盘（DRIVE_FIXED = 3），不碰网络盘和光驱。
            if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != 3 {
                return None;
            }
            let (mut total, mut free) = (0u64, 0u64);
            unsafe { GetDiskFreeSpaceExW(PCWSTR(root.as_ptr()), None, Some(&mut total), Some(&mut free)) }.ok()?;
            (total > 0).then(|| Volume { letter, used: total.saturating_sub(free), total })
        })
        .collect()
}

fn cpu_times() -> Option<[u64; 2]> {
    let (mut idle, mut kernel, mut user) = Default::default();
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
    let ticks = |v: FILETIME| u64::from(v.dwHighDateTime) << 32 | u64::from(v.dwLowDateTime);
    Some([ticks(idle), ticks(kernel) + ticks(user)])
}
fn cpu_load(prev: [u64; 2], cur: [u64; 2]) -> Option<f32> {
    let total = cur[1].checked_sub(prev[1])?;
    let busy = total.checked_sub(cur[0].checked_sub(prev[0])?)?;
    (total > 0).then(|| 100. * busy as f32 / total as f32)
}

/// 利用率与按时间统计的占用之比；两者缺一或接近空闲时按 1 算，避免把零头放大。
fn utility_scale(time: Option<f32>, utility: Option<f32>) -> f32 {
    match (time, utility) {
        (Some(time), Some(utility)) if time >= 1. => (utility / time).clamp(0.1, 4.),
        _ => 1.,
    }
}

/// 全部处理器组的逻辑处理器数。
fn logical_processors() -> Option<usize> {
    const ALL_PROCESSOR_GROUPS: u16 = 0xffff;
    let count = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
    (count > 0).then_some(count as usize)
}

/// 「Processor Information」实例名是「组,序号」；按组和序号排好，去掉各级合计。
fn core_order(name: &str) -> Option<(u32, u32)> {
    let (group, index) = name.split_once(',')?;
    Some((group.trim().parse().ok()?, index.trim().parse().ok()?))
}

/// 双精度读数且不截到 100（PDH_FMT_NOCAP100 = 0x8000），睿频时单核利用率会超过 100，由调用方截断。
const UTILITY_FORMAT: PDH_FMT = PDH_FMT(PDH_FMT_DOUBLE.0 | 0x8000);

/// 任务管理器口径的处理器利用率：总体与逐个逻辑处理器，覆盖全部处理器组。
struct Utility {
    query: isize,
    total: isize,
    cores: isize,
}
impl Utility {
    fn open() -> Option<Self> {
        let mut utility = Self { query: 0, total: 0, cores: 0 };
        if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut utility.query) } != 0 {
            return None;
        }
        let total = unsafe { PdhAddEnglishCounterW(utility.query, w!("\\Processor Information(_Total)\\% Processor Utility"), 0, &mut utility.total) };
        // 旧系统没有这个计数器：放弃，继续按时间统计。
        if total != 0 {
            return None;
        }
        unsafe { PdhAddEnglishCounterW(utility.query, w!("\\Processor Information(*)\\% Processor Utility"), 0, &mut utility.cores) };
        // 速率计数器要先采一次基准。
        unsafe { PdhCollectQueryData(utility.query) };
        Some(utility)
    }
    fn read(&self) -> (Option<f32>, Vec<f32>) {
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return (None, Vec::new());
        }
        let mut value = PDH_FMT_COUNTERVALUE::default();
        let total = (unsafe { PdhGetFormattedCounterValue(self.total, UTILITY_FORMAT, None, &mut value) } == 0 && value.CStatus <= 1)
            .then(|| unsafe { value.Anonymous.doubleValue } as f32)
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0., 100.));
        (total, self.cores())
    }
    fn cores(&self) -> Vec<f32> {
        if self.cores == 0 {
            return Vec::new();
        }
        let (mut size, mut count) = (0u32, 0u32);
        unsafe { PdhGetFormattedCounterArrayW(self.cores, UTILITY_FORMAT, &mut size, &mut count, None) };
        if size == 0 {
            return Vec::new();
        }
        // 缓冲区里先是 count 个条目，后面跟着实例名字符串；按 8 字节对齐分配。
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        if unsafe { PdhGetFormattedCounterArrayW(self.cores, UTILITY_FORMAT, &mut size, &mut count, Some(items)) } != 0 {
            return Vec::new();
        }
        let items = unsafe { std::slice::from_raw_parts(items, count as usize) };
        let mut cores: Vec<((u32, u32), f32)> = items
            .iter()
            .filter(|item| item.FmtValue.CStatus <= 1)
            .filter_map(|item| {
                let name = unsafe { item.szName.to_string() }.ok()?;
                let value = unsafe { item.FmtValue.Anonymous.doubleValue } as f32;
                Some((core_order(&name)?, if value.is_finite() { value.clamp(0., 100.) } else { 0. }))
            })
            .collect();
        cores.sort_by_key(|(order, _)| *order);
        cores.into_iter().map(|(_, value)| value).collect()
    }
}
impl Drop for Utility {
    fn drop(&mut self) {
        if self.query != 0 {
            unsafe { PdhCloseQuery(self.query) };
        }
    }
}

fn interfaces() -> Option<(Interfaces, u64)> {
    let mut table = std::ptr::null_mut();
    unsafe { GetIfTable2(&mut table) }.ok().ok()?;
    // 行数由同一次系统分配给出，只在释放表前借用行。
    let rows = unsafe { std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize) };
    let mut counters = HashMap::new();
    let mut speed = 0u64;
    for row in rows {
        if row.OperStatus == IfOperStatusUp && row.InterfaceAndOperStatusFlags._bitfield & 3 == 1 && row.Type != 24 {
            counters.insert(unsafe { row.InterfaceLuid.Value }, [row.InOctets, row.OutOctets]);
            if row.ReceiveLinkSpeed < u64::MAX {
                speed = speed.max(row.ReceiveLinkSpeed);
            }
        }
    }
    unsafe { FreeMibTable(table.cast()) };
    Some((counters, speed))
}

fn net_rates(prev: &Interfaces, cur: &Interfaces, secs: f64) -> [Option<f32>; 2] {
    if secs <= 0. || secs > 5. {
        return [None; 2];
    }
    std::array::from_fn(|i| {
        let mut changes = cur
            .iter()
            .filter_map(|(key, bytes)| bytes[i].checked_sub(prev.get(key)?[i]))
            .peekable();
        if changes.peek().is_none() {
            return None;
        }
        Some((changes.map(|n| n as f64).sum::<f64>() / secs) as f32)
    })
}

/// 同一个 PDH 查询里的四个计数器：磁盘读、写、空闲时间，处理器性能百分比（换算当前频率）。
struct Counters {
    query: isize,
    counters: [isize; 5],
}
impl Counters {
    fn open() -> Option<Self> {
        let mut disk = Self {
            query: 0,
            counters: [0; 5],
        };
        if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut disk.query) } != 0 {
            return None;
        }
        let names = [
            w!("\\PhysicalDisk(_Total)\\Disk Read Bytes/sec"),
            w!("\\PhysicalDisk(_Total)\\Disk Write Bytes/sec"),
            w!("\\PhysicalDisk(_Total)\\% Idle Time"),
            w!("\\Processor Information(_Total)\\% Processor Performance"),
            // 真正空着的内存（空闲 + 已清零页）；可用内存减去它就是随时能让出来的备用缓存。
            w!("\\Memory\\Free & Zero Page List Bytes"),
        ];
        for (slot, name) in disk.counters.iter_mut().zip(names) {
            unsafe { PdhAddEnglishCounterW(disk.query, name, 0, slot) };
        }
        Some(disk)
    }
    fn read(&self) -> [Option<f32>; 5] {
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return [None; 5];
        }
        self.counters.map(|c| {
            let mut v = PDH_FMT_COUNTERVALUE::default();
            if c == 0 || unsafe { PdhGetFormattedCounterValue(c, PDH_FMT_DOUBLE, None, &mut v) } != 0 || v.CStatus > 1 {
                return None;
            }
            let rate = unsafe { v.Anonymous.doubleValue } as f32;
            (rate.is_finite() && rate >= 0.).then_some(rate)
        })
    }
}
impl Drop for Counters {
    fn drop(&mut self) {
        if self.query != 0 {
            unsafe { PdhCloseQuery(self.query) };
        }
    }
}

fn query_stat(luid: LUID, kind: D3DKMT_QUERYSTATISTICS_TYPE, index: u32) -> Option<D3DKMT_QUERYSTATISTICS_RESULT> {
    let mut q = D3DKMT_QUERYSTATISTICS {
        Type: kind,
        AdapterLuid: luid,
        ..Default::default()
    };
    if kind == D3DKMT_QUERYSTATISTICS_NODE {
        q.Anonymous.QueryNode.NodeId = index;
    }
    if kind == D3DKMT_QUERYSTATISTICS_SEGMENT {
        q.Anonymous.QuerySegment.SegmentId = index;
    }
    // 内核根据 Type 写入对应的联合体成员。
    unsafe { D3DKMTQueryStatistics(&raw mut q) }.is_ok().then_some(q.QueryResult)
}

/// 这块适配器有没有真实的引擎统计：有引擎节点，且开机以来累计运行时间大于 0。
/// 虚拟显示驱动列出的同卡副本没有引擎统计（#381）。
fn engine_active(luid: LUID) -> bool {
    let Some(info) = query_stat(luid, D3DKMT_QUERYSTATISTICS_ADAPTER, 0) else { return false };
    let nodes = unsafe { info.AdapterInformation.NodeCount };
    (0..nodes).any(|i| query_stat(luid, D3DKMT_QUERYSTATISTICS_NODE, i).is_some_and(|r| unsafe { r.NodeInformation.GlobalInformation.RunningTime } > 0))
}

/// 性能计数器实例名里的 LUID 写法：`luid_0x高位_0x低位`。
fn luid_key(luid: LUID) -> String {
    format!("luid_0x{:08x}_0x{:08x}", luid.HighPart as u32, luid.LowPart)
}

/// 有「GPU Engine」性能计数器实例的适配器（任务管理器 GPU 页的数据来源）。
/// 虚拟显示驱动列出的同卡副本没有实例；部分驱动下副本的 D3DKMT 统计与真身相同，分不出来（#381）。
fn engine_counter_luids() -> Option<std::collections::HashSet<String>> {
    let path = w!("\\GPU Engine(*)\\Running Time");
    let mut len = 0u32;
    let status = unsafe { PdhExpandWildCardPathW(PCWSTR::null(), path, ::windows::core::PWSTR::null(), &mut len, 0) };
    if status != PDH_MORE_DATA && status != 0 || len == 0 {
        return None;
    }
    let mut buffer = vec![0u16; len as usize + 2];
    len = buffer.len() as u32;
    if unsafe { PdhExpandWildCardPathW(PCWSTR::null(), path, ::windows::core::PWSTR(buffer.as_mut_ptr()), &mut len, 0) } != 0 {
        return None;
    }
    let luids: std::collections::HashSet<String> = buffer
        .split(|&c| c == 0)
        .filter_map(|path| {
            let path = String::from_utf16_lossy(path).to_ascii_lowercase();
            let start = path.find("luid_0x")?;
            path.get(start..start + "luid_0x00000000_0x00000000".len()).map(str::to_string)
        })
        .collect();
    (!luids.is_empty()).then_some(luids)
}

/// 选性能页显卡时比较的条件。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct GpuCandidate {
    dedicated: u64,
    /// 有 GPU Engine 性能计数器实例。
    counters: bool,
    active: bool,
    outputs: bool,
}

/// 虚拟显示驱动会让 DXGI 把同一块显卡列出多份（名称、ID、专用显存相同，只有 LUID 不同），其中只有一份有引擎统计（#381）。
/// 先按专用显存取最大（混合显卡显示独显），显存相同时依次比有无性能计数器实例、有无引擎活动、有无显示输出，最后取枚举靠前的。
fn pick_gpu(candidates: &[GpuCandidate]) -> Option<usize> {
    (0..candidates.len()).max_by_key(|&i| {
        let c = &candidates[i];
        (c.dedicated, c.counters, c.active, c.outputs, std::cmp::Reverse(i))
    })
}

/// 把候选适配器和选择结果写进诊断，便于排查读数异常。
fn log_choice(adapters: &[(::windows::Win32::Graphics::Dxgi::DXGI_ADAPTER_DESC1, bool)], candidates: &[GpuCandidate], chosen: usize) {
    use std::fmt::Write;
    let mut line = format!("{} 性能页显卡：选中 #{chosen}", chrono::Local::now().format("%m-%d %H:%M:%S"));
    for (i, ((d, _), c)) in adapters.iter().zip(candidates).enumerate() {
        let name = String::from_utf16_lossy(&d.Description[..d.Description.iter().position(|&n| n == 0).unwrap_or(d.Description.len())]);
        let mark = |v: bool| if v { "有" } else { "无" };
        let _ = write!(line, " | #{i} {name} {:04X}:{:04X} 显存 {}MB 计数器{} 引擎{} 输出{}", d.VendorId, d.DeviceId, c.dedicated >> 20, mark(c.counters), mark(c.active), mark(c.outputs));
    }
    crate::resources::append_log(&crate::model::config_dir().join("diagnostics"), "performance-gpu", &line);
}

struct Gpu {
    luid: LUID,
    handle: Option<u32>,
    nodes: u32,
    segments: u32,
    capacity: u64,
    shared: u64,
    /// 每个节点的引擎类别（取不到元数据时为空）。
    engines: Vec<Option<&'static str>>,
    name: String,
    previous: Option<(Instant, Vec<i64>)>,
}

impl Gpu {
    fn open() -> Option<Self> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
        let adapters: Vec<_> = (0..)
            .map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok())
            .filter_map(|a| Some((unsafe { a.GetDesc1() }.ok()?, unsafe { a.EnumOutputs(0) }.is_ok())))
            .filter(|(d, _)| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0)
            .collect();
        let counted = engine_counter_luids();
        let candidates: Vec<GpuCandidate> = adapters
            .iter()
            .map(|(d, outputs)| GpuCandidate {
                dedicated: d.DedicatedVideoMemory as u64,
                // 读不到计数器列表（计数器被禁用等）时这一项不参与比较。
                counters: counted.as_ref().is_none_or(|luids| luids.contains(&luid_key(d.AdapterLuid))),
                active: engine_active(d.AdapterLuid),
                outputs: *outputs,
            })
            .collect();
        let chosen = pick_gpu(&candidates)?;
        let desc = adapters[chosen].0;
        let name = String::from_utf16_lossy(
            &desc.Description[..desc
                .Description
                .iter()
                .position(|&n| n == 0)
                .unwrap_or(desc.Description.len())],
        );
        log_choice(&adapters, &candidates, chosen);
        let mut gpu = Self {
            luid: desc.AdapterLuid,
            handle: None,
            nodes: 0,
            segments: 0,
            capacity: desc.DedicatedVideoMemory as u64,
            shared: desc.SharedSystemMemory as u64,
            engines: Vec::new(),
            name,
            previous: None,
        };
        let info = unsafe { gpu.stat(D3DKMT_QUERYSTATISTICS_ADAPTER, 0)?.AdapterInformation };
        gpu.nodes = info.NodeCount;
        gpu.segments = info.NbSegments;
        let mut open = D3DKMT_OPENADAPTERFROMLUID {
            AdapterLuid: gpu.luid,
            hAdapter: 0,
        };
        if unsafe { D3DKMTOpenAdapterFromLuid(&mut open) }.is_ok() {
            gpu.handle = Some(open.hAdapter);
            gpu.engines = (0..gpu.nodes).map(|i| gpu.engine(i)).collect();
        }
        Some(gpu)
    }
    /// 节点的引擎类别，按任务管理器的分法起中文名；不常见的类别不单独列出。
    fn engine(&self, node: u32) -> Option<&'static str> {
        let mut meta = D3DKMT_NODEMETADATA { NodeOrdinalAndAdapterIndex: node, ..Default::default() };
        let mut q = D3DKMT_QUERYADAPTERINFO {
            hAdapter: self.handle?,
            Type: KMTQAITYPE_NODEMETADATA,
            pPrivateDriverData: (&raw mut meta).cast(),
            PrivateDriverDataSize: size_of_val(&meta) as u32,
        };
        unsafe { D3DKMTQueryAdapterInfo(&mut q) }.is_ok().then_some(())?;
        // 结构体按 1 字节对齐，先把字段拷出来再用。
        let (kind, name) = (meta.NodeData.EngineType, meta.NodeData.FriendlyName);
        let friendly = String::from_utf16_lossy(&name[..name.iter().position(|&n| n == 0).unwrap_or(name.len())]);
        match kind {
            DXGK_ENGINE_TYPE_3D => Some("3D"),
            DXGK_ENGINE_TYPE_VIDEO_DECODE => Some("视频解码"),
            DXGK_ENGINE_TYPE_VIDEO_ENCODE => Some("视频编码"),
            DXGK_ENGINE_TYPE_VIDEO_PROCESSING => Some("视频处理"),
            DXGK_ENGINE_TYPE_COPY => Some("复制"),
            DXGK_ENGINE_TYPE_OTHER if friendly.to_lowercase().starts_with("compute") => Some("计算"),
            _ => None,
        }
    }
    fn stat(&self, kind: D3DKMT_QUERYSTATISTICS_TYPE, index: u32) -> Option<D3DKMT_QUERYSTATISTICS_RESULT> {
        query_stat(self.luid, kind, index)
    }
    fn read(&mut self, now: Instant, r: &mut Reading, temperature: bool) -> bool {
        let times: Option<Vec<_>> = (0..self.nodes)
            .map(|i| {
                Some(unsafe {
                    self.stat(D3DKMT_QUERYSTATISTICS_NODE, i)?
                        .NodeInformation
                        .GlobalInformation
                        .RunningTime
                })
            })
            .collect();
        let Some(times) = times else {
            return false;
        };
        if let Some((at, prev)) = &self.previous {
            let interval = now.duration_since(*at).as_secs_f64();
            if interval > 0. && interval <= 5. {
                let loads: Vec<Option<f32>> = times
                    .iter()
                    .zip(prev)
                    .map(|(a, b)| a.checked_sub(*b).filter(|n| *n >= 0).map(|ticks| (ticks as f64 / (1e5 * interval)).clamp(0., 100.) as f32))
                    .collect();
                r.gpu = loads.iter().flatten().copied().reduce(f32::max);
                // 同类引擎取最忙的节点，按第一次出现的顺序排。
                for (load, kind) in loads.iter().zip(&self.engines) {
                    let (Some(load), Some(kind)) = (load, kind) else { continue };
                    match r.gpu_engines.iter_mut().find(|(k, _)| k == kind) {
                        Some((_, v)) => *v = v.max(*load),
                        None => r.gpu_engines.push((kind, *load)),
                    }
                }
            }
        }
        self.previous = Some((now, times));
        r.gpu_name = self.name.clone();
        if self.capacity > 0 {
            let used = (0..self.segments)
                .map(|i| Some(unsafe { self.stat(D3DKMT_QUERYSTATISTICS_SEGMENT, i)?.SegmentInformation }))
                .try_fold(0u64, |total, seg| {
                    let s = seg?;
                    Some(total + if s.Aperture == 0 { s.BytesResident } else { 0 })
                });
            r.video_memory = used.map(|v| (v, self.capacity));
        }
        if self.shared > 0 {
            // 共享段（Aperture）里常驻的字节，就是任务管理器里的「共享 GPU 内存」。
            let used = (0..self.segments)
                .map(|i| Some(unsafe { self.stat(D3DKMT_QUERYSTATISTICS_SEGMENT, i)?.SegmentInformation }))
                .try_fold(0u64, |total, seg| {
                    let s = seg?;
                    Some(total + if s.Aperture != 0 { s.BytesResident } else { 0 })
                });
            r.shared_memory = used.map(|v| (v, self.shared));
        }
        if let Some(handle) = self.handle.filter(|_| temperature) {
            let mut perf = D3DKMT_ADAPTER_PERFDATA::default();
            let mut q = D3DKMT_QUERYADAPTERINFO {
                hAdapter: handle,
                Type: KMTQAITYPE_ADAPTERPERFDATA,
                pPrivateDriverData: (&raw mut perf).cast(),
                PrivateDriverDataSize: size_of_val(&perf) as u32,
            };
            if unsafe { D3DKMTQueryAdapterInfo(&mut q) }.is_ok() && (1..1300).contains(&perf.Temperature) {
                r.gpu_temp = Some(perf.Temperature as f32 / 10.);
            }
        }
        true
    }
}
impl Drop for Gpu {
    fn drop(&mut self) {
        if let Some(h) = self.handle {
            let _ = unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: h }) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counter_resets_and_adapter_changes_do_not_spike() {
        assert_eq!(cpu_load([20, 100], [40, 180]), Some(75.));
        assert_eq!(cpu_load([20, 100], [1, 10]), None);
        let prev = HashMap::from([(1, [100, 90]), (2, [800, 900])]);
        let cur = HashMap::from([(1, [300, 40]), (3, [5000, 9000])]);
        assert_eq!(net_rates(&prev, &cur, 2.), [Some(100.), None]);
        let (cores, kernel) = core_loads(&[[0, 0, 0], [0, 0, 0]], &[[50, 80, 20], [100, 100, 0]]);
        assert_eq!(cores, vec![50., 0.]);
        assert_eq!(kernel, Some(15.));
    }
    #[test]
    fn duplicate_adapters_pick_the_one_with_engine_statistics() {
        let card = |dedicated: u64, active: bool, outputs: bool| GpuCandidate { dedicated, counters: true, active, outputs };
        let copy = |dedicated: u64| GpuCandidate { dedicated, counters: false, active: true, outputs: false };
        // 虚拟显示驱动把同一块 RTX 3050 列成三份，只有第一份有引擎统计（#381）；原来的写法选中最后一份。
        assert_eq!(pick_gpu(&[card(4096, true, true), card(4096, false, false), card(4096, false, false)]), Some(0));
        assert_eq!(pick_gpu(&[card(4096, false, false), card(4096, false, false), card(4096, true, false)]), Some(2));
        // 本机实测：副本的 D3DKMT 统计与真身相同，靠计数器实例区分，真身不在第一位也能选中。
        assert_eq!(pick_gpu(&[copy(128), copy(128), card(128, true, false)]), Some(2));
        // 独显直连：输出在独显上，核显副本都不影响。
        assert_eq!(pick_gpu(&[card(128, true, false), card(4096, true, true), card(4096, false, false)]), Some(1));
        // 混合显卡：仍显示专用显存大的独显，即使它此刻没有活动、不带输出。
        assert_eq!(pick_gpu(&[card(128, true, true), card(4096, false, false)]), Some(1));
        // 全部并列时取枚举靠前的。
        assert_eq!(pick_gpu(&[card(128, false, false), card(128, false, false)]), Some(0));
        assert_eq!(pick_gpu(&[]), None);
    }
    #[test]
    fn utility_matches_task_manager_and_lists_every_core_in_order() {
        assert_eq!(utility_scale(Some(30.), Some(54.)), 1.8, "睿频时利用率高于按时间统计");
        assert_eq!(utility_scale(Some(0.5), Some(3.)), 1., "接近空闲时不放大零头");
        assert_eq!(utility_scale(None, Some(40.)), 1.);
        assert_eq!(core_order("1,5"), Some((1, 5)));
        assert_eq!(core_order("0,_Total"), None);
        assert_eq!(core_order("_Total"), None);
        assert_eq!(luid_key(LUID { LowPart: 0x10375, HighPart: 0 }), "luid_0x00000000_0x00010375");
        // 本机有 GPU 时，计数器列表能读到真实适配器。
        if let Some(luids) = engine_counter_luids() {
            assert!(luids.iter().all(|key| key.len() == "luid_0x00000000_0x00000000".len()));
        }
        // 本机实测：利用率计数器可用，逐核数与全部逻辑处理器一致。
        let Some(utility) = Utility::open() else { return };
        std::thread::sleep(Duration::from_millis(600));
        let (total, cores) = utility.read();
        assert!(total.is_some_and(|v| (0.0..=100.0).contains(&v)));
        assert_eq!(Some(cores.len()), logical_processors());
        assert!(cores.iter().all(|v| (0.0..=100.0).contains(v)));
    }
    #[test]
    fn detail_sampling_lists_programs_and_volumes() {
        let mut sampler = Sampler::default();
        sampler.read(Instant::now(), true, false);
        std::thread::sleep(Duration::from_millis(1050));
        let r = sampler.read(Instant::now(), true, false);
        assert!(!r.cores.is_empty() && r.cores.iter().all(|v| (0.0..=100.0).contains(v)));
        assert!(!r.by_memory.is_empty() && r.by_memory.iter().all(|p| !p.name.is_empty() && p.memory > 0));
        assert!(r.by_memory.windows(2).all(|w| w[0].memory >= w[1].memory));
        assert!(r.volumes.iter().all(|v| v.used <= v.total) && !r.volumes.is_empty());
        assert!(r.memory_cache.is_some() && r.memory_kernel.is_some() && r.memory_free.is_some());
        println!("{:?} {:?} {:?} {:?} {:?}", r.cpu_mhz, r.cpu_kernel, r.disk_active, r.link_speed, &r.by_cpu);
        let quiet = sampler.read(Instant::now(), false, false);
        assert!(quiet.by_memory.is_empty() && quiet.volumes.is_empty(), "收起后不再统计程序和分区");
    }
    #[test]
    fn windows_samples_live_cpu_and_memory() {
        let mut sampler = Sampler::default();
        let first = sampler.read(Instant::now(), false, false);
        // 利用率计数器打开时已采好基准，第一次就可能有读数；按时间统计时第一次没有。
        assert!(first.cpu.is_none_or(|v| (0.0..=100.0).contains(&v)));
        std::thread::sleep(Duration::from_millis(1050));
        let next = sampler.read(Instant::now(), false, false);
        assert!(next.cpu.is_some_and(|v| (0.0..=100.0).contains(&v)));
        assert!(next.memory.is_some_and(|(used, total)| used <= total && total > 0));
        assert_eq!((next.cpu_temp, next.gpu_temp), (None, None));
        println!("{next:?}");
    }
}
