//! 共享 Codex App Server 的本机交互。服务令牌、真实请求 ID 和响应都留在宿主。

use eframe::egui;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{ErrorKind, Read},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tungstenite::{
    client::{client_with_config, IntoClientRequest},
    http::{header::AUTHORIZATION, HeaderValue},
    protocol::WebSocketConfig,
    Error, Message, WebSocket,
};
use url::Url;

const URL_ENV: &str = "DAOZAI_CODEX_APP_SERVER_URL";
const TOKEN_ENV: &str = "DAOZAI_CODEX_APP_SERVER_TOKEN_FILE";
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_THREADS: usize = 32;
const MAX_REQUESTS: usize = 32;
const MAX_DETAILS: usize = 6000;
const MAX_PATCHES: usize = 64;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ConnectionStatus {
    #[default]
    Disabled,
    Connecting,
    Connected,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PendingRequest {
    pub id: u64,
    pub thread_id: String,
    pub turn_id: Option<String>,
    pub title: String,
    pub kind: RequestKind,
    pub submitting: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RequestKind {
    Approval {
        details: String,
        can_approve: bool,
        can_deny: bool,
    },
    Questions(Vec<Question>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Question {
    pub id: String,
    pub title: String,
    pub prompt: String,
    pub options: Vec<String>,
    pub free_form: bool,
}

pub(crate) enum Reply {
    Approve,
    Deny,
    Answers(BTreeMap<String, String>),
}

#[derive(Default)]
pub(crate) struct Client {
    snapshot: Snapshot,
    worker: Option<Worker>,
    retry_at: Option<Instant>,
    #[cfg(test)]
    test_endpoint: Option<(String, HeaderValue)>,
}

#[derive(Default)]
struct Snapshot {
    status: ConnectionStatus,
    pending: Vec<PendingRequest>,
}

type Submission = (u64, Reply);
type Updates = Arc<Mutex<Option<Snapshot>>>;

struct Worker {
    submissions: SyncSender<Submission>,
    updates: Updates,
    stopped: Arc<AtomicBool>,
}

impl Client {
    pub(crate) fn configured() -> bool {
        std::env::var_os(URL_ENV).is_some() && std::env::var_os(TOKEN_ENV).is_some()
    }

    #[cfg(test)]
    pub(crate) fn for_test(url: String, token: &str) -> Self {
        let auth = HeaderValue::from_str(&format!("Bearer {token}")).unwrap();
        Self {
            test_endpoint: Some((url, auth)),
            ..Self::default()
        }
    }

    pub(crate) fn is_configured(&self) -> bool {
        #[cfg(test)]
        if self.test_endpoint.is_some() {
            return true;
        }
        Self::configured()
    }

    pub(crate) fn status(&self) -> ConnectionStatus {
        self.snapshot.status
    }

    pub(crate) fn pending(&self) -> &[PendingRequest] {
        &self.snapshot.pending
    }

    pub(crate) fn poll(&mut self, enabled: bool, ctx: &egui::Context) {
        if !enabled || !self.is_configured() {
            self.snapshot = Snapshot::default();
            self.worker = None;
            self.retry_at = None;
            return;
        }
        let now = Instant::now();
        let update = self
            .worker
            .as_ref()
            .and_then(|worker| worker.updates.lock().ok()?.take());
        if let Some(mut update) = update {
            // UI 已送达后台的选择不可因刚生成的旧快照恢复按钮。
            for pending in &mut update.pending {
                if pending.error.is_none()
                    && self
                        .snapshot
                        .pending
                        .iter()
                        .any(|old| old.id == pending.id && old.submitting)
                {
                    pending.submitting = true;
                }
            }
            self.snapshot = update;
            if self.snapshot.status == ConnectionStatus::Unavailable {
                self.worker = None;
                self.retry_at = Some(now + IO_TIMEOUT);
            }
        }
        if self.worker.is_none() && self.retry_at.is_none_or(|retry| now >= retry) {
            self.worker = self.start(ctx.clone());
            self.snapshot.status = if self.worker.is_some() {
                ConnectionStatus::Connecting
            } else {
                ConnectionStatus::Unavailable
            };
            self.retry_at = Some(now + IO_TIMEOUT);
        }
        if let Some(retry) = self.retry_at.filter(|_| self.worker.is_none()) {
            ctx.request_repaint_after(retry.saturating_duration_since(now));
        }
    }

    fn start(&self, ctx: egui::Context) -> Option<Worker> {
        #[cfg(test)]
        if let Some((url, auth)) = self.test_endpoint.clone() {
            return Worker::start(ctx, move || open_socket(&url, auth));
        }
        Worker::start(ctx, open_configured_socket)
    }

    pub(crate) fn submit(&mut self, id: u64, reply: Reply) -> bool {
        let Some(worker) = &self.worker else {
            return false;
        };
        let Some(request) = self
            .snapshot
            .pending
            .iter_mut()
            .find(|request| request.id == id)
        else {
            return false;
        };
        if request.submitting || request.error.is_some() || request.kind.response(&reply).is_none()
        {
            return false;
        }
        if worker.submissions.try_send((id, reply)).is_err() {
            return false;
        }
        request.submitting = true;
        true
    }
}

impl Worker {
    fn start(
        ctx: egui::Context,
        open: impl FnOnce() -> Option<WebSocket<TcpStream>> + Send + 'static,
    ) -> Option<Self> {
        let (submissions, received) = mpsc::sync_channel(MAX_REQUESTS);
        let updates: Updates = Arc::new(Mutex::new(None));
        let worker_updates = Arc::clone(&updates);
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stopped = Arc::clone(&stopped);
        std::thread::Builder::new()
            .name("daozai-codex-live".into())
            .spawn(move || {
                let notify = |snapshot| {
                    if let Ok(mut update) = worker_updates.lock() {
                        *update = Some(snapshot);
                    }
                    ctx.request_repaint();
                };
                if !worker_stopped.load(Ordering::Acquire) {
                    if let Some(mut socket) = open() {
                        run(&mut socket, received, &worker_stopped, &notify);
                    }
                }
                notify(Snapshot {
                    status: ConnectionStatus::Unavailable,
                    pending: Vec::new(),
                });
            })
            .ok()?;
        Some(Self {
            submissions,
            updates,
            stopped,
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

fn local_endpoint(raw: &str) -> Option<(Url, SocketAddr)> {
    let url = Url::parse(raw).ok()?;
    if url.scheme() != "ws"
        || url.host_str() != Some("127.0.0.1")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "/" | "/rpc")
    {
        return None;
    }
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, url.port_or_known_default()?));
    Some((url, addr))
}

fn bearer(path: &Path) -> Option<HeaderValue> {
    if !path.is_absolute() || !path.symlink_metadata().ok()?.file_type().is_file() {
        return None;
    }
    let mut content = String::new();
    File::open(path)
        .ok()?
        .take(4097)
        .read_to_string(&mut content)
        .ok()?;
    if content.len() > 4096 {
        return None;
    }
    let token = content.trim();
    if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return None;
    }
    let mut header = HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
    header.set_sensitive(true);
    Some(header)
}

fn open_configured_socket() -> Option<WebSocket<TcpStream>> {
    let raw = std::env::var(URL_ENV).ok()?;
    let path = std::env::var_os(TOKEN_ENV)?;
    open_socket(&raw, bearer(Path::new(&path))?)
}

fn open_socket(raw: &str, auth: HeaderValue) -> Option<WebSocket<TcpStream>> {
    let (url, addr) = local_endpoint(raw)?;
    let mut request = url.as_str().into_client_request().ok()?;
    request.headers_mut().insert(AUTHORIZATION, auth);
    let stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT).ok()?;
    stream.set_read_timeout(Some(IO_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(IO_TIMEOUT)).ok()?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(256 * 1024))
        .max_frame_size(Some(256 * 1024))
        .max_write_buffer_size(512 * 1024);
    let (socket, _) = client_with_config(request, stream, Some(config)).ok()?;
    socket
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(100)))
        .ok()?;
    Some(socket)
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(untagged)]
enum RpcId {
    Number(i64),
    Text(String),
}

impl RpcId {
    fn parse(value: &Value) -> Option<Self> {
        let id: Self = serde_json::from_value(value.clone()).ok()?;
        if matches!(&id, Self::Text(id) if !identity(id)) {
            return None;
        }
        Some(id)
    }
}

enum Query {
    Initialize,
    Loaded,
    Attach(String),
}

#[derive(Default)]
struct AttachedThread {
    title: Option<String>,
    active_turn: Option<String>,
    ended_turn: Option<String>,
    attached: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ApprovalKind {
    Command,
    File,
    Permissions,
}

struct ActiveRequest {
    display: PendingRequest,
    approval: Option<ApprovalKind>,
    file: Option<String>,
    grant_root: bool,
    submitted_at: Option<Instant>,
}

type PatchKey = (String, String, String);

#[derive(Default)]
struct Session {
    connected: bool,
    sequence: u64,
    queries: BTreeMap<RpcId, (Query, Instant)>,
    threads: BTreeMap<String, AttachedThread>,
    patches: BTreeMap<PatchKey, String>,
    requests: BTreeMap<RpcId, ActiveRequest>,
    seen: BTreeSet<RpcId>,
    dirty: bool,
}

fn send(socket: &mut WebSocket<TcpStream>, value: Value) -> Result<(), Error> {
    socket.send(Message::Text(value.to_string().into()))
}

fn run(
    socket: &mut WebSocket<TcpStream>,
    inputs: Receiver<Submission>,
    stopped: &AtomicBool,
    notify: &impl Fn(Snapshot),
) {
    if stopped.load(Ordering::Acquire) {
        return;
    }
    let mut session = Session::default();
    let mut next_list = Instant::now();
    let init = session.query(Query::Initialize, "initialize", json!({
        "clientInfo":{"name":"daozai_shared_session","title":"岛仔","version":env!("CARGO_PKG_VERSION")},
        "capabilities":{"experimentalApi":true,"requiredHumanApproval":true},
    }), next_list);
    if send(socket, init).is_err() {
        return;
    }

    while !stopped.load(Ordering::Acquire) {
        let now = Instant::now();
        match socket.read() {
            Ok(Message::Text(text)) => {
                let Ok(message) = serde_json::from_str(&text) else {
                    return;
                };
                let Ok(outgoing) = session.receive(message, now) else {
                    return;
                };
                for message in outgoing {
                    if send(socket, message).is_err() {
                        return;
                    }
                }
            }
            Ok(Message::Close(_)) => return,
            Ok(_) => {}
            Err(Error::Io(error))
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return,
        }

        for _ in 0..MAX_REQUESTS {
            if stopped.load(Ordering::Acquire) {
                return;
            }
            match inputs.try_recv() {
                Ok((id, reply)) => {
                    if let Some(value) = session.submit(id, reply, now) {
                        // 一个明确的用户动作最多写一次。连接丢失时不尝试重发。
                        if stopped.load(Ordering::Acquire) || send(socket, value).is_err() {
                            return;
                        }
                    } else {
                        session.dirty = true;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if !session.expire(now) {
            return;
        }
        if session.connected && now >= next_list && !session.has_loaded_query() {
            next_list = now + POLL_INTERVAL;
            let list = session.query(
                Query::Loaded,
                "thread/loaded/list",
                json!({"limit":MAX_THREADS}),
                now,
            );
            if send(socket, list).is_err() {
                return;
            }
        }
        if std::mem::take(&mut session.dirty) {
            notify(session.snapshot());
        }
    }
}

fn next_handle() -> u64 {
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    SEQUENCE.fetch_add(1, Ordering::Relaxed)
}

impl Session {
    fn snapshot(&self) -> Snapshot {
        let mut pending: Vec<_> = self
            .requests
            .values()
            .filter(|item| {
                self.threads
                    .get(&item.display.thread_id)
                    .is_some_and(|thread| thread.attached)
            })
            .map(|item| item.display.clone())
            .collect();
        pending.sort_by_key(|item| item.id);
        Snapshot {
            status: if self.connected {
                ConnectionStatus::Connected
            } else {
                ConnectionStatus::Connecting
            },
            pending,
        }
    }

    fn query(&mut self, query: Query, method: &'static str, params: Value, now: Instant) -> Value {
        self.sequence += 1;
        let id = RpcId::Text(format!("daozai-{}", self.sequence));
        let value = json!({"id":id,"method":method,"params":params});
        self.queries.insert(id, (query, now));
        value
    }

    fn has_loaded_query(&self) -> bool {
        self.queries
            .values()
            .any(|(query, _)| matches!(query, Query::Loaded))
    }

    fn receive(&mut self, message: Value, now: Instant) -> Result<Vec<Value>, ()> {
        let id = RpcId::parse(&message["id"]);
        let Some(method) = message["method"].as_str() else {
            if let Some(id) = id {
                return self.receive_reply(id, &message, now);
            }
            return Ok(Vec::new());
        };
        if !self.connected {
            return Ok(Vec::new());
        }
        let params = &message["params"];
        if let Some(id) = id {
            self.receive_request(id, method, params)?;
        } else {
            self.receive_notification(method, params);
        }
        Ok(Vec::new())
    }

    fn receive_reply(
        &mut self,
        id: RpcId,
        message: &Value,
        now: Instant,
    ) -> Result<Vec<Value>, ()> {
        if let Some((query, _)) = self.queries.remove(&id) {
            let result = &message["result"];
            return Ok(match query {
                Query::Initialize => {
                    if !result.is_object() || !message["error"].is_null() {
                        return Err(());
                    }
                    self.connected = true;
                    self.dirty = true;
                    vec![json!({"method":"initialized"})]
                }
                Query::Loaded => self.attach_loaded(result, now),
                Query::Attach(expected) => {
                    let thread = &result["thread"];
                    if thread["id"].as_str() != Some(expected.as_str()) {
                        self.requests
                            .retain(|_, item| item.display.thread_id != expected);
                        return Ok(Vec::new());
                    }
                    if let Some(attached) = self.threads.get_mut(&expected) {
                        attached.attached = true;
                        attached.title = readable_line(&thread["name"], 120);
                        if let Some(title) = &attached.title {
                            for request in self
                                .requests
                                .values_mut()
                                .filter(|item| item.display.thread_id == expected)
                            {
                                request.display.title.push_str(&format!(" · {title}"));
                            }
                        }
                    }
                    self.dirty = true;
                    Vec::new()
                }
            });
        }
        if !message["error"].is_null() {
            if let Some(request) = self
                .requests
                .get_mut(&id)
                .filter(|request| request.submitted_at.is_some())
            {
                request.reject("Codex 没有接受这次操作，请回到会话确认。");
                self.dirty = true;
            }
        }
        Ok(Vec::new())
    }

    fn attach_loaded(&mut self, result: &Value, now: Instant) -> Vec<Value> {
        let Some(list) = result["data"].as_array() else {
            return Vec::new();
        };
        let loaded: BTreeSet<_> = list
            .iter()
            .take(MAX_THREADS)
            .filter_map(|entry| parse_identity(entry))
            .collect();
        self.threads.retain(|id, _| loaded.contains(id));
        let old_len = self.requests.len();
        self.requests
            .retain(|_, request| loaded.contains(&request.display.thread_id));
        self.patches
            .retain(|(thread, _, _), _| loaded.contains(thread));
        self.dirty |= self.requests.len() != old_len;

        let mut outgoing = Vec::new();
        for id in loaded {
            if self.threads.entry(id.clone()).or_default().attached
                || self
                    .queries
                    .values()
                    .any(|(query, _)| matches!(query, Query::Attach(existing) if *existing == id))
            {
                continue;
            }
            let params = json!({"threadId":id,"excludeTurns":true});
            outgoing.push(self.query(Query::Attach(id), "thread/resume", params, now));
        }
        outgoing
    }

    fn receive_request(&mut self, rpc_id: RpcId, method: &str, params: &Value) -> Result<(), ()> {
        if self.seen.contains(&rpc_id) || self.requests.len() >= MAX_REQUESTS {
            return Ok(());
        }
        let (Some(thread_id), Some(turn_id)) = (
            parse_identity(&params["threadId"]),
            parse_identity(&params["turnId"]),
        ) else {
            return Ok(());
        };
        let Some(attached) = self.threads.get_mut(&thread_id) else {
            return Ok(());
        };
        if attached
            .active_turn
            .as_ref()
            .is_some_and(|active| *active != turn_id)
            || attached.ended_turn.as_ref() == Some(&turn_id)
        {
            return Ok(());
        }

        let (label, kind, approval, file, grant_root) = match method {
            "item/commandExecution/requestApproval"
                if params["kind"].is_null()
                    || matches!(
                        params["kind"].as_str(),
                        Some("command" | "humanCommand" | "writeStdin")
                    ) =>
            {
                (
                    "命令审批",
                    command_approval(params),
                    Some(ApprovalKind::Command),
                    None,
                    false,
                )
            }
            "item/fileChange/requestApproval" => {
                let Some(item_id) = parse_identity(&params["itemId"]) else {
                    return Ok(());
                };
                let grant_root = !params["grantRoot"].is_null();
                let patch =
                    self.patches
                        .get(&(thread_id.clone(), turn_id.clone(), item_id.clone()));
                (
                    "文件改动审批",
                    file_approval(patch, grant_root, decision_available(params, "decline")),
                    Some(ApprovalKind::File),
                    Some(item_id),
                    grant_root,
                )
            }
            "item/permissions/requestApproval" => (
                "权限审批",
                permissions_approval(params),
                Some(ApprovalKind::Permissions),
                None,
                false,
            ),
            "item/tool/requestUserInput" => {
                let Some(questions) = questions(&params["questions"]) else {
                    return Ok(());
                };
                (
                    "等待回答",
                    RequestKind::Questions(questions),
                    None,
                    None,
                    false,
                )
            }
            _ => return Ok(()),
        };
        if self.seen.len() >= 8192 {
            return Err(());
        }
        self.seen.insert(rpc_id.clone());
        attached.active_turn = Some(turn_id.clone());
        let title = attached
            .title
            .as_ref()
            .map_or_else(|| label.to_owned(), |title| format!("{label} · {title}"));
        let display = PendingRequest {
            id: next_handle(),
            thread_id,
            turn_id: Some(turn_id),
            title,
            kind,
            submitting: false,
            error: None,
        };
        self.requests.insert(
            rpc_id,
            ActiveRequest {
                display,
                approval,
                file,
                grant_root,
                submitted_at: None,
            },
        );
        self.dirty = true;
        Ok(())
    }

    fn receive_notification(&mut self, method: &str, params: &Value) {
        let Some(thread) = parse_identity(&params["threadId"]) else {
            return;
        };
        if !self.threads.contains_key(&thread) {
            return;
        }
        match method {
            "serverRequest/resolved" => {
                let Some(id) = RpcId::parse(&params["requestId"]) else {
                    return;
                };
                if self
                    .requests
                    .get(&id)
                    .is_some_and(|request| request.display.thread_id == thread)
                {
                    self.requests.remove(&id);
                    self.dirty = true;
                }
            }
            "turn/started" | "turn/completed" => {
                let Some(turn) = parse_identity(&params["turn"]["id"]) else {
                    return;
                };
                let attached = self.threads.get_mut(&thread).unwrap();
                let started = method == "turn/started";
                if started {
                    attached.active_turn = Some(turn.clone());
                } else {
                    attached.ended_turn = Some(turn.clone());
                    if attached.active_turn.as_ref() == Some(&turn) {
                        attached.active_turn = None;
                    }
                }
                let keep = |id: &str, candidate_turn: &str| {
                    id != thread || ((candidate_turn == turn) == started)
                };
                let old_len = self.requests.len();
                self.requests.retain(|_, request| {
                    keep(
                        &request.display.thread_id,
                        request.display.turn_id.as_deref().unwrap_or(""),
                    )
                });
                self.patches
                    .retain(|(thread, turn, _), _| keep(thread, turn));
                self.dirty |= self.requests.len() != old_len;
            }
            "thread/closed" | "thread/archived" | "thread/deleted" => {
                self.threads.remove(&thread);
                let old_len = self.requests.len();
                self.requests
                    .retain(|_, request| request.display.thread_id != thread);
                self.patches.retain(|(id, _, _), _| *id != thread);
                self.dirty |= self.requests.len() != old_len;
            }
            "item/started" if params["item"]["type"] == "fileChange" => self.update_patch(
                thread,
                &params["turnId"],
                &params["item"]["id"],
                &params["item"]["changes"],
            ),
            "item/fileChange/patchUpdated" => self.update_patch(
                thread,
                &params["turnId"],
                &params["itemId"],
                &params["changes"],
            ),
            _ => {}
        }
    }

    fn update_patch(&mut self, thread: String, turn: &Value, item: &Value, changes: &Value) {
        let (Some(turn), Some(item)) = (parse_identity(turn), parse_identity(item)) else {
            return;
        };
        let key = (thread, turn, item);
        let patch = format_patch(changes);
        if self.patches.get(&key) == patch.as_ref() {
            return;
        }
        self.patches.remove(&key);
        if let Some(patch) = &patch {
            if self.patches.len() == MAX_PATCHES {
                self.patches.pop_first();
            }
            self.patches.insert(key.clone(), patch.clone());
        }
        for request in self.requests.values_mut().filter(|request| {
            request.file.as_ref() == Some(&key.2)
                && request.display.thread_id == key.0
                && request.display.turn_id.as_ref() == Some(&key.1)
        }) {
            if request.submitted_at.is_some() || request.display.error.is_some() {
                continue;
            }
            let can_deny = matches!(
                request.display.kind,
                RequestKind::Approval { can_deny: true, .. }
            );
            request.display.kind = file_approval(patch.as_ref(), request.grant_root, can_deny);
            // 文件内容变化后，已显示的交互句柄失效，必须就新的 diff 明确选择。
            request.display.id = next_handle();
            self.dirty = true;
        }
    }

    fn submit(&mut self, id: u64, reply: Reply, now: Instant) -> Option<Value> {
        let (rpc_id, request) = self
            .requests
            .iter_mut()
            .find(|(_, request)| request.display.id == id)?;
        if request.submitted_at.is_some() || request.display.error.is_some() {
            return None;
        }
        let thread = self.threads.get(&request.display.thread_id)?;
        if !thread.attached || thread.active_turn != request.display.turn_id {
            return None;
        }
        let response = request.display.kind.response(&reply)?;
        let response = if request.approval == Some(ApprovalKind::Permissions) {
            json!({"permissions":{},"scope":"turn"})
        } else {
            response
        };
        request.submitted_at = Some(now);
        request.display.submitting = true;
        self.dirty = true;
        Some(json!({"id":rpc_id,"result":response}))
    }

    fn expire(&mut self, now: Instant) -> bool {
        let mut usable = true;
        self.queries.retain(|_, (query, sent)| {
            if now.saturating_duration_since(*sent) < RESPONSE_TIMEOUT {
                return true;
            }
            usable &= !matches!(query, Query::Initialize);
            false
        });
        for request in self.requests.values_mut() {
            if request
                .submitted_at
                .is_some_and(|sent| now.saturating_duration_since(sent) >= RESPONSE_TIMEOUT)
            {
                request.reject("Codex 尚未确认结果，请回到会话查看。");
                self.dirty = true;
            }
        }
        usable
    }
}

impl ActiveRequest {
    fn reject(&mut self, message: &str) {
        self.submitted_at = None;
        self.display.submitting = false;
        self.display.error = Some(message.to_owned());
    }
}

fn identity(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 160
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

fn parse_identity(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|value| identity(value))
        .map(str::to_owned)
}

fn readable(text: &str, limit: usize, multiline: bool) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= limit
        && text.chars().all(|ch| {
            !matches!(ch, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
                && (!ch.is_control() || multiline && matches!(ch, '\r' | '\n' | '\t'))
        })
}

fn readable_line(value: &Value, limit: usize) -> Option<String> {
    value
        .as_str()
        .filter(|value| readable(value, limit, false))
        .map(str::to_owned)
}

fn decision_available(params: &Value, decision: &str) -> bool {
    let advertised = &params["availableDecisions"];
    advertised.is_null()
        || advertised
            .as_array()
            .is_some_and(|choices| choices.iter().any(|choice| choice == decision))
}

fn command_approval(params: &Value) -> RequestKind {
    let command = params["command"]
        .as_str()
        .filter(|command| readable(command, MAX_DETAILS, true));
    let cwd = readable_line(&params["cwd"], 512);
    let reason = params["reason"]
        .as_str()
        .filter(|reason| readable(reason, 512, true));
    let complete = command
        .zip(cwd.as_deref())
        .map(|(command, cwd)| {
            let mut details = format!("目录　{cwd}\n命令\n{command}");
            if let Some(reason) = reason {
                details.push_str(&format!("\n原因　{reason}"));
            }
            details
        })
        .filter(|details| readable(details, MAX_DETAILS, true));
    let simple = params["networkApprovalContext"].is_null()
        && params["additionalPermissions"].is_null()
        && params["kind"] != "writeStdin";
    let can_approve = simple && complete.is_some() && decision_available(params, "accept");
    let mut details = complete.unwrap_or_else(|| "此请求的命令或工作目录无法完整显示。".into());
    if !simple {
        details.push_str("\n此请求另有权限或授权范围，请在 Codex 查看完整内容。");
    }
    RequestKind::Approval {
        details,
        can_approve,
        can_deny: decision_available(params, "decline"),
    }
}

fn file_approval(patch: Option<&String>, grant_root: bool, can_deny: bool) -> RequestKind {
    let can_approve = patch.is_some() && !grant_root;
    let mut details = patch
        .cloned()
        .unwrap_or_else(|| "尚无可完整展示的文件改动。".into());
    if grant_root {
        details.push_str("\n此请求还涉及目录授权，请在 Codex 查看完整内容。");
    }
    RequestKind::Approval {
        details,
        can_approve,
        can_deny,
    }
}

fn format_patch(changes: &Value) -> Option<String> {
    let changes = changes
        .as_array()
        .filter(|items| (1..=12).contains(&items.len()))?;
    let mut text = String::new();
    for change in changes {
        let path = readable_line(&change["path"], 512)?;
        let kind = match change["kind"]["type"].as_str()? {
            "add" => "新增",
            "delete" => "删除",
            "update" => "修改",
            _ => return None,
        };
        let diff = change["diff"]
            .as_str()
            .filter(|diff| readable(diff, MAX_DETAILS, true))?;
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&format!("{kind}　{path}"));
        let move_to = &change["kind"]["move_path"];
        if !move_to.is_null() {
            text.push_str(&format!(" → {}", readable_line(move_to, 512)?));
        }
        text.push('\n');
        text.push_str(diff);
    }
    readable(&text, MAX_DETAILS, true).then_some(text)
}

fn permissions_approval(params: &Value) -> RequestKind {
    let reason = params["reason"]
        .as_str()
        .filter(|reason| readable(reason, 512, true));
    let permissions = serde_json::to_string_pretty(&params["permissions"])
        .ok()
        .filter(|permissions| permissions != "null" && readable(permissions, 2048, true));
    let mut details = String::from("权限范围请在 Codex 核对。岛仔可拒绝本次请求。");
    if let Some(reason) = reason {
        details.push_str(&format!("\n原因　{reason}"));
    }
    if let Some(permissions) = permissions {
        details.push_str(&format!("\n请求范围\n{permissions}"));
    }
    RequestKind::Approval {
        details,
        can_approve: false,
        can_deny: true,
    }
}

fn questions(payload: &Value) -> Option<Vec<Question>> {
    let questions = payload
        .as_array()
        .filter(|questions| (1..=3).contains(&questions.len()))?;
    let mut seen = BTreeSet::new();
    questions
        .iter()
        .map(|question| {
            if question["isSecret"].as_bool().unwrap_or(false) {
                return None;
            }
            let id = parse_identity(&question["id"]).filter(|id| seen.insert(id.clone()))?;
            let title = readable_line(&question["header"], 120)?;
            let mut prompt = question["question"]
                .as_str()
                .filter(|prompt| readable(prompt, 1200, true))?
                .to_owned();
            let options = if let Some(options) = question["options"].as_array() {
                if options.len() > 8 {
                    return None;
                }
                let mut labels = BTreeSet::new();
                options
                    .iter()
                    .map(|option| {
                        let label = readable_line(&option["label"], 120)
                            .filter(|label| labels.insert(label.clone()))?;
                        if let Some(description) = option["description"]
                            .as_str()
                            .filter(|description| !description.is_empty())
                        {
                            if !readable(description, 320, true) {
                                return None;
                            }
                            prompt.push_str(&format!("\n{label}　{description}"));
                        }
                        Some(label)
                    })
                    .collect::<Option<Vec<_>>>()?
            } else if question["options"].is_null() {
                Vec::new()
            } else {
                return None;
            };
            let free_form = options.is_empty() || question["isOther"].as_bool() == Some(true);
            Some(Question {
                id,
                title,
                prompt,
                options,
                free_form,
            })
        })
        .collect()
}

impl RequestKind {
    fn response(&self, reply: &Reply) -> Option<Value> {
        match (self, reply) {
            (
                Self::Approval {
                    can_approve: true, ..
                },
                Reply::Approve,
            ) => Some(json!({"decision":"accept"})),
            (Self::Approval { can_deny: true, .. }, Reply::Deny) => {
                Some(json!({"decision":"decline"}))
            }
            (Self::Questions(questions), Reply::Answers(answers))
                if questions.len() == answers.len() =>
            {
                let mut output = serde_json::Map::new();
                for question in questions {
                    let answer = answers.get(&question.id)?;
                    if !question.options.contains(answer)
                        && (!question.free_form || !readable(answer, 2048, true))
                    {
                        return None;
                    }
                    output.insert(question.id.clone(), json!({"answers":[answer]}));
                }
                Some(json!({"answers":output}))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const THREAD: &str = "thread-test";
    const TURN: &str = "turn-test";

    fn receive(session: &mut Session, message: Value) -> Vec<Value> {
        session.receive(message, Instant::now()).unwrap()
    }

    fn attached() -> Session {
        let mut session = Session {
            connected: true,
            ..Session::default()
        };
        let messages =
            session.attach_loaded(&json!({"data":[THREAD],"nextCursor":null}), Instant::now());
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["method"], "thread/resume");
        assert_eq!(
            messages[0]["params"],
            json!({"threadId":THREAD,"excludeTurns":true})
        );
        receive(
            &mut session,
            json!({"id":messages[0]["id"],"result":{"thread":{"id":THREAD,"name":"合成会话"}}}),
        );
        session
    }

    fn command(id: i64) -> Value {
        json!({"id":id,"method":"item/commandExecution/requestApproval","params":{
            "threadId":THREAD,"turnId":TURN,"itemId":"cmd","command":"echo synthetic",
            "cwd":"D:\\fixture","availableDecisions":["accept","decline"],
        }})
    }

    fn question(id: i64) -> Value {
        json!({"id":id,"method":"item/tool/requestUserInput","params":{
            "threadId":THREAD,"turnId":TURN,"itemId":"question","questions":[{
                "id":"answer","header":"选择","question":"请选择","isOther":false,"isSecret":false,
                "options":[{"label":"甲","description":"首选"},{"label":"乙","description":""}],
            }],
        }})
    }

    #[test]
    fn codex_live_never_connects_to_dns_external_or_credential_urls() {
        for invalid in [
            "ws://localhost:18522",
            "ws://127.0.0.2:18522",
            "ws://[::1]:18522/",
            "ws://other.invalid:18522",
            "https://127.0.0.1:18522/",
            "ws://a@127.0.0.1:18522/",
            "ws://127.0.0.1:18522/path",
            "ws://127.0.0.1:18522/rpc?key=test",
        ] {
            assert!(local_endpoint(invalid).is_none(), "{invalid}");
        }
        assert_eq!(
            local_endpoint("ws://127.0.0.1:18522/rpc").unwrap().1,
            "127.0.0.1:18522".parse().unwrap()
        );
    }

    #[test]
    fn codex_live_holds_early_replay_until_same_thread_attach_is_confirmed() {
        let mut session = Session {
            connected: true,
            ..Session::default()
        };
        let attach = session
            .attach_loaded(&json!({"data":[THREAD]}), Instant::now())
            .remove(0);
        receive(&mut session, command(84));
        let early = session.requests[&RpcId::Number(84)].display.id;
        assert!(session.snapshot().pending.is_empty());
        assert!(session
            .submit(early, Reply::Approve, Instant::now())
            .is_none());
        receive(
            &mut session,
            json!({"id":attach["id"],"result":{"thread":{"id":THREAD,"name":"同一会话"}}}),
        );
        assert_eq!(session.snapshot().pending[0].id, early);
        assert!(session.snapshot().pending[0].title.contains("同一会话"));
        assert_eq!(
            session.submit(early, Reply::Approve, Instant::now()),
            Some(json!({"id":84,"result":{"decision":"accept"}}))
        );

        let mut session = Session {
            connected: true,
            ..Session::default()
        };
        let attach = session
            .attach_loaded(&json!({"data":[THREAD]}), Instant::now())
            .remove(0);
        receive(&mut session, command(85));
        receive(
            &mut session,
            json!({"id":attach["id"],"result":{"thread":{"id":"other-thread"}}}),
        );
        assert!(session.snapshot().pending.is_empty());
        assert!(session.requests.is_empty());
    }

    #[test]
    fn codex_live_does_not_submit_unknown_unsafe_expired_or_foreign_requests() {
        let mut session = attached();
        let mut unknown = command(30);
        unknown["method"] = json!("mcpServer/elicitation/request");
        receive(&mut session, unknown);
        let mut secret = question(31);
        secret["params"]["questions"][0]["isSecret"] = json!(true);
        receive(&mut session, secret);
        let mut foreign = command(32);
        foreign["params"]["threadId"] = json!("other-thread");
        receive(&mut session, foreign);
        assert!(session.snapshot().pending.is_empty());

        let mut widened = command(33);
        widened["params"]["additionalPermissions"] = json!({"network":{"enabled":true}});
        receive(&mut session, widened);
        let id = session.snapshot().pending[0].id;
        assert!(session.submit(id, Reply::Approve, Instant::now()).is_none());
        assert_eq!(
            session.submit(id, Reply::Deny, Instant::now()),
            Some(json!({"id":33,"result":{"decision":"decline"}}))
        );
        assert!(session.submit(id, Reply::Deny, Instant::now()).is_none());
        receive(
            &mut session,
            json!({"method":"serverRequest/resolved","params":{"threadId":"other-thread","requestId":33}}),
        );
        assert_eq!(session.snapshot().pending.len(), 1);
        assert!(session.expire(Instant::now() + RESPONSE_TIMEOUT));
        assert!(session.snapshot().pending[0].error.is_some());
        assert!(session.submit(id, Reply::Deny, Instant::now()).is_none());
        receive(
            &mut session,
            json!({"method":"turn/completed","params":{"threadId":THREAD,"turn":{"id":TURN}}}),
        );
        assert!(session.snapshot().pending.is_empty());
        receive(&mut session, command(34));
        assert!(session.snapshot().pending.is_empty());
    }

    #[test]
    fn codex_live_requires_current_full_patch_and_declines_permission_as_turn_only() {
        let mut session = attached();
        receive(
            &mut session,
            json!({"id":"file-approval","method":"item/fileChange/requestApproval","params":{
                "threadId":THREAD,"turnId":TURN,"itemId":"file","grantRoot":null,
            }}),
        );
        let old_id = session.snapshot().pending[0].id;
        assert!(session
            .submit(old_id, Reply::Approve, Instant::now())
            .is_none());
        receive(
            &mut session,
            json!({"method":"item/fileChange/patchUpdated","params":{
                "threadId":THREAD,"turnId":TURN,"itemId":"file","changes":[{
                    "path":"synthetic.txt","kind":{"type":"update","move_path":"moved.txt"},"diff":"-A\n+B",
                }],
            }}),
        );
        let patch_id = session.snapshot().pending[0].id;
        assert!(
            matches!(&session.snapshot().pending[0].kind, RequestKind::Approval {details, ..} if details.contains("moved.txt"))
        );
        assert_ne!(patch_id, old_id);
        assert!(session
            .submit(old_id, Reply::Deny, Instant::now())
            .is_none());
        assert_eq!(
            session.submit(patch_id, Reply::Approve, Instant::now()),
            Some(json!({"id":"file-approval","result":{"decision":"accept"}}))
        );

        receive(
            &mut session,
            json!({"id":200,"method":"item/permissions/requestApproval","params":{
                "threadId":THREAD,"turnId":TURN,"itemId":"permission","permissions":{"network":{"enabled":true}},
            }}),
        );
        let perm_id = session.snapshot().pending[1].id;
        assert!(session
            .submit(perm_id, Reply::Approve, Instant::now())
            .is_none());
        assert_eq!(
            session.submit(perm_id, Reply::Deny, Instant::now()),
            Some(json!({"id":200,"result":{"permissions":{},"scope":"turn"}}))
        );
    }

    fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(Instant::now() < deadline, "等待合成 Codex 服务超时");
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    fn read_wire(socket: &mut WebSocket<TcpStream>) -> Value {
        let message = socket.read().unwrap();
        serde_json::from_str(message.to_text().unwrap()).unwrap()
    }

    #[test]
    fn codex_live_sends_only_explicit_choices_to_original_rpc_ids_and_resolves() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let (result_tx, result_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut stream = None;
            wait_until(|| {
                stream = listener.accept().ok().map(|(stream, _)| stream);
                stream.is_some()
            });
            let stream = stream.unwrap();
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            let mut socket = tungstenite::accept_hdr(
                stream,
                |request: &tungstenite::handshake::server::Request, response| {
                    assert_eq!(request.headers()[AUTHORIZATION], "Bearer synthetic-token");
                    Ok(response)
                },
            )
            .unwrap();
            let init = read_wire(&mut socket);
            assert_eq!(init["method"], "initialize");
            assert_eq!(
                init["params"]["capabilities"]["requiredHumanApproval"],
                true
            );
            send(
                &mut socket,
                json!({"id":init["id"],"result":{"userAgent":"mock"}}),
            )
            .unwrap();
            assert_eq!(read_wire(&mut socket)["method"], "initialized");
            let mut choices = 0;
            let mut emitted = false;
            while choices < 2 {
                let request = read_wire(&mut socket);
                match request["method"].as_str() {
                    Some("thread/loaded/list") => send(
                        &mut socket,
                        json!({"id":request["id"],"result":{"data":[THREAD]}}),
                    )
                    .unwrap(),
                    Some("thread/resume") => {
                        assert!(!emitted);
                        assert_eq!(request["params"]["excludeTurns"], true);
                        send(&mut socket, json!({"id":request["id"],"result":{"thread":{"id":THREAD,"name":"合成会话"}}})).unwrap();
                        send(&mut socket, command(141)).unwrap();
                        send(&mut socket, question(142)).unwrap();
                        emitted = true;
                    }
                    None => {
                        assert!(emitted);
                        result_tx.send(request.clone()).unwrap();
                        choices += 1;
                        send(&mut socket, json!({"method":"serverRequest/resolved","params":{"threadId":THREAD,"requestId":request["id"]}})).unwrap();
                    }
                    other => panic!("未知方法：{other:?}"),
                }
            }
            // 留出一个读取循环，先送达回复结束事件再关闭测试服务。
            std::thread::sleep(Duration::from_millis(100));
        });
        let mut client = Client::for_test(format!("ws://{address}/rpc"), "synthetic-token");
        let ctx = egui::Context::default();
        wait_until(|| {
            client.poll(true, &ctx);
            client.pending().len() == 2
        });
        assert_eq!(client.status(), ConnectionStatus::Connected);
        assert!(result_rx.try_recv().is_err());
        let command_id = client.pending()[0].id;
        let question_id = client.pending()[1].id;
        assert!(client.submit(command_id, Reply::Approve));
        assert!(!client.submit(command_id, Reply::Approve));
        assert!(!client.submit(
            question_id,
            Reply::Answers(BTreeMap::from([("answer".into(), "未列出的答案".into())]))
        ));
        assert!(client.submit(
            question_id,
            Reply::Answers(BTreeMap::from([("answer".into(), "乙".into())]))
        ));
        assert_eq!(
            result_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            json!({"id":141,"result":{"decision":"accept"}})
        );
        assert_eq!(
            result_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            json!({"id":142,"result":{"answers":{"answer":{"answers":["乙"]}}}})
        );
        wait_until(|| {
            client.poll(true, &ctx);
            client.pending().is_empty()
        });
        assert!(!client.submit(question_id, Reply::Answers(BTreeMap::new())));
        server.join().unwrap();
    }
}
