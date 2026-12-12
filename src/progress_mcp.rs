//! 岛仔进度专用 MCP 入口（`daozai.exe --progress-mcp`）。
//!
//! 与 `mcp` 的通用入口完全隔离：这里只认一项工具 `report_progress`，不暴露待办、
//! 日程和番茄计时，不读写用户配置，不开端口，也不向全局进度文件写任何东西。
//! 每次调用只校验整数百分比并原样回执 `daozai-progress:accepted`；真实的任务归属
//! 仍由岛仔从客户端落盘的事件流读取，因此这里不做线程 ID 校验，也不需要岛仔正在运行。
//!
//! 帧处理与 `mcp` 共用同一套约定（单行 JSON-RPC、128 KiB 上限），但为了不依赖
//! Windows 专用的 `mcp` 模块，本文件自带一份等价实现；超长行只回一条错误，
//! 不结束会话，避免客户端一次失误就断掉整轮上报。

use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Read, Write};

/// 与 `src/mcp.rs` 的 `PROTOCOL` 保持一致。
const PROTOCOL: &str = "2025-11-25";
/// 与 `src/mcp.rs` 的 `MAX_FRAME` 保持一致。
const MAX_FRAME: u64 = 128 * 1024;
/// 超长行最多再丢弃这么多字节；超过说明对端不是在发 JSON-RPC，直接结束会话。
const OVERSIZE_DRAIN: u64 = 2 * 1024 * 1024;
/// 唯一工具名，与专用配置里注册的服务名一致（`mcp_servers.daozai_progress`）。
const TOOL: &str = "report_progress";
/// 成功回执的精确内容，客户端与岛仔都按整串比对。
pub const ACCEPTED: &str = "daozai-progress:accepted";
const BAD_PERCENT: &str = "percent 应是 0 到 100 的整数，例如 {\"percent\": 68}。";
const ONLY_TOOL: &str =
    "专用进度入口只提供 report_progress；待办、日程和番茄计时请使用设置里单独启用的普通 AI 接入。";

const INSTRUCTIONS: &str = "这是岛仔的进度上报口。开始一项需要多步的任务时报一次，进入新阶段、要长时间等待或需要用户确认之前再报一次，任务真正完成时报 100；简单问答不必上报，也不要固定心跳。percent 是 0 到 100 的整数，可以下调。岛仔只把这里当作进度来源之一，任务归属由本机事件流判定。";

#[derive(Default)]
pub struct Session {
    negotiated: bool,
    ready: bool,
}

impl Session {
    pub fn new() -> Self {
        Self::default()
    }

    /// 处理一条完整的 JSON-RPC 文本；无需回应（通知）时返回 `None`。
    pub(crate) fn handle(&mut self, bytes: &[u8]) -> Option<Value> {
        let error = |id: Value, code: i64, message: &str| json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}});
        let Ok(message) = serde_json::from_slice::<Value>(bytes) else {
            return Some(error(Value::Null, -32700, "Parse error"));
        };
        if !message.is_object() {
            return Some(error(Value::Null, -32600, "Invalid request"));
        }
        let method = message["method"].as_str();
        let id = message.get("id").cloned();
        if message["jsonrpc"] != "2.0"
            || method.is_none()
            || id.as_ref().is_some_and(|id| !valid_id(id))
        {
            return Some(error(Value::Null, -32600, "Invalid request"));
        }
        let method = method.unwrap();
        let Some(id) = id else {
            if self.negotiated && method == "notifications/initialized" {
                self.ready = true;
            }
            return None;
        };
        let result = match method {
            "initialize" => {
                let Some(version) = message["params"]["protocolVersion"].as_str() else {
                    return Some(error(id, -32602, "Missing protocol version"));
                };
                self.negotiated = true;
                // 重新初始化要重新收到 initialized 通知才开放工具，避免半截状态被当成就绪。
                self.ready = false;
                let version = match version {
                    "2024-11-05" | "2025-03-26" | "2025-06-18" | PROTOCOL => version,
                    _ => PROTOCOL,
                };
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {
                        "name": "daozai_progress",
                        "title": "岛仔进度",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": INSTRUCTIONS,
                })
            }
            "ping" => json!({}),
            "tools/list" if self.ready => tool_list(),
            "tools/call" if self.ready => tool_call(&message["params"]),
            "tools/list" | "tools/call" => {
                return Some(error(id, -32002, "Server not initialized"))
            }
            _ => return Some(error(id, -32601, "Method not found")),
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
}

