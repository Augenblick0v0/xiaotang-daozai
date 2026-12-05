#![cfg(windows)]

use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use tungstenite::{
    accept_hdr,
    handshake::server::{ErrorResponse, Request, Response},
    http::StatusCode,
    Message,
};

const TOKEN: &str = "daozai-fixture-token";
const DEADLINE: Duration = Duration::from_secs(5);
const INITIALIZE: &str = r#"{"id":1,"method":"initialize","params":{"title":"岛仔联调"}} "#;
const RESULT: &str = r#"{"id":1,"result":{}}"#;
const QUESTION: &str = r#"{"id":2,"method":"item/tool/requestUserInput","params":{"threadId":"synthetic-thread","turnId":"synthetic-turn"}}"#;
const RESPONSE: &str = r#"{"id":2,"result":{"answers":{"q":{"answers":["示例答案"]}}}}"#;

struct TokenFile(PathBuf);

impl TokenFile {
    fn new() -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let path = env::temp_dir().join(format!(
            "daozai-codex-adapter-test-{}-{}.token",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&path, format!("{TOKEN}\r\n")).unwrap();
        Self(path)
    }

    fn command(&self, listener: &TcpListener) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_daozai-codex-adapter"));
        command
            .arg("app-server")
            .arg("--analytics-default-enabled")
            .env(
                "DAOZAI_CODEX_APP_SERVER_URL",
                format!("ws://{}", listener.local_addr().unwrap()),
            )
            .env("DAOZAI_CODEX_APP_SERVER_TOKEN_FILE", &self.0);
        command
    }
}

impl Drop for TokenFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn codex_adapter_forwards_rpc_in_both_directions_and_keeps_identity_fields() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let token = TokenFile::new();
    let mut child = token
        .command(&listener)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        let mut ws = accept_hdr(stream, |req: &Request, response: Response| {
            assert_eq!(req.uri().path(), "/");
            assert_eq!(req.headers()["authorization"], format!("Bearer {TOKEN}"));
            Ok(response)
        })
        .unwrap();
        assert_eq!(ws.read().unwrap().into_text().unwrap(), INITIALIZE);
        ws.send(Message::Text(RESULT.into())).unwrap();
        ws.send(Message::Text(QUESTION.into())).unwrap();
        assert_eq!(ws.read().unwrap().into_text().unwrap(), RESPONSE);
        ws.close(None).unwrap();
    });
    let stdout = child.stdout.take().unwrap();
    let (lines, output) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if lines.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let input = child.stdin.as_mut().unwrap();
    write!(input, "{INITIALIZE}\r\n").unwrap();
    input.flush().unwrap();
    assert_eq!(output.recv_timeout(DEADLINE).unwrap(), RESULT);
    assert_eq!(output.recv_timeout(DEADLINE).unwrap(), QUESTION);
    writeln!(input, "{RESPONSE}").unwrap();
    input.flush().unwrap();
    server.join().unwrap();
    let done = child.wait_with_output().unwrap();
    assert!(done.status.success());
    assert!(done.stderr.is_empty());
    assert!(output.try_recv().is_err());
    reader.join().unwrap();
}

#[test]
fn codex_adapter_reports_auth_failure_without_echoing_the_gateway_body() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server_listener = listener.try_clone().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = server_listener.accept().unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        let response = accept_hdr(stream, |_: &Request, _: Response| {
            let mut error = ErrorResponse::new(Some(format!("mock gateway echoed {TOKEN}")));
            *error.status_mut() = StatusCode::UNAUTHORIZED;
            Err(error)
        });
        assert!(response.is_err());
    });
    let output = TokenFile::new().command(&listener).output().unwrap();
    server.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("未接受本机令牌"));
    assert!(!error.contains(TOKEN));
}

#[test]
fn unrelated_invocation_preserves_the_real_cli_exit_code() {
    let output = Command::new(env!("CARGO_BIN_EXE_daozai-codex-adapter"))
        .args(["/d", "/c", "exit 37"])
        .env("DAOZAI_CODEX_REAL_CLI", env::var_os("ComSpec").unwrap())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(37));
}
