//! 事件与轮次模型（T02）：把「本轮跑到哪、算不算结束、进度是谁给的」从各客户端日志格式里拆出来。
//!
//! 这里只有纯数据结构和纯函数：不读盘、不起线程、不看时钟。`task_scan` 负责把日志行喂进来。
//! 规则对齐方案第 3.2 节：
//! - 唯一键 = 来源 + 数据根 + 线程 + 轮次。晚到的上一轮事件只能修旧轮，不能覆盖新轮。
//! - 运行状态、动作、进度分开存：显式成功 / 出错 / 取消优先于同轮的任何活动。
//! - 进度优先级：同轮已确认的 MCP 整数百分比 > 同轮计划的完成比例 > 未知（0 合法，允许 80→60 下调）。
//! - 没有可信结束事件时是「状态待确认」，绝不等于成功。

use serde_json::Value;

use super::Stage;

/// 刚有动静的阈值：有工具的按工具算，没工具的按这个降到「正在思考」。
pub const FRESH_MS: i64 = 10_000;

/// Pacer 的成功回执（实测：`pacer-progress:accepted. Report again as soon as ...`）。
pub const PACER_RECEIPT: &str = "pacer-progress:accepted";
/// 岛仔原生进度服务的成功回执（契约值，见方案第 3.2 节）。
pub const DAOZAI_RECEIPT: &str = "daozai-progress:accepted";

/// 主动上报服务的两套命名空间。岛仔与 Pacer 各用一套，互不冒充。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Upstream {
    Pacer,
    Daozai,
}

impl Upstream {
    /// MCP server 名 → 服务。只认白名单，别的一律不算（避免把别的工具的百分比当进度）。
    pub fn from_server(server: &str) -> Option<Self> {
        let key = server.trim().to_ascii_lowercase().replace(['-', '.'], "_");
        match key.as_str() {
            "pacer_progress" | "pacer" | "codex_pacer" | "pacerprogress" => Some(Self::Pacer),
            "daozai_progress" | "daozai" | "daozai_pacer" => Some(Self::Daozai),
            _ => None,
        }
    }

    /// `mcp__pacer_progress__report_progress` / 只写 `pacer_progress__report_progress` 都要认。
    pub fn from_tool_path(path: &str) -> Option<Self> {
        let mut parts = path.trim().split("__");
        let head = parts.next()?;
        // 正常是 `mcp__server__tool`；有的客户端只写 `server__tool`。
        let server = if head.eq_ignore_ascii_case("mcp") || head.eq_ignore_ascii_case("null") {
            parts.next()?
        } else {
            head
        };
        Self::from_server(server)
    }

    /// 只有这条回执才算「工具真的收到了」。回执前后可以有别的文字（实测带 Wall time 前缀）。
    pub fn receipt(self) -> &'static str {
        match self {
            Self::Pacer => PACER_RECEIPT,
            Self::Daozai => DAOZAI_RECEIPT,
        }
    }

    /// 写进 `TaskMeta.progress_source` 的展示名。
    pub fn label(self) -> &'static str {
        match self {
            Self::Pacer => "Pacer",
            Self::Daozai => "岛仔",
        }
    }
}

/// 计划（`update_plan` / TodoWrite / DSH 待办）在 `TaskMeta.progress_source` 里的值。
pub const PLAN_SOURCE: &str = "计划";

/// `report_progress` 的参数只认整数百分比：0 合法、100 合法，浮点 / 字符串 / 越界一律不认。
/// Agent 偶尔会写 68.5 或 "68"，那不是工具契约里的东西，当作没有上报。
pub fn percent_from_arguments(args: &Value) -> Option<u8> {
    let percent = args.as_object()?.get("percent")?;
    let n = percent.as_i64()?;
    u8::try_from(n).ok().filter(|n| *n <= 100)
}

/// 旧格式的 `arguments` 是字符串形式的 JSON。
pub fn percent_from_json_str(raw: &str) -> Option<u8> {
    let value: Value = serde_json::from_str(raw).ok()?;
    percent_from_arguments(&value)
}

/// 一次被接受的上报。
#[derive(Clone, Debug, PartialEq)]
pub struct ProgressReport {
    pub upstream: Upstream,
    pub percent: u8,
    /// 回执时间（毫秒）。乱序判断用它，不用文件顺序代替。
    pub at_ms: i64,
    /// 同一毫秒时的文件内顺序。
    pub order: u64,
    /// 归属轮次：空串表示「发布时没带，按当时那一轮算」。
    pub turn_id: String,
    /// MCP 调用 id：同一调用可能同时落两种格式，用它可以去重。
    pub call_id: Option<String>,
}