fn valid_id(id: &Value) -> bool {
    id.is_string() || id.is_i64() || id.is_u64()
}

fn tool_list() -> Value {
    json!({"tools": [{
        "name": TOOL,
        "description": "向岛仔上报当前这一轮任务的完成度。开始、阶段推进、等待前和完成时各报一次，percent 是 0 到 100 的整数。",
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["percent"],
            "properties": {
                "percent": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 100,
                    "description": "这一轮任务已完成的百分比，0 到 100 的整数，可以下调。"
                }
            }
        },
        // 回执只表示「已收到」，不写文件也不碰界面，所以按只读工具标注。
        "annotations": {"readOnlyHint": true, "idempotentHint": true, "openWorldHint": false}
    }]})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PercentArgs {
    percent: i64,
}

fn failure(message: &str) -> Value {
    json!({"content":[{"type":"text","text":message}],"isError":true})
}

fn tool_call(params: &Value) -> Value {
    match params["name"].as_str() {
        Some(TOOL) => {}
        Some(_) => return failure(ONLY_TOOL),
        None => return failure("工具参数无效，请给出 name 与 arguments。"),
    }
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let Ok(args) = serde_json::from_value::<PercentArgs>(args) else {
        return failure(BAD_PERCENT);
    };
    if !(0..=100).contains(&args.percent) {
        return failure(BAD_PERCENT);
    }
    // 只回执，不落盘：岛仔按客户端落盘的事件流认定归属，这里没有第二个真实来源。
    json!({"content":[{"type":"text","text":ACCEPTED}]})
}

/// 逐行读请求、回响应，直到 EOF。供 `run_stdio` 与单元测试共用。
pub(crate) fn serve(input: &mut impl BufRead, output: &mut impl Write) -> io::Result<()> {
    let mut session = Session::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let size = input
            .by_ref()
            .take(MAX_FRAME + 1)
            .read_until(b'\n', &mut line)?;
        if size == 0 {
            return Ok(());
        }
        if size as u64 > MAX_FRAME {
            drain_line(input, line.last() == Some(&b'\n'))?;
            write_frame(
                output,
                &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"请求过大"}}),
            )?;
            continue;
        }
        if let Some(reply) = session.handle(&line) {
            write_frame(output, &reply)?;
        }
    }
}

/// 丢弃超长行的剩余部分；已经读到换行时不用再读。
fn drain_line(input: &mut impl BufRead, ended: bool) -> io::Result<()> {
    if ended {
        return Ok(());
    }
    let mut budget = OVERSIZE_DRAIN;
    let mut scratch = Vec::new();
    while budget > 0 {
        scratch.clear();
        let chunk = budget.min(64 * 1024);
        let size = input.by_ref().take(chunk).read_until(b'\n', &mut scratch)?;
        if size == 0 {
            return Ok(());
        }
        if scratch.last() == Some(&b'\n') {
            return Ok(());
        }
        budget = budget.saturating_sub(size as u64);
    }
    Err(io::Error::new(io::ErrorKind::InvalidData, "MCP 消息过长"))
}

fn write_frame(writer: &mut impl Write, payload: &impl serde::Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, payload)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

/// 专用入口：stdin 逐行读 JSON-RPC，stdout 逐行回，不碰岛仔的界面与配置。
pub fn run_stdio() -> io::Result<()> {
    let mut input = BufReader::new(io::stdin().lock());
    let mut output = io::stdout().lock();
    serve(&mut input, &mut output)
}

