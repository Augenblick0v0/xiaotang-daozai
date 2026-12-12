//! 扫描本机三个 AI 编码客户端（DeepSeek Harness / Codex CLI / Claude Code）的本地会话日志，
//! 汇总成「正在跑 / 等你 / 刚结束」的任务列表，供岛上任务页绘制。
//! 全程只读：不写、不锁、不改任何会话文件；坏行、坏文件只跳过，绝不 panic。

// T02 / T05 的子模块都挂在本模块下面（`lib.rs` 只需要一句 `pub mod task_scan;`）：
// - `task_event`：轮次账本、进度来源校验、阶段判定，纯数据结构，可单测。
// - `task_index`：Codex 只读轮次索引（SQLite），能读就用，读不到就退回日志。
// - `task_cache`：按文件的增量读取缓存，跨拍记住读到哪、解析到哪。
#[path = "task_cache.rs"]
pub mod task_cache;
#[path = "task_event.rs"]
pub mod task_event;
#[path = "task_index.rs"]
pub mod task_index;

use crate::poll_clock::PollClock;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// 标题最多留多少个字符（按 chars，不按字节）。
const TITLE_CHARS: usize = 34;
/// JSONL 只读尾部这么多字节，往前的历史不碰（Codex 单文件可达几十 MB）。
const TAIL_BYTES: u64 = 4 * 1024 * 1024;
/// 头部读多少字节：会话元信息（cwd、模型、首条提问）都在文件开头，尾部读不到。
const HEAD_BYTES: u64 = 512 * 1024;
/// 速度样本留几个：取最近几次的均值，避免数字在两拍之间来回跳。
const SPEED_SAMPLES: usize = 6;
/// 超过这么久没有新样本，速度显示 0（过期残值不许挂着）。
const SPEED_TTL_MS: i64 = 60_000;
/// 一拍里最多攒多少条「刚完成」的额外通知。
const FINISHED_MAX: usize = 32;
/// 缓存里多久没被扫到的文件就可以丢掉（源关了之后不许复活）。
const CACHE_IDLE_MS: i64 = 10 * 60_000;
/// 索引重探间隔：可用时勤快点，不可用时很久才再试一次。
const INDEX_OK_MS: i64 = 15_000;
const INDEX_BUSY_MS: i64 = 60_000;
const INDEX_OFF_MS: i64 = 300_000;
/// 单行超过这个长度直接跳过：宁可漏一条事件，也不让一行大 base64 拖慢整轮扫描。
const LINE_MAX_BYTES: usize = 8 * 1024 * 1024;
/// DSH 的 turn 还开着但没有「正在跑工具」的边界信息时，多久没活动就从「调用工具」降级成「正在思考」。
const FRESH_MS: i64 = 10_000;
/// 超过这么久没有任何活动，就不再把那轮会话当成「在跑」（100ns 不适用，这里是毫秒）。
const STALE_MS: i64 = 120 * 60_000;
/// 后台扫描节拍。
const POLL_INTERVAL: Duration = Duration::from_millis(550);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Dsh,
    Codex,
    Claude,
}

impl Source {
    /// 点开任务时要抬到前台的客户端可执行文件名（全名，比较时不区分大小写）。
    /// Claude Code 是终端里的命令行，没有自己的窗口，返回 None。
    pub fn window_exe(self) -> Option<&'static str> {
        match self {
            Source::Dsh => Some("DeepSeek Harness.exe"),
            Source::Codex => Some("codex.exe"),
            Source::Claude => None,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Source::Dsh => "dsh",
            Source::Codex => "codex",
            Source::Claude => "claude",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Source::Dsh => "DeepSeek Harness",
            Source::Codex => "Codex",
            Source::Claude => "Claude Code",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Source::Dsh => "DSH",
            Source::Codex => "Codex",
            Source::Claude => "Claude",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Source::Dsh => 0,
            Source::Codex => 1,
            Source::Claude => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Starting,
    Thinking,
    Tool,
    WaitingInput,
    WaitingApproval,
    Done,
    Failed,
    /// 用户主动停止 / 协议中断。收场了，但绝不是「成功」。
    Cancelled,
    /// 长时间既没有可信活动也没有结束事件：状态待确认，不许当完成。
    Stale,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Stage::Starting => "启动中",
            Stage::Thinking => "正在思考",
            Stage::Tool => "调用工具",
            Stage::WaitingInput => "等你回复",
            Stage::WaitingApproval => "等你确认",
            Stage::Done => "已完成",
            Stage::Failed => "出错了",
            Stage::Cancelled => "已停止",
            Stage::Stale => "状态待确认",
        }
    }

    /// 需要人动手（列表里排最前、UI 打琥珀色）。
    pub fn needs_user(self) -> bool {
        matches!(self, Stage::WaitingInput | Stage::WaitingApproval)
    }

    /// 还在跑。
    pub fn alive(self) -> bool {
        matches!(self, Stage::Starting | Stage::Thinking | Stage::Tool)
    }

    /// 已经收场：完成、出错、停止都算收场（停止不是成功）。
    pub fn terminal(self) -> bool {
        matches!(self, Stage::Done | Stage::Failed | Stage::Cancelled)
    }

    /// 只有这一种阶段能触发「完成」提醒。
    pub fn success(self) -> bool {
        matches!(self, Stage::Done)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TaskItem {
    /// 稳定唯一：`源前缀:会话 id`，例如 `"dsh:09613bbe-…"`。
    pub id: String,
    pub source: Source,
    /// 父会话 id：只有 DSH 的子 agent 会话有（顶层会话为 `None`）。
    /// 存的是裸会话 id —— 就是父行 `id` 里冒号后面那一段，也可直接喂给 `rate_with_children`。
    pub parent: Option<String>,
    /// 会话标题，已压空白、去首尾、最多 200 字符。
    pub title: String,
    /// 工作目录名（cwd 最后一段），拿不到给空串。
    pub project: String,
    pub model: String,
    pub stage: Stage,
    /// 0.0..=1.0；只有能真实算出来时才 `Some`。
    pub progress: Option<f32>,
    /// 待办清单的原始条数 `(已完成, 总数)`：角标的进度环要把所有报了待办的会话合起来算，
    /// 光有百分比凑不出「总进度」。拿不到给 `None`。
    pub progress_items: Option<(u32, u32)>,
    /// 本轮（或当前这一步）的起点。岛上「已跑」只按这个算，不要拿会话创建时间。
    pub started_ms: i64,
    /// 本轮已经跑了多久（毫秒）。收场之后仍然有用：岛上会说「本轮 1 分 51 秒」。
    /// 算不出来给 0。
    pub turn_ms: i64,
    pub updated_ms: i64,
    pub output_tokens: u64,
    /// token/秒，拿不到 0.0。
    pub rate: f32,
    /// 对应日志文件（「在资源管理器里显示」用）。
    pub log: Option<PathBuf>,
    /// T02 新增：轮次、上报来源、动作、计量样本。上面的展示字段才是兼容面，
    /// 这里只做补充；老调用方按字段名读写，不受影响。
    pub meta: crate::task_meta::TaskMeta,
}

#[derive(Clone, Debug)]
pub struct Roots {
    pub dsh: PathBuf,
    pub codex: PathBuf,
    pub claude: PathBuf,
}

impl Roots {
    /// 真实路径：`%USERPROFILE%\.dsh`、`%USERPROFILE%\.codex`、`%USERPROFILE%\.claude`。
    /// Codex 官方支持 `CODEX_HOME` 自定义数据根，设了就用它，别去翻默认目录。
    pub fn real() -> Self {
        let home = home_dir();
        Self {
            dsh: home.join(".dsh"),
            codex: codex_home(&home),
            claude: home.join(".claude"),
        }
    }
}

/// Codex 数据根：`CODEX_HOME` 优先，否则 `<用户目录>\.codex`。
pub fn codex_home(home: &Path) -> PathBuf {
    match std::env::var_os("CODEX_HOME") {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => home.join(".codex"),
    }
}

impl Default for Roots {
    fn default() -> Self {
        Self::real()
    }
}

pub struct ScanConfig {
    /// 按 `Source::index()` 取；关掉的源连目录都不读。
    pub sources: [bool; 3],
    /// 只保留最近 N 分钟内有活动的会话。
    pub keep_minutes: u32,
    /// 「现在」由调用方给，方便测试。
    pub now_ms: i64,
}

/// 纯函数、无副作用、可在测试里指向临时目录。
/// 不带跨拍缓存：每次都从头读一遍，只有测试和一次性诊断走这条路。
pub fn scan(roots: &Roots, cfg: &ScanConfig) -> Vec<TaskItem> {
    scan_inner(roots, cfg, None, None)
}

/// 带增量缓存 + 只读索引的扫描（`Watcher` 用这个）：
/// 文件只读新增字节，索引能读就拿来补父子关系和轮次 id。
pub fn scan_with_cache(
    roots: &Roots,
    cfg: &ScanConfig,
    cache: &mut ScanCache,
    index: Option<&task_index::IndexSnapshot>,
) -> Vec<TaskItem> {
    scan_inner(roots, cfg, Some(cache), index)
}

fn scan_inner(
    roots: &Roots,
    cfg: &ScanConfig,
    mut cache: Option<&mut ScanCache>,
    index: Option<&task_index::IndexSnapshot>,
) -> Vec<TaskItem> {
    let cutoff = cfg.now_ms.saturating_sub(cfg.keep_minutes as i64 * 60_000);
    let mut items: Vec<TaskItem> = Vec::new();
    if cfg.sources[Source::Dsh.index()] {
        items.extend(scan_dsh(roots, cutoff, cfg.now_ms));
    }
    if cfg.sources[Source::Codex.index()] {
        items.extend(scan_codex(roots, cutoff, cfg.now_ms, cache.as_deref_mut()));
    }
    if cfg.sources[Source::Claude.index()] {
        items.extend(scan_claude(roots, cutoff, cfg.now_ms, cache.as_deref_mut()));
    }
    // 同一 id 只留一条（先到先得）。
    let mut seen = HashSet::new();
    items.retain(|it| seen.insert(it.id.clone()));
    // 索引只能补「日志里看不到的东西」，永远不能把在跑改成完成。
    if let Some(snapshot) = index {
        merge_index(&mut items, snapshot);
    }
    for it in &mut items {
        // 标题洗成空串（会话 id 之类）时退回目录名，总比留一片空白强。
        if it.title.trim().is_empty() {
            it.title = if it.project.trim().is_empty() {
                "未命名会话".to_string()
            } else {
                it.project.clone()
            };
        }
    }
    expire_speed(&mut items, cfg.now_ms);
    items.sort_by(|a, b| {
        stage_rank(a.stage)
            .cmp(&stage_rank(b.stage))
            .then(b.updated_ms.cmp(&a.updated_ms))
    });
    // 汇总、通知使用完整快照，分页仅在 UI 层进行。
    if let Some(cache) = cache.as_deref_mut() {
        prune_cache(cache, roots, cfg);
    }
    items
}

/// 缓存里只留还开着、而且最近真的被扫到的文件：源关掉之后不许靠旧缓存复活。
fn prune_cache(cache: &mut ScanCache, roots: &Roots, cfg: &ScanConfig) {
    let dsh_on = cfg.sources[Source::Dsh.index()];
    let codex_on = cfg.sources[Source::Codex.index()];
    let claude_on = cfg.sources[Source::Claude.index()];
    let now = cfg.now_ms;
    let dsh = roots.dsh.clone();
    let codex = roots.codex.clone();
    let claude = roots.claude.clone();
    cache.prune(|path, log| {
        if now.saturating_sub(log.last_seen_ms) > CACHE_IDLE_MS {
            return false;
        }
        if !codex_on && path.starts_with(&codex) {
            return false;
        }
        if !claude_on && path.starts_with(&claude) {
            return false;
        }
        if !dsh_on && path.starts_with(&dsh) {
            return false;
        }
        true
    });
}

/// 跨拍缓存的实际类型：每个文件存一份对应的解析状态。
pub type ScanCache = task_cache::FileCache<ScanAccum>;

/// 一个会话文件的解析状态。同一个缓存既装 Codex 的 rollout，也装 Claude 的 transcript，
/// 所以这里按来源分叉；首次见到某个文件时由扫描方决定建哪一种。
#[derive(Default)]
pub enum ScanAccum {
    /// 还没认领（刚建条目时的默认值）。
    #[default]
    None,
    Codex(Box<CodexAccum>),
    Claude(Box<ClaudeAccum>),
}

impl ScanAccum {
    fn codex_mut(&mut self) -> &mut CodexAccum {
        if !matches!(self, Self::Codex(_)) {
            *self = Self::Codex(Box::default());
        }
        match self {
            Self::Codex(accum) => accum,
            _ => unreachable!("上面刚建成 Codex"),
        }
    }

    fn claude_mut(&mut self) -> &mut ClaudeAccum {
        if !matches!(self, Self::Claude(_)) {
            *self = Self::Claude(Box::default());
        }
        match self {
            Self::Claude(accum) => accum,
            _ => unreachable!("上面刚建成 Claude"),
        }
    }
}

/// 速度样本：最近几次的平均值，涨落不要直接糊到岛上。
fn push_speed(samples: &mut Vec<f32>, value: f32) {
    if !value.is_finite() || value < 0.0 {
        return;
    }
    samples.push(value);
    while samples.len() > SPEED_SAMPLES {
        samples.remove(0);
    }
}

fn mean_speed(samples: &[f32]) -> f32 {
    let live: Vec<f32> = samples
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .collect();
    if live.is_empty() {
        return 0.0;
    }
    live.iter().sum::<f32>() / live.len() as f32
}

/// 速度过期：超过 `SPEED_TTL_MS` 没有新样本（会话不再活动），就不再显示上一次的残值。
pub fn expire_speed(items: &mut [TaskItem], now_ms: i64) {
    for item in items.iter_mut() {
        if now_ms.saturating_sub(item.updated_ms) <= SPEED_TTL_MS {
            continue;
        }
        item.rate = 0.0;
        item.meta.speed_samples.clear();
    }
}

/// 用只读索引补齐日志里看不到的东西：父子关系、来源（originator）、缺失的轮次 id、空标题。
///
/// 只做「补空」，绝不用索引把日志里还在跑的轮次改成完成——方案要求数据库缺行 / 锁消失
/// / 目录被清掉都不能产生成功。
pub fn merge_index(items: &mut [TaskItem], index: &task_index::IndexSnapshot) {
    for item in items.iter_mut() {
        if item.source != Source::Codex {
            continue;
        }
        let Some(thread_id) = item.id.split_once(':').map(|(_, id)| id.to_string()) else {
            continue;
        };
        if item.parent.is_none() {
            if let Some(parent) = index.parent(&thread_id) {
                if parent != thread_id {
                    item.parent = Some(parent.to_string());
                }
            }
        }
        if item.meta.originator.is_empty() {
            let originator = index.originator(&thread_id);
            if !originator.is_empty() {
                item.meta.originator = originator.to_string();
            }
        }
        if item.meta.turn_id.is_empty() {
            if let Some(turn) = index.open_turn(&thread_id) {
                item.meta.turn_id = turn.turn_id.clone();
            }
        }
        if item.title.trim().is_empty() {
            let title = index.title(&thread_id);
            if !title.trim().is_empty() {
                let clean = clean_title(title);
                if !clean.is_empty() {
                    item.title = clean;
                }
            }
        }
    }
}

/// 一拍之内「刚完成」的任务：两次快照之间从在跑到收场，或者上一拍压根没看见就已经收场。
/// 首轮启动只建快照，不补弹历史；停止（Cancelled）和待确认（Stale）都不算完成。
pub fn new_finish_events(
    prev: &[TaskItem],
    next: &[TaskItem],
    since_ms: i64,
    has_snapshot: bool,
) -> Vec<TaskItem> {
    if !has_snapshot {
        return Vec::new();
    }
    let mut out = Vec::new();
    for item in next {
        if !item.stage.terminal() {
            continue;
        }
        let before = prev.iter().find(|old| old.id == item.id);
        let just_ended = before.map(|old| old.stage.alive()).unwrap_or(false);
        let never_seen = before.is_none() && item.updated_ms >= since_ms;
        if !just_ended && !never_seen {
            continue;
        }
        // 同一轮已经报过一次就别再报（同一轮的新活动会推进 updated_ms）。
        if before
            .map(|old| old.stage.terminal() && old.meta.turn_id == item.meta.turn_id)
            .unwrap_or(false)
        {
            continue;
        }
        out.push(item.clone());
    }
    out
}

/// 会话文件还热、可那一轮早就没人看了：再算「在跑」会一直显示「已跑 149 小时」。
/// 这里只是不把它当成活着——而且只降到「状态待确认」，**绝不**改成「已完成」，
/// 因为没有可信结束事件时不许发成功通知（方案第 3.2 节）。
/// 放在扫描之后单独做，纯解析函数 `scan` 就仍然是对时间点无偏的。
pub fn demote_stale(items: &mut [TaskItem], now_ms: i64) {
    for it in items.iter_mut() {
        if it.stage.alive() && now_ms.saturating_sub(it.updated_ms) > STALE_MS {
            it.stage = Stage::Stale;
            // 停在那儿的会话不该还挂着速度残值。
            it.rate = 0.0;
            it.meta.speed_samples.clear();
        }
    }
}

/// 全局总速度：岛上收起时显示的是这个，不是某一个会话的数字，避免数字一直跳。
/// 只算还在 `alive()` 的条目（含 DSH 子会话）：收场会话留下的是最后一次采样的残值，
/// 算进去总速度就永远停在一个非零值上、再也降不下来。
pub fn total_rate(items: &[TaskItem]) -> f32 {
    items
        .iter()
        .filter(|it| it.stage.alive())
        .map(|it| it.rate)
        .sum()
}

/// 总速度的平滑：直接把每次扫描的合计贴到岛上，数字会随「这一步在出字还是在
/// 跑工具」在两三个会话之间来回跳，看着像坏了。按时间常数慢慢靠近目标值，
/// 会话换气（这一步没出字）时只往下掉一点，不会瞬间归零。
pub fn smooth_rate(prev: f32, target: f32, dt_ms: i64) -> f32 {
    if !prev.is_finite() || prev < 0.0 {
        return target.max(0.0);
    }
    let target = target.max(0.0);
    let dt = (dt_ms as f32 / 1000.0).clamp(0.0, 10.0);
    if dt <= 0.0 {
        return prev;
    }
    // 涨得快、落得慢：新会话一开始出字就立刻跟上去（1.5 秒），
    // 而「这一步在跑工具、暂时没出字」的空档按 6 秒慢慢衰减，不会被当成 0。
    let tau = if target > prev { 1.5 } else { 6.0 };
    let alpha = 1.0 - (-dt / tau).exp();
    let next = prev + (target - prev) * alpha;
    if target <= 0.0 && next < 1.0 {
        0.0
    } else {
        next
    }
}

/// 父行要显示的合计速度：自己（还活着的话）加上它所有子 agent 会话。
/// 子行只显示自己的 `rate`，别用这个 —— 否则父和子会把同一个数字显示两遍。
/// `parent_id` 给 `TaskItem.parent` 里那个裸会话 id，给完整的 `dsh:<uuid>` 也认；
/// 非 DSH 来源没有父子关系，等价于自己那条的 rate。
pub fn rate_with_children(items: &[TaskItem], parent_id: &str) -> f32 {
    let bare = parent_id
        .split_once(':')
        .map(|(_, rest)| rest)
        .unwrap_or(parent_id);
    let source = parent_id.split_once(':').map(|(source, _)| source);
    let own = items
        .iter()
        .find(|it| {
            it.id == parent_id
                || source.is_none() && it.id.split_once(':').map(|(_, rest)| rest) == Some(bare)
        })
        .filter(|it| it.stage.alive())
        .map(|it| it.rate)
        .unwrap_or(0.0);
    // 子会话收场了也不再算它的速度：那个数是最后一次采样的残值，挂了会一直占着。
    let children: f32 = items
        .iter()
        .filter(|it| {
            it.parent.as_deref() == Some(bare)
                && source.is_none_or(|s| s == it.source.key())
                && it.stage.alive()
        })
        .map(|it| it.rate)
        .sum();
    own + children
}

/// 在后台线程定期扫描，结果通过通道回传，UI 线程永不阻塞。
pub struct Watcher {
    has_snapshot: bool,
    items: Vec<TaskItem>,
    /// `inject` 塞过条目就锁住，别再让后台扫描覆盖（预览/测试用）。
    manual: bool,
    clock: PollClock,
    rx: Option<Receiver<Vec<TaskItem>>>,
    roots: Roots,
    /// 跨拍增量缓存：后台线程用，UI 线程不碰（`tick` 里只在后台线程加锁）。
    cache: Arc<Mutex<ScanCache>>,
    /// 只读索引状态：能读就用，读不到隔一会儿再试。
    index: Arc<Mutex<IndexSlot>>,
    /// 一拍之内就收场的任务，由 `take_finished` 一次取走（额外提醒用）。
    finished: Vec<TaskItem>,
    /// 上一拍收到结果的时刻（毫秒），用来判断「这一拍里完成的」。
    last_tick_ms: i64,
    sources: [bool; 3],
}

/// 索引槽：上次探测的结果 + 下次什么时候再试。
struct IndexSlot {
    snapshot: Option<task_index::IndexSnapshot>,
    state: task_index::IndexState,
    note: String,
    next_probe_ms: i64,
}

impl IndexSlot {
    fn new() -> Self {
        Self {
            snapshot: None,
            state: task_index::IndexState::Missing,
            note: "还没探测".to_string(),
            next_probe_ms: 0,
        }
    }
}

impl Watcher {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            manual: false,
            has_snapshot: false,
            clock: PollClock::default(),
            rx: None,
            roots: Roots::real(),
            cache: Arc::new(Mutex::new(ScanCache::new())),
            index: Arc::new(Mutex::new(IndexSlot::new())),
            finished: Vec::new(),
            last_tick_ms: 0,
            sources: [false; 3],
        }
    }

    pub(crate) fn has_snapshot(&self) -> bool {
        self.has_snapshot
    }

    pub fn items(&self) -> &[TaskItem] {
        &self.items
    }

    /// 一拍之内就收场的任务（上一拍还没见过、或者上一拍还在跑）：需要额外提醒时一次取走。
    /// 取走之后不会重复给；停止和待确认都不算完成。
    pub fn take_finished(&mut self) -> Vec<TaskItem> {
        std::mem::take(&mut self.finished)
    }

    /// 索引诊断：只给结构、原因和时刻，不含任何会话内容。
    pub fn index_note(&self) -> String {
        match self.index.lock() {
            Ok(slot) => format!("{}：{}", slot.state.label(), slot.note),
            Err(_) => "索引状态不可用".to_string(),
        }
    }

    /// 直接把条目塞进来：渲染预览和测试用，正式路径一律走 `tick`。
    pub fn inject(&mut self, items: Vec<TaskItem>) {
        self.items = items;
        self.has_snapshot = true;
        self.manual = true;
    }

    /// 每次先收上一次的结果；没有在跑的扫描且到点了就起一个后台线程。
    pub fn tick(&mut self, _now: Instant, cfg: ScanConfig) {
        if self.manual {
            return;
        }
        if self.sources != cfg.sources {
            self.sources = cfg.sources;
            self.rx = None;
            self.items.retain(|it| cfg.sources[it.source.index()]);
            self.finished.retain(|it| cfg.sources[it.source.index()]);
            self.cache = Arc::new(Mutex::new(ScanCache::new()));
            self.index = Arc::new(Mutex::new(IndexSlot::new()));
            self.clock = PollClock::default();
            self.has_snapshot = false;
        }
        if !cfg.sources.contains(&true) {
            return;
        }
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok(mut items) => {
                    demote_stale(&mut items, cfg.now_ms);
                    let finished = new_finish_events(
                        &self.items,
                        &items,
                        self.last_tick_ms,
                        self.has_snapshot,
                    );
                    for item in finished {
                        push_finished(&mut self.finished, item);
                    }
                    self.items = items;
                    self.has_snapshot = true;
                    self.last_tick_ms = cfg.now_ms;
                    self.rx = None;
                }
                Err(TryRecvError::Empty) => {}
                // 线程死了（或 send 失败）：保留上一次结果，等下一拍重新起线程。
                Err(TryRecvError::Disconnected) => self.rx = None,
            }
        }
        if self.rx.is_some() || !self.clock.ready(POLL_INTERVAL) {
            return;
        }
        self.clock = PollClock::now();
        let (tx, rx) = mpsc::channel();
        let roots = self.roots.clone();
        let cache = Arc::clone(&self.cache);
        let index = Arc::clone(&self.index);
        let spawned = std::thread::Builder::new()
            .name("daozai-tasks".to_string())
            .spawn(move || {
                // 扫描内部不 unwrap、不索引越界；锁中毒也照样读，别让一次意外把结果弄丢。
                let items = scan_background(&roots, &cfg, &cache, &index);
                let _ = tx.send(items);
            });
        if spawned.is_ok() {
            self.rx = Some(rx);
        }
    }
}