/// 本轮进度：数值、条数、来源、时刻四件套。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    /// 0.0..=1.0，拿不到就是 None（宁可不画，也不编）。
    pub fraction: Option<f32>,
    /// 待办原始条数，岛上的环要把多个会话合起来加权。
    pub items: Option<(u32, u32)>,
    /// `Pacer` / `岛仔` / `计划` / 空。
    pub source: &'static str,
    pub at_ms: i64,
}

/// 一条会话日志里的一轮。
#[derive(Clone, Debug, Default)]
pub struct Turn {
    pub turn_id: String,
    pub title: String,
    pub started_ms: i64,
    pub completed_ms: Option<i64>,
    pub aborted_ms: Option<i64>,
    /// 显式出错（task_complete 带 error）。
    pub failed: bool,
    /// 跑到一半被 max_tokens 之类截断：既不算成功也不算失败。
    pub interrupted: bool,
    pub last_activity_ms: i64,
    pub last_was_tool: bool,
    pub action: String,
    /// 还没配对的工具调用（按调用 id）。
    waiting: std::collections::HashMap<String, Stage>,
    pub open_calls: std::collections::HashSet<String>,
    pub plan: Option<(u32, u32)>,
    pub plan_at_ms: i64,
    pub report: Option<ProgressReport>,
    pub output_tokens: u64,
    pub cached_input: Option<u64>,
    pub input_tokens: Option<u64>,
    pub context_window: Option<u64>,
    /// 本轮第一次出现的文件内顺序。
    pub first_order: u64,
}

impl Turn {
    fn touch(&mut self, at_ms: i64) {
        self.last_activity_ms = self.last_activity_ms.max(at_ms);
    }

    /// 有没有「显式结束」：完成、取消、失败三种都算。
    pub fn has_explicit_end(&self) -> bool {
        self.completed_ms.is_some() || self.aborted_ms.is_some() || self.failed
    }

    /// 本轮阶段。`now_ms` 留给调用方对齐时钟；阶段本身只取决于事件，不拿时间推完成。
    pub fn stage(&self, _now_ms: i64) -> Stage {
        // 取消是终态，优先于同轮的任何活动；但结束之后又有新活动说明还没收场。
        if let Some(aborted) = self.aborted_ms {
            if self.last_activity_ms <= aborted {
                return Stage::Cancelled;
            }
        }
        if self.failed && self.completed_ms.is_some() {
            return Stage::Failed;
        }
        if let Some(done) = self.completed_ms {
            if self.last_activity_ms <= done {
                return Stage::Done;
            }
        }
        if self.interrupted {
            // 被截断的一轮没有可信结束：既不能说成功，也别装成还在跑。
            return Stage::Stale;
        }
        for stage in [Stage::WaitingInput, Stage::WaitingApproval] {
            if self
                .waiting
                .iter()
                .any(|(id, s)| *s == stage && self.open_calls.contains(id))
            {
                return stage;
            }
        }
        if !self.open_calls.is_empty() {
            return Stage::Tool;
        }
        // Codex / Claude 的尾部事件就是它最后在干的事：最后一条是工具就不再假装在思考。
        if self.last_was_tool {
            return Stage::Tool;
        }
        Stage::Thinking
    }

    /// 进度：同轮 MCP 上报优先，其次是计划完成比例。
    pub fn progress(&self) -> Progress {
        if let Some(report) = &self.report {
            return Progress {
                fraction: Some(report.percent as f32 / 100.0),
                items: self.plan,
                source: report.upstream.label(),
                at_ms: report.at_ms,
            };
        }
        if let Some((done, total)) = self.plan {
            if total > 0 {
                return Progress {
                    fraction: Some(done as f32 / total as f32),
                    items: Some((done, total)),
                    source: PLAN_SOURCE,
                    at_ms: self.plan_at_ms,
                };
            }
        }
        Progress {
            fraction: None,
            items: self.plan,
            source: "",
            at_ms: 0,
        }
    }
}

/// 一本「轮次账本」：同一条会话日志里的所有轮，按出现顺序排。
#[derive(Clone, Debug)]
pub struct TurnBook {
    turns: Vec<Turn>,
    order: u64,
    max_turns: usize,
}

