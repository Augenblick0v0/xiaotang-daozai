//! 只读轮次索引（T05）：在能读的时候顺手拿「当前轮次、父子关系、标题」，
//! 读不到就立刻退回纯日志判断——不建库、不迁移、不改 WAL、不写任何一行。
//!
//! 实测结构（2026-12-13 本机 Codex 0.177.1）：
//! - `state_5.sqlite`：`threads(id, title, cwd, model, originator, updated_at_ms, rollout_path, archived)`、
//!   `thread_spawn_edges(parent_thread_id, child_thread_id, status)`。
//! - `thread_history_1.sqlite`：`thread_turns(thread_id, turn_id, status, started_at, completed_at,
//!   error_json, rollout_ordinal, root_turn_id, …)`，`status` 实测有 `inProgress` / `completed`。
//!
//! 这些结构随时可能变，所以先按 `pragma table_info` 判能力：缺表、缺列、忙、权限不足一律降级。

use std::collections::{HashMap, HashSet};

/// Codex 状态库文件名。
pub const STATE_DB: &str = "state_5.sqlite";
/// Codex 轮次历史库文件名。
pub const HISTORY_DB: &str = "thread_history_1.sqlite";

/// 索引里的一条会话。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IndexThread {
    pub thread_id: String,
    pub title: String,
    pub cwd: String,
    pub model: String,
    pub originator: String,
    pub updated_ms: i64,
    pub rollout_path: String,
    pub archived: bool,
}

/// 索引里的一轮。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnRow {
    pub thread_id: String,
    pub turn_id: String,
    /// `inProgress` / `completed` / 其它客户端自定义值，照抄不解释。
    pub status: String,
    pub started_ms: i64,
    pub completed_ms: Option<i64>,
    pub had_error: bool,
    pub ordinal: i64,
}

impl TurnRow {
    pub fn in_progress(&self) -> bool {
        self.status.eq_ignore_ascii_case("inProgress")
            || self.status.eq_ignore_ascii_case("in_progress")
    }

    pub fn completed(&self) -> bool {
        self.status.eq_ignore_ascii_case("completed")
    }
}

/// 一次索引读取的结果快照。
#[derive(Clone, Debug, Default)]
pub struct IndexSnapshot {
    pub threads: HashMap<String, IndexThread>,
    /// 子 → 父。
    pub parent_of: HashMap<String, String>,
    /// 父 → 子（顺序按读到的顺序）。
    pub children_of: HashMap<String, Vec<String>>,
    /// 线程 → 轮次（按 ordinal 升序）。
    pub turns: HashMap<String, Vec<TurnRow>>,
    /// 诊断：这次读到了什么、缺了什么。默认脱敏，只写结构不写内容。
    pub note: String,
}

impl IndexSnapshot {
    pub fn is_empty(&self) -> bool {
        self.threads.is_empty() && self.turns.is_empty() && self.parent_of.is_empty()
    }

    pub fn latest_turn(&self, thread_id: &str) -> Option<&TurnRow> {
        self.turns.get(thread_id)?.last()
    }

    /// 当前开着的轮次：同一条会话里状态是 inProgress 的最新一轮。
    pub fn open_turn(&self, thread_id: &str) -> Option<&TurnRow> {
        self.turns
            .get(thread_id)?
            .iter()
            .rev()
            .find(|turn| turn.in_progress())
    }

    pub fn parent(&self, thread_id: &str) -> Option<&str> {
        self.parent_of.get(thread_id).map(String::as_str)
    }

    /// 会话级标题（索引里那份可能是模型生成的），拿不到给空串。
    pub fn title(&self, thread_id: &str) -> &str {
        self.threads
            .get(thread_id)
            .map(|thread| thread.title.as_str())
            .unwrap_or("")
    }

    pub fn originator(&self, thread_id: &str) -> &str {
        self.threads
            .get(thread_id)
            .map(|thread| thread.originator.as_str())
            .unwrap_or("")
    }
}

/// 索引可用性。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexState {
    /// 读到了可用的行。
    Ready,
    /// 结构不认识（缺表 / 缺关键列 / 版本变了）：立刻退回日志，隔一会儿再探。
    Unsupported,
    /// 被锁 / 忙：这次不用，稍后再试。
    Busy,
    /// 文件不在或没权限。
    Missing,
}

