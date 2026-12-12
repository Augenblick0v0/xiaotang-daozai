#![cfg(windows)]
//! 岛仔进度专用 MCP 的真实 stdio 联调：
//!
//! - 启动 `daozai.exe --progress-mcp` 子进程，验证 initialize / initialized /
//!   tools/list / 合法与错误调用 / EOF / 超长输入 / 两个客户端并行；
//! - 全程不启动岛仔界面，因此同时验证「岛仔未启动时回执照常」；
//! - 配置往返只使用 `CODEX_HOME` 指向的临时目录，不碰真实用户配置。

use serde_json::Value;
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const DEADLINE: Duration = Duration::from_secs(20);
const ACCEPTED: &str = "daozai-progress:accepted";

/// 临时目录：测试结束（含 panic 展开）时清理。
struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let path = env::temp_dir().join(format!(
            "daozai-progress-stdio-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Client {
    child: Child,
    replies: mpsc::Receiver<String>,
    stderr: Arc<Mutex<String>>,
    home: Temp,
}

impl Client {
    fn start() -> Self {
        let home = Temp::new("stdio");
        let mut child = Command::new(env!("CARGO_BIN_EXE_daozai"))
            .arg("--progress-mcp")
            // 隔离岛仔自己的数据目录与客户端配置根，测试绝不落到真实用户目录。
            .env("DAOZAI_DATA_DIR", home.join("data"))
            .env("CODEX_HOME", home.join("codex"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("无法启动 daozai.exe --progress-mcp");
        let stdout = child.stdout.take().expect("缺少 stdout");
        let stderr = child.stderr.take().expect("缺少 stderr");
        let (sender, replies) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(line) => {
                        if sender.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        let buffer = Arc::new(Mutex::new(String::new()));
        let sink = buffer.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut chunk = String::new();
            while reader.read_line(&mut chunk).unwrap_or(0) > 0 {
                if let Ok(mut text) = sink.lock() {
                    text.push_str(&chunk);
                }
                chunk.clear();
            }
        });
        Self {
            child,
            replies,
            stderr: buffer,
            home,
        }
    }

    fn write(&mut self, line: &str) {
        let stdin = self.child.stdin.as_mut().expect("缺少 stdin");
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
    }

    fn read(&self) -> Value {
        let line = self.replies.recv_timeout(DEADLINE).unwrap_or_else(|_| {
            panic!(
                "等不到回应；stderr：{}",
                self.stderr.lock().unwrap().clone()
            )
        });
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("回应不是 JSON：{line}"))
    }

    fn handshake(&mut self) -> Value {
        self.write(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#);
        let init = self.read();
        self.write(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        init
    }

    fn report(&mut self, id: u32, percent: i64) -> Value {
        self.write(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"report_progress","arguments":{{"percent":{percent}}}}}}}"#
        ));
        self.read()
    }

    /// 关掉 stdin，等子进程自己结束，返回是否为成功退出。
    fn close(mut self) -> bool {
        drop(self.child.stdin.take());
        let deadline = Instant::now() + DEADLINE;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
                _ => {
                    let _ = self.child.kill();
                    let stderr = self.stderr.lock().unwrap().clone();
                    panic!("子进程没有在 EOF 后结束；stderr：{stderr}");
                }
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn handshake_and_tool_contract_over_real_stdio() {
    let mut client = Client::start();

    // 未初始化前不开放工具。
    client.write(r#"{"jsonrpc":"2.0","id":0,"method":"tools/list"}"#);
    assert_eq!(client.read()["error"]["code"], -32002);

    let init = client.handshake();
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "daozai_progress");
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("上报"));

    client.write(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
    let list = client.read();
    let tools = list["result"]["tools"].as_array().expect("tools 应为数组");
    assert_eq!(tools.len(), 1, "专用入口只暴露一项工具：{list}");
    assert_eq!(tools[0]["name"], "report_progress");
    assert_eq!(
        tools[0]["inputSchema"]["properties"]["percent"]["minimum"],
        0
    );
    assert_eq!(
        tools[0]["inputSchema"]["properties"]["percent"]["maximum"],
        100
    );

    // 岛仔本体没有启动，回执照常返回，且是精确的一串。
    for (id, percent) in [(3u32, 68i64), (4, 0), (5, 100)] {
        let reply = client.report(id, percent);
        assert_eq!(reply["result"]["content"][0]["text"], ACCEPTED);
        assert_eq!(
            reply["result"]["content"][0]["text"].as_str().unwrap(),
            ACCEPTED
        );
        assert_eq!(reply["result"]["isError"], Value::Null);
    }

    // 错误调用是工具级错误，不会中断会话。
    for (id, percent) in [(6u32, 101i64), (7, -1)] {
        let reply = client.report(id, percent);
        assert_eq!(reply["result"]["isError"], true);
        assert!(reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("0 到 100"));
    }
    // 其他工具（普通 MCP 的能力）在专用入口不可用。
    client.write(r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"add_todo","arguments":{"text":"x"}}}"#);
    let other = client.read();
    assert_eq!(other["result"]["isError"], true);
    assert!(other["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("report_progress"));
    // 未知方法按协议拒绝。
    client.write(r#"{"jsonrpc":"2.0","id":9,"method":"resources/list"}"#);
    assert_eq!(client.read()["error"]["code"], -32601);

    // 出错后仍然能继续上报。
    assert_eq!(
        client.report(10, 54)["result"]["content"][0]["text"],
        ACCEPTED
    );

    assert!(client.close(), "EOF 后应以成功状态退出");
}

#[test]
fn oversized_request_is_rejected_without_killing_the_session() {
    let mut client = Client::start();
    client.handshake();
    client.write(&"z".repeat(200_000));
    assert_eq!(client.read()["error"]["message"], "请求过大");
    assert_eq!(
        client.report(2, 68)["result"]["content"][0]["text"],
        ACCEPTED
    );
    assert!(client.close());
}

#[test]
fn two_clients_run_side_by_side() {
    let mut first = Client::start();
    let mut second = Client::start();
    first.handshake();
    second.handshake();
    assert_eq!(
        first.report(2, 40)["result"]["content"][0]["text"],
        ACCEPTED
    );
    assert_eq!(
        second.report(2, 90)["result"]["content"][0]["text"],
        ACCEPTED
    );
    assert_eq!(
        first.report(3, 88)["result"]["content"][0]["text"],
        ACCEPTED
    );
    assert!(first.close());
    assert!(second.close());
}

#[test]
fn config_round_trip_in_isolated_codex_home() {
    let home = Temp::new("config");
    let codex = home.join("codex");
    let path = codex.join("config.toml");
    let previous_home = env::var_os("CODEX_HOME");
    let previous_allow = env::var_os("DAOZAI_PROGRESS_DEBUG_PATH_OK");
    env::set_var("CODEX_HOME", &codex);

    assert_eq!(
        daozai::progress_config::config_path().as_deref(),
        Some(path.as_path())
    );
    let detected = daozai::progress_config::detect();
    assert!(detected.contains("未安装"), "{detected}");

    // 没有受控白名单时，测试程序（调试构建）不允许被注册成正式上报服务。
    env::remove_var("DAOZAI_PROGRESS_DEBUG_PATH_OK");
    let exe_is_provisional = env::current_exe()
        .map(|exe| {
            exe.to_string_lossy()
                .to_lowercase()
                .contains("\\target\\debug\\")
        })
        .unwrap_or(false);
    if exe_is_provisional {
        let refused = daozai::progress_config::install().expect_err("调试构建应被拒绝");
        assert!(refused.contains("调试构建"), "{refused}");
        assert!(!path.exists(), "拒绝时不应创建配置文件");
    }

    env::set_var("DAOZAI_PROGRESS_DEBUG_PATH_OK", "1");
    let user = "# 用户注释\nmodel = \"gpt-5\"\n\n[mcp_servers.other]\ncommand = \"other.exe\"\n";
    fs::create_dir_all(&codex).unwrap();
    fs::write(&path, user).unwrap();

    let installed = daozai::progress_config::install().expect("隔离目录里应能安装");
    assert!(installed.contains("已写入岛仔进度上报服务"), "{installed}");
    let body = fs::read_to_string(&path).unwrap();
    assert!(body.starts_with(user), "用户内容必须原样保留：{body}");
    assert!(body.contains("[mcp_servers.daozai_progress]"));
    assert!(body.contains("--progress-mcp"));
    assert!(codex.join("config.toml.daozai-progress.bak").exists());

    let detected = daozai::progress_config::detect();
    assert!(detected.contains("已安装"), "{detected}");

    // 重复安装不改动文件。
    let again = daozai::progress_config::install().unwrap();
    assert!(again.contains("无需改动"), "{again}");
    assert_eq!(fs::read_to_string(&path).unwrap(), body);

    let removed = daozai::progress_config::uninstall().expect("应能撤销");
    assert!(removed.contains("删除岛仔进度段"), "{removed}");
    assert_eq!(fs::read_to_string(&path).unwrap(), user);
    assert!(daozai::progress_config::detect().contains("未安装"));

    match previous_home {
        Some(value) => env::set_var("CODEX_HOME", value),
        None => env::remove_var("CODEX_HOME"),
    }
    match previous_allow {
        Some(value) => env::set_var("DAOZAI_PROGRESS_DEBUG_PATH_OK", value),
        None => env::remove_var("DAOZAI_PROGRESS_DEBUG_PATH_OK"),
    }
}

#[test]
fn dedicated_entry_never_reads_the_generic_configuration() {
    // 专用入口不写任何文件：跑一轮完整会话后，隔离目录里不应出现进度文件。
    let mut client = Client::start();
    client.handshake();
    assert_eq!(
        client.report(2, 68)["result"]["content"][0]["text"],
        ACCEPTED
    );
    let data = client.home.join("data");
    let leftovers: Vec<_> = fs::read_dir(&data)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    assert!(leftovers.is_empty(), "专用入口不应落盘：{leftovers:?}");
    assert!(client.close());
}