impl Default for TurnBook {
    fn default() -> Self {
        Self::new()
    }
}

impl TurnBook {
    pub fn new() -> Self {
        Self {
            turns: Vec::new(),
            order: 0,
            // 只留最近若干轮：旧会话重新打开时，远古轮次对展示没有意义，留着只会涨内存。
            max_turns: 8,
        }
    }

    fn next_order(&mut self) -> u64 {
        self.order = self.order.saturating_add(1);
        self.order
    }

    pub fn turns(&self) -> &[Turn] {
        &self.turns
    }

    /// 收集阶段给轮次补时间兜底用（整份日志没有可信时间戳时用文件 mtime）。
    pub fn turns_mut(&mut self) -> &mut [Turn] {
        &mut self.turns
    }

    pub fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    pub fn current(&self) -> Option<&Turn> {
        self.turns.last()
    }

    pub fn current_id(&self) -> Option<&str> {
        self.turns.last().map(|turn| turn.turn_id.as_str())
    }

    /// 最近一轮的标题：本轮没有（窗口截断、注入内容被排除）就往前找，绝不编。
    pub fn latest_title(&self) -> Option<&str> {
        self.turns
            .iter()
            .rev()
            .map(|turn| turn.title.as_str())
            .find(|title| !title.is_empty())
    }