/// 后台线程里跑的一次扫描：读日志 → 按需探索引 → 合并 → 回传。
fn scan_background(
    roots: &Roots,
    cfg: &ScanConfig,
    cache: &Arc<Mutex<ScanCache>>,
    index: &Arc<Mutex<IndexSlot>>,
) -> Vec<TaskItem> {
    let mut items = {
        let mut guard = match cache.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        // 缓存只在后台线程里用，所以这里持锁做完整轮扫描（单飞，不与其他扫描并发）。
        scan_inner(roots, cfg, Some(&mut *guard), None)
    };

    // 索引只查「日志里确实存在的会话」：没有活跃会话就不碰数据库。
    let want: HashSet<String> = items
        .iter()
        .filter(|item| item.source == Source::Codex)
        .filter_map(|item| item.id.split_once(':').map(|(_, id)| id.to_string()))
        .collect();
    let snapshot = {
        let mut slot = match index.lock() {
            Ok(slot) => slot,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !want.is_empty() && cfg.now_ms >= slot.next_probe_ms {
            let probe = task_index::probe(&roots.codex, &want, cfg.now_ms);
            slot.state = probe.state;
            slot.note = probe.reason.clone();
            slot.next_probe_ms = cfg.now_ms.saturating_add(index_backoff(probe.state));
            slot.snapshot = if probe.usable() {
                Some(probe.snapshot)
            } else {
                None
            };
        }
        slot.snapshot.clone()
    };
    if let Some(snapshot) = snapshot.as_ref() {
        merge_index(&mut items, snapshot);
    }
    items
}

fn index_backoff(state: task_index::IndexState) -> i64 {
    match state {
        task_index::IndexState::Ready => INDEX_OK_MS,
        task_index::IndexState::Busy => INDEX_BUSY_MS,
        _ => INDEX_OFF_MS,
    }
}

fn push_finished(queue: &mut Vec<TaskItem>, item: TaskItem) {
    while queue.len() >= FINISHED_MAX {
        queue.remove(0);
    }
    queue.push(item);
}

impl Default for Watcher {
    fn default() -> Self {
        Self::new()
    }
}

fn stage_rank(stage: Stage) -> u8 {
    if stage.needs_user() {
        0
    } else if stage.alive() {
        1
    } else {
        2
    }
}

/* ---------- 通用小工具 ---------- */

/// 标题：连续空白/换行压成单个空格，去掉提问常见的 markdown 前缀，最多 `TITLE_CHARS` 字符。
/// 会话里能拿来当标题的往往是一整段提问，直接摊在岛上会挤满两行，所以这里先洗一遍。
fn clean_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(4 * TITLE_CHARS));
    let mut pending_space = false;
    let mut count = 0usize;
    for ch in raw.chars() {
        if ch == '\n' || ch == '\r' {
            // 只取第一段有内容的行：后面的换行段落通常已经是提问正文了。
            if !out.is_empty() {
                break;
            }
            continue;
        }
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        // 行首的引用/列表/标题装饰对标题没有意义。
        if out.is_empty() && matches!(ch, '#' | '>' | '-' | '*' | '·' | '`') {
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
            count += 1;
        }
        if count >= TITLE_CHARS {
            break;
        }
        out.push(ch);
        count += 1;
    }
    let out = out.trim_end().to_string();
    // 第一句就是一个链接时（「https://github.com/… 看下这个」），链接本身当标题没有信息量。
    let out = if out.starts_with("http://") || out.starts_with("https://") {
        let rest: Vec<&str> = out.split_whitespace().skip(1).collect();
        if rest.is_empty() {
            return String::new();
        }
        rest.join(" ")
    } else {
        out
    };
    // 会话 id 当标题是最没用的一种：交给调用方退回项目名。
    if is_session_id_title(&out) {
        return String::new();
    }
    out
}

/// `session-6d4a6714-fd2f-4db1-95f1-079a40fc…` 这种是缓存文件名漏进来的，不是标题。
fn is_session_id_title(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("session-") else {
        return false;
    };
    let hex = rest.chars().filter(|c| *c != '-').count();
    rest.chars().all(|c| c.is_ascii_hexdigit() || c == '-') && hex >= 16
}

/// Claude Code 会往 transcript 里塞「伪 user 行」：斜杠命令、IDE 打开文件提示、
/// 本地命令回执（实测首条 user 常常就是这些）。它们不是用户提问，既不能当标题，
/// 也不该算「用户刚发话还没答」。
fn is_meta_user_line(text: &str) -> bool {
    const META: [&str; 8] = [
        "<command-name>",
        "<command-message>",
        "<command-args>",
        "<local-command",
        "<ide_",
        "<system-reminder",
        "<bash-",
        "<user-prompt-submit",
    ];
    let head = text.trim_start().to_ascii_lowercase();
    if head.starts_with('[') && text.trim_end().ends_with(']') {
        // `[Request interrupted by user for tool use]` 这类是 CLI 写进去的状态行。
        return true;
    }
    META.iter().any(|tag| head.starts_with(tag))
}

/// 客户端会把「注入的环境说明 / 项目规则 / 派活前言」当成一条 user 消息写进会话日志，
/// 它们不是真人提问，绝不能拿去当标题（方案：排除项目规则等注入内容）。
fn is_injected_prompt(text: &str) -> bool {
    // 整段以这些开头的一律是注入的说明。
    const PREFIX: [&str; 7] = [
        "you are working inside orca",
        "you are a helpful assistant",
        "you are an ai assistant",
        "you are codex",
        "you are claude",
        "you are deepseek",
        "you are the daozai",
    ];
    // 出现在开头一小段里的标签 / 文件名，也是注入内容。
    const INLINE: [&str; 7] = [
        "<user_instructions",
        "<environment_context",
        "<system-reminder",
        "<permissions instructions",
        "# agents.md instructions",
        "instructions from:",
        "<worker_instructions",
    ];
    let lower = text.trim_start().to_ascii_lowercase();
    let head: String = lower.chars().take(240).collect();
    if PREFIX.iter().any(|marker| head.starts_with(*marker)) {
        return true;
    }
    if INLINE.iter().any(|marker| head.contains(*marker)) {
        return true;
    }
    // Orca 的派活前言：会话 id + 任务块分隔线同时出现才判，别误伤正常提问。
    let orca = head.contains("orca_session_id") || head.contains("orca orchestration");
    orca && (head.contains("=== task ===")
        || head.contains("worker_done")
        || head.contains("coordinator"))
}

