//! 增量读取缓存（T05）：每个会话文件记住「读到哪、还有一个半行、解析到哪一步」，
//! 下一拍只读新增字节；文件回卷、被替换、轮换时整份重来。
//!
//! 约束（方案第 3.3 节）：
//! - 只读，不写、不锁、不改任何会话文件。
//! - 空闲时不得重读没有变化的文件（长度和 mtime 都没变就直接返回 None）。
//! - 单次读取有上限，几十 MB 的会话靠多拍追平，不阻塞扫描线程。
//! - 半行 JSON 留到下一拍拼，绝不把残行当坏数据丢掉。

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// 首次见到一个文件时最多读这么多；超过就只读头尾（中间那段认输，但不拖慢首屏）。
pub const FULL_READ_BYTES: u64 = 8 * 1024 * 1024;
/// 超大文件只读头这么多（session_meta / 首条提问都在开头）。
pub const HEAD_BYTES: u64 = 512 * 1024;
/// 超大文件只读尾这么多（当前状态在末尾）。
pub const TAIL_BYTES: u64 = 4 * 1024 * 1024;
/// 单次增量读取上限：一拍读不完就下一拍继续。
pub const MAX_DELTA_BYTES: u64 = 4 * 1024 * 1024;
/// 半行最多留这么长，超了直接丢掉（一行大到这个程度本身就该跳）。
pub const PARTIAL_MAX_BYTES: usize = 8 * 1024 * 1024;

/// 文件的「身份」：长度 + mtime。两者都没变就认为没有新内容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStat {
    pub len: u64,
    pub mtime_ms: i64,
}

/// 增量读取的结果。
#[derive(Clone, Debug, Default)]
pub struct Delta {
    /// 只含**完整行**的文本（结尾一定带换行或为空）。
    pub text: String,
    /// 整份重来：调用方原有的解析状态已经被清掉。
    pub rebuilt: bool,
    /// 第一次见到这个文件。
    pub fresh: bool,
    /// 还有没读完的字节（这一拍读到了上限）。
    pub more: bool,
}

/// 一个文件的缓存：读到的位置、半行尾巴、调用方自己的解析状态。
#[derive(Clone, Debug)]
pub struct CachedLog<A> {
    /// 下一次从这里开始读。
    pub offset: u64,
    pub len: u64,
    pub mtime_ms: i64,
    /// 还没拼成整行的那一截。
    pub partial: String,
    /// 调用方放的解析状态（轮次账本等）。
    pub state: A,
    pub first_seen_ms: i64,
    pub last_seen_ms: i64,
    /// 这个文件被真正读过几次（诊断用）。
    pub reads: u32,
    /// 出现过回卷 / 替换的次数（诊断用）。
    pub rebuilds: u32,
}

/// 按路径缓存的增量读取器。`A` 由调用方定义，必须能 `Default`（重建时清空）。
#[derive(Debug)]
pub struct FileCache<A> {
    logs: HashMap<PathBuf, CachedLog<A>>,
    discovery: Option<(PathBuf, i64, i64)>,
    #[cfg(windows)]
    watch: Option<DirectoryWatch>,
    /// 最多同时缓存多少个文件，超了按最久没活动的淘汰。
    max_files: usize,
    /// 累计读盘字节数，测试和诊断都用得上。
    pub bytes_read: u64,
}

impl<A> Default for FileCache<A> {
    fn default() -> Self {
        Self {
            logs: HashMap::new(),
            discovery: None,
            #[cfg(windows)]
            watch: None,
            max_files: 512,
            bytes_read: 0,
        }
    }
}

impl<A> FileCache<A> {
    pub fn new() -> Self {
        Self::default()
    }

    // Only rescan history on directory changes or occasional reconciliation. Active files are always checked.
    pub fn active_paths(&mut self, root: &Path, now: i64, retention: i64) -> Option<Vec<PathBuf>> {
        let same = self
            .discovery
            .as_ref()
            .is_some_and(|(path, _, _)| path == root);
        #[cfg(windows)]
        let changed = {
            if !same {
                self.watch = DirectoryWatch::open(root);
            }
            self.watch.as_ref().is_some_and(DirectoryWatch::changed)
        };
        #[cfg(not(windows))]
        let changed = false;
        let interval = if cfg!(windows) { 15_000 } else { 3_000 };
        if !changed
            && same
            && self.discovery.as_ref().is_some_and(|(_, last, keep)| {
                (0..interval).contains(&now.saturating_sub(*last)) && *keep == retention
            })
        {
            return Some(
                self.logs
                    .keys()
                    .filter(|p| p.starts_with(root))
                    .cloned()
                    .collect(),
            );
        }
        #[cfg(windows)]
        if self.watch.is_none() {
            self.watch = DirectoryWatch::open(root);
        }
        self.discovery = Some((root.to_owned(), now, retention));
        None
    }