    /// 事件没带轮次 id 时挂到当前轮：没有当前轮就造一个空 id 的轮。
    fn target(&self, turn_id: Option<&str>) -> String {
        match turn_id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => id.to_string(),
            None => self.current_id().unwrap_or("").to_string(),
        }
    }

    fn slot(&mut self, turn_id: &str) -> &mut Turn {
        if let Some(idx) = self.turns.iter().position(|turn| turn.turn_id == turn_id) {
            return &mut self.turns[idx];
        }
        let order = self.next_order();
        let turn = Turn {
            turn_id: turn_id.to_string(),
            first_order: order,
            ..Turn::default()
        };
        self.turns.push(turn);
        while self.turns.len() > self.max_turns {
            self.turns.remove(0);
        }
        let last = self.turns.len() - 1;
        &mut self.turns[last]
    }

    /// 找一轮；不存在就算了（不能凭一个迟到的 id 造出新轮来）。
    fn find(&mut self, turn_id: &str) -> Option<&mut Turn> {
        self.turns.iter_mut().find(|turn| turn.turn_id == turn_id)
    }

    pub fn on_task_started(
        &mut self,
        turn_id: Option<&str>,
        at_ms: i64,
        context_window: Option<u64>,
    ) {
        let key = self.target(turn_id);
        let turn = self.slot(&key);
        if turn.started_ms == 0 || at_ms < turn.started_ms {
            turn.started_ms = at_ms;
        }
        turn.touch(at_ms);
        if context_window.is_some() {
            turn.context_window = context_window;
        }
    }

    pub fn on_task_complete(&mut self, turn_id: Option<&str>, at_ms: i64, failed: bool) {
        let key = self.target(turn_id);
        let turn = self.slot(&key);
        turn.completed_ms = Some(turn.completed_ms.map_or(at_ms, |prev| prev.max(at_ms)));
        if failed {
            turn.failed = true;
        }
        turn.open_calls.clear();
        turn.touch(at_ms);
    }

    /// 用户主动停止 / 协议中断。
    pub fn on_turn_aborted(&mut self, turn_id: Option<&str>, at_ms: i64) {
        let key = self.target(turn_id);
        let turn = self.slot(&key);
        turn.aborted_ms = Some(turn.aborted_ms.map_or(at_ms, |prev| prev.max(at_ms)));
        turn.open_calls.clear();
        turn.touch(at_ms);
    }

    /// 被 max_tokens 之类截断：留作「待续」，不许算成功。
    pub fn on_turn_interrupted(&mut self, turn_id: Option<&str>, at_ms: i64) {
        let key = self.target(turn_id);
        let turn = self.slot(&key);
        turn.interrupted = true;
        turn.touch(at_ms);
    }

    /// 真人提问：只有**本轮第一条**有效提问当标题（后续消息是正文补充）。
    /// 返回是否真的写入了标题。
    pub fn on_user_message(&mut self, turn_id: Option<&str>, title: &str, at_ms: i64) -> bool {
        let key = self.target(turn_id);
        let turn = self.slot(&key);
        turn.touch(at_ms);
        if turn.started_ms == 0 {
            turn.started_ms = at_ms;
        }
        if turn.title.is_empty() && !title.is_empty() {
            turn.title = title.to_string();
            return true;
        }
        false
    }

    pub fn on_plan(&mut self, turn_id: Option<&str>, done: u32, total: u32, at_ms: i64) {
        let key = self.target(turn_id);
        let turn = self.slot(&key);
        turn.plan = Some((done, total));
        turn.plan_at_ms = at_ms;
        turn.touch(at_ms);
    }

    pub fn on_activity(&mut self, turn_id: Option<&str>, at_ms: i64, tool: bool, action: &str) {
        let key = self.target(turn_id);
        let turn = self.slot(&key);
        turn.last_was_tool = tool;
        if tool && !action.is_empty() {
            turn.action = action.to_string();
        }
        turn.touch(at_ms);
    }

    pub fn on_tool_start(&mut self, turn_id: Option<&str>, at_ms: i64, call_id: &str, name: &str) {
        let key = self.target(turn_id);
        let turn = self.slot(&key);
        if !call_id.is_empty() {
            turn.open_calls.insert(call_id.to_string());
            match name {
                "request_user_input" | "AskUserQuestion" => {
                    turn.waiting.insert(call_id.into(), Stage::WaitingInput);
                }
                "request_permissions" | "ExitPlanMode" => {
                    turn.waiting.insert(call_id.into(), Stage::WaitingApproval);
                }
                _ => {}
            }
        }
        turn.last_was_tool = true;
        let action = action_for_tool(name);
        if !action.is_empty() {
            turn.action = action.to_string();
        }
        turn.touch(at_ms);
    }

    pub fn on_tool_end(&mut self, turn_id: Option<&str>, at_ms: i64, call_id: &str) {
        let key = self.target(turn_id);
        let turn = self.slot(&key);
        if !call_id.is_empty() {
            turn.open_calls.remove(call_id);
            turn.waiting.remove(call_id);
        }
        turn.touch(at_ms);
    }

    pub fn set_tokens(
        &mut self,
        turn_id: Option<&str>,
        output: u64,
        cached_input: Option<u64>,
        input_tokens: Option<u64>,
        context_window: Option<u64>,
    ) {
        let key = self.target(turn_id);
        let turn = self.slot(&key);
        if output > 0 {
            turn.output_tokens = turn.output_tokens.max(output);
        }
        if cached_input.is_some() {
            turn.cached_input = cached_input;
        }
        if input_tokens.is_some() {
            turn.input_tokens = input_tokens;
        }
        if context_window.is_some() {
            turn.context_window = context_window;
        }
    }

    /// 接受一次 MCP 上报。被打回的原因：不属于已知轮次、乱序、同一调用的重复格式。
    pub fn on_report(&mut self, report: ProgressReport) -> bool {
        let key = if report.turn_id.trim().is_empty() {
            // 先把当前轮 id 摘出来（拥有值），免得后面再借 self。
            let current = self.current_id().map(str::to_string);
            match current {
                Some(id) => id,
                None => {
                    // 还没有任何轮：造一个空 id 的轮装它，总比丢掉一条真实回执强。
                    self.slot("");
                    String::new()
                }
            }
        } else {
            report.turn_id.clone()
        };
        let Some(turn) = self.find(&key) else {
            // 轮次已被淘汰 / 不属于这条会话：不能凭一条回报造轮，也不能串到别的轮上。
            return false;
        };
        if let Some(prev) = &turn.report {
            if report.at_ms < prev.at_ms {
                return false;
            }
            if report.at_ms == prev.at_ms && report.order < prev.order {
                return false;
            }
            // 同一次调用落了两种格式（McpToolCall + function_call_output）：只认先到的那份。
            if let (Some(new_id), Some(old_id)) =
                (report.call_id.as_deref(), prev.call_id.as_deref())
            {
                if !new_id.is_empty() && new_id == old_id {
                    return false;
                }
            }
        }
        turn.report = Some(report);
        true
    }
}