/// `D:\proj\demo` → `demo`；拿不到给空串。
fn last_segment(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

fn home_dir() -> PathBuf {
    for key in ["USERPROFILE", "HOME"] {
        if let Some(v) = std::env::var_os(key) {
            if !v.is_empty() {
                return PathBuf::from(v);
            }
        }
    }
    // Windows 上 USERPROFILE 正常都在，兜底拼 HOMEDRIVE + HOMEPATH。
    if let (Some(drive), Some(rest)) = (std::env::var_os("HOMEDRIVE"), std::env::var_os("HOMEPATH"))
    {
        let mut path = PathBuf::from(drive);
        path.push(rest);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    PathBuf::new()
}

/// 文件最后修改时间（UTC 毫秒）。
fn file_mtime_ms(path: &Path) -> Option<i64> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    match modified.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).ok(),
        Err(_) => None,
    }
}

/// RFC3339 → UTC 毫秒。
fn rfc3339_ms(text: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

/// unix 秒（整数或小数）→ 毫秒。
fn secs_to_ms(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        return Some(n.saturating_mul(1000));
    }
    value
        .as_f64()
        .filter(|f| f.is_finite())
        .map(|f| (f * 1000.0) as i64)
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 形如 `3f2a1b4c-5d6e-7f80-9a1b-2c3d4e5f6071` 的 uuid 串？
fn is_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(i, b)| match i {
        8 | 13 | 18 | 23 => *b == b'-',
        _ => b.is_ascii_hexdigit(),
    })
}

/// 文件名 stem 尾部的 uuid（`rollout-2026-11-20T21-42-28-<uuid>`）。
fn trailing_uuid(stem: &str) -> Option<String> {
    if stem.len() < 36 {
        return None;
    }
    let tail = stem.get(stem.len() - 36..)?;
    is_uuid(tail).then(|| tail.to_string())
}

/// 读文件尾部 `TAIL_BYTES` 字节；起点在文件中间时丢掉第一行残行。
fn read_tail(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return None;
    }
    let mut buf = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut buf).ok()?;
    // 中途截断可能切在多字节字符里，lossy 会把残片换成替换符，那一行本来也要丢。
    let text = String::from_utf8_lossy(&buf).into_owned();
    if start == 0 {
        return Some(text);
    }
    let cut = text.find('\n')?;
    text.get(cut + 1..).map(str::to_string)
}

/// 读「头部 + 尾部」：头部有 `session_meta`/`turn_context`/首条提问，尾部有当前状态。
/// 8 MiB 以内的会话整份读（E04 实测：原先头 128 KiB + 尾 256 KiB 会丢中间的轮次事件）；
/// 再大的才只取两头，中间那段认输，靠 `Watcher` 的增量缓存往后补齐。
fn read_window(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len <= task_cache::FULL_READ_BYTES {
        let mut buf = Vec::with_capacity(len as usize);
        file.read_to_end(&mut buf).ok()?;
        return Some(String::from_utf8_lossy(&buf).into_owned());
    }
    let mut head = vec![0u8; HEAD_BYTES as usize];
    file.read_exact(&mut head).ok()?;
    let head = String::from_utf8_lossy(&head).into_owned();
    let Some(cut) = head.rfind('\n') else {
        return read_tail(path);
    };
    let tail = read_tail(path)?;
    Some(format!("{}\n{}", &head[..cut], tail))
}

/* ---------- DSH ---------- */

/// DSH 的 `record.rows[key]` 形如 `{"ver":N,"seq":N,"val":<真实值>}`，这里取 `val`。
fn dsh_row<'a>(rows: &'a Value, key: &str) -> Option<&'a Value> {
    rows.get(key)?.get("val")
}

/// 读一个 DSH 会话缓存文件，返回整份 JSON；坏文件 / 超大文件给 `None`。
/// 父子关系（`subagentCatalog`）和会话字段在同一份 JSON 里，所以一个文件只读一次。
fn dsh_load(path: &Path) -> Option<Value> {
    let raw = fs::read(path).ok()?;
    if raw.len() > 8 * 1024 * 1024 {
        return None;
    }
    serde_json::from_slice(&raw).ok()
}

/// 父会话在 `subagentCatalog` 里登记着它派出去的子 agent 会话 id。
/// 子会话缓存的文件名是裸 uuid（没有 `session-` 前缀），光看文件名认不出爹，
/// 只能从父会话这边反查。结构实测为 `rows.subagentCatalog.val.head.values[].childId`。
fn dsh_child_ids(root: &Value) -> Vec<String> {
    let Some(catalog) = root
        .get("record")
        .and_then(|r| r.get("rows"))
        .and_then(|rows| dsh_row(rows, "subagentCatalog"))
    else {
        return Vec::new();
    };
    // head 是个分页头（`{values:[…]}`）；日后结构变成直接给数组时也能读。
    let values = catalog
        .get("head")
        .and_then(|head| head.get("values"))
        .or_else(|| catalog.get("values"))
        .and_then(Value::as_array);
    let mut out = Vec::new();
    for entry in values.into_iter().flatten() {
        if let Some(id) = non_empty(entry.get("childId").and_then(Value::as_str)) {
            out.push(id);
        }
    }
    out
}

fn scan_dsh(roots: &Roots, cutoff_ms: i64, now_ms: i64) -> Vec<TaskItem> {
    let dir = roots
        .dsh
        .join("storages")
        .join("session_projcache")
        .join("sessions");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    // 子会话 id → 父会话 id。一条会话要先读到**父**那一行才知道自己是谁的孩子，
    // 所以这轮先全部扫出来，最后一并回填 `parent`。
    let mut child_parent: HashMap<String, String> = HashMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.to_ascii_lowercase().ends_with(".json") {
            continue;
        }
        if !entry.file_type().map(|k| k.is_file()).unwrap_or(false) {
            continue;
        }
        let path = entry.path();
        // 先按 mtime 过滤：本机 340+ 个缓存文件里通常只有个位数是热的。
        let Some(mtime) = file_mtime_ms(&path) else {
            continue;
        };
        if mtime < cutoff_ms {
            continue;
        }
        let stem = Path::new(&name)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        // 文件名规则只决定会话 id，不决定留不留：子 agent 会话就是裸 `<uuid>.json`，
        // `strip_prefix` 落空时 stem 自己就是 id，所以子会话不会被这里漏掉。
        let session_id = stem.strip_prefix("session-").unwrap_or(&stem).to_string();
        if session_id.is_empty() {
            continue;
        }
        let Some(root) = dsh_load(&path) else {
            continue;
        };
        for child in dsh_child_ids(&root) {
            // 同一个子会话可能被多个父登记过（转交 / 续聊），只认最先登记的那个父，别来回覆盖。
            child_parent
                .entry(child)
                .or_insert_with(|| session_id.clone());
        }
        if let Some(item) = parse_dsh(&roots.dsh, &path, &session_id, mtime, now_ms, &root) {
            out.push(item);
        }
    }
    if !child_parent.is_empty() {
        for item in &mut out {
            if item.source != Source::Dsh {
                continue;
            }
            let Some(session_id) = item.id.split_once(':').map(|(_, rest)| rest) else {
                continue;
            };
            if let Some(parent) = child_parent.get(session_id) {
                // 自己登记自己（同一个 id 既是父又是子）是坏数据，别当真。
                if parent != session_id {
                    item.parent = Some(parent.clone());
                }
            }
        }
    }
    out
}