/// 设置页「握手可用」用的只读自检：在本进程内跑一遍握手、工具列表和一次合法调用。
///
/// 不启动子进程，不读用户配置，也不产生任何副作用。
pub fn handshake_summary() -> String {
    let mut session = Session::new();
    let Some(init) = session.handle(
        br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
    ) else {
        return "握手自检未通过：initialize 没有回应。".into();
    };
    let name = init["result"]["serverInfo"]["name"]
        .as_str()
        .unwrap_or_default();
    if name != "daozai_progress" {
        return "握手自检未通过：服务名不是 daozai_progress。".into();
    }
    let version = init["result"]["protocolVersion"]
        .as_str()
        .unwrap_or_default();
    if session
        .handle(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .is_some()
    {
        return "握手自检未通过：initialized 通知不应有回应。".into();
    }
    let Some(list) = session.handle(br#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#) else {
        return "握手自检未通过：tools/list 没有回应。".into();
    };
    let tools = list["result"]["tools"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if tools.len() != 1 || tools[0]["name"].as_str() != Some(TOOL) {
        return format!(
            "握手自检未通过：工具列表应只有 {TOOL}，实际 {} 项。",
            tools.len()
        );
    }
    let accepted = session
        .handle(br#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"report_progress","arguments":{"percent":0}}}"#)
        .is_some_and(|reply| reply["result"]["content"][0]["text"] == ACCEPTED);
    if !accepted {
        return "握手自检未通过：合法调用没有回执 daozai-progress:accepted。".into();
    }
    format!("握手可用（协议 {version}，工具 {TOOL}，回执 {ACCEPTED}）。")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(input: &str) -> Vec<Value> {
        let mut output = Vec::new();
        serve(&mut io::Cursor::new(input.as_bytes().to_vec()), &mut output).unwrap();
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn ready_session() -> Session {
        let mut session = Session::new();
        session
            .handle(br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#)
            .unwrap();
        assert!(session
            .handle(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .is_none());
        session
    }

    fn call(session: &mut Session, arguments: &str) -> Value {
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"report_progress","arguments":{arguments}}}}}"#
        );
        session.handle(line.as_bytes()).unwrap()
    }

    #[test]
    fn handshake_exposes_only_the_progress_tool() {
        let mut session = Session::new();
        let early = session
            .handle(br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
            .unwrap();
        assert_eq!(early["error"]["code"], -32002);

        let init = session
            .handle(br#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#)
            .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(init["result"]["serverInfo"]["name"], "daozai_progress");
        assert!(init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("上报"));

        // 未收到 initialized 通知前不开放工具。
        let pending = session
            .handle(br#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#)
            .unwrap();
        assert_eq!(pending["error"]["code"], -32002);
        assert!(session
            .handle(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .is_none());

        let list = session
            .handle(br#"{"jsonrpc":"2.0","id":4,"method":"tools/list"}"#)
            .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], TOOL);
        assert_eq!(
            tools[0]["inputSchema"]["properties"]["percent"]["maximum"],
            100
        );
        assert_eq!(
            tools[0]["inputSchema"]["properties"]["percent"]["minimum"],
            0
        );
        assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
    }

    #[test]
    fn valid_percent_returns_the_exact_receipt() {
        let mut session = ready_session();
        for percent in [0u8, 1, 68, 99, 100] {
            let reply = call(&mut session, &format!("{{\"percent\":{percent}}}"));
            assert_eq!(reply["result"]["isError"], Value::Null);
            assert_eq!(reply["result"]["content"][0]["text"], ACCEPTED);
            assert_eq!(
                reply["result"]["content"][0]["text"].as_str().unwrap(),
                "daozai-progress:accepted"
            );
        }
    }

    #[test]
    fn invalid_percent_is_a_tool_error_not_a_crash() {
        let mut session = ready_session();
        for arguments in [
            r#"{"percent":101}"#,
            r#"{"percent":-1}"#,
            r#"{"percent":68.5}"#,
            r#"{"percent":"68"}"#,
            r#"{"percent":null}"#,
            r#"{}"#,
            r#"{"percent":68,"thread_id":"x"}"#,
            r#"[]"#,
        ] {
            let reply = call(&mut session, arguments);
            assert_eq!(reply["result"]["isError"], true, "arguments={arguments}");
            assert_eq!(reply["result"]["content"][0]["text"], BAD_PERCENT);
        }
        // 出错后会话仍然可用。
        let ok = call(&mut session, r#"{"percent":54}"#);
        assert_eq!(ok["result"]["content"][0]["text"], ACCEPTED);
    }

    #[test]
    fn other_tools_and_methods_stay_out_of_the_dedicated_entry() {
        let mut session = ready_session();
        for name in [
            "add_todo",
            "list_calendar",
            "focus_timer",
            "report_progress_v2",
        ] {
            let line = format!(
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"{name}","arguments":{{}}}}}}"#
            );
            let reply = session.handle(line.as_bytes()).unwrap();
            assert_eq!(reply["result"]["isError"], true, "name={name}");
            assert_eq!(reply["result"]["content"][0]["text"], ONLY_TOOL);
        }
        for method in ["resources/list", "prompts/list", "tools/other"] {
            let line = format!(r#"{{"jsonrpc":"2.0","id":9,"method":"{method}"}}"#);
            let reply = session.handle(line.as_bytes()).unwrap();
            assert_eq!(reply["error"]["code"], -32601, "method={method}");
        }
        assert_eq!(
            session
                .handle(br#"{"jsonrpc":"2.0","id":8,"method":"ping"}"#)
                .unwrap()["result"],
            json!({})
        );
    }

    #[test]
    fn malformed_messages_are_rejected_without_state_change() {
        let mut session = ready_session();
        assert_eq!(session.handle(b"{").unwrap()["error"]["code"], -32700);
        assert_eq!(session.handle(b"[]").unwrap()["error"]["code"], -32600);
        assert_eq!(
            session.handle(br#"{"id":1,"method":"ping"}"#).unwrap()["error"]["code"],
            -32600
        );
        assert_eq!(
            session
                .handle(br#"{"jsonrpc":"2.0","id":{},"method":"ping"}"#)
                .unwrap()["error"]["code"],
            -32600
        );
        assert_eq!(
            session
                .handle(br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
                .unwrap()["error"]["code"],
            -32602
        );
        // 通知不回应，也不会把未初始化状态当成就绪。
        let mut fresh = Session::new();
        assert!(fresh
            .handle(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .is_none());
        assert_eq!(
            fresh
                .handle(br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
                .unwrap()["error"]["code"],
            -32002
        );
    }

    #[test]
    fn independent_sessions_do_not_share_state() {
        let mut first = ready_session();
        let mut second = Session::new();
        assert_eq!(
            call(&mut first, r#"{"percent":40}"#)["result"]["content"][0]["text"],
            ACCEPTED
        );
        assert_eq!(
            second
                .handle(br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
                .unwrap()["error"]["code"],
            -32002
        );
        let handshake =
            br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#;
        assert_eq!(
            second.handle(handshake).unwrap()["result"]["protocolVersion"],
            "2024-11-05"
        );
    }

    #[test]
    fn oversized_frame_keeps_the_session_alive() {
        let mut input = String::new();
        input.push_str(&"x".repeat(200_000));
        input.push('\n');
        input.push_str(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
        );
        input.push('\n');
        input.push_str(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        input.push('\n');
        input.push_str(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"report_progress","arguments":{"percent":68}}}"#,
        );
        input.push('\n');
        let replies = run(&input);
        assert_eq!(replies.len(), 3);
        assert_eq!(replies[0]["error"]["message"], "请求过大");
        assert_eq!(
            replies[1]["result"]["serverInfo"]["name"],
            "daozai_progress"
        );
        assert_eq!(replies[2]["result"]["content"][0]["text"], ACCEPTED);
    }

    #[test]
    fn unrecoverable_oversize_is_an_io_error() {
        let mut input = "y".repeat((OVERSIZE_DRAIN + MAX_FRAME + 4096) as usize);
        input.push('\n');
        let mut output = Vec::new();
        let error = serve(&mut io::Cursor::new(input.into_bytes()), &mut output).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn eof_closes_the_session_cleanly() {
        let mut input = String::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
        );
        input.push('\n');
        let replies = run(&input);
        assert_eq!(replies.len(), 1);
        assert!(run("").is_empty());
    }

    #[test]
    fn handshake_summary_reports_the_contract_without_side_effects() {
        let summary = handshake_summary();
        assert!(summary.starts_with("握手可用"), "{summary}");
        assert!(summary.contains(TOOL), "{summary}");
    }
}