/// 工具名 → 展示用的动作。认不出来就留空，界面上退回通用阶段文案。
pub fn action_for_tool(name: &str) -> &'static str {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return "";
    }
    // MCP 调用名是 `mcp__server__tool`，先取最后一段再判。
    let leaf = lower.rsplit("__").next().unwrap_or(lower.as_str());
    match leaf {
        "apply_patch" | "edit" | "write" | "multiedit" | "notebookedit" | "str_replace_editor" => {
            "修改代码"
        }
        "exec_command" | "shell" | "bash" | "pwsh" | "powershell" | "write_stdin"
        | "kill_command" | "run_command" => "执行命令",
        "read" | "read_file" | "view" | "cat" | "open_file" => "读取文件",
        "grep" | "glob" | "search" | "web_search" | "web_search_call" | "codebase_search"
        | "find" | "ls" => "搜索资料",
        "update_plan" | "todowrite" | "todo_write" | "plan" => "更新计划",
        "task" | "agent" | "spawn_agent" | "subagent" => "等待子任务",
        "report_progress" => "上报进度",
        _ => "",
    }
}

/// 从 `result.content[].text` / `output[].text` 里取出所有文本块。
pub fn result_texts(value: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["content", "output"] {
        if let Some(text) = value.get(key).and_then(Value::as_str) {
            out.push(text.to_string());
        }
        if let Some(items) = value.get(key).and_then(Value::as_array) {
            for item in items {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    out.push(text.to_string());
                }
            }
        }
    }
    out
}