fn parse_dsh(
    _dsh: &Path,
    path: &Path,
    session_id: &str,
    mtime: i64,
    now_ms: i64,
    root: &Value,
) -> Option<TaskItem> {
    let record = root.get("record")?;
    let rows = record.get("rows")?;
    let identity = record.get("identity").unwrap_or(&Value::Null);

    let title_row = dsh_row(rows, "title").and_then(Value::as_str);
    // 注：DSH 的 title 行只存一句被截断的预览（十来个字），首个提问的全文在 titleInput 里。
    let title_input = dsh_row(rows, "titleInput")
        .and_then(|v| v.get("first"))
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str);
    // `title` 行本身也可能就是一句长提问、一个链接，或者客户端把注入的说明当成了首条消息，
    // 所以两处都要过 `clean_title` + 注入过滤；洗完是空的就交给调用方退回项目名。
    let title = non_empty(title_row)
        .map(|t| clean_title(&t))
        .filter(|t| !t.is_empty() && !is_injected_prompt(t))
        .or_else(|| {
            non_empty(title_input)
                .map(|t| clean_title(&t))
                .filter(|t| !t.is_empty() && !is_injected_prompt(t))
        })
        .unwrap_or_default();

    let metadata = dsh_row(rows, "sessionListMetadata");
    let blank = metadata
        .and_then(|v| v.get("blank"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let time_context = dsh_row(rows, "timeContext");
    let last_msg = time_context
        .and_then(|v| v.get("lastMessageTime"))
        .and_then(Value::as_i64);
    let created = identity.get("createdAt").and_then(Value::as_i64);
    let cwd = dsh_row(rows, "workingDirectory")
        .and_then(Value::as_str)
        .or_else(|| identity.get("cwd").and_then(Value::as_str))
        .unwrap_or("");
    let project = last_segment(cwd);

    // 从来没有过消息的空壳会话（只写了默认行）不占列表。
    if blank || (title.is_empty() && last_msg.is_none()) {
        return None;
    }

    let boundary = dsh_row(rows, "turnBoundary");
    let kind = boundary
        .and_then(|v| v.get("lastStepBoundary"))
        .and_then(|v| v.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let open_turn = boundary
        .and_then(|v| v.get("openTurnStartSeq"))
        .map(|v| !v.is_null())
        .unwrap_or(false);
    let turn_open = dsh_row(rows, "approvalState")
        .and_then(|v| v.get("turnOpen"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let question_active = dsh_row(rows, "userQuestions")
        .and_then(|v| v.get("questions"))
        .and_then(|v| v.get("active"))
        .and_then(Value::as_array)
        .map(|a| !a.is_empty())
        .unwrap_or(false);

    let updated_ms = last_msg.map(|t| t.max(mtime)).unwrap_or(mtime);
    // 会话可能开了好几天，「已跑」必须按**本轮**算：DSH 自己的「深度求索中，用时 X」是从这一轮
    // 的提问时间算起的，那个时间在 sessionListMetadata.lastPromptAt 里。
    // 别用 lastTurnInjectionTime / openStep.startTime 当起点：那两个是**每一步**都会刷新的
    // 事件时间，拿它们计时会把跑了半小时的一轮说成刚跑十分钟。
    let turn_start = metadata
        .and_then(|v| v.get("lastPromptAt"))
        .and_then(Value::as_i64)
        .or_else(|| {
            time_context
                .and_then(|v| v.get("lastTurnInjectionTime"))
                .and_then(Value::as_i64)
        })
        .or_else(|| {
            dsh_row(rows, "sessionStats")
                .and_then(|v| v.get("openStep"))
                .and_then(|v| v.get("startTime"))
                .and_then(Value::as_i64)
        })
        .or_else(|| {
            time_context
                .and_then(|v| v.get("lastInjectionTime"))
                .and_then(Value::as_i64)
        })
        .or(created);
    let started_ms = turn_start.unwrap_or(mtime);
    // 本轮还没关就用「现在」当终点，关了就用到最后一条消息的时间。
    let turn_end = if open_turn { now_ms } else { updated_ms };
    let turn_ms = turn_end.saturating_sub(started_ms).max(0);

    // 推断（真实数据里没采到样本）：openStep.pendingCalls 里出现"等审批"字样的条目 ⇒ 在等你确认。
    let awaiting_approval = dsh_row(rows, "sessionStats")
        .and_then(|v| v.get("openStep"))
        .and_then(|v| v.get("pendingCalls"))
        .and_then(Value::as_object)
        .map(|calls| {
            calls
                .values()
                .any(|c| value_mentions(c, &["approval", "approve", "await", "pending"]))
        })
        .unwrap_or(false);

    // 阶段只认「这一轮开了没有」这一个硬信号：`openTurnStartSeq` 有值就是这一轮还没结束。
    // 之前拿 lastStepBoundary.kind 推，步骤收尾但轮次还开着时会被说成「调用工具 · 已跑 52 分」，
    // 实际那一轮早就跑完了。
    let stage = if question_active {
        Stage::WaitingInput
    } else if awaiting_approval {
        Stage::WaitingApproval
    } else if open_turn {
        // 刚有动静算在调工具，久没动静算在思考；两种情况都还在这一轮里。
        if now_ms.saturating_sub(updated_ms) <= FRESH_MS {
            Stage::Tool
        } else {
            Stage::Thinking
        }
    } else if turn_open {
        // 轮次已收尾但审批状态还开着：还在等下一轮。
        Stage::Thinking
    } else {
        Stage::Done
    };
    let _ = kind;

    let progress_items = dsh_row(rows, "todos")
        .and_then(Value::as_array)
        .and_then(|list| todo_counts(list));
    let progress = progress_items.map(|(done, total)| done as f32 / total as f32);

    let model = dsh_row(rows, "modelSelection")
        .and_then(|v| v.get("lastUsed"))
        .and_then(|v| v.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let stats = dsh_row(rows, "sessionStats");
    let output_tokens = dsh_row(rows, "tokenUsage")
        .and_then(|v| v.get("totals"))
        .and_then(|v| v.get("outputTokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let rate = {
        let decode_ms = stats
            .and_then(|v| v.get("decodeMs"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let decode_tokens = stats
            .and_then(|v| v.get("decodeTokens"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if decode_ms <= 0.0 {
            0.0
        } else {
            let rate = decode_tokens as f32 / (decode_ms as f32 / 1000.0);
            if rate.is_finite() && rate >= 0.0 {
                rate
            } else {
                0.0
            }
        }
    };

    let log = path.to_path_buf();
    // 轮次 id：DSH 的 turnBoundary 只给「第几轮」（lastTurn），拿它当轮次身份。
    let turn_id = boundary
        .and_then(|v| v.get("lastTurn"))
        .map(|v| match v {
            Value::String(s) => s.trim().to_string(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    // 计量：tokenUsage 区分「缓存读」与「未缓存输入」，contextPressure 给窗口大小。
    let cached_input = dsh_row(rows, "tokenUsage")
        .and_then(|v| v.get("totals"))
        .and_then(|v| v.get("cacheReadTokens"))
        .and_then(Value::as_u64);
    let input_tokens = dsh_row(rows, "tokenUsage")
        .and_then(|v| v.get("totals"))
        .and_then(|v| v.get("uncachedInputTokens"))
        .and_then(Value::as_u64);
    let context_window = dsh_row(rows, "contextPressure")
        .and_then(|v| v.get("contextWindow"))
        .and_then(Value::as_u64);
    Some(TaskItem {
        id: format!("{}:{}", Source::Dsh.key(), session_id),
        source: Source::Dsh,
        // 父子关系要等扫完所有会话才知道（子会话的父写在父那一行里），先留空。
        parent: None,
        title: clean_title(&title),
        project,
        model,
        stage,
        progress,
        progress_items,
        started_ms,
        turn_ms,
        updated_ms,
        output_tokens,
        rate,
        log: Some(log),
        meta: crate::task_meta::TaskMeta {
            turn_id,
            // DSH 的缓存行里没有 originator 字段，留给索引 / 上层补。
            originator: String::new(),
            progress_source: if progress_items.is_some() {
                task_event::PLAN_SOURCE.to_string()
            } else {
                String::new()
            },
            progress_at_ms: if progress_items.is_some() {
                updated_ms
            } else {
                0
            },
            // DSH 缓存里没有工具名，别硬编动作。
            action: String::new(),
            cached_input,
            input_tokens,
            context_window,
            speed_samples: if rate > 0.0 { vec![rate] } else { Vec::new() },
        },
    })
}

/// 递归查一个 JSON 片段里有没有出现指定关键词（大小写不敏感）。
fn value_mentions(value: &Value, needles: &[&str]) -> bool {
    match value {
        Value::String(s) => {
            let lower = s.to_ascii_lowercase();
            needles.iter().any(|n| lower.contains(n))
        }
        Value::Array(items) => items.iter().any(|v| value_mentions(v, needles)),
        Value::Object(map) => map.iter().any(|(k, v)| {
            let key = k.to_ascii_lowercase();
            needles.iter().any(|n| key.contains(n)) || value_mentions(v, needles)
        }),
        _ => false,
    }
}

/* ---------- Codex CLI ---------- */

fn scan_codex(
    roots: &Roots,
    cutoff_ms: i64,
    now_ms: i64,
    mut cache: Option<&mut ScanCache>,
) -> Vec<TaskItem> {
    let root = roots.codex.join("sessions");
    let files = cache
        .as_deref_mut()
        .and_then(|c| c.active_paths(&root, now_ms, now_ms.saturating_sub(cutoff_ms)))
        .unwrap_or_else(|| {
            let mut files = Vec::new();
            collect_rollouts(&root, 4, &mut files);
            files
        });
    let mut out = Vec::new();
    if cache.is_none() {
        // 一次性扫描（测试 / 诊断）：整份读，不跨拍。
        for path in files {
            let Some(mtime) = file_mtime_ms(&path) else {
                continue;
            };
            if mtime < cutoff_ms {
                continue;
            }
            if let Some(item) = parse_codex(&path, mtime, now_ms) {
                out.push(item);
            }
        }
        return out;
    }
    // 正式路径：只读新增字节，解析状态留在缓存里。
    for path in files {
        let Some(stat) = task_cache::stat_of(&path) else {
            continue;
        };
        if stat.mtime_ms < cutoff_ms {
            continue;
        }
        let Some(slot) = cache.as_deref_mut() else {
            break;
        };
        let changed = slot.read(&path, &stat, now_ms);
        let Some(state) = slot.state_mut(&path) else {
            continue;
        };
        let accum = state.codex_mut();
        if let Some(delta) = changed {
            for line in delta.text.lines() {
                accum.feed(line);
            }
        }
        if let Some(item) = accum.finish(&path, stat.mtime_ms, now_ms) {
            out.push(item);
        }
    }
    out
}

fn collect_rollouts(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            collect_rollouts(&entry.path(), depth - 1, out);
        } else if kind.is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("rollout-") && name.to_ascii_lowercase().ends_with(".jsonl") {
                out.push(entry.path());
            }
        }
    }
}

/// 待办清单的原始条数：`(已完成, 总数)`。空清单给 `None`——没条目就别瞎估。
/// 百分比由调用方自己算：岛上那个环要把多个会话的条数合起来，只留百分比就没法加权了。
fn todo_counts(list: &[Value]) -> Option<(u32, u32)> {
    if list.is_empty() {
        return None;
    }
    let done = list
        .iter()
        .filter(|step| step.get("status").and_then(Value::as_str) == Some("completed"))
        .count() as u32;
    Some((done, list.len() as u32))
}

/// 一条 Codex rollout 的增量解析状态。`task_cache` 按文件保存它，下一拍只喂新增行；
/// 已经确认的轮次、进度、速度样本不会因为「超出读取窗口」而消失（E04 的丢事件就此修掉）。
#[derive(Default)]
pub struct CodexAccum {
    book: task_event::TurnBook,
    /// 文件内顺序：同一毫秒的多条事件靠它判新旧。
    order: u64,
    session_id: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
    originator: String,
    output_tokens: u64,
    context_window: Option<u64>,
    cached_input: Option<u64>,
    input_tokens: Option<u64>,
    last_ts_ms: Option<i64>,
    /// 上一次 token_count 的（时刻, 累计输出），用来算瞬时速度。
    prev_usage: Option<(i64, u64)>,
    speed: Vec<f32>,
    /// 还没等到输出的 MCP 上报调用：call_id → （服务、百分比、发起时刻）。
    pending_reports: HashMap<String, (task_event::Upstream, u8, i64)>,
}

impl CodexAccum {
    /// 吃一行 JSONL。坏行、超长行、不认识的类型都只跳过，绝不 panic。
    fn feed(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() || line.len() > LINE_MAX_BYTES {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        self.order = self.order.saturating_add(1);
        let order = self.order;
        let ts = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(rfc3339_ms);
        if ts.is_some() {
            self.last_ts_ms = ts;
        }
        let at = ts.unwrap_or_else(|| self.last_ts_ms.unwrap_or(0));
        let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = value.get("payload").unwrap_or(&Value::Null);
        // 轮次归属统一从 payload 里取（实测 item_completed / task_started / task_complete 都在
        // payload 上带 turn_id）；没有就挂到当前轮。
        let turn_id = payload
            .get("turn_id")
            .and_then(Value::as_str)
            .or_else(|| {
                payload
                    .get("turn_attribution")
                    .and_then(|attr| attr.get("turn_id"))
                    .and_then(Value::as_str)
            })
            .or_else(|| value.get("turn_id").and_then(Value::as_str));
        match kind {
            "session_meta" => {
                if self.session_id.is_none() {
                    self.session_id = non_empty(payload.get("session_id").and_then(Value::as_str))
                        .or_else(|| non_empty(payload.get("id").and_then(Value::as_str)));
                }
                if self.cwd.is_none() {
                    self.cwd = non_empty(payload.get("cwd").and_then(Value::as_str));
                }
                if self.originator.is_empty() {
                    self.originator = non_empty(payload.get("originator").and_then(Value::as_str))
                        .unwrap_or_default();
                }
            }
            "turn_context" => {
                if self.model.is_none() {
                    self.model = non_empty(payload.get("model").and_then(Value::as_str));
                }
                if self.cwd.is_none() {
                    self.cwd = non_empty(payload.get("cwd").and_then(Value::as_str));
                }
            }
            "event_msg" => match payload.get("type").and_then(Value::as_str).unwrap_or("") {
                "task_started" => {
                    let started = payload.get("started_at").and_then(secs_to_ms).or(ts);
                    let window = payload.get("model_context_window").and_then(Value::as_u64);
                    if window.is_some() {
                        self.context_window = window;
                    }
                    if self.book.current_id() != turn_id || turn_id.is_none() {
                        self.pending_reports.clear();
                        self.prev_usage = None;
                        self.speed.clear();
                    }
                    self.book
                        .on_task_started(turn_id, started.unwrap_or(at), window);
                }
                "task_complete" => {
                    let done = payload
                        .get("completed_at")
                        .and_then(secs_to_ms)
                        .or(ts)
                        .unwrap_or(at);
                    self.book.on_task_complete(
                        turn_id,
                        done.max(at),
                        codex_error(payload).is_some(),
                    );
                }
                "turn_aborted" => {
                    // 用户主动停止 / 协议中断：终态，但绝不是成功。
                    let done = payload
                        .get("completed_at")
                        .and_then(secs_to_ms)
                        .or(ts)
                        .unwrap_or(at);
                    self.book.on_turn_aborted(turn_id, done.max(at));
                }
                "token_count" => {
                    let info = payload.get("info");
                    let total_usage = info.and_then(|i| i.get("total_token_usage"));
                    if let Some(total) = total_usage
                        .and_then(|t| t.get("output_tokens"))
                        .and_then(Value::as_u64)
                    {
                        self.output_tokens = total;
                    }
                    self.cached_input = total_usage
                        .and_then(|t| t.get("cached_input_tokens"))
                        .and_then(Value::as_u64)
                        .or(self.cached_input);
                    self.input_tokens = total_usage
                        .and_then(|t| t.get("input_tokens"))
                        .and_then(Value::as_u64)
                        .or(self.input_tokens);
                    self.context_window = info
                        .and_then(|i| i.get("model_context_window"))
                        .and_then(Value::as_u64)
                        .or(self.context_window);
                    self.book.set_tokens(
                        turn_id,
                        self.output_tokens,
                        self.cached_input,
                        self.input_tokens,
                        self.context_window,
                    );
                    if let Some(sample_at) = ts {
                        if let Some((prev_at, prev_total)) = self.prev_usage {
                            let dt = (sample_at - prev_at) as f32 / 1000.0;
                            // 太密的样本是同一拍重复，太稀的是跨了长空档，都不算速度。
                            if (0.25..=120.0).contains(&dt) && self.output_tokens >= prev_total {
                                let delta = (self.output_tokens - prev_total) as f32;
                                push_speed(&mut self.speed, delta / dt);
                            }
                        }
                        self.prev_usage = Some((sample_at, self.output_tokens));
                    }
                }
                "item_completed" => {
                    let item = payload.get("item").unwrap_or(&Value::Null);
                    match item.get("type").and_then(Value::as_str).unwrap_or("") {
                        "UserMessage" => {
                            // 真人的提问才当标题；注入的环境说明、项目规则一律排除。
                            if let Some(text) = codex_item_text(item) {
                                if !is_injected_prompt(&text) {
                                    self.book.on_user_message(turn_id, &text, at);
                                }
                            }
                        }
                        "McpToolCall" => self.on_mcp_call(item, payload, turn_id, at, order),
                        "AgentMessage" => self.book.on_activity(turn_id, at, false, ""),
                        _ => {}
                    }
                }
                _ => {}
            },
            "response_item" => match payload.get("type").and_then(Value::as_str).unwrap_or("") {
                "message" => {
                    // developer / system 是注入的说明，不算本轮活动；assistant 才是模型在说话。
                    let role = payload.get("role").and_then(Value::as_str).unwrap_or("");
                    if role.eq_ignore_ascii_case("assistant") {
                        self.book.on_activity(turn_id, at, false, "");
                    }
                }
                "reasoning" => self.book.on_activity(turn_id, at, false, ""),
                "function_call" | "custom_tool_call" => {
                    let name = payload.get("name").and_then(Value::as_str).unwrap_or("");
                    let call_id = payload.get("call_id").and_then(Value::as_str).unwrap_or("");
                    if name == "update_plan" {
                        self.on_update_plan(payload, turn_id, at);
                    }
                    // 旧格式的 MCP 上报：这里只记下调用，回执在 function_call_output 里。
                    if name == "report_progress" || name.ends_with("__report_progress") {
                        if let (Some(upstream), Some(percent), false) = (
                            upstream_of(payload),
                            report_percent(payload),
                            call_id.is_empty(),
                        ) {
                            self.pending_reports
                                .insert(call_id.to_string(), (upstream, percent, at));
                        }
                    }
                    self.book.on_tool_start(turn_id, at, call_id, name);
                }
                "function_call_output" | "custom_tool_call_output" => {
                    let call_id = payload.get("call_id").and_then(Value::as_str).unwrap_or("");
                    self.book.on_tool_end(turn_id, at, call_id);
                    if let Some((upstream, percent, started_at)) =
                        self.pending_reports.remove(call_id)
                    {
                        let texts = task_event::result_texts(payload);
                        if task_event::receipt_accepted(upstream, &texts) {
                            let at_ms = if at > 0 { at } else { started_at };
                            self.book.on_report(task_event::ProgressReport {
                                upstream,
                                percent,
                                at_ms,
                                order,
                                turn_id: turn_id.unwrap_or("").to_string(),
                                call_id: Some(call_id.to_string()),
                            });
                        }
                    }
                }
                // 其余响应项（web_search_call / tool_search_call…）都按工具阶段算。
                _ => self.book.on_activity(turn_id, at, true, ""),
            },
            "token_usage_record" => {
                if let Some(total) = payload
                    .get("usage")
                    .and_then(|u| u.get("output_tokens"))
                    .and_then(Value::as_u64)
                {
                    self.output_tokens = self.output_tokens.max(total);
                }
            }
            _ => {}
        }
    }

    /// `update_plan` 是计划，不是进度上报：它只喂「计划完成比例」这一档。
    fn on_update_plan(&mut self, payload: &Value, turn_id: Option<&str>, at: i64) {
        let parsed = match payload.get("arguments") {
            Some(Value::String(raw)) => serde_json::from_str::<Value>(raw).ok(),
            Some(value) => Some(value.clone()),
            None => None,
        };
        let Some(parsed) = parsed else {
            return;
        };
        if let Some(plan) = parsed.get("plan").and_then(Value::as_array) {
            if let Some((done, total)) = todo_counts(plan) {
                self.book.on_plan(turn_id, done, total, at);
            }
        }
    }

    /// 新版 Codex 把 MCP 调用整条包在 `item_completed` 里：
    /// `{"type":"McpToolCall","server":"pacer_progress","tool":"report_progress",…,"result":{…}}`。
    /// 只认「server 在白名单 + tool 是 report_progress + result 里有对应回执 + 参数是整数」这一条路。
    fn on_mcp_call(
        &mut self,
        item: &Value,
        payload: &Value,
        turn_id: Option<&str>,
        at: i64,
        order: u64,
    ) {
        let server = item.get("server").and_then(Value::as_str).unwrap_or("");
        let tool = item.get("tool").and_then(Value::as_str).unwrap_or("");
        let call_id = item.get("id").and_then(Value::as_str).unwrap_or("");
        let status = item.get("status").and_then(Value::as_str).unwrap_or("");
        self.book.on_tool_start(turn_id, at, call_id, tool);
        let report = self.mcp_report(
            item, server, tool, call_id, turn_id, payload, at, order, status,
        );
        if let Some(report) = report {
            self.book.on_report(report);
        }
        self.book.on_tool_end(turn_id, at, call_id);
    }

    #[allow(clippy::too_many_arguments)]
    fn mcp_report(
        &self,
        item: &Value,
        server: &str,
        tool: &str,
        call_id: &str,
        turn_id: Option<&str>,
        payload: &Value,
        at: i64,
        order: u64,
        status: &str,
    ) -> Option<task_event::ProgressReport> {
        if !status.eq_ignore_ascii_case("completed") || tool != "report_progress" {
            return None;
        }
        let upstream = task_event::Upstream::from_server(server)?;
        let result = item.get("result")?;
        // 工具报错 / 没有回执：一律不算「上报成功」。放宽回执校验来求覆盖率是禁止的。
        if result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return None;
        }
        let texts = task_event::result_texts(result);
        if !task_event::receipt_accepted(upstream, &texts) {
            return None;
        }
        let percent = task_event::percent_from_arguments(item.get("arguments")?)?;
        let at_ms = payload
            .get("completed_at_ms")
            .and_then(Value::as_i64)
            .filter(|ms| *ms > 0)
            .unwrap_or(at);
        Some(task_event::ProgressReport {
            upstream,
            percent,
            at_ms,
            order,
            turn_id: turn_id.unwrap_or("").to_string(),
            call_id: (!call_id.is_empty()).then(|| call_id.to_string()),
        })
    }

    /// 把累到现在的状态落成一条 `TaskItem`。没有变化时也照常产出（增量扫描的省法）。
    fn finish(&mut self, path: &Path, mtime: i64, now_ms: i64) -> Option<TaskItem> {
        if self.book.is_empty() {
            // 只有 session_meta、连一轮都没开始：这是空壳，不占列表。
            return None;
        }
        let now = if now_ms > 0 {
            now_ms
        } else {
            self.last_ts_ms.unwrap_or(mtime)
        };
        let stamp = self.last_ts_ms.unwrap_or(mtime);
        // 整份日志都没有可信时间戳时用文件 mtime 兜底，绝不留下 0 让「已跑」变成天文数字。
        for turn in self.book.turns_mut() {
            if turn.started_ms == 0 {
                turn.started_ms = stamp;
            }
            if turn.last_activity_ms == 0 {
                turn.last_activity_ms = turn.started_ms;
            }
        }
        let turn = self.book.current()?.clone();
        let stage = turn.stage(now);
        let progress = turn.progress();
        let started_ms = if turn.started_ms > 0 {
            turn.started_ms
        } else {
            mtime
        };
        let updated_ms = self.last_ts_ms.unwrap_or(mtime);
        let end = turn.completed_ms.or(turn.aborted_ms).unwrap_or(updated_ms);
        let turn_ms = end.saturating_sub(started_ms).max(0);
        let rate = if now.saturating_sub(updated_ms) > SPEED_TTL_MS {
            0.0
        } else {
            mean_speed(&self.speed)
        };
        let title = self
            .book
            .latest_title()
            .map(str::to_string)
            .unwrap_or_default();
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let id_tail = self
            .session_id
            .clone()
            .or_else(|| trailing_uuid(&stem))
            .unwrap_or(stem);
        let project = self.cwd.as_deref().map(last_segment).unwrap_or_default();
        let title = if title.trim().is_empty() {
            project.clone()
        } else {
            title
        };
        let output_tokens = if turn.output_tokens > 0 {
            turn.output_tokens
        } else {
            self.output_tokens
        };
        Some(TaskItem {
            id: format!("{}:{}", Source::Codex.key(), id_tail),
            source: Source::Codex,
            // Codex 的子 agent 是同一个 rollout 里的 response_item；真正的父子靠只读索引补。
            parent: None,
            title: clean_title(&title),
            project,
            model: self.model.clone().unwrap_or_default(),
            stage,
            progress: progress.fraction,
            progress_items: progress.items,
            started_ms,
            turn_ms,
            updated_ms,
            output_tokens,
            rate,
            log: Some(path.to_path_buf()),
            meta: crate::task_meta::TaskMeta {
                turn_id: turn.turn_id.clone(),
                originator: self.originator.clone(),
                progress_source: progress.source.to_string(),
                progress_at_ms: progress.at_ms,
                action: turn.action.clone(),
                cached_input: turn.cached_input.or(self.cached_input),
                input_tokens: turn.input_tokens.or(self.input_tokens),
                context_window: turn.context_window.or(self.context_window),
                speed_samples: self.speed.clone(),
            },
        })
    }
}

/// 单文件一次性解析（没有跨拍缓存时用）。
fn parse_codex(path: &Path, mtime: i64, now_ms: i64) -> Option<TaskItem> {
    // 只读一次：8 MiB 以内整读，再大的读头尾。
    let text = read_window(path)?;
    let mut accum = CodexAccum::default();
    for line in text.lines() {
        accum.feed(line);
    }
    accum.finish(path, mtime, now_ms)
}

fn codex_error(payload: &Value) -> Option<String> {
    match payload.get("error")? {
        Value::String(s) => non_empty(Some(s.as_str())),
        Value::Object(map) => map
            .get("message")
            .and_then(Value::as_str)
            .and_then(|s| non_empty(Some(s))),
        _ => None,
    }
}

/// `item.content[0].text`（真实 rollout 里 item.type 是 `"UserMessage"` / `"AgentMessage"`）。
fn codex_item_text(item: &Value) -> Option<String> {
    let content = item.get("content")?.as_array()?;
    for part in content {
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            let text = clean_title(text);
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

/// MCP 上报属于哪个服务：先看 `namespace`（`mcp__pacer_progress`），再看工具名本身。
fn upstream_of(payload: &Value) -> Option<task_event::Upstream> {
    if let Some(namespace) = payload.get("namespace").and_then(Value::as_str) {
        if let Some(upstream) = task_event::Upstream::from_tool_path(namespace) {
            return Some(upstream);
        }
    }
    let name = payload.get("name").and_then(Value::as_str)?;
    task_event::Upstream::from_tool_path(name)
}

/// 上报参数：新版是对象，旧版是字符串形式的 JSON。
fn report_percent(payload: &Value) -> Option<u8> {
    match payload.get("arguments")? {
        Value::String(raw) => task_event::percent_from_json_str(raw),
        other => task_event::percent_from_arguments(other),
    }
}

/* ---------- Claude Code ---------- */

fn scan_claude(
    roots: &Roots,
    cutoff_ms: i64,
    now_ms: i64,
    mut cache: Option<&mut ScanCache>,
) -> Vec<TaskItem> {
    let root = roots.claude.join("projects");
    let Ok(projects) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for project in projects.flatten() {
        if !project.file_type().map(|k| k.is_dir()).unwrap_or(false) {
            continue;
        }
        let Ok(files) = fs::read_dir(project.path()) else {
            continue;
        };
        for file in files.flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            if !name.to_ascii_lowercase().ends_with(".jsonl") {
                continue;
            }
            // 只要 `<uuid>.jsonl` 这种会话文件；子代理产物（agent-*.jsonl / journal.jsonl）不算任务。
            let stem = Path::new(&name)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !is_uuid(&stem) {
                continue;
            }
            if !file.file_type().map(|k| k.is_file()).unwrap_or(false) {
                continue;
            }
            let path = file.path();
            if cache.is_none() {
                // 一次性扫描（测试 / 诊断）：整份读。
                let Some(mtime) = file_mtime_ms(&path) else {
                    continue;
                };
                if mtime < cutoff_ms {
                    continue;
                }
                if let Some(item) = parse_claude(&path, &stem, mtime, now_ms) {
                    out.push(item);
                }
                continue;
            }
            let Some(stat) = task_cache::stat_of(&path) else {
                continue;
            };
            if stat.mtime_ms < cutoff_ms {
                continue;
            }
            let Some(slot) = cache.as_deref_mut() else {
                break;
            };
            let changed = slot.read(&path, &stat, now_ms);
            let Some(state) = slot.state_mut(&path) else {
                continue;
            };
            let accum = state.claude_mut();
            if let Some(delta) = changed {
                for line in delta.text.lines() {
                    accum.feed(line);
                }
            }
            if let Some(item) = accum.finish(&path, &stem, stat.mtime_ms, now_ms) {
                out.push(item);
            }
        }
    }
    out
}

/// 一条 Claude Code transcript 的增量解析状态。
/// Claude 没有轮次 id，所以「一轮」= 一条真人 user 消息到下一次真人 user 消息，id 是本地序号。
#[derive(Default)]
pub struct ClaudeAccum {
    book: task_event::TurnBook,
    seq: u64,
    order: u64,
    session_id: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
    ai_title: Option<String>,
    output_tokens: u64,
    cached_input: Option<u64>,
    input_tokens: Option<u64>,
    context_window: Option<u64>,
    first_ts: Option<i64>,
    last_ts: Option<i64>,
    /// 还没等到 tool_result 的 MCP 上报调用。
    pending_reports: HashMap<String, (task_event::Upstream, u8, i64)>,
}

impl ClaudeAccum {
    fn feed(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() || line.len() > LINE_MAX_BYTES {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        // 子代理 / sidechain 的条目不属于当前会话，跳过。
        if value
            .get("isSidechain")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return;
        }
        self.order = self.order.saturating_add(1);
        let order = self.order;
        let ts = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(rfc3339_ms);
        if let Some(ts) = ts {
            self.first_ts = self.first_ts.or(Some(ts));
            self.last_ts = Some(ts);
        }
        let at = ts.unwrap_or_else(|| self.last_ts.unwrap_or(0));
        if self.session_id.is_none() {
            self.session_id = non_empty(value.get("sessionId").and_then(Value::as_str));
        }
        if self.cwd.is_none() {
            self.cwd = non_empty(value.get("cwd").and_then(Value::as_str));
        }
        match value.get("type").and_then(Value::as_str).unwrap_or("") {
            "ai-title" => {
                if self.ai_title.is_none() {
                    self.ai_title = non_empty(value.get("aiTitle").and_then(Value::as_str));
                }
            }
            "user" => {
                let Some(message) = value.get("message") else {
                    return;
                };
                let mut texts: Vec<String> = Vec::new();
                let mut is_tool_result = false;
                match message.get("content") {
                    Some(Value::String(text)) => texts.push(text.clone()),
                    Some(Value::Array(parts)) => {
                        for part in parts {
                            match part.get("type").and_then(Value::as_str).unwrap_or("") {
                                "text" => {
                                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                                        texts.push(text.to_string());
                                    }
                                }
                                "tool_result" => {
                                    is_tool_result = true;
                                    let Some(call_id) =
                                        part.get("tool_use_id").and_then(Value::as_str)
                                    else {
                                        continue;
                                    };
                                    let current = self.book.current_id().map(str::to_string);
                                    self.book.on_tool_end(current.as_deref(), at, call_id);
                                    self.on_report_output(part, call_id, current, at, order);
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
                let joined = clean_title(&texts.join(" "));
                // 真人提问（不是工具回执、不是斜杠命令/IDE 提示、不是注入说明）⇒ 开新一轮。
                if !is_tool_result
                    && !joined.is_empty()
                    && !is_meta_user_line(&joined)
                    && !is_injected_prompt(&joined)
                {
                    self.seq = self.seq.saturating_add(1);
                    self.pending_reports.clear();
                    let turn = format!("c{}", self.seq);
                    self.book.on_task_started(Some(&turn), at, None);
                    self.book.on_user_message(Some(&turn), &joined, at);
                }
            }
            "assistant" => {
                let Some(message) = value.get("message") else {
                    return;
                };
                if self.model.is_none() {
                    self.model = non_empty(message.get("model").and_then(Value::as_str));
                }
                let current = self.book.current_id().map(str::to_string);
                if let Some(usage) = message.get("usage") {
                    if let Some(tokens) = usage.get("output_tokens").and_then(Value::as_u64) {
                        self.output_tokens = self.output_tokens.saturating_add(tokens);
                    }
                    if let Some(tokens) = usage.get("input_tokens").and_then(Value::as_u64) {
                        self.input_tokens = Some(tokens);
                    }
                    if let Some(tokens) =
                        usage.get("cache_read_input_tokens").and_then(Value::as_u64)
                    {
                        self.cached_input = Some(tokens);
                    }
                    self.book.set_tokens(
                        current.as_deref(),
                        self.output_tokens,
                        self.cached_input,
                        self.input_tokens,
                        self.context_window,
                    );
                }
                if let Some(parts) = message.get("content").and_then(Value::as_array) {
                    for part in parts {
                        if part.get("type").and_then(Value::as_str) != Some("tool_use") {
                            continue;
                        }
                        let name = part.get("name").and_then(Value::as_str).unwrap_or("");
                        let call_id = part.get("id").and_then(Value::as_str).unwrap_or("");
                        if name == "TodoWrite" {
                            if let Some(list) = part
                                .get("input")
                                .and_then(|input| input.get("todos"))
                                .and_then(Value::as_array)
                            {
                                if let Some((done, total)) = todo_counts(list) {
                                    self.book.on_plan(current.as_deref(), done, total, at);
                                }
                            }
                        }
                        if name.ends_with("__report_progress") {
                            if let Some(upstream) = task_event::Upstream::from_tool_path(name) {
                                if let Some(percent) = part
                                    .get("input")
                                    .and_then(task_event::percent_from_arguments)
                                {
                                    if !call_id.is_empty() {
                                        self.pending_reports
                                            .insert(call_id.to_string(), (upstream, percent, at));
                                    }
                                }
                            }
                        }
                        self.book
                            .on_tool_start(current.as_deref(), at, call_id, name);
                    }
                }
                match message
                    .get("stop_reason")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                {
                    "end_turn" | "stop" | "stop_sequence" => {
                        self.book.on_task_complete(current.as_deref(), at, false)
                    }
                    // 被截断：既不算成功也不算失败，标「待续」。
                    "max_tokens" => self.book.on_turn_interrupted(current.as_deref(), at),
                    "tool_use" => self.book.on_activity(current.as_deref(), at, true, ""),
                    _ => self.book.on_activity(current.as_deref(), at, false, ""),
                }
            }
            _ => {}
        }
    }

    /// tool_result 里带着 MCP 回执：对上调用 id 才算一次真实上报。
    fn on_report_output(
        &mut self,
        part: &Value,
        call_id: &str,
        current: Option<String>,
        at: i64,
        order: u64,
    ) {
        let Some((upstream, percent, started_at)) = self.pending_reports.remove(call_id) else {
            return;
        };
        if part.get("is_error").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let texts = claude_tool_result_texts(part);
        if !task_event::receipt_accepted(upstream, &texts) {
            return;
        }
        let at_ms = if at > 0 { at } else { started_at };
        self.book.on_report(task_event::ProgressReport {
            upstream,
            percent,
            at_ms,
            order,
            turn_id: current.unwrap_or_default(),
            call_id: Some(call_id.to_string()),
        });
    }

    fn finish(&mut self, path: &Path, stem: &str, mtime: i64, now_ms: i64) -> Option<TaskItem> {
        if self.book.is_empty() {
            return None;
        }
        let now = if now_ms > 0 {
            now_ms
        } else {
            self.last_ts.unwrap_or(mtime)
        };
        let stamp = self.last_ts.or(self.first_ts).unwrap_or(mtime);
        for turn in self.book.turns_mut() {
            if turn.started_ms == 0 {
                turn.started_ms = stamp;
            }
            if turn.last_activity_ms == 0 {
                turn.last_activity_ms = turn.started_ms;
            }
        }
        let turn = self.book.current()?.clone();
        let stage = turn.stage(now);
        let progress = turn.progress();
        let started_ms = if turn.started_ms > 0 {
            turn.started_ms
        } else {
            mtime
        };
        let updated_ms = self.last_ts.unwrap_or(mtime);
        let end = turn.completed_ms.or(turn.aborted_ms).unwrap_or(updated_ms);
        let turn_ms = end.saturating_sub(started_ms).max(0);
        let id_tail = self.session_id.clone().unwrap_or_else(|| stem.to_string());
        let project = self.cwd.as_deref().map(last_segment).unwrap_or_default();
        let title = self
            .ai_title
            .clone()
            .or_else(|| self.book.latest_title().map(str::to_string))
            .unwrap_or_default();
        let title = if title.trim().is_empty() {
            project.clone()
        } else {
            title
        };
        Some(TaskItem {
            id: format!("{}:{}", Source::Claude.key(), id_tail),
            source: Source::Claude,
            // Claude 的子代理写在 agent-*.jsonl 里、本来就不进列表，所以没有父子关系。
            parent: None,
            title: clean_title(&title),
            project,
            model: self.model.clone().unwrap_or_default(),
            stage,
            progress: progress.fraction,
            progress_items: progress.items,
            started_ms,
            turn_ms,
            updated_ms,
            output_tokens: self.output_tokens,
            rate: 0.0,
            log: Some(path.to_path_buf()),
            meta: crate::task_meta::TaskMeta {
                turn_id: turn.turn_id.clone(),
                // Claude transcript 没有 originator 字段。
                originator: String::new(),
                progress_source: progress.source.to_string(),
                progress_at_ms: progress.at_ms,
                action: turn.action.clone(),
                cached_input: turn.cached_input.or(self.cached_input),
                input_tokens: turn.input_tokens.or(self.input_tokens),
                context_window: turn.context_window.or(self.context_window),
                speed_samples: Vec::new(),
            },
        })
    }
}

/// Claude 的 tool_result 文本：`content` 可能是数组，也可能直接是字符串。
fn claude_tool_result_texts(part: &Value) -> Vec<String> {
    let mut out = task_event::result_texts(part);
    if let Some(text) = part.get("content").and_then(Value::as_str) {
        out.push(text.to_string());
    }
    out
}

/// 单文件一次性解析（没有跨拍缓存时用）。
fn parse_claude(path: &Path, stem: &str, mtime: i64, now_ms: i64) -> Option<TaskItem> {
    let text = read_window(path)?;
    let mut accum = ClaudeAccum::default();
    for line in text.lines() {
        accum.feed(line);
    }
    accum.finish(path, stem, mtime, now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now_ms() -> i64 {
        std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    /// 每个测试独占一个临时目录，跑完不删（temp 目录，系统会清）。
    fn temp_root(tag: &str) -> PathBuf {
        let unique = format!(
            "daozai-task-scan-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        let _ = fs::create_dir_all(&root);
        root
    }

    fn all_on() -> [bool; 3] {
        [true, true, true]
    }

    fn write_file(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, body);
    }

    fn dsh_session(
        title: &str,
        todos: Value,
        kind: &str,
        open_turn: Option<i64>,
        now: i64,
    ) -> String {
        // 真实数据里 kind=start ⇒ turn 开着；kind=end ⇒ turn 已收。
        let turn_open = kind == "start" || open_turn.is_some();
        let rows = serde_json::json!({
            "title": {"ver": 1, "seq": 10, "val": title},
            "workingDirectory": {"ver": 1, "seq": 10, "val": "D:\\proj\\demo_project"},
            "modelSelection": {"ver": 3, "seq": 10, "val": {"lastUsed": {"provider": "sub", "model": "deepseek-v4.1-flash", "reasoningEffort": "high"}, "pending": null}},
            "turnBoundary": {"ver": 2, "seq": 10, "val": {"openTurnStartSeq": open_turn, "lastStepStartSeq": 10, "lastStepBoundary": {"kind": kind, "seq": 10}, "lastTurn": 1}},
            "approvalState": {"ver": 1, "seq": 10, "val": {"policy": "never", "turnOpen": turn_open}},
            "sessionStats": {"ver": 1, "seq": 10, "val": {"decodeMs": 5000, "decodeTokens": 1000, "openStep": null}},
            "tokenUsage": {"ver": 2, "seq": 10, "val": {"totals": {"outputTokens": 1234}}},
            "todos": {"ver": 2, "seq": 10, "val": todos},
            "timeContext": {"ver": 3, "seq": 10, "val": {"lastMessageTime": now}},
            "userQuestions": {"ver": 2, "seq": 10, "val": {"questions": {"active": [], "settled": []}}},
        });
        serde_json::json!({
            "version": 7,
            "record": {
                "identity": {"formatVersion": 4, "createdAt": now - 60_000, "cwd": "D:\\proj\\demo_project"},
                "rows": rows,
            }
        })
        .to_string()
    }

    fn dsh_roots(now: i64) -> (Roots, PathBuf) {
        let root = temp_root("dsh");
        let dsh = root.join("dsh");
        let file = dsh
            .join("storages")
            .join("session_projcache")
            .join("sessions")
            .join("session-09613bbe-d1a8-42eb-afec-59b27c83caa7.json");
        let todos = serde_json::json!([
            {"content": "读仓库结构", "status": "completed"},
            {"content": "写解析器", "status": "in_progress"},
            {"content": "补测试", "status": "pending"},
        ]);
        write_file(
            &file,
            &dsh_session("你是一个 Rust 工程师", todos, "start", Some(5), now),
        );
        let roots = Roots {
            dsh,
            codex: root.join("codex"),
            claude: root.join("claude"),
        };
        (roots, file)
    }

    #[test]
    fn dsh_running_task_reports_stage_progress_model_project() {
        let now = now_ms();
        let (roots, _) = dsh_roots(now);
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(items.len(), 1, "应当只产出一条任务：{items:?}");
        let item = &items[0];
        assert_eq!(item.source, Source::Dsh);
        assert_eq!(
            item.stage,
            Stage::Tool,
            "lastStepBoundary.kind=start 应判为调用工具"
        );
        assert_eq!(item.progress, Some(1.0 / 3.0));
        // 岛上的环要把多个会话的条数合起来，所以条数也得留着（1/3 里的 1 和 3）。
        assert_eq!(item.progress_items, Some((1, 3)));
        assert_eq!(item.model, "deepseek-v4.1-flash");
        assert_eq!(item.project, "demo_project");
        assert_eq!(item.title, "你是一个 Rust 工程师");
        assert_eq!(item.id, "dsh:09613bbe-d1a8-42eb-afec-59b27c83caa7");
        assert_eq!(item.output_tokens, 1234);
        assert!(item.rate > 0.0);
        assert!(item.log.is_some());
    }

    #[test]
    fn dsh_null_todos_gives_no_progress() {
        let now = now_ms();
        let root = temp_root("dsh-null-todos");
        let dsh = root.join("dsh");
        let file = dsh
            .join("storages")
            .join("session_projcache")
            .join("sessions")
            .join("session-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.json");
        write_file(
            &file,
            &dsh_session("没有清单的会话", Value::Null, "end", None, now),
        );
        let roots = Roots {
            dsh,
            codex: root.join("codex"),
            claude: root.join("claude"),
        };
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].progress, None, "todos 为 null 时不许瞎估进度");
        assert_eq!(items[0].stage, Stage::Done);
    }

    /// 父会话 fixture：比 `dsh_session` 多一行 `subagentCatalog`（实测结构），
    /// 里面登记着它派出的子 agent 会话 id。
    fn dsh_parent_session(title: &str, children: &[&str], at: i64) -> String {
        let mut value: Value =
            serde_json::from_str(&dsh_session(title, Value::Null, "start", Some(5), at))
                .expect("fixture 必须先是合法 JSON");
        let values: Vec<Value> = children
            .iter()
            .map(|child| {
                serde_json::json!({
                    "version": 3,
                    "childId": child,
                    "childCreatedAt": at - 30_000,
                    "mode": "continuable",
                    "label": "研究这个下载中心的来源",
                    "name": "dl-probe",
                })
            })
            .collect();
        if let Some(rows) = value
            .get_mut("record")
            .and_then(|record| record.get_mut("rows"))
            .and_then(Value::as_object_mut)
        {
            rows.insert(
                "subagentCatalog".to_string(),
                serde_json::json!({
                    "ver": 1,
                    "seq": 11,
                    "val": {
                        "inheritedEventCount": 0,
                        "head": {"values": values},
                    },
                }),
            );
        }
        value.to_string()
    }

    fn dsh_sessions_dir(root: &Path) -> PathBuf {
        root.join("dsh")
            .join("storages")
            .join("session_projcache")
            .join("sessions")
    }

    fn dsh_only_roots(root: &Path) -> Roots {
        Roots {
            dsh: root.join("dsh"),
            codex: root.join("codex"),
            claude: root.join("claude"),
        }
    }

    #[test]
    fn dsh_subagent_sessions_hang_under_their_parent() {
        let now = now_ms();
        let root = temp_root("dsh-subagents");
        let sessions = dsh_sessions_dir(&root);
        let parent_id = "09613bbe-d1a8-42eb-afec-59b27c83caa7";
        // 子 agent 会话的缓存文件是**裸 uuid** 文件名（没有 session- 前缀）。
        let child_a = "1332bfa5-4baa-4ddf-b93b-f690c3aba2a4";
        let child_b = "2f8c1d40-9e77-4a11-8a6b-1c2d3e4f5a60";
        write_file(
            &sessions.join(format!("session-{parent_id}.json")),
            &dsh_parent_session("整理下载中心的任务", &[child_a, child_b], now),
        );
        write_file(
            &sessions.join(format!("{child_a}.json")),
            &dsh_session("研究这个下载中心的来源", Value::Null, "start", Some(5), now),
        );
        write_file(
            &sessions.join(format!("{child_b}.json")),
            &dsh_session("看下这个仓库的提交历史", Value::Null, "start", Some(5), now),
        );
        let roots = dsh_only_roots(&root);
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(
            items.len(),
            3,
            "父 + 两个子都要扫出来（子会话是裸 uuid 文件名）：{items:?}"
        );
        let parent = items
            .iter()
            .find(|it| it.id == format!("dsh:{parent_id}"))
            .unwrap_or_else(|| panic!("父会话没扫出来：{items:?}"));
        assert_eq!(parent.parent, None, "顶层会话没有父");
        for child in [child_a, child_b] {
            let item = items
                .iter()
                .find(|it| it.id == format!("dsh:{child}"))
                .unwrap_or_else(|| panic!("子会话 {child} 没扫出来：{items:?}"));
            assert_eq!(
                item.parent.as_deref(),
                Some(parent_id),
                "子会话 {child} 应当挂在父会话下"
            );
            assert_eq!(item.source, Source::Dsh, "子会话的来源仍然只按 DSH 算");
        }
    }

    #[test]
    fn truncation_never_splits_a_parent_from_its_children() {
        const SIBLINGS: usize = 20;
        // 父行显示的是「父 + 子」的合计速度，子行被截掉，那个数就成了凭空多出来的。
        let now = now_ms();
        let root = temp_root("dsh-truncate");
        let sessions = dsh_sessions_dir(&root);
        let parent_id = "09613bbe-d1a8-42eb-afec-59b27c83caa7";
        let children: Vec<String> = (0..SIBLINGS)
            .map(|i| format!("00000000-0000-0000-0000-0000000000{i:02}"))
            .collect();
        let refs: Vec<&str> = children.iter().map(String::as_str).collect();
        // 间隔 10 秒拉开 updated_ms，免得排序并列、结果随机。
        write_file(
            &sessions.join(format!("session-{parent_id}.json")),
            &dsh_parent_session("开一堆子 agent 干活", &refs, now + SIBLINGS as i64 * 10_000),
        );
        for (i, child) in children.iter().enumerate() {
            write_file(
                &sessions.join(format!("{child}.json")),
                &dsh_session(
                    "子任务",
                    Value::Null,
                    "start",
                    Some(5),
                    now + i as i64 * 10_000,
                ),
            );
        }
        let roots = dsh_only_roots(&root);
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(
            items.len(),
            SIBLINGS + 1,
            "被留下的父会话，它的子会话一律不裁：{items:?}"
        );
        assert!(
            items.iter().any(|it| it.id == format!("dsh:{parent_id}")),
            "父会话要在列表里"
        );
        for child in &children {
            assert!(
                items.iter().any(|it| it.id == format!("dsh:{child}")),
                "子会话 {child} 被截断了：{items:?}"
            );
        }
    }

    /// 真机速度稳定性：每 2 秒采一次，看总速度到底在跳什么。
    #[test]
    #[ignore]
    fn live_total_rate_stability() {
        let roots = Roots::real();
        let mut w = Watcher::new();
        let mut smooth = 0.0f32;
        for step in 0..15 {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let cfg = ScanConfig {
                sources: [true; 3],
                keep_minutes: 240,
                now_ms: now_ms(),
            };
            w.tick(std::time::Instant::now(), cfg);
            let items = w.items();
            let total: f32 = total_rate(items);
            let alive: Vec<String> = items
                .iter()
                .filter(|it| it.stage.alive())
                .map(|it| format!("{}={:.1}", it.id, it.rate))
                .collect();
            smooth = smooth_rate(smooth, total, if step == 0 { 0 } else { 2000 });
            println!(
                "[{step:02}] 原始={total:.1} 平滑={smooth:.1} 在跑 {} 条：{}",
                alive.len(),
                alive.join("  ")
            );
            let needs: Vec<String> = items
                .iter()
                .filter(|it| it.stage.needs_user())
                .map(|it| format!("{}={:.1}", it.id, it.rate))
                .collect();
            if !needs.is_empty() {
                println!("     等你 {} 条：{}", needs.len(), needs.join("  "));
            }
        }
        let _ = roots;
    }

    #[test]
    fn smooth_rate_absorbs_short_gaps_between_scans() {
        // 一步在出字一步在跑工具：直接贴原值会在 168 和 0 之间跳。
        let mut v = 168.0;
        v = smooth_rate(v, 0.0, 2000);
        assert!(v > 90.0, "一个空档不该把速度打到 0：{v}");
        v = smooth_rate(v, 168.0, 2000);
        assert!(v > 120.0, "回到出字时应该回到接近原值：{v}");
        // 真停下来（目标一直是 0）之后慢慢衰减到消失。
        let mut idle = 120.0;
        for _ in 0..20 {
            idle = smooth_rate(idle, 0.0, 2000);
        }
        assert_eq!(idle, 0.0);
        // 两个会话相加的目标值会稳定收敛过去。
        let mut two = 0.0;
        for _ in 0..6 {
            two = smooth_rate(two, 178.7, 2000);
        }
        assert!((two - 178.7).abs() < 20.0, "总速度应收敛到合计值：{two}");
    }

    #[test]
    fn total_rate_sums_only_alive_tasks() {
        let now = now_ms();
        let mut tool = dsh_item(Stage::Tool, now);
        tool.rate = 100.0;
        let mut thinking = dsh_item(Stage::Thinking, now);
        thinking.rate = 50.0;
        // 收场的会话留着最后一次采样的残值，算进去总速度就永远降不下来。
        let mut done = dsh_item(Stage::Done, now);
        done.rate = 999.0;
        assert_eq!(total_rate(&[tool, thinking, done]), 150.0);
        assert_eq!(total_rate(&[]), 0.0);
    }

    #[test]
    fn rate_with_children_adds_subagents_but_not_stale_ones() {
        let now = now_ms();
        let parent_id = "09613bbe-d1a8-42eb-afec-59b27c83caa7";
        let mut parent = dsh_item(Stage::Tool, now);
        parent.id = format!("dsh:{parent_id}");
        parent.rate = 100.0;
        let mut child_a = dsh_item(Stage::Tool, now);
        child_a.id = "dsh:1332bfa5-4baa-4ddf-b93b-f690c3aba2a4".into();
        child_a.parent = Some(parent_id.to_string());
        child_a.rate = 50.0;
        let mut child_b = dsh_item(Stage::Thinking, now);
        child_b.id = "dsh:2f8c1d40-9e77-4a11-8a6b-1c2d3e4f5a60".into();
        child_b.parent = Some(parent_id.to_string());
        child_b.rate = 30.0;
        let all = vec![parent.clone(), child_a.clone(), child_b.clone()];
        assert_eq!(
            rate_with_children(&all, parent_id),
            180.0,
            "父 100 + 子 50 + 子 30"
        );
        // 完整 id（`dsh:<uuid>`）也认，省得调用方还要自己截前缀。
        assert_eq!(rate_with_children(&all, &format!("dsh:{parent_id}")), 180.0);
        // 父已收场、子还活着：只算子项。
        let mut done_parent = parent.clone();
        done_parent.stage = Stage::Done;
        assert_eq!(
            rate_with_children(&[done_parent, child_a, child_b], parent_id),
            80.0
        );
        // 非 DSH 来源没有父子关系：等价于自己那条。
        let mut solo = dsh_item(Stage::Tool, now);
        solo.id = "codex:01a1f931-bd5c-7693-84d4-86ed8b87024a".into();
        solo.source = Source::Codex;
        solo.rate = 42.0;
        assert_eq!(
            rate_with_children(&[solo], "codex:01a1f931-bd5c-7693-84d4-86ed8b87024a"),
            42.0
        );
    }

    fn codex_line(value: Value) -> String {
        format!("{value}\n")
    }

    fn codex_lines(extra_tail: &str) -> String {
        let mut body = String::new();
        body.push_str(&codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:42:31.135Z",
            "ordinal": 0,
            "type": "session_meta",
            "payload": {"session_id": "01a1f931-bd5c-7693-84d4-86ed8b87024a", "cwd": "D:\\proj\\demo_project", "cli_version": "0.167.0"}
        })));
        body.push_str(&codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:42:31.136Z",
            "ordinal": 1,
            "type": "turn_context",
            "payload": {"model": "gpt-6.2-sol", "effort": "high", "cwd": "D:\\proj\\demo_project"}
        })));
        body.push_str(&codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:42:31.500Z",
            "ordinal": 2,
            "type": "event_msg",
            "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": "把首页改成暗色"}]}}
        })));
        body.push_str(&codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:42:31.600Z",
            "ordinal": 3,
            "type": "event_msg",
            "payload": {"type": "task_started", "started_at": 1_795_000_000, "turn_id": "t1"}
        })));
        body.push_str(&codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:43:00.000Z",
            "ordinal": 4,
            "type": "response_item",
            "payload": {"type": "function_call", "name": "shell"}
        })));
        body.push_str(&codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:43:01.000Z",
            "ordinal": 5,
            "type": "response_item",
            "payload": {"type": "function_call", "name": "shell"}
        })));
        body.push_str(extra_tail);
        body
    }

    fn codex_roots(tag: &str, body: &str) -> Roots {
        let root = temp_root(tag);
        let codex = root.join("codex");
        let file = codex
            .join("sessions")
            .join("2026")
            .join("11")
            .join("20")
            .join("rollout-2026-11-20T21-42-28-01a1f931-bd5c-7693-84d4-86ed8b87024a.jsonl");
        write_file(&file, body);
        Roots {
            dsh: root.join("dsh"),
            codex,
            claude: root.join("claude"),
        }
    }

    #[test]
    fn codex_running_then_done_then_failed() {
        let now = now_ms();
        // 1) 只有 task_started + 工具调用 ⇒ 在跑、阶段是调用工具。
        let roots = codex_roots("codex-alive", &codex_lines(""));
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(items.len(), 1, "{items:?}");
        assert!(
            items[0].stage.alive(),
            "最后一个 task_started 晚于 task_complete 时算在跑"
        );
        assert_eq!(items[0].stage, Stage::Tool);
        assert_eq!(items[0].project, "demo_project");
        assert_eq!(items[0].title, "把首页改成暗色");
        assert_eq!(items[0].progress, None);

        // 2) 追加一条无 error 的 task_complete ⇒ 已完成。
        let done_tail = codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:44:00.000Z",
            "ordinal": 6,
            "type": "event_msg",
            "payload": {"type": "task_complete", "completed_at": 1_795_000_100, "duration_ms": 30000}
        }));
        let roots = codex_roots("codex-done", &codex_lines(&done_tail));
        let items = scan(&roots, &cfg);
        assert_eq!(items[0].stage, Stage::Done, "{items:?}");

        // 3) task_complete 带 error.message ⇒ 出错了。
        let failed_tail = codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:44:00.000Z",
            "ordinal": 6,
            "type": "event_msg",
            "payload": {"type": "task_complete", "completed_at": 1_795_000_100, "error": {"message": "stream disconnected"}}
        }));
        let roots = codex_roots("codex-failed", &codex_lines(&failed_tail));
        let items = scan(&roots, &cfg);
        assert_eq!(items[0].stage, Stage::Failed, "{items:?}");
    }

    #[test]
    fn codex_half_written_last_line_does_not_panic() {
        let now = now_ms();
        let mut body = codex_lines("");
        // 最后一行写到一半（进程还在写文件）。
        body.push_str("{\"timestamp\":\"2026-11-20T13:45:00.000Z\",\"ordinal\":6,\"type\":\"response_item\",\"payload\":{\"type\":\"func");
        let roots = codex_roots("codex-half", &body);
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(items.len(), 1, "半行不许把整个文件丢掉");
        assert_eq!(items[0].stage, Stage::Tool, "前面的完整行照常解析");
    }

    #[test]
    fn claude_finished_turn_is_done() {
        let now = now_ms();
        let root = temp_root("claude-done");
        let claude = root.join("claude");
        let file = claude
            .join("projects")
            .join("d--proj-demo")
            .join("11111111-2222-3333-4444-555555555555.jsonl");
        let mut body = String::new();
        body.push_str(
            &serde_json::json!({
                "type": "user",
                "timestamp": "2026-11-20T10:00:00.000Z",
                "isSidechain": false,
                "cwd": "D:\\proj\\demo_project",
                "sessionId": "11111111-2222-3333-4444-555555555555",
                "message": {"role": "user", "content": "把标题改短一点"}
            })
            .to_string(),
        );
        body.push('\n');
        body.push_str(
            &serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-11-20T10:00:05.000Z",
                "isSidechain": false,
                "cwd": "D:\\proj\\demo_project",
                "sessionId": "11111111-2222-3333-4444-555555555555",
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-4-5",
                    "stop_reason": "end_turn",
                    "usage": {"output_tokens": 42},
                    "content": [{"type": "text", "text": "改好了"}]
                }
            })
            .to_string(),
        );
        body.push('\n');
        write_file(&file, &body);
        let roots = Roots {
            dsh: root.join("dsh"),
            codex: root.join("codex"),
            claude,
        };
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0].source, Source::Claude);
        assert_eq!(items[0].stage, Stage::Done);
        assert_eq!(items[0].title, "把标题改短一点");
        assert_eq!(items[0].project, "demo_project");
        assert_eq!(items[0].model, "claude-sonnet-4-5");
    }

    #[test]
    fn claude_pending_tool_use_is_tool_stage() {
        let now = now_ms();
        let root = temp_root("claude-tool");
        let claude = root.join("claude");
        let file = claude
            .join("projects")
            .join("d--proj-demo")
            .join("22222222-3333-4444-5555-666666666666.jsonl");
        let mut body = String::new();
        body.push_str(&serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-11-20T10:00:00.000Z",
            "cwd": "D:\\proj\\demo_project",
            "sessionId": "22222222-3333-4444-5555-666666666666",
            "message": {"role": "assistant", "model": "claude-sonnet-4-5", "stop_reason": "tool_use", "content": [{"type": "tool_use", "id": "toolu_1", "name": "Bash"}]}
        }).to_string());
        body.push('\n');
        write_file(&file, &body);
        let roots = Roots {
            dsh: root.join("dsh"),
            codex: root.join("codex"),
            claude,
        };
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].stage, Stage::Tool);
    }

    #[test]
    fn codex_update_plan_gives_real_progress() {
        // 真实 rollout 里 update_plan 的 arguments 是字符串形式的 JSON，不能当对象读。
        let now = now_ms();
        let plan = serde_json::json!({
            "timestamp": "2026-11-20T13:43:02.000Z",
            "ordinal": 6,
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": "update_plan",
                "arguments": serde_json::json!({
                    "plan": [
                        {"step": "读仓库结构", "status": "completed"},
                        {"step": "写解析器", "status": "in_progress"},
                        {"step": "补测试", "status": "pending"}
                    ]
                }).to_string(),
                "call_id": "call_plan_1"
            }
        });
        let roots = codex_roots("codex-plan", &codex_lines(&codex_line(plan)));
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(
            items[0].progress,
            Some(1.0 / 3.0),
            "completed 占全部步骤的比例就是进度"
        );
        assert_eq!(
            items[0].progress_items,
            Some((1, 3)),
            "条数也要留着给岛上的环"
        );
    }

    #[test]
    fn claude_todo_write_gives_real_progress() {
        let now = now_ms();
        let root = temp_root("claude-todos");
        let claude = root.join("claude");
        let file = claude
            .join("projects")
            .join("d--proj-demo")
            .join("44444444-5555-6666-7777-888888888888.jsonl");
        let mut body = String::new();
        body.push_str(
            &serde_json::json!({
                "type": "user",
                "timestamp": "2026-11-20T10:00:00.000Z",
                "isSidechain": false,
                "cwd": "D:\\proj\\demo_project",
                "sessionId": "44444444-5555-6666-7777-888888888888",
                "message": {"role": "user", "content": "把设置页拆一下"}
            })
            .to_string(),
        );
        body.push('\n');
        body.push_str(
            &serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-11-20T10:00:05.000Z",
                "isSidechain": false,
                "cwd": "D:\\proj\\demo_project",
                "sessionId": "44444444-5555-6666-7777-888888888888",
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-4-5",
                    "stop_reason": "tool_use",
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_todo_1",
                        "name": "TodoWrite",
                        "input": {"todos": [
                            {"content": "读设置页", "status": "completed", "activeForm": "读设置页"},
                            {"content": "拆组件", "status": "completed", "activeForm": "拆组件"},
                            {"content": "补测试", "status": "pending", "activeForm": "补测试"},
                            {"content": "跑验证", "status": "pending", "activeForm": "跑验证"}
                        ]}
                    }]
                }
            })
            .to_string(),
        );
        body.push('\n');
        write_file(&file, &body);
        let roots = Roots {
            dsh: root.join("dsh"),
            codex: root.join("codex"),
            claude,
        };
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0].progress, Some(0.5), "TodoWrite 的完成比例就是进度");
        assert_eq!(
            items[0].progress_items,
            Some((2, 4)),
            "条数也要留着给岛上的环"
        );
    }

    #[test]
    fn claude_meta_user_line_is_not_the_title() {
        // 真实 Claude 数据里首条 user 常是斜杠命令 / IDE 提示这类注入行，不能当标题。
        let now = now_ms();
        let root = temp_root("claude-meta");
        let claude = root.join("claude");
        let file = claude
            .join("projects")
            .join("d--proj-demo")
            .join("33333333-4444-5555-6666-777777777777.jsonl");
        let mut body = String::new();
        body.push_str(&serde_json::json!({
            "type": "user",
            "timestamp": "2026-11-20T10:00:00.000Z",
            "sessionId": "33333333-4444-5555-6666-777777777777",
            "cwd": "D:\\proj\\demo_project",
            "message": {"role": "user", "content": "<command-name>/goal</command-name> <command-message>goal</command-message>"}
        }).to_string());
        body.push('\n');
        body.push_str(&serde_json::json!({
            "type": "user",
            "timestamp": "2026-11-20T10:00:01.000Z",
            "sessionId": "33333333-4444-5555-6666-777777777777",
            "cwd": "D:\\proj\\demo_project",
            "message": {"role": "user", "content": [{"type": "text", "text": "开发一个课件整理 skill"}]}
        }).to_string());
        body.push('\n');
        body.push_str(&serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-11-20T10:00:09.000Z",
            "sessionId": "33333333-4444-5555-6666-777777777777",
            "cwd": "D:\\proj\\demo_project",
            "message": {"role": "assistant", "model": "claude-sonnet-4-5", "stop_reason": "end_turn", "usage": {"output_tokens": 7}, "content": [{"type": "text", "text": "好"}]}
        }).to_string());
        body.push('\n');
        write_file(&file, &body);
        let roots = Roots {
            dsh: root.join("dsh"),
            codex: root.join("codex"),
            claude,
        };
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "开发一个课件整理 skill");
    }

    #[test]
    fn disabled_source_is_not_scanned_and_missing_dirs_are_harmless() {
        let now = now_ms();
        let (roots, _) = dsh_roots(now);
        // dsh 关掉：即便目录里有一条活会话，也不许产出 dsh 任务；
        // codex/claude 指向不存在的目录同样不许 panic。
        let cfg = ScanConfig {
            sources: [false, false, false],
            keep_minutes: 30,
            now_ms: now,
        };
        assert!(scan(&roots, &cfg).is_empty());
        let cfg = ScanConfig {
            sources: [false, true, true],
            keep_minutes: 30,
            now_ms: now,
        };
        assert!(scan(&roots, &cfg).is_empty());
        let missing = Roots {
            dsh: roots.dsh.join("没有这个目录"),
            codex: roots.codex.join("没有这个目录"),
            claude: roots.claude.join("没有这个目录"),
        };
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        assert!(scan(&missing, &cfg).is_empty());
    }

    #[test]
    fn keep_minutes_zero_drops_everything() {
        let now = now_ms();
        let (roots, _) = dsh_roots(now);
        // 现场写出来的文件 mtime≈now，keep_minutes=0 ⇒ 截止时间=now，全被滤掉。
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 0,
            now_ms: now + 1_000,
        };
        assert!(scan(&roots, &cfg).is_empty());
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now + 1_000,
        };
        assert_eq!(
            scan(&roots, &cfg).len(),
            1,
            "同样的 fixture 在 30 分钟窗口里应当留下"
        );
    }

    #[test]
    fn sorting_prefers_waiting_then_alive_then_terminal() {
        let now = now_ms();
        let mut waiting = dsh_item(Stage::WaitingInput, now - 5_000);
        waiting.id = "dsh:waiting".into();
        let mut alive = dsh_item(Stage::Tool, now - 1_000);
        alive.id = "dsh:alive".into();
        let mut done = dsh_item(Stage::Done, now);
        done.id = "dsh:done".into();
        let mut items = vec![done, alive, waiting];
        items.sort_by(|a, b| {
            stage_rank(a.stage)
                .cmp(&stage_rank(b.stage))
                .then(b.updated_ms.cmp(&a.updated_ms))
        });
        assert_eq!(items[0].stage, Stage::WaitingInput);
        assert_eq!(items[1].stage, Stage::Tool);
        assert_eq!(items[2].stage, Stage::Done);
    }

    fn dsh_item(stage: Stage, updated: i64) -> TaskItem {
        TaskItem {
            id: String::new(),
            source: Source::Dsh,
            parent: None,
            title: "t".into(),
            project: "p".into(),
            model: "m".into(),
            stage,
            progress: None,
            progress_items: None,
            started_ms: updated,
            turn_ms: 0,
            updated_ms: updated,
            output_tokens: 0,
            rate: 0.0,
            log: None,
            meta: crate::task_meta::TaskMeta::default(),
        }
    }

    /* ---------- T02：Pacer / 岛仔回执、按轮次聚合、停止与缺失边界 ---------- */

    /// 造一条「AI 主动上报」的 item_completed（实测的新版 McpToolCall 形状）。
    fn codex_mcp_line(
        turn: &str,
        server: &str,
        percent: u64,
        receipt: &str,
        completed_ms: i64,
    ) -> String {
        codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:43:30.000Z",
            "type": "event_msg",
            "payload": {
                "type": "item_completed",
                "turn_id": turn,
                "item": {
                    "type": "McpToolCall",
                    "id": format!("call_{turn}_{percent}"),
                    "server": server,
                    "tool": "report_progress",
                    "arguments": {"percent": percent},
                    "status": "completed",
                    "result": {
                        "content": [{"type": "text", "text": receipt}],
                        "isError": false
                    }
                },
                "completed_at_ms": completed_ms
            }
        }))
    }

    fn codex_turn_started(turn: &str, started_at: i64, window: u64) -> String {
        codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:42:31.600Z",
            "type": "event_msg",
            "payload": {
                "type": "task_started",
                "turn_id": turn,
                "root_turn_id": turn,
                "started_at": started_at,
                "model_context_window": window
            }
        }))
    }

    fn codex_turn_complete(turn: &str, completed_at: i64) -> String {
        codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:44:00.000Z",
            "type": "event_msg",
            "payload": {
                "type": "task_complete",
                "turn_id": turn,
                "completed_at": completed_at
            }
        }))
    }

    fn codex_aborted(turn: &str, completed_at: i64) -> String {
        codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:44:00.000Z",
            "type": "event_msg",
            "payload": {
                "type": "turn_aborted",
                "turn_id": turn,
                "reason": "interrupted",
                "completed_at": completed_at
            }
        }))
    }

    const PACER_OK: &str =
        "pacer-progress:accepted. Report again as soon as you make more progress.";

    #[test]
    fn pacer_report_gives_real_progress_and_source() {
        let now = now_ms();
        // 先报 3%，再报 68%：后者覆盖前者，来源记 Pacer。
        let body = codex_lines(&format!(
            "{}{}",
            codex_mcp_line("t1", "pacer_progress", 3, PACER_OK, 1_795_000_200_000),
            codex_mcp_line("t1", "pacer_progress", 68, PACER_OK, 1_795_000_300_000)
        ));
        let roots = codex_roots("codex-pacer", &body);
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(items.len(), 1, "{items:?}");
        let item = &items[0];
        assert_eq!(item.progress, Some(0.68), "同一轮后到的上报为准");
        assert_eq!(item.meta.progress_source, "Pacer");
        assert_eq!(item.meta.progress_at_ms, 1_795_000_300_000);
        assert_eq!(item.meta.turn_id, "t1");
        assert_eq!(item.meta.action, "上报进度");
        assert_eq!(item.progress_items, None, "只有上报没有计划时不许编条数");
        assert!(item.stage.alive(), "上报 68% 不等于结束：{item:?}");
    }

    #[test]
    fn daozai_receipt_is_its_own_namespace() {
        let now = now_ms();
        let body = codex_lines(&codex_mcp_line(
            "t1",
            "daozai_progress",
            42,
            "daozai-progress:accepted",
            1_795_000_200_000,
        ));
        let roots = codex_roots("codex-daozai", &body);
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(items[0].progress, Some(0.42));
        assert_eq!(items[0].meta.progress_source, "岛仔");
    }

    #[test]
    fn wrong_or_missing_receipt_is_not_progress() {
        let now = now_ms();
        // 1) 岛仔的 server 却拿到 Pacer 的回执 → 不算；2) 回执串被改写 → 不算。
        let body = codex_lines(&format!(
            "{}{}",
            codex_mcp_line("t1", "daozai_progress", 55, PACER_OK, 1_795_000_200_000),
            codex_mcp_line(
                "t1",
                "pacer_progress",
                77,
                "pacer-progress:ok",
                1_795_000_300_000
            )
        ));
        let roots = codex_roots("codex-bad-receipt", &body);
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(items[0].progress, None, "回执不对就不许当进度");
        assert_eq!(items[0].meta.progress_source, "");
    }

    #[test]
    fn legacy_function_call_pair_gives_progress() {
        let now = now_ms();
        let call = codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:43:10.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "status": "completed",
                "name": "report_progress",
                "namespace": "mcp__pacer_progress",
                "arguments": "{\"percent\":34}",
                "call_id": "call_legacy_1"
            }
        }));
        let output = codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:43:11.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": "call_legacy_1",
                "output": [
                    {"type": "input_text", "text": "Wall time: 0.01 seconds\nOutput:"},
                    {"type": "input_text", "text": PACER_OK}
                ]
            }
        }));
        let roots = codex_roots("codex-legacy", &codex_lines(&format!("{call}{output}")));
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(items[0].progress, Some(0.34), "旧格式按 call_id 配对");
        assert_eq!(items[0].meta.progress_source, "Pacer");
    }

    #[test]
    fn next_turn_does_not_inherit_previous_progress() {
        let now = now_ms();
        let body = codex_lines(&format!(
            "{}{}{}{}",
            // 第一轮：上报 93% 然后完成。
            codex_mcp_line("t1", "pacer_progress", 93, PACER_OK, 1_795_000_200_000),
            codex_turn_complete("t1", 1_795_000_210_000),
            // 第二轮：换了个问题，没有上报也没有计划。
            codex_turn_started("t2", 1_795_000_300, 272_000),
            codex_line(serde_json::json!({
                "timestamp": "2026-11-20T13:45:00.000Z",
                "type": "event_msg",
                "payload": {
                    "type": "item_completed",
                    "turn_id": "t2",
                    "item": {"type": "UserMessage", "content": [{"type": "text", "text": "再改一版首页"}]}
                }
            }))
        ));
        let roots = codex_roots("codex-two-turns", &body);
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        let item = &items[0];
        assert_eq!(item.meta.turn_id, "t2", "展示的是当前轮");
        assert_eq!(item.title, "再改一版首页", "标题跟着本轮走");
        assert_eq!(item.progress, None, "上一轮的 93% 不许带到新一轮");
        assert!(item.stage.alive());
    }

    #[test]
    fn aborted_turn_is_cancelled_and_never_success() {
        let now = now_ms();
        let body = codex_lines(&codex_aborted("t1", 1_795_000_290_000));
        let roots = codex_roots("codex-aborted", &body);
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        assert_eq!(items[0].stage, Stage::Cancelled, "{items:?}");
        assert!(!items[0].stage.success(), "停止不是成功");
        assert!(!items[0].stage.alive());
        // 停止的任务不该出现在「刚完成」的提醒里当成功。
        let events = new_finish_events(&[], &items, 0, true);
        assert_eq!(events.len(), 1, "停止仍然是一次收场事件");
        assert!(!events[0].stage.success());
    }

    #[test]
    fn inject_ed_title_is_not_used_as_project_fallback() {
        // 客户端把派活前言写成首条 user 消息：不许当标题，退回目录名。
        assert!(is_injected_prompt(
            "You are working inside Orca, a multi-agent IDE. You are a dispatched worker."
        ));
        assert!(is_injected_prompt(
            "<user_instructions>按这个来</user_instructions>"
        ));
        assert!(is_injected_prompt(
            "说明 orca_session_id:xxx === TASK === 做这个 worker_done 收尾"
        ));
        assert!(!is_injected_prompt("把设置页拆一下"));
        assert!(!is_injected_prompt("修一下 <system> 标签的渲染"));
    }

    #[test]
    fn speed_expires_when_nothing_new_arrives() {
        let now = now_ms();
        let mut fresh = dsh_item(Stage::Tool, now);
        fresh.rate = 120.0;
        fresh.meta.speed_samples = vec![120.0];
        let mut old = dsh_item(Stage::Tool, now - SPEED_TTL_MS - 1);
        old.rate = 120.0;
        old.meta.speed_samples = vec![120.0];
        let mut items = vec![fresh, old];
        expire_speed(&mut items, now);
        assert_eq!(items[0].rate, 120.0, "新鲜样本照常显示");
        assert_eq!(items[1].rate, 0.0, "过期残值必须清掉");
        assert!(items[1].meta.speed_samples.is_empty());
    }

    #[test]
    fn stale_demotion_is_pending_not_done() {
        let now = now_ms();
        let mut old = dsh_item(Stage::Tool, now - STALE_MS - 1);
        old.rate = 42.0;
        let mut items = vec![old];
        demote_stale(&mut items, now);
        assert_eq!(items[0].stage, Stage::Stale);
        assert!(!items[0].stage.terminal(), "待确认不能当收场");
        assert!(!items[0].stage.success());
        assert_eq!(items[0].rate, 0.0, "待确认不挂速度残值");
    }

    #[test]
    fn finish_events_only_fire_for_real_finishes() {
        let now = now_ms();
        let mut running = dsh_item(Stage::Tool, now);
        running.id = "dsh:run".into();
        let mut done = running.clone();
        done.stage = Stage::Done;
        // 首轮只建快照，不补弹历史。
        assert!(new_finish_events(&[], &[done.clone()], now, false).is_empty());
        // 上一拍还在跑、这一拍完成：报一次。
        let events = new_finish_events(
            std::slice::from_ref(&running),
            std::slice::from_ref(&done),
            now,
            true,
        );
        assert_eq!(events.len(), 1);
        // 一直是完成：不再重复报。
        assert!(new_finish_events(
            std::slice::from_ref(&done),
            std::slice::from_ref(&done),
            now,
            true
        )
        .is_empty());
        // 一拍之内快速完成（上一拍根本没看见，但活动发生在这一拍里）：要报。
        let mut quick = dsh_item(Stage::Done, now);
        quick.id = "dsh:quick".into();
        let events = new_finish_events(&[], std::slice::from_ref(&quick), now - 2_000, true);
        assert_eq!(events.len(), 1);
        // 更早的老任务新出现在列表里：不补弹。
        let mut older = dsh_item(Stage::Done, now - 60 * 60_000);
        older.id = "dsh:older".into();
        assert!(new_finish_events(&[], &[older], now - 2_000, true).is_empty());
        // 在跑 / 等人 / 待确认都不是完成事件。
        let mut waiting = running.clone();
        waiting.id = "dsh:wait".into();
        waiting.stage = Stage::WaitingApproval;
        let mut stale = running.clone();
        stale.id = "dsh:stale".into();
        stale.stage = Stage::Stale;
        assert!(new_finish_events(&[], &[waiting, stale], now - 2_000, true).is_empty());
    }

    #[test]
    fn incremental_cache_keeps_early_events_and_bounded_reads() {
        let now = now_ms();
        // 第一拍：只有第一轮的开始和一次上报。
        let body = codex_lines(&codex_mcp_line(
            "t1",
            "pacer_progress",
            21,
            PACER_OK,
            1_795_000_200_000,
        ));
        let roots = codex_roots("codex-cache", &body);
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now,
        };
        let mut cache: ScanCache = ScanCache::new();
        let first = scan_with_cache(&roots, &cfg, &mut cache, None);
        assert_eq!(first.len(), 1, "{first:?}");
        assert_eq!(first[0].progress, Some(0.21));

        // 第二拍：文件长了，但老事件已经读过——进度不许因为「超出窗口」而丢。
        let rollout = codex_rollout_path(&roots);
        let mut grown = body.clone();
        grown.push_str(&codex_line(serde_json::json!({
            "timestamp": "2026-11-20T13:44:30.000Z",
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": {
                        "input_tokens": 1000,
                        "cached_input_tokens": 200,
                        "output_tokens": 500
                    },
                    "model_context_window": 272000
                }
            }
        })));
        write_file(&rollout, &grown);
        let cfg = ScanConfig {
            sources: all_on(),
            keep_minutes: 30,
            now_ms: now + 2_000,
        };
        let second = scan_with_cache(&roots, &cfg, &mut cache, None);
        assert_eq!(second.len(), 1);
        assert_eq!(
            second[0].progress,
            Some(0.21),
            "先前的上报还在回合里，不能被截断吃掉"
        );
        assert_eq!(
            second[0].meta.input_tokens,
            Some(1000),
            "只读增量也要读到计量"
        );
        assert_eq!(second[0].meta.cached_input, Some(200));
        assert_eq!(second[0].meta.context_window, Some(272_000));
        assert!(cache.bytes_read > 0, "确实读盘了");

        // 关掉 codex 源之后，缓存里那条不许留着复活。
        let cfg_off = ScanConfig {
            sources: [true, false, true],
            keep_minutes: 30,
            now_ms: now + 4_000,
        };
        let third = scan_with_cache(&roots, &cfg_off, &mut cache, None);
        assert!(third.is_empty());
        assert!(!cache.contains(&rollout), "源关了，对应的缓存条目必须清掉");
    }

    #[test]
    fn merge_index_only_fills_blanks() {
        let now = now_ms();
        let mut item = dsh_item(Stage::Tool, now);
        item.id = "codex:thread-a".into();
        item.source = Source::Codex;
        item.title = "日志里的标题".into();
        item.project = "demo".into();
        let mut index = task_index::IndexSnapshot::default();
        index.threads.insert(
            "thread-a".into(),
            task_index::IndexThread {
                thread_id: "thread-a".into(),
                title: "索引里的标题".into(),
                originator: "orca_desktop".into(),
                ..task_index::IndexThread::default()
            },
        );
        index
            .parent_of
            .insert("thread-a".into(), "thread-parent".into());
        index.turns.insert(
            "thread-a".into(),
            vec![task_index::TurnRow {
                thread_id: "thread-a".into(),
                turn_id: "turn-9".into(),
                status: "inProgress".into(),
                ordinal: 9,
                ..task_index::TurnRow::default()
            }],
        );
        let mut items = vec![item];
        merge_index(&mut items, &index);
        assert_eq!(items[0].parent.as_deref(), Some("thread-parent"));
        assert_eq!(items[0].meta.originator, "orca_desktop");
        assert_eq!(items[0].meta.turn_id, "turn-9", "日志没给轮次 id 时才补");
        assert_eq!(items[0].title, "日志里的标题", "索引不许盖掉日志标题");
        assert!(
            items[0].stage.alive(),
            "索引里说完成也不能把日志里在跑的改成完成"
        );
    }

    #[test]
    fn codex_home_env_overrides_default_root() {
        let home = PathBuf::from("C:\\Users\\tester");
        let previous = std::env::var_os("CODEX_HOME");
        // 没设 CODEX_HOME 时就是 <home>\.codex。
        std::env::remove_var("CODEX_HOME");
        assert_eq!(codex_home(&home), home.join(".codex"));
        // 设了就用它（Codex 官方的自定义数据根）。
        let custom = temp_root("codex-home");
        std::env::set_var("CODEX_HOME", &custom);
        assert_eq!(codex_home(&home), custom);
        match previous {
            Some(value) => std::env::set_var("CODEX_HOME", value),
            None => std::env::remove_var("CODEX_HOME"),
        }
    }

    /// `codex_roots` 写出来的那条 rollout 的完整路径（增量缓存测试要用）。
    fn codex_rollout_path(roots: &Roots) -> PathBuf {
        roots
            .codex
            .join("sessions")
            .join("2026")
            .join("11")
            .join("20")
            .join("rollout-2026-11-20T21-42-28-01a1f931-bd5c-7693-84d4-86ed8b87024a.jsonl")
    }

    #[test]
    fn title_is_collapsed_and_truncated() {
        // 多段提问只取第一段：后面的段落已经是正文，摊到岛上没有意义。
        let long = format!("  a\n\n\tb   {}", "字".repeat(400));
        assert_eq!(clean_title(&long), "a");
        // 单行太长时按 TITLE_CHARS 截断，行内空白压成一个空格。
        let one_line = format!("a  b   {}", "字".repeat(400));
        let title = clean_title(&one_line);
        assert!(title.starts_with("a b 字"), "{title}");
        assert_eq!(title.chars().count(), TITLE_CHARS);
        assert_eq!(clean_title("  \n  "), "");
        // 会话 id、纯链接都不当标题，交给调用方退回项目名。
        assert_eq!(
            clean_title("session-6d4a6714-fd2f-4db1-95f1-079a40fc1234"),
            ""
        );
        assert_eq!(
            clean_title("https://github.com/Renly1994/xiaotang-daozai"),
            ""
        );
        assert_eq!(clean_title("https://example.com/a 看下这个"), "看下这个");
    }

    #[test]
    fn last_segment_handles_both_separators() {
        assert_eq!(last_segment("D:\\proj\\demo"), "demo");
        assert_eq!(last_segment("D:/proj/demo/"), "demo");
        assert_eq!(last_segment(""), "");
        assert_eq!(last_segment("demo"), "demo");
    }

    /// 真机实测用：只在手动指定时跑（`cargo test --lib task_scan -- --ignored --nocapture`）。
    #[test]
    #[ignore]
    fn live_scan() {
        let roots = Roots::real();
        // 默认 30 分钟窗口；想连历史数据一起看（比如 Claude 的旧会话）就设 DAOZAI_LIVE_KEEP=1000000。
        let keep = std::env::var("DAOZAI_LIVE_KEEP")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(30);
        let now = now_ms();
        let cfg = ScanConfig {
            sources: [true, true, true],
            keep_minutes: keep,
            now_ms: now,
        };
        let items = scan(&roots, &cfg);
        println!("roots = {roots:?}");
        println!("keep_minutes={keep} items={}", items.len());
        for it in &items {
            let progress = it
                .progress
                .map(|p| format!("{:.0}%", p * 100.0))
                .unwrap_or_else(|| "无".to_string());
            let idle_min = now.saturating_sub(it.updated_ms) / 60_000;
            println!(
                "{} {:<6} 进度={:<4} 本轮={:>4.1}分 {:>6.1}t/s {:>7}tok 更新={}分钟前 | {} | {} | {} | {} | 父={}",
                it.source.short(),
                it.stage.label(),
                progress,
                it.turn_ms as f64 / 60_000.0,
                it.rate,
                it.output_tokens,
                idle_min,
                it.project,
                it.model,
                it.id,
                it.title,
                it.parent.as_deref().unwrap_or("—")
            );
            if let Some(log) = &it.log {
                println!("    log = {}", log.display());
            }
        }
        // 岛上收起时看的就是这两个数：全局总速度，以及每条父会话的「父 + 子」合计。
        println!(
            "总速度 = {:.1} t/s（alive {} 条 / 共 {} 条）",
            total_rate(&items),
            items.iter().filter(|it| it.stage.alive()).count(),
            items.len()
        );
        for it in items.iter().filter(|it| it.parent.is_none()) {
            let children: Vec<&TaskItem> = items
                .iter()
                .filter(|child| child.parent.as_deref() == it.id.split_once(':').map(|(_, id)| id))
                .collect();
            if children.is_empty() {
                continue;
            }
            println!(
                "  {} 父自身 {:>6.1} + {} 个子 = {:>6.1} t/s | {}",
                it.id,
                it.rate,
                children.len(),
                rate_with_children(&items, &it.id),
                it.title
            );
        }
    }
}

#[test]
#[ignore = "Local diagnostic, only aggregate counts and timings are printed"]
fn ai_task_local_scan_probe() {
    let roots = Roots::real();
    let mut cache = ScanCache::new();
    let cfg = ScanConfig {
        sources: [false, true, false],
        keep_minutes: 30,
        now_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64,
    };
    for i in 0..21 {
        let before = cache.bytes_read;
        let start = Instant::now();
        let result = scan_with_cache(&roots, &cfg, &mut cache, None);
        let elapsed = start.elapsed().as_micros();
        let reports = result
            .iter()
            .filter(|t| t.meta.progress_source == "Pacer")
            .count();
        println!(
            "sample,{i},{elapsed},{},{},{}",
            cache.bytes_read - before,
            result.len(),
            reports
        );
    }
}