    pub fn len(&self) -> usize {
        self.logs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.logs.is_empty()
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.logs.contains_key(path)
    }

    pub fn state(&self, path: &Path) -> Option<&A> {
        self.logs.get(path).map(|log| &log.state)
    }

    pub fn state_mut(&mut self, path: &Path) -> Option<&mut A> {
        self.logs.get_mut(path).map(|log| &mut log.state)
    }

    pub fn log(&self, path: &Path) -> Option<&CachedLog<A>> {
        self.logs.get(path)
    }

    /// 丢掉不需要的文件（源被关掉、文件被删、太久没活动）。返回丢掉的条数。
    pub fn prune(&mut self, mut keep: impl FnMut(&Path, &CachedLog<A>) -> bool) -> usize {
        let before = self.logs.len();
        self.logs.retain(|path, log| keep(path, log));
        before - self.logs.len()
    }

    /// 只按路径丢掉一条（源关闭时用）。
    pub fn forget(&mut self, path: &Path) -> bool {
        self.logs.remove(path).is_some()
    }
}

impl<A: Default> FileCache<A> {
    /// 读一个新文件，或读它的新增部分。
    ///
    /// - 没有变化 → `None`（空闲时不重读）。
    /// - 首次见到 / 长度变小（回卷、替换、轮换）→ `rebuilt = true`，`state` 已重置。
    /// - 追加 → 只读新增字节，半行留到下一拍。
    pub fn read(&mut self, path: &Path, stat: &FileStat, now_ms: i64) -> Option<Delta> {
        let fresh = !self.logs.contains_key(path);
        if fresh {
            self.logs.insert(
                path.to_path_buf(),
                CachedLog {
                    offset: 0,
                    len: 0,
                    mtime_ms: -1,
                    partial: String::new(),
                    state: A::default(),
                    first_seen_ms: now_ms,
                    last_seen_ms: now_ms,
                    reads: 0,
                    rebuilds: 0,
                },
            );
            if self.logs.len() > self.max_files {
                self.evict_idlest(path);
            }
        }
        let log = self.logs.get_mut(path)?;
        log.last_seen_ms = now_ms;
        if !fresh && log.len == stat.len && log.mtime_ms == stat.mtime_ms && log.offset >= stat.len
        {
            // 长度和 mtime 都没变：这一拍不用碰磁盘。
            return None;
        }
        let rewritten = log.len == stat.len && log.mtime_ms != stat.mtime_ms;
        log.mtime_ms = stat.mtime_ms;
        log.len = stat.len;
        log.reads = log.reads.saturating_add(1);

        // 首次见到，或者文件变短了（回卷 / 被替换 / 轮换）：整份重来。
        if fresh || rewritten || stat.len < log.offset {
            let text = match read_whole(path, stat.len) {
                Some(text) => text,
                None => {
                    log.offset = 0;
                    return None;
                }
            };
            log.offset = stat.len;
            log.partial.clear();
            log.state = A::default();
            if !fresh {
                log.rebuilds = log.rebuilds.saturating_add(1);
            }
            let (complete, partial) = split_complete(&text);
            log.partial = partial;
            self.bytes_read = self.bytes_read.saturating_add(text.len() as u64);
            return Some(Delta {
                text: complete,
                rebuilt: true,
                fresh,
                more: false,
            });
        }

        // 追加：只读新增部分。拍读到上限就留在下一拍继续。
        let from = log.offset;
        let want = stat.len.saturating_sub(from).min(MAX_DELTA_BYTES);
        if want == 0 {
            return None;
        }
        let (raw, consumed) = read_from(path, from, want)?;
        log.offset = from + consumed;
        let mut joined = std::mem::take(&mut log.partial);
        joined.push_str(&raw);
        let (complete, partial) = split_complete(&joined);
        log.partial = if partial.len() > PARTIAL_MAX_BYTES {
            String::new()
        } else {
            partial
        };
        self.bytes_read = self.bytes_read.saturating_add(consumed);
        Some(Delta {
            text: complete,
            rebuilt: false,
            fresh: false,
            // 还没读到文件末尾：这一拍撞到上限了，下一拍接着读。
            more: log.offset < stat.len,
        })
    }

    fn evict_idlest(&mut self, keep: &Path) {
        let victim = self
            .logs
            .iter()
            .filter(|(path, _)| path.as_path() != keep)
            .min_by_key(|(_, log)| log.last_seen_ms)
            .map(|(path, _)| path.clone());
        if let Some(victim) = victim {
            self.logs.remove(&victim);
        }
    }
}

/// 当前文件的身份（长度 + mtime）。拿不到给 None。
pub fn stat_of(path: &Path) -> Option<FileStat> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis() as i64;
    Some(FileStat {
        len: meta.len(),
        mtime_ms: mtime,
    })
}