impl IndexState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ready => "可用",
            Self::Unsupported => "结构不支持",
            Self::Busy => "忙",
            Self::Missing => "读不到",
        }
    }
}

/// 一次探测的完整结果。
#[derive(Clone, Debug)]
pub struct IndexProbe {
    pub state: IndexState,
    pub snapshot: IndexSnapshot,
    pub reason: String,
    pub at_ms: i64,
}

impl IndexProbe {
    fn fallback(state: IndexState, reason: impl Into<String>, at_ms: i64) -> Self {
        Self {
            state,
            snapshot: IndexSnapshot::default(),
            reason: reason.into(),
            at_ms,
        }
    }

    /// 只有 Ready 且真的读到东西才值得拿去合并。
    pub fn usable(&self) -> bool {
        self.state == IndexState::Ready && !self.snapshot.is_empty()
    }
}

/// 纯函数：把查到的三张表拼成快照。空 id、自环、孤儿都在这里挡掉。
pub fn build_snapshot(
    threads: Vec<IndexThread>,
    edges: Vec<(String, String, String)>,
    turns: Vec<TurnRow>,
) -> IndexSnapshot {
    let mut snapshot = IndexSnapshot::default();
    for thread in threads {
        if thread.thread_id.trim().is_empty() {
            continue;
        }
        snapshot.threads.insert(thread.thread_id.clone(), thread);
    }
    for (parent, child, _status) in edges {
        if parent.is_empty() || child.is_empty() || parent == child {
            // 自己登记自己、缺一端：坏数据，不当父子。
            continue;
        }
        if snapshot.parent_of.contains_key(&child) {
            continue;
        }
        snapshot
            .parent_of
            .entry(child.clone())
            .or_insert(parent.clone());
        snapshot.children_of.entry(parent).or_default().push(child);
    }
    for turn in turns {
        if turn.thread_id.is_empty() || turn.turn_id.is_empty() {
            continue;
        }
        snapshot
            .turns
            .entry(turn.thread_id.clone())
            .or_default()
            .push(turn);
    }
    for list in snapshot.turns.values_mut() {
        list.sort_by_key(|turn| turn.ordinal);
        // 同一个 turn_id 出现两次（重写 / 重放）只留最后一条。
        let mut seen: HashSet<String> = HashSet::new();
        list.reverse();
        list.retain(|turn| seen.insert(turn.turn_id.clone()));
        list.reverse();
    }
    snapshot
}

