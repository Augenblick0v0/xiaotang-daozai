//! Codex Hooks 只写任务状态，插件只获得可展示的字段。

use ring::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

const HOOK_LIMIT: u64 = 2 * 1024 * 1024;
const RECORD_LIMIT: u64 = 1024;
const MAX_RECORDS: usize = 128;
const MAX_TASKS: usize = 8;
const MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;
const ACTIVE_AGE_MS: i64 = 2 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Status {
    Running,
    WaitingApproval,
    Completed,
    Unknown,
}

#[derive(Deserialize)]
struct Hook {
    session_id: String,
    turn_id: Option<String>,
    hook_event_name: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    turn: Option<String>,
    status: Status,
    updated_at: i64,
    completed_at: Option<i64>,
    completed_turn: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Task {
    id: String,
    title: String,
    status: Status,
    updated_at: i64,
    completed_at: Option<i64>,
    #[serde(skip)]
    thread: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Snapshot {
    connected: bool,
    tasks: Vec<Task>,
}

impl Snapshot {
    fn task_url(&self, id: &str, now: i64) -> Option<String> {
        let task = self.tasks.iter().find(|task| task.id == id)?;
        if !fresh(task.updated_at, now) || !valid_thread(&task.thread) {
            return None;
        }
        Some(format!("codex://threads/{}", task.thread))
    }

    pub(crate) fn open_task(&self, id: &str) -> Result<(), &'static str> {
        let url = self
            .task_url(id, now())
            .ok_or("这条 Codex 会话已从任务列表移除")?;
        open_url(&url)
    }
}

#[derive(Default)]
pub(crate) struct Watcher {
    last: Option<Snapshot>,
    pending: Option<Receiver<Snapshot>>,
    next_at: Option<Instant>,
}

impl Watcher {
    pub(crate) fn poll(&mut self, enabled: bool) -> Option<Snapshot> {
        if !enabled {
            *self = Self::default();
            return None;
        }
        if let Some(pending) = &self.pending {
            match pending.try_recv() {
                Ok(snapshot) => {
                    self.pending = None;
                    if self.last.as_ref() != Some(&snapshot) {
                        self.last = Some(snapshot.clone());
                        return Some(snapshot);
                    }
                }
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => self.pending = None,
            }
        }
        let now = Instant::now();
        if self.next_at.is_none_or(|next| now >= next) {
            self.next_at = Some(now + Duration::from_secs(1));
            let (sender, receiver) = mpsc::channel();
            if std::thread::Builder::new()
                .name("codex-tasks".into())
                .spawn(move || {
                    let _ = sender.send(snapshot());
                })
                .is_ok()
            {
                self.pending = Some(receiver);
            }
        }
        None
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn directory() -> PathBuf {
    let root = if std::env::var_os("DAOZAI_DATA_DIR").is_some() {
        crate::model::config_dir()
    } else {
        std::env::var_os("LOCALAPPDATA")
            .map(|local| PathBuf::from(local).join("Daozai"))
            .unwrap_or_else(crate::model::config_dir)
    };
    root.join("codex-task-hooks")
}

fn valid_thread(value: &str) -> bool {
    if let Some(suffix) = value.strip_prefix("thr_") {
        return (3..=60).contains(&suffix.len())
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    }
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn fresh(at: i64, now: i64) -> bool {
    (0..=MAX_AGE_MS).contains(&now.saturating_sub(at))
}

fn read_json<T: serde::de::DeserializeOwned>(input: impl Read, limit: u64) -> Option<T> {
    let mut bytes = Vec::new();
    input.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit)
        .then(|| serde_json::from_slice(&bytes).ok())
        .flatten()
}

fn read_record(path: &Path) -> Option<Record> {
    if !fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    read_json(File::open(path).ok()?, RECORD_LIMIT)
}

fn record_path(root: &Path, thread: &str) -> PathBuf {
    root.join(format!("{thread}.json"))
}

fn record_files(root: &Path) -> io::Result<Vec<(i64, PathBuf, String)>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(root)?
        .take(MAX_RECORDS * 2)
        .filter_map(Result::ok)
    {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let Some(thread) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
            .filter(|thread| valid_thread(thread))
            .map(str::to_owned)
        else {
            continue;
        };
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        entries.push((
            chrono::DateTime::<chrono::Utc>::from(modified).timestamp_millis(),
            entry.path(),
            thread,
        ));
    }
    entries.sort_unstable_by(|left, right| right.cmp(left));
    Ok(entries)
}

fn capture(root: &Path, hook: Hook, now: i64) -> io::Result<()> {
    if !valid_thread(&hook.session_id) {
        return Ok(());
    }
    let status = match hook.hook_event_name.as_str() {
        "UserPromptSubmit" | "PreModelRequest" => Status::Running,
        "PermissionRequest" => Status::WaitingApproval,
        "Stop" => Status::Completed,
        "Interrupt" | "SessionEnd" => Status::Unknown,
        _ => return Ok(()),
    };
    let turn = hook.turn_id.filter(|turn| {
        !turn.is_empty()
            && turn.len() <= 100
            && turn
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    });
    fs::create_dir_all(root)?;
    let path = record_path(root, &hook.session_id);
    let old = read_record(&path);
    if old.as_ref().is_some_and(|old| {
        old.updated_at > now
            || (hook.hook_event_name != "UserPromptSubmit"
                && old
                    .turn
                    .as_ref()
                    .zip(turn.as_ref())
                    .is_some_and(|(a, b)| a != b))
    }) {
        return Ok(());
    }
    if status == Status::Unknown
        && old
            .as_ref()
            .is_none_or(|old| old.status == Status::Completed)
    {
        return Ok(());
    }
    if status == Status::Running
        && hook.hook_event_name == "PreModelRequest"
        && old.as_ref().is_some_and(|old| {
            old.status == Status::Running && now.saturating_sub(old.updated_at) < 60_000
        })
    {
        return Ok(());
    }
    let mut completed_at = old.as_ref().and_then(|record| record.completed_at);
    let mut completed_turn = old
        .as_ref()
        .and_then(|record| record.completed_turn.clone());
    if status == Status::Completed
        && (completed_at.is_none()
            || turn
                .as_ref()
                .is_some_and(|turn| completed_turn.as_ref() != Some(turn))
            || (turn.is_none()
                && old
                    .as_ref()
                    .is_some_and(|old| old.status != Status::Completed)))
    {
        completed_at = Some(now);
        completed_turn = turn.clone();
    }
    let record = Record {
        turn: turn.or_else(|| old.and_then(|record| record.turn)),
        status,
        updated_at: now,
        completed_at,
        completed_turn,
    };
    crate::model::atomic_write(&path, &serde_json::to_vec(&record)?)?;
    // 此目录只保存 hook 生成的短记录。清理过期记录，并限制保留数量。
    if let Ok(entries) = record_files(root) {
        for (index, (modified, entry, _)) in entries.into_iter().enumerate() {
            if entry != path && (index >= MAX_RECORDS || now.saturating_sub(modified) > MAX_AGE_MS)
            {
                let _ = fs::remove_file(entry);
            }
        }
    }
    Ok(())
}

fn snapshot_at(root: &Path, now: i64) -> Snapshot {
    let Ok(entries) = record_files(root) else {
        return Snapshot::default();
    };
    let mut tasks = entries
        .into_iter()
        .filter_map(|(_, path, thread)| {
            let record = read_record(&path)?;
            if !fresh(record.updated_at, now) {
                return None;
            }
            let hash = digest(&SHA256, thread.as_bytes());
            let id: String = hash.as_ref()[..16]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            let age = now.saturating_sub(record.updated_at);
            let status = if age > ACTIVE_AGE_MS
                && matches!(record.status, Status::Running | Status::WaitingApproval)
            {
                Status::Unknown
            } else {
                record.status
            };
            Some(Task {
                title: format!("Codex 会话 {}", &id[..5]),
                id,
                status,
                updated_at: record.updated_at,
                completed_at: record.completed_at.filter(|&at| fresh(at, now)),
                thread,
            })
        })
        .collect::<Vec<_>>();
    tasks.sort_unstable_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
    tasks.truncate(MAX_TASKS);
    Snapshot {
        connected: !tasks.is_empty(),
        tasks,
    }
}

pub fn snapshot() -> Snapshot {
    snapshot_at(&directory(), now())
}

/// 命令钩子始终中立返回，Codex 自己继续处理原流程。
#[cfg(windows)]
pub fn run_hook() {
    use io::Write;
    use windows::{
        core::w,
        Win32::{
            Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0},
            System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
        },
    };
    if let Some(hook) = read_json(io::stdin().lock(), HOOK_LIMIT) {
        let at = now();
        if let Ok(lock) = unsafe { CreateMutexW(None, false, w!("Local\\Daozai.CodexTaskHooks")) } {
            // 同一会话的多个 Hook 进程共享状态文件，串行更新与清理。
            if matches!(
                unsafe { WaitForSingleObject(lock, 400) },
                WAIT_OBJECT_0 | WAIT_ABANDONED
            ) {
                let _ = capture(&directory(), hook, at);
                let _ = unsafe { ReleaseMutex(lock) };
            }
            let _ = unsafe { CloseHandle(lock) };
        }
    }
    let _ = writeln!(io::stdout().lock(), "{{}}");
}

#[cfg(windows)]
pub(crate) fn open_thread(thread: &str) -> Result<(), &'static str> {
    if !valid_thread(thread) {
        return Err("Codex 会话标识无效");
    }
    open_url(&format!("codex://threads/{thread}"))
}