/// 回执校验：文本里出现该服务的回执串才算成功。
pub fn receipt_accepted(upstream: Upstream, texts: &[String]) -> bool {
    let needle = upstream.receipt();
    texts.iter().any(|text| {
        text.lines().any(|line| {
            let line = line.trim();
            line == needle
                || (upstream == Upstream::Pacer
                    && line
                        .strip_prefix(needle)
                        .is_some_and(|tail| tail.starts_with('.')))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn report(percent: u8, at_ms: i64, order: u64, turn: &str) -> ProgressReport {
        ProgressReport {
            upstream: Upstream::Pacer,
            percent,
            at_ms,
            order,
            turn_id: turn.to_string(),
            call_id: None,
        }
    }

    #[test]
    fn percent_only_accepts_integer_in_range() {
        assert_eq!(percent_from_arguments(&json!({"percent": 0})), Some(0));
        assert_eq!(percent_from_arguments(&json!({"percent": 68})), Some(68));
        assert_eq!(percent_from_arguments(&json!({"percent": 100})), Some(100));
        // 非整数 / 越界 / 字符串 / 缺字段都不算「工具上报」。
        assert_eq!(percent_from_arguments(&json!({"percent": 68.5})), None);
        assert_eq!(percent_from_arguments(&json!({"percent": "68"})), None);
        assert_eq!(percent_from_arguments(&json!({"percent": -1})), None);
        assert_eq!(percent_from_arguments(&json!({"percent": 101})), None);
        assert_eq!(percent_from_arguments(&json!({"progress": 68})), None);
        assert_eq!(percent_from_arguments(&json!("68")), None);
        // 旧格式：arguments 是字符串形式的 JSON。
        assert_eq!(percent_from_json_str("{\"percent\": 42}"), Some(42));
        assert_eq!(percent_from_json_str("不是 JSON"), None);
    }

    #[test]
    fn upstream_whitelist_and_receipts_do_not_cross() {
        assert_eq!(
            Upstream::from_server("pacer_progress"),
            Some(Upstream::Pacer)
        );
        assert_eq!(
            Upstream::from_tool_path("mcp__pacer_progress__report_progress"),
            Some(Upstream::Pacer)
        );
        assert_eq!(
            Upstream::from_tool_path("mcp__daozai_progress__report_progress"),
            Some(Upstream::Daozai)
        );
        // 别的 MCP 工具不是进度来源。
        assert_eq!(Upstream::from_server("mempalace"), None);
        assert_eq!(Upstream::from_tool_path("mcp__mempalace__status"), None);
        assert_eq!(Upstream::from_server(""), None);

        let pacer = vec![format!(
            "Wall time: 0.0164 seconds\nOutput:\n{PACER_RECEIPT}. 继续"
        )];
        assert!(receipt_accepted(Upstream::Pacer, &pacer));
        // 岛仔的回执不能被当成 Pacer 的，反之亦然。
        assert!(!receipt_accepted(Upstream::Daozai, &pacer));
        let daozai = vec![DAOZAI_RECEIPT.to_string()];
        assert!(receipt_accepted(Upstream::Daozai, &daozai));
        assert!(!receipt_accepted(Upstream::Pacer, &daozai));
        assert!(!receipt_accepted(Upstream::Pacer, &["没有回执".into()]));
    }

    #[test]
    fn progress_prefers_mcp_report_over_plan() {
        let mut book = TurnBook::new();
        book.on_task_started(Some("t1"), 1_000, None);
        book.on_plan(Some("t1"), 2, 5, 1_100);
        let turn = book.current().expect("有本轮");
        assert_eq!(turn.progress().fraction, Some(0.4));
        assert_eq!(turn.progress().source, PLAN_SOURCE);
        assert!(book.on_report(report(68, 1_200, 1, "t1")));
        let turn = book.current().expect("有本轮");
        assert_eq!(turn.progress().fraction, Some(0.68), "MCP 上报盖过计划");
        assert_eq!(turn.progress().source, "Pacer");
        assert_eq!(turn.progress().items, Some((2, 5)), "条数仍然留着给环加权");
        assert_eq!(turn.progress().at_ms, 1_200);
    }

    #[test]
    fn report_may_go_down_but_not_backwards_in_time() {
        let mut book = TurnBook::new();
        book.on_task_started(Some("t1"), 1_000, None);
        assert!(book.on_report(report(80, 2_000, 2, "t1")));
        // 允许下调（方案：AI 发现工作量变大可以报小）。
        assert!(book.on_report(report(60, 3_000, 3, "t1")));
        assert_eq!(book.current().unwrap().report.as_ref().unwrap().percent, 60);
        // 乱序：更早的回执晚到，不许把 60 顶回 80。
        assert!(!book.on_report(report(90, 2_500, 4, "t1")));
        assert_eq!(book.current().unwrap().report.as_ref().unwrap().percent, 60);
        // 同一毫秒按文件顺序判新旧。
        assert!(book.on_report(report(70, 3_000, 5, "t1")));
        assert!(!book.on_report(report(75, 3_000, 4, "t1")));
        assert_eq!(book.current().unwrap().report.as_ref().unwrap().percent, 70);
    }

    #[test]
    fn late_report_only_fixes_the_old_turn() {
        let mut book = TurnBook::new();
        book.on_task_started(Some("t1"), 1_000, None);
        book.on_report(report(90, 1_500, 1, "t1"));
        book.on_task_complete(Some("t1"), 2_000, false);
        book.on_task_started(Some("t2"), 3_000, None);
        // 上一轮的迟到回执：能修 t1，但不能串到本轮 t2。
        assert!(book.on_report(report(100, 1_800, 2, "t1")));
        assert_eq!(book.turns()[0].report.as_ref().unwrap().percent, 100);
        assert!(
            book.current().unwrap().report.is_none(),
            "新轮不许继承旧进度"
        );
        assert_eq!(book.current().unwrap().turn_id, "t2");
        // 不存在的轮次：既不采纳也不得凭空造轮。
        assert!(!book.on_report(report(30, 3_100, 3, "t9")));
        assert_eq!(book.turns().len(), 2);
    }

    #[test]
    fn same_call_in_two_formats_counts_once() {
        let mut book = TurnBook::new();
        book.on_task_started(Some("t1"), 1_000, None);
        let mut first = report(68, 2_000, 1, "t1");
        first.call_id = Some("call_abc".into());
        assert!(book.on_report(first));
        let mut duplicate = report(68, 2_000, 2, "t1");
        duplicate.call_id = Some("call_abc".into());
        assert!(!book.on_report(duplicate), "同一调用的两种格式只算一次");
    }

    #[test]
    fn cancel_and_failure_never_become_success() {
        let mut book = TurnBook::new();
        book.on_task_started(Some("t1"), 1_000, None);
        book.on_report(report(100, 1_100, 1, "t1"));
        // 100% 上报不等于结束：还在跑。
        assert_eq!(book.current().unwrap().stage(1_200), Stage::Thinking);
        assert!(book.current().unwrap().stage(1_200).alive());
        book.on_turn_aborted(Some("t1"), 1_300);
        assert_eq!(book.current().unwrap().stage(1_400), Stage::Cancelled);
        assert!(book.current().unwrap().stage(1_400).terminal());
        assert!(!book.current().unwrap().stage(1_400).success());
        assert!(!book.current().unwrap().stage(1_400).alive());

        let mut failed = TurnBook::new();
        failed.on_task_started(Some("t1"), 1_000, None);
        failed.on_task_complete(Some("t1"), 2_000, true);
        assert_eq!(failed.current().unwrap().stage(2_100), Stage::Failed);

        let mut truncated = TurnBook::new();
        truncated.on_task_started(Some("t1"), 1_000, None);
        truncated.on_turn_interrupted(Some("t1"), 2_000);
        assert_eq!(
            truncated.current().unwrap().stage(2_100),
            Stage::Stale,
            "被截断的一轮是待确认，不是成功"
        );
        assert!(!truncated.current().unwrap().stage(2_100).terminal());
    }

    #[test]
    fn explicit_end_wins_over_same_turn_activity() {
        let mut book = TurnBook::new();
        book.on_task_started(Some("t1"), 1_000, None);
        book.on_tool_start(Some("t1"), 1_500, "call_1", "exec_command");
        assert_eq!(book.current().unwrap().stage(1_600), Stage::Tool);
        book.on_tool_end(Some("t1"), 1_700, "call_1");
        book.on_task_complete(Some("t1"), 2_000, false);
        assert_eq!(book.current().unwrap().stage(2_000), Stage::Done);
        // 同一轮里结束之后又出字：说明其实没完，别急着报成功。
        book.on_activity(Some("t1"), 2_500, false, "");
        assert_ne!(book.current().unwrap().stage(2_600), Stage::Done);
    }

    #[test]
    fn title_is_the_first_real_question_of_the_current_turn() {
        let mut book = TurnBook::new();
        book.on_task_started(Some("t1"), 1_000, None);
        book.on_user_message(Some("t1"), "第一轮的问题", 1_100);
        book.on_user_message(Some("t1"), "补充说明", 1_200);
        assert_eq!(book.latest_title(), Some("第一轮的问题"));
        book.on_task_complete(Some("t1"), 2_000, false);
        book.on_task_started(Some("t2"), 3_000, None);
        // 新轮还没提问：标题仍取上一轮有效标题，不要空着。
        assert_eq!(book.latest_title(), Some("第一轮的问题"));
        book.on_user_message(Some("t2"), "第二轮的问题", 3_100);
        assert_eq!(book.latest_title(), Some("第二轮的问题"), "标题跟着本轮走");
        // 空标题永远不占位。
        book.on_user_message(Some("t2"), "", 3_200);
        assert_eq!(book.latest_title(), Some("第二轮的问题"));
    }

    #[test]
    fn action_is_named_from_the_tool() {
        assert_eq!(action_for_tool("exec_command"), "执行命令");
        assert_eq!(action_for_tool("apply_patch"), "修改代码");
        assert_eq!(
            action_for_tool("mcp__pacer_progress__report_progress"),
            "上报进度"
        );
        assert_eq!(action_for_tool("Read"), "读取文件");
        assert_eq!(action_for_tool("Grep"), "搜索资料");
        assert_eq!(action_for_tool("TodoWrite"), "更新计划");
        assert_eq!(action_for_tool("没见过的东西"), "");
        let mut book = TurnBook::new();
        book.on_task_started(Some("t1"), 1_000, None);
        book.on_tool_start(Some("t1"), 1_100, "c1", "apply_patch");
        assert_eq!(book.current().unwrap().action, "修改代码");
    }

    #[test]
    fn turn_book_keeps_only_recent_turns() {
        let mut book = TurnBook::new();
        for i in 0..20 {
            let id = format!("t{i}");
            book.on_task_started(Some(&id), 1_000 + i as i64, None);
        }
        assert!(
            book.turns().len() <= 8,
            "只留最近几轮：{}",
            book.turns().len()
        );
        assert_eq!(book.current_id(), Some("t19"));
    }
}

#[test]
fn waiting_tracks_the_matching_call_only() {
    let mut book = TurnBook::new();
    book.on_task_started(Some("a"), 1, None);
    for (name, stage) in [
        ("AskUserQuestion", Stage::WaitingInput),
        ("request_permissions", Stage::WaitingApproval),
    ] {
        book.on_tool_start(None, 2, "q", name);
        book.on_tool_end(None, 3, "other");
        assert_eq!(book.current().unwrap().stage(3), stage);
        book.on_tool_end(None, 4, "q");
        assert!(!book.current().unwrap().stage(4).needs_user());
    }
}