/// 路径是否在指定根下面。忽略 Windows 长路径前缀与大小写。
pub fn path_under(root: &str, path: &str) -> bool {
    let norm = |text: &str| -> String {
        let text = text.trim();
        let text = text.strip_prefix(r"\\?\").unwrap_or(text);
        text.replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    let root = norm(root);
    if root.is_empty() {
        return false;
    }
    let path = norm(path);
    path == root || path.starts_with(&format!("{root}\\"))
}

/// 秒 → 毫秒（索引里的 started_at / completed_at 是秒）。
#[allow(dead_code)]
fn secs_to_ms(value: i64) -> i64 {
    value.saturating_mul(1000)
}

#[cfg(windows)]
mod imp {
    use super::*;
    use rusqlite::{Connection, OpenFlags};
    use std::path::Path;
    use std::time::Duration;

    /// 只读打开：不加写锁、不建库、不跑迁移、不改 WAL 设置。
    fn open_ro(path: &Path) -> Result<Connection, (IndexState, String)> {
        if !path.is_file() {
            return Err((IndexState::Missing, format!("{} 不存在", path.display())));
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)
            .map_err(|err| (IndexState::Missing, format!("打不开：{err}")))?;
        // 只等一小会儿：扫描线程不能为了索引卡住。
        let _ = conn.busy_timeout(Duration::from_millis(120));
        Ok(conn)
    }

    fn columns(conn: &Connection, table: &str) -> HashSet<String> {
        let mut out = HashSet::new();
        let Ok(mut stmt) = conn.prepare(&format!("pragma table_info({table})")) else {
            return out;
        };
        let Ok(mut rows) = stmt.query([]) else {
            return out;
        };
        while let Ok(Some(row)) = rows.next() {
            if let Ok(name) = row.get::<_, String>(1) {
                out.insert(name);
            }
        }
        out
    }

    fn pick(cols: &HashSet<String>, name: &str) -> String {
        if cols.contains(name) {
            name.to_string()
        } else {
            "NULL".to_string()
        }
    }

    fn text(row: &rusqlite::Row<'_>, idx: usize) -> String {
        row.get::<_, Option<String>>(idx)
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    fn int(row: &rusqlite::Row<'_>, idx: usize) -> i64 {
        row.get::<_, Option<i64>>(idx).ok().flatten().unwrap_or(0)
    }

    fn read_threads(conn: &Connection, root: &str, snapshot: &mut IndexSnapshot) -> usize {
        let cols = columns(conn, "threads");
        if !cols.contains("id") {
            return 0;
        }
        let sql = format!(
            "SELECT id, {}, {}, {}, {}, {}, {}, {} FROM threads ORDER BY {} DESC LIMIT 400",
            pick(&cols, "title"),
            pick(&cols, "cwd"),
            pick(&cols, "model"),
            pick(&cols, "originator"),
            pick(&cols, "updated_at_ms"),
            pick(&cols, "rollout_path"),
            pick(&cols, "archived"),
            if cols.contains("updated_at_ms") {
                "updated_at_ms"
            } else {
                "rowid"
            }
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            return 0;
        };
        let Ok(mut rows) = stmt.query([]) else {
            return 0;
        };
        let mut read = 0usize;
        while let Ok(Some(row)) = rows.next() {
            let thread = IndexThread {
                thread_id: text(row, 0),
                title: text(row, 1),
                cwd: text(row, 2),
                model: text(row, 3),
                originator: text(row, 4),
                updated_ms: int(row, 5),
                rollout_path: text(row, 6),
                archived: int(row, 7) != 0,
            };
            if thread.thread_id.is_empty() {
                continue;
            }
            // 索引里记着别的根的会话（自定义 CODEX_HOME、旧目录）：不认。
            if !thread.rollout_path.is_empty() && !path_under(root, &thread.rollout_path) {
                continue;
            }
            snapshot.threads.insert(thread.thread_id.clone(), thread);
            read += 1;
        }
        read
    }

    fn read_edges(conn: &Connection, snapshot: &mut IndexSnapshot) -> usize {
        let cols = columns(conn, "thread_spawn_edges");
        if !cols.contains("parent_thread_id") || !cols.contains("child_thread_id") {
            return 0;
        }
        let sql = format!(
            "SELECT parent_thread_id, child_thread_id, {} FROM thread_spawn_edges LIMIT 4000",
            pick(&cols, "status")
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            return 0;
        };
        let Ok(mut rows) = stmt.query([]) else {
            return 0;
        };
        let mut edges = Vec::new();
        let mut read = 0usize;
        while let Ok(Some(row)) = rows.next() {
            let parent = text(row, 0);
            let child = text(row, 1);
            if parent.is_empty() || child.is_empty() || parent == child {
                continue;
            }
            edges.push((parent, child, text(row, 2)));
            read += 1;
        }
        let merged = build_snapshot(Vec::new(), edges, Vec::new());
        snapshot.parent_of.extend(merged.parent_of);
        snapshot.children_of.extend(merged.children_of);
        read
    }

    fn read_turns(
        conn: &Connection,
        want: &HashSet<String>,
        snapshot: &mut IndexSnapshot,
    ) -> usize {
        let cols = columns(conn, "thread_turns");
        if !cols.contains("thread_id") || !cols.contains("turn_id") || !cols.contains("status") {
            return 0;
        }
        let sql = format!(
            "SELECT thread_id, turn_id, status, {}, {}, {}, {} FROM thread_turns \
             ORDER BY {} DESC LIMIT 800",
            pick(&cols, "started_at"),
            pick(&cols, "completed_at"),
            pick(&cols, "error_json"),
            pick(&cols, "rollout_ordinal"),
            if cols.contains("rollout_ordinal") {
                "rollout_ordinal"
            } else {
                "rowid"
            }
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            return 0;
        };
        let Ok(mut rows) = stmt.query([]) else {
            return 0;
        };
        let mut turns = Vec::new();
        let mut read = 0usize;
        while let Ok(Some(row)) = rows.next() {
            let thread_id = text(row, 0);
            // 只关心日志里确实存在的会话：别的历史行不必读进内存。
            if !want.contains(&thread_id) {
                continue;
            }
            let completed = int(row, 4);
            let error = text(row, 5);
            turns.push(TurnRow {
                thread_id,
                turn_id: text(row, 1),
                status: text(row, 2),
                started_ms: secs_to_ms(int(row, 3)),
                completed_ms: (completed > 0).then(|| secs_to_ms(completed)),
                had_error: !error.trim().is_empty() && error.trim() != "null",
                ordinal: int(row, 6),
            });
            read += 1;
        }
        let merged = build_snapshot(Vec::new(), Vec::new(), turns);
        for (thread_id, list) in merged.turns {
            snapshot.turns.entry(thread_id).or_default().extend(list);
        }
        for list in snapshot.turns.values_mut() {
            list.sort_by_key(|turn| turn.ordinal);
        }
        read
    }

    /// 读一次索引。`codex_home` 是选定的数据根，`want` 是日志里已经发现的线程 id。
    pub fn probe(codex_home: &Path, want: &HashSet<String>, now_ms: i64) -> IndexProbe {
        if want.is_empty() {
            // 没有活跃会话就不碰数据库——方案要求「仅对活跃范围查询」。
            return IndexProbe::fallback(IndexState::Missing, "没有活跃会话，跳过索引", now_ms);
        }
        let root = codex_home.to_string_lossy().to_string();
        let mut snapshot = IndexSnapshot::default();
        let mut notes: Vec<String> = Vec::new();
        let mut state = IndexState::Unsupported;

        let state_path = codex_home.join(STATE_DB);
        match open_ro(&state_path) {
            Ok(conn) => {
                let threads = read_threads(&conn, &root, &mut snapshot);
                let edges = read_edges(&conn, &mut snapshot);
                if threads > 0 {
                    state = IndexState::Ready;
                }
                notes.push(format!("threads={threads} edges={edges}"));
                if threads == 0 {
                    notes.push("state 库没有可用行".to_string());
                }
            }
            Err((why, reason)) => {
                notes.push(format!("state 库：{reason}"));
                state = why;
            }
        }

        let history_path = codex_home.join(HISTORY_DB);
        match open_ro(&history_path) {
            Ok(conn) => {
                let turns = read_turns(&conn, want, &mut snapshot);
                notes.push(format!("turns={turns}"));
                if turns > 0 {
                    state = IndexState::Ready;
                }
            }
            Err((why, reason)) => {
                notes.push(format!("history 库：{reason}"));
                if state != IndexState::Ready {
                    state = why;
                }
            }
        }

        // 只有能追到一个父的会话才保留父子边，避免把无关会话连成一串。
        snapshot
            .parent_of
            .retain(|child, parent| !child.is_empty() && !parent.is_empty() && child != parent);

        IndexProbe {
            state,
            snapshot,
            reason: notes.join(" | "),
            at_ms: now_ms,
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    use std::path::Path;

    /// 非 Windows 目标上不接 SQLite（Cargo 只在 windows 目标下带 rusqlite）。
    pub fn probe(_codex_home: &Path, _want: &HashSet<String>, now_ms: i64) -> IndexProbe {
        IndexProbe::fallback(IndexState::Unsupported, "当前目标没有 SQLite 支持", now_ms)
    }
}

pub use imp::probe;

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(id: &str, title: &str, updated: i64) -> IndexThread {
        IndexThread {
            thread_id: id.to_string(),
            title: title.to_string(),
            updated_ms: updated,
            ..IndexThread::default()
        }
    }

    fn turn(thread: &str, id: &str, status: &str, ordinal: i64) -> TurnRow {
        TurnRow {
            thread_id: thread.to_string(),
            turn_id: id.to_string(),
            status: status.to_string(),
            ordinal,
            ..TurnRow::default()
        }
    }

    #[test]
    fn snapshot_keeps_latest_and_open_turn() {
        let snapshot = build_snapshot(
            vec![thread("t1", "改一下任务页", 100)],
            vec![("t1".into(), "t2".into(), "open".into())],
            vec![
                turn("t1", "a", "completed", 5),
                turn("t1", "b", "inProgress", 6),
                turn("t1", "c", "completed", 4),
            ],
        );
        assert_eq!(
            snapshot.latest_turn("t1").map(|t| t.turn_id.as_str()),
            Some("b")
        );
        assert_eq!(
            snapshot.open_turn("t1").map(|t| t.turn_id.as_str()),
            Some("b")
        );
        assert_eq!(snapshot.parent("t2"), Some("t1"));
        assert_eq!(snapshot.title("t1"), "改一下任务页");
        assert_eq!(snapshot.originator("没有这个会话"), "");
    }

    #[test]
    fn bad_edges_and_duplicate_turns_are_dropped() {
        let snapshot = build_snapshot(
            Vec::new(),
            vec![
                ("p".into(), "p".into(), "open".into()),
                ("".into(), "c".into(), "open".into()),
                ("p".into(), "c".into(), "open".into()),
                ("p".into(), "c".into(), "open".into()),
            ],
            vec![
                turn("t1", "same", "completed", 1),
                turn("t1", "same", "inProgress", 2),
            ],
        );
        assert_eq!(snapshot.parent("p"), None, "自环不算父子");
        assert_eq!(snapshot.parent("c"), Some("p"));
        assert_eq!(snapshot.children_of.get("p").map(Vec::len), Some(1));
        let turns = snapshot.turns.get("t1").expect("有轮次");
        assert_eq!(turns.len(), 1, "同一 turn_id 只留一条");
        assert_eq!(turns[0].status, "inProgress", "后来居上");
    }

    #[test]
    fn path_under_handles_long_prefix_and_case() {
        let root = r"C:\Users\me\.codex";
        assert!(path_under(
            root,
            r"\\?\C:\Users\me\.codex\sessions\a\b.jsonl"
        ));
        assert!(path_under(root, r"c:/users/me/.codex/sessions/a/b.jsonl"));
        assert!(path_under(root, r"C:\Users\me\.codex"));
        assert!(!path_under(root, r"D:\other\.codex\sessions\a.jsonl"));
        assert!(!path_under("", r"C:\anything"));
    }

    #[cfg(windows)]
    #[test]
    fn probe_reads_a_real_sqlite_layout_read_only() {
        use rusqlite::Connection;
        let dir = std::env::temp_dir().join(format!(
            "daozai-task-index-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let state_path = dir.join(STATE_DB);
        let conn = Connection::open(&state_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE threads(id TEXT PRIMARY KEY, title TEXT, cwd TEXT, model TEXT, \
             originator TEXT, updated_at_ms INTEGER, rollout_path TEXT, archived INTEGER);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads VALUES('th1','改任务页','C:\\\\proj\\\\demo','gpt','orca_desktop', 1700000000000, ?1, 0)",
            rusqlite::params![state_path.with_file_name("deep").join("sessions").to_string_lossy()],
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TABLE thread_spawn_edges(parent_thread_id TEXT, child_thread_id TEXT, status TEXT);\
             INSERT INTO thread_spawn_edges VALUES('th1','th2','open');",
        )
        .unwrap();
        drop(conn);

        let history_path = dir.join(HISTORY_DB);
        let conn = Connection::open(&history_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE thread_turns(thread_id TEXT, turn_id TEXT, status TEXT, started_at INTEGER, \
             completed_at INTEGER, error_json TEXT, rollout_ordinal INTEGER);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO thread_turns VALUES('th2','turn-1','inProgress',1700000000,NULL,NULL,7)",
            [],
        )
        .unwrap();
        drop(conn);

        let mut want = HashSet::new();
        want.insert("th2".to_string());
        let probe = probe(&dir, &want, 1_700_000_100_000);
        assert_eq!(probe.state, IndexState::Ready, "{}", probe.reason);
        let open = probe
            .snapshot
            .open_turn("th2")
            .expect("索引里那一轮应当读出来");
        assert_eq!(open.turn_id, "turn-1");
        assert_eq!(open.started_ms, 1_700_000_000_000, "秒要换成毫秒");
        // 没有活跃会话时绝不碰库。
        let empty: HashSet<String> = HashSet::new();
        let skipped = super::probe(&dir, &empty, 1_700_000_100_000);
        assert!(!skipped.usable());
        // 库不存在：退回日志，而不是报错。
        let missing = super::probe(&dir.join("没有这个目录"), &want, 1_700_000_100_000);
        assert!(!missing.usable());
        assert_eq!(missing.state, IndexState::Missing);
    }
}