/// 把一段文本切成「完整行」和「最后那一截残行」。
fn split_complete(text: &str) -> (String, String) {
    match text.rfind('\n') {
        Some(idx) => {
            let cut = idx + 1;
            (text[..cut].to_string(), text[cut..].to_string())
        }
        None => (String::new(), text.to_string()),
    }
}

/// 首次读到 / 整份重来：小文件整份读，超大文件读头尾（中间那段认输）。
fn read_whole(path: &Path, len: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    if len <= FULL_READ_BYTES {
        let mut buf = Vec::with_capacity(len as usize);
        file.read_to_end(&mut buf).ok()?;
        return Some(String::from_utf8_lossy(&buf).into_owned());
    }
    let mut head = vec![0u8; HEAD_BYTES.min(len) as usize];
    file.read_exact(&mut head).ok()?;
    let head = String::from_utf8_lossy(&head).into_owned();
    // 头部最后一行可能是切开的：只留到最后一个换行。
    let head = match head.rfind('\n') {
        Some(idx) => head[..idx].to_string(),
        None => String::new(),
    };
    let tail_len = TAIL_BYTES.min(len.saturating_sub(HEAD_BYTES));
    let start = len.saturating_sub(tail_len);
    let mut tail = vec![0u8; tail_len as usize];
    file.seek(SeekFrom::Start(start)).ok()?;
    file.read_exact(&mut tail).ok()?;
    let tail = String::from_utf8_lossy(&tail).into_owned();
    // 尾部第一行也多半是残行，丢掉；残行丢错也无非少一条事件。
    let tail = match tail.find('\n') {
        Some(idx) => tail[idx + 1..].to_string(),
        None => String::new(),
    };
    Some(format!("{head}\n{tail}"))
}