#[cfg(windows)]
fn open_url(url: &str) -> Result<(), &'static str> {
    use windows::{
        core::{w, PCWSTR},
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    };
    let wide: Vec<_> = url.encode_utf16().chain([0]).collect();
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    (result.0 as usize > 32)
        .then_some(())
        .ok_or("无法打开 Codex 会话，请确认已安装 Codex 桌面版")
}

#[cfg(not(windows))]
fn open_url(_: &str) -> Result<(), &'static str> {
    Err("当前系统不支持打开 Codex 桌面会话")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "019a8fce-443c-73ba-8dbc-8c76914dcbda";
    const SECOND: &str = "019a8fce-443c-73ba-8dbc-8c76914dcbd0";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            Self(std::env::temp_dir().join(format!(
                "daozai-codex-tasks-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            )))
        }

        fn capture(&self, thread: &str, turn: &str, event: &str, at: i64) {
            capture(
                &self.0,
                Hook {
                    session_id: thread.into(),
                    turn_id: Some(turn.into()),
                    hook_event_name: event.into(),
                },
                at,
            )
            .unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn codex_tasks_keep_turn_identity_and_publish_only_supported_statuses() {
        let dir = TempDir::new();
        let at = now();
        assert!(!snapshot_at(&dir.0, at).connected);
        dir.capture(FIRST, "turn_1", "UserPromptSubmit", at);
        dir.capture(SECOND, "turn_2", "UserPromptSubmit", at);
        let first = snapshot_at(&dir.0, at)
            .tasks
            .into_iter()
            .find(|task| task.thread == FIRST)
            .unwrap();
        dir.capture(FIRST, "turn_1", "PermissionRequest", at + 1);
        let waiting = snapshot_at(&dir.0, at + 1);
        assert_eq!(waiting.tasks[0].id, first.id);
        assert_eq!(waiting.tasks[0].status, Status::WaitingApproval);
        assert_eq!(waiting.tasks[1].status, Status::Running);
        dir.capture(FIRST, "turn_1", "PreModelRequest", at + 2);
        assert_eq!(snapshot_at(&dir.0, at + 2).tasks[0].status, Status::Running);
        dir.capture(FIRST, "turn_1", "Stop", at + 3);
        dir.capture(FIRST, "turn_1", "Stop", at + 4);
        let finished = snapshot_at(&dir.0, at + 4);
        assert_eq!(finished.tasks[0].status, Status::Completed);
        assert_eq!(finished.tasks[0].completed_at, Some(at + 3));
        dir.capture(FIRST, "turn_3", "UserPromptSubmit", at + 5);
        dir.capture(FIRST, "turn_1", "Stop", at + 6);
        dir.capture(FIRST, "turn_3", "Interrupt", at + 7);
        let interrupted = snapshot_at(&dir.0, at + 7);
        assert_eq!(interrupted.tasks[0].status, Status::Unknown);
        assert_eq!(interrupted.tasks[0].completed_at, Some(at + 3));
    }

    #[test]
    fn codex_tasks_bind_links_and_keep_raw_hook_payload_out_of_sdk() {
        let dir = TempDir::new();
        let at = now();
        let fixture = serde_json::json!({
            "session_id": FIRST,
            "turn_id": "turn_1",
            "hook_event_name": "Stop",
            "cwd": "private-cwd",
            "last_assistant_message": "private-answer",
            "prompt": "private-prompt"
        });
        let raw = serde_json::to_vec(&fixture).unwrap();
        capture(&dir.0, read_json(raw.as_slice(), HOOK_LIMIT).unwrap(), at).unwrap();
        dir.capture(SECOND, "turn_2", "UserPromptSubmit", at);
        dir.capture("thr_bad/path", "turn_3", "Stop", at);
        dir.capture("thr_unsupported", "turn_4", "PreToolUse", at);
        let snapshot = snapshot_at(&dir.0, at);
        assert_eq!(snapshot.tasks.len(), 2);
        for task in &snapshot.tasks {
            assert_eq!(
                snapshot.task_url(&task.id, at),
                Some(format!("codex://threads/{}", task.thread))
            );
        }
        assert_eq!(snapshot.task_url(FIRST, at), None);
        assert_eq!(
            snapshot.task_url(&snapshot.tasks[0].id, at + MAX_AGE_MS + 1),
            None
        );
        let expired = snapshot_at(&dir.0, at + MAX_AGE_MS + 1);
        assert!(!expired.connected && expired.tasks.is_empty());
        for serialized in [
            serde_json::to_string(&snapshot).unwrap(),
            fs::read_to_string(record_path(&dir.0, FIRST)).unwrap(),
        ] {
            for hidden in ["private-cwd", "private-answer", "private-prompt", FIRST] {
                assert!(!serialized.contains(hidden));
            }
        }
        assert_eq!(
            snapshot_at(&dir.0, at + ACTIVE_AGE_MS + 1)
                .tasks
                .iter()
                .find(|task| task.thread == SECOND)
                .unwrap()
                .status,
            Status::Unknown
        );
    }

    #[test]
    fn codex_tasks_watcher_filters_duplicates_and_revokes_pending_reads() {
        let mut watcher = Watcher {
            next_at: Some(Instant::now() + Duration::from_secs(10)),
            ..Default::default()
        };
        let connected = Snapshot {
            connected: true,
            tasks: Vec::new(),
        };
        let put = |watcher: &mut Watcher, value| {
            let (sender, receiver) = mpsc::channel();
            sender.send(value).unwrap();
            watcher.pending = Some(receiver);
        };
        put(&mut watcher, connected.clone());
        assert_eq!(watcher.poll(true), Some(connected.clone()));
        put(&mut watcher, connected);
        assert_eq!(watcher.poll(true), None);
        put(&mut watcher, Snapshot::default());
        assert_eq!(watcher.poll(false), None);
        assert!(watcher.last.is_none() && watcher.pending.is_none());
    }
}