/// 读 `[from, from + want)`，返回（文本，实际消费的字节数）。
fn read_from(path: &Path, from: u64, want: u64) -> Option<(String, u64)> {
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::with_capacity(want.min(1024 * 1024) as usize);
    let read = file.take(want).read_to_end(&mut buf).ok()?;
    Some((String::from_utf8_lossy(&buf).into_owned(), read as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    fn temp_dir(tag: &str) -> PathBuf {
        let unique = format!(
            "daozai-task-cache-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let dir = std::env::temp_dir().join(unique);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn append(path: &Path, body: &str) {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("能打开临时文件");
        file.write_all(body.as_bytes()).expect("能写入临时文件");
        file.flush().expect("能 flush");
    }

    /// 简单的解析状态：累计见过多少整行、多少字节。
    #[derive(Default, Debug, PartialEq)]
    struct Counter {
        lines: u32,
        chars: usize,
    }

    #[test]
    fn unchanged_file_is_not_read_again() {
        let dir = temp_dir("unchanged");
        let path = dir.join("rollout.jsonl");
        append(&path, "{\"a\":1}\n");
        let mut cache: FileCache<Counter> = FileCache::new();
        let stat = stat_of(&path).expect("有 stat");
        let first = cache.read(&path, &stat, 1_000).expect("首次一定有内容");
        assert!(first.fresh && first.rebuilt);
        assert_eq!(first.text, "{\"a\":1}\n");
        let stat = stat_of(&path).expect("有 stat");
        assert!(
            cache.read(&path, &stat, 2_000).is_none(),
            "长度和 mtime 都没变就不许再读盘"
        );
    }

    #[test]
    fn append_only_returns_new_lines() {
        let dir = temp_dir("append");
        let path = dir.join("rollout.jsonl");
        append(&path, "one\ntwo\n");
        let mut cache: FileCache<Counter> = FileCache::new();
        let stat = stat_of(&path).unwrap();
        assert_eq!(cache.read(&path, &stat, 1_000).unwrap().text, "one\ntwo\n");
        append(&path, "three\n");
        let stat = stat_of(&path).unwrap();
        let delta = cache.read(&path, &stat, 2_000).expect("有新增");
        assert_eq!(delta.text, "three\n", "只给新增的那一行");
        assert!(!delta.rebuilt);
    }

    #[test]
    fn half_written_line_waits_for_the_rest() {
        let dir = temp_dir("partial");
        let path = dir.join("rollout.jsonl");
        append(&path, "{\"complete\":true}\n{\"half\":");
        let mut cache: FileCache<Counter> = FileCache::new();
        let stat = stat_of(&path).unwrap();
        let first = cache.read(&path, &stat, 1_000).expect("有内容");
        assert_eq!(first.text, "{\"complete\":true}\n", "半行不许当整行交出去");
        append(&path, "\"done\"}\n");
        let stat = stat_of(&path).unwrap();
        let second = cache.read(&path, &stat, 2_000).expect("有新增");
        assert_eq!(
            second.text, "{\"half\":\"done\"}\n",
            "补齐之后拼成整行，前面的残行不许丢"
        );
    }

    #[test]
    fn shrink_rebuilds_and_resets_state() {
        let dir = temp_dir("shrink");
        let path = dir.join("rollout.jsonl");
        append(&path, "aaaaaaaaaa\nbbbbbbbbbb\n");
        let mut cache: FileCache<Counter> = FileCache::new();
        let stat = stat_of(&path).unwrap();
        cache.read(&path, &stat, 1_000).expect("首次");
        if let Some(state) = cache.state_mut(&path) {
            state.lines = 2;
        }
        // 文件被替换成更短的内容（轮换 / 重写）。
        fs::write(&path, "new\n").unwrap();
        let stat = stat_of(&path).unwrap();
        let delta = cache.read(&path, &stat, 2_000).expect("回卷要有结果");
        assert!(delta.rebuilt, "长度变小必须整份重来");
        assert_eq!(delta.text, "new\n");
        let state = cache.state(&path).expect("有状态");
        assert_eq!(*state, Counter::default(), "回卷要清掉旧解析状态");
        assert_eq!(cache.log(&path).unwrap().rebuilds, 1);
    }

    #[test]
    fn big_append_is_read_in_bounded_chunks() {
        let dir = temp_dir("chunk");
        let path = dir.join("rollout.jsonl");
        append(&path, "start\n");
        let mut cache: FileCache<Counter> = FileCache::new();
        let stat = stat_of(&path).unwrap();
        cache.read(&path, &stat, 1_000).unwrap();
        // 造一块比单次上限更大的追加内容。
        let line = format!("{}\n", "x".repeat(1024));
        let mut body = String::new();
        while body.len() as u64 <= MAX_DELTA_BYTES {
            body.push_str(&line);
        }
        append(&path, &body);
        let before = cache.bytes_read;
        let stat = stat_of(&path).unwrap();
        let delta = cache.read(&path, &stat, 2_000).expect("有新增");
        let read = cache.bytes_read - before;
        assert!(
            read <= MAX_DELTA_BYTES,
            "一拍读盘不得超过上限：{read} > {MAX_DELTA_BYTES}"
        );
        assert!(read < stat.len, "超过上限的部分留给下一拍，这一拍只读一段");
        let seen = delta.text.len() as u64 + cache.log(&path).unwrap().partial.len() as u64;
        assert_eq!(seen, read, "读到的字节要么是整行要么留在半行里");
    }

    #[test]
    fn prune_drops_closed_sources() {
        let dir = temp_dir("prune");
        let a = dir.join("a.jsonl");
        let b = dir.join("b.jsonl");
        append(&a, "a\n");
        append(&b, "b\n");
        let mut cache: FileCache<Counter> = FileCache::new();
        let (sa, sb) = (stat_of(&a).unwrap(), stat_of(&b).unwrap());
        cache.read(&a, &sa, 1_000).unwrap();
        cache.read(&b, &sb, 1_000).unwrap();
        assert_eq!(cache.len(), 2);
        // 只留 a：b 那条必须彻底消失，源关掉之后不许复活。
        let dropped = cache.prune(|path, _| path == a.as_path());
        assert_eq!(dropped, 1);
        assert!(cache.contains(&a));
        assert!(!cache.contains(&b));
        assert!(cache.state(&b).is_none());
    }
}

// Owned kernel notification handle, never cloned. The scan mutex serializes access across workers.
#[cfg(windows)]
#[derive(Debug)]
struct DirectoryWatch(usize);
#[cfg(windows)]
impl DirectoryWatch {
    fn open(root: &Path) -> Option<Self> {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Storage::FileSystem::*;
        let wide: Vec<_> = root.as_os_str().encode_wide().chain([0]).collect();
        let handle = unsafe {
            FindFirstChangeNotificationW(
                windows::core::PCWSTR(wide.as_ptr()),
                true,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME,
            )
        }
        .ok()?;
        Some(Self(handle.0 as usize))
    }
    fn handle(&self) -> windows::Win32::Foundation::HANDLE {
        windows::Win32::Foundation::HANDLE(self.0 as _)
    }
    fn changed(&self) -> bool {
        use windows::Win32::{
            Foundation::WAIT_OBJECT_0, Storage::FileSystem::FindNextChangeNotification,
            System::Threading::WaitForSingleObject,
        };
        unsafe {
            if WaitForSingleObject(self.handle(), 0) != WAIT_OBJECT_0 {
                return false;
            }
            let _ = FindNextChangeNotification(self.handle());
        }
        true
    }
}
#[cfg(windows)]
impl Drop for DirectoryWatch {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Storage::FileSystem::FindCloseChangeNotification(self.handle());
        }
    }
}
